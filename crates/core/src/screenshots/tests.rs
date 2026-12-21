use super::*;
use std::path::PathBuf;

/// 固定"现在"，所有年龄都以它为基准，免得测试跟真实时钟赛跑。
fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000)
}

fn shot(name: &str, age_secs: u64, len: u64) -> Shot {
    Shot {
        name: name.to_string(),
        modified: now() - Duration::from_secs(age_secs),
        len,
    }
}

const DAY: u64 = 86_400;

/// 隔离的临时目录，Drop 时删掉（断言失败也删）。
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("ff_shots_{tag}_{}_{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时截图目录失败");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn put(&self, name: &str, bytes: usize) {
        std::fs::write(self.0.join(name), vec![0u8; bytes]).expect("写夹具失败");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn both_buckets_off_never_selects_anything() {
    let shots = vec![
        shot("snip_20200101_000000_10x10.png", 400 * DAY, 1024),
        shot("screenshot_20200101_000000.png", 300 * DAY, 2048),
    ];
    let picked = select_expired(
        &shots,
        Policy {
            keep_days: 0,
            max_total_mb: 0,
        },
        now(),
    );
    assert!(picked.is_empty(), "两档都关时一张都不许删: {picked:?}");
}

/// 20 张"刚截的"，用来把待判的几张挤出「最新 20 张」那条保护 ——
/// 保护是全目录排名算的（少于 20 张时一张都不会删，那是刻意的保守）。
fn fresh_fillers() -> Vec<Shot> {
    (0..20)
        .map(|i| shot(&format!("snip_fresh_{i:02}.png"), 60 + i as u64, 1))
        .collect()
}

#[test]
fn exactly_n_days_is_kept_and_one_second_more_is_expired() {
    let mut shots = vec![
        // 正好第 90 天：保留。
        shot("snip_a.png", 90 * DAY, 1),
        // 比第 90 天多 1 秒：过期。
        shot("snip_b.png", 90 * DAY + 1, 1),
        // 比第 90 天少 1 秒：保留。
        shot("snip_c.png", 90 * DAY - 1, 1),
    ];
    shots.extend(fresh_fillers());
    let picked = select_expired(&shots, CLEANUP_90_DAYS, now());
    assert_eq!(picked, vec![1], "只有正好超过 90 天的那张该删");
}

#[test]
fn recent_24_hours_is_kept_even_when_it_is_older_than_keep_days() {
    // keep_days=1：30 小时前那张按年龄算过期，23 小时前那张被 24 小时保护钉住。
    let mut shots = vec![
        shot("snip_old.png", 30 * 3600, 1),
        shot("snip_fresh.png", 23 * 3600, 1),
    ];
    shots.extend(fresh_fillers());
    let picked = select_expired(
        &shots,
        Policy {
            keep_days: 1,
            max_total_mb: 0,
        },
        now(),
    );
    assert_eq!(picked, vec![0], "24 小时内的那张不许进清单");
}

#[test]
fn newest_twenty_are_kept_even_when_past_keep_days() {
    // 25 张都过期；最新的 20 张（下标 0..19）仍然保留，只删最旧的 5 张（下标 20..24）。
    let shots: Vec<Shot> = (0..25)
        .map(|i| shot(&format!("snip_{i:02}.png"), 100 * DAY + i as u64, 1))
        .collect();
    let picked = select_expired(
        &shots,
        Policy {
            keep_days: 1,
            max_total_mb: 0,
        },
        now(),
    );
    assert_eq!(
        picked,
        vec![24, 23, 22, 21, 20],
        "只该删最旧的 5 张（最旧在前）"
    );
}

#[test]
fn budget_deletes_from_the_oldest_and_stops_at_the_budget() {
    let mib = 1024 * 1024;
    // 21 张各 1 MiB：最新的 20 张被保底钉住，只有最旧那张可动。
    let shots: Vec<Shot> = (0..21)
        .map(|i| shot(&format!("snip_{i:02}.png"), DAY + (21 - i as u64) * 60, mib))
        .collect();
    // 21 MiB 超了 20 MiB 的预算：从最旧删一张就够，不许删多。
    assert_eq!(
        select_expired(
            &shots,
            Policy {
                keep_days: 0,
                max_total_mb: 20
            },
            now()
        ),
        vec![0]
    );
    // 正好等于预算：一张都不删。
    assert!(
        select_expired(
            &shots,
            Policy {
                keep_days: 0,
                max_total_mb: 21
            },
            now()
        )
        .is_empty(),
        "等于预算不该再删"
    );
}

#[test]
fn usage_sums_count_and_bytes() {
    let shots = vec![shot("snip_a.png", DAY, 10), shot("snip_b.png", DAY, 32)];
    assert_eq!(usage(&shots), (2, 42));
    assert_eq!(usage(&[]), (0, 0));
}

#[test]
fn scan_keeps_only_our_png_files() {
    let dir = TempDir::new("scan");
    dir.put("snip_20260101_120000_10x10.png", 4);
    dir.put("snip_20260101_120001_10x10.PNG", 5);
    dir.put("screenshot_20260101_120002.png", 6);
    // 下面是"不该收"的：用户自己放的 PNG、不是 PNG、自己放的大写前缀。
    dir.put("mine.png", 7);
    dir.put("Snip_uppercase.png", 8);
    dir.put("snip_note.txt", 9);
    std::fs::create_dir(dir.path().join("snip_dir.png")).expect("建子目录失败");
    std::fs::write(dir.path().join("snip_dir.png").join("inner.png"), b"x")
        .expect("写子目录夹具失败");

    let shots = scan(dir.path()).expect("目录读得动");
    let mut names: Vec<&str> = shots.iter().map(|s| s.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "screenshot_20260101_120002.png",
            "snip_20260101_120000_10x10.png",
            "snip_20260101_120001_10x10.PNG",
        ],
        "只认自己的前缀 + .png 扩展名 + 普通文件"
    );
}

#[test]
fn scan_of_a_missing_dir_is_empty_but_a_file_in_its_place_is_an_error() {
    let dir = TempDir::new("missing");
    let gone = dir.path().join("nope");
    assert!(scan(&gone).expect("目录不存在不是错误").is_empty());

    // 同名文件占着位置：read_dir 真失败，必须报错而不是折成"空"。
    let file_as_dir = dir.path().join("occupied");
    std::fs::write(&file_as_dir, b"x").expect("写夹具失败");
    let err = scan(&file_as_dir).expect_err("read_dir 失败要报出来");
    assert!(err.contains("读不了截图目录"), "报错要带上下文: {err}");
}

#[test]
fn scan_reports_metadata_errors_instead_of_treating_them_as_an_empty_dir() {
    // 4 万字符的单段路径：try_exists / read_dir 都会失败（名称过长），不是 NotFound。
    // 旧写法 try_exists().unwrap_or(false) 把它折成「目录不存在」→ Ok(空清单)。
    let too_long = PathBuf::from("x".repeat(40_000));
    let err = scan(&too_long).expect_err("读不了的位置必须报错，不能折成空清单");
    assert!(err.contains("读不了截图目录"), "报错要带上下文: {err}");
}

#[test]
fn our_prefixes_are_recognised_exactly() {
    assert!(is_ours("snip_20260101_120000_10x10.png"));
    assert!(is_ours("screenshot_20260101_120000.png"));
    assert!(!is_ours("Snip_20260101_120000.png"));
    assert!(!is_ours("my_snip_20260101.png"));
    assert!(!is_ours("snip.png"));
}
