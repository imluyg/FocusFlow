//! 截图目录（`data/screenshots/`）的占用统计与「过期」选择。
//!
//! 这里只有两件事：**只读扫描**与**纯函数选择**。删除不在这里 —— core 的 windows
//! features 只开得到 `Win32_Storage_FileSystem`，回收站要 `Win32_UI_Shell`，所以真正
//! 动手在 desktop 侧（`SHFileOperationW` + `FOF_ALLOWUNDO`，见 `app_actions.rs`）。
//!
//! 三条口径都来自产品承诺（README：「程序不自动删、也不上传任何东西」）：
//! - **只认自己写的名字**：`snip_`（现版）或 `screenshot_`（旧版）前缀；用户自己放进
//!   目录里的 PNG、以及任何别的东西一律不进清单；
//! - **默认一张都不删**：`Policy` 两档都为 0 时 `select_expired` 返回空集合；
//! - **保底两档**：最近 24 小时的不删、最新 20 张不删 —— 用户刚截的还没顾上看。

use std::path::Path;
use std::time::{Duration, SystemTime};

/// 自己写出来的文件名前缀：`snip_` 是现版（`desktop-native/src/snip/commit.rs`），
/// `screenshot_` 是旧版留下的那一批。大小写按落盘的实际形状**严格**比（写入端全是小写），
/// 不做大小写不敏感匹配：那会把用户手放的 `Snip_某某.png` 也算成"自己的"。
pub const OWN_PREFIXES: [&str; 2] = ["snip_", "screenshot_"];

/// 最近 24 小时内的截图永不进清单。
pub const PROTECT_RECENT: Duration = Duration::from_secs(24 * 60 * 60);

/// 最新 N 张永不进清单（按修改时间排）。
pub const PROTECT_NEWEST: usize = 20;

/// 目录里的一张截图。`modified` 取文件的修改时间（落盘时就是拍照那一刻）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shot {
    pub name: String,
    pub modified: SystemTime,
    pub len: u64,
}

/// 保留策略。**0 = 不启用那一档**（与 `[gui] idle_trim_after_secs` 的 0=关同一口径）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// 早于 N 天（不含正好第 N 天）的截图算过期。
    pub keep_days: u32,
    /// 过期之外，再把总量压到 N MB 以内（从最旧的开始删）。
    pub max_total_mb: u64,
}

/// V1 那颗「清理 90 天前截图…」用的策略：按天，不设总量上限（总量那一档留到 V2）。
pub const CLEANUP_90_DAYS: Policy = Policy {
    keep_days: 90,
    max_total_mb: 0,
};

/// 这个名字是不是我们自己写出来的（`snip_` / `screenshot_` 开头）。
pub fn is_ours(name: &str) -> bool {
    OWN_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// 扫一遍目录，只收"普通文件 + `.png`（大小写不敏感）+ 自己写的前缀"。
///
/// - 目录**不存在** ⇒ 空清单（不是错误：新装、换过数据文件夹、用户清空过）；
/// - `read_dir` 真失败（同名文件占着、共享冲突、权限）⇒ `Err` —— 不许折成"空"，
///   那会让界面念"0 张"而实际上什么都没扫到；
/// - 单个条目问不出大小/时间（扫描途中被删）⇒ 跳过它：看不见的图不许进删除清单。
///
/// 返回按修改时间升序（最旧在前），同时间按名字，便于上层原样展示。
pub fn scan(dir: &Path) -> Result<Vec<Shot>, String> {
    // 直接 read_dir：只有 NotFound 才是「目录不存在」这个正常答案；权限、名称过长、
    // 重解析点成环等失败都必须报 Err。旧写法 try_exists().unwrap_or(false) 把
    // try_exists 的 Err 也折成「不存在」→ Ok(空)，清理页会念「没有该删的」，
    // 其实一张都没扫到 —— 与上面写下的契约相反。
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("读不了截图目录 {}: {e}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in rd {
        let Ok(entry) = entry else { continue };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.to_ascii_lowercase().ends_with(".png") || !is_ours(&name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        out.push(Shot {
            name,
            modified,
            len: meta.len(),
        });
    }
    out.sort_by(|a, b| {
        a.modified
            .cmp(&b.modified)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

/// 总量读数：`(张数, 字节)`。界面那一行「当前 521 张 · 26.6 MB」就是它。
pub fn usage(shots: &[Shot]) -> (usize, u64) {
    (shots.len(), shots.iter().map(|s| s.len).sum())
}

/// 挑出该删的下标（**纯函数**，不碰文件系统；返回按下标对应的修改时间升序）。
///
/// 判定顺序：
/// 1. 保底：最近 24 小时 / 最新 20 张先钉住，任何一档都不许删它们；
/// 2. `keep_days`：年龄 **严格大于** N 天算过期（正好第 N 天保留，差 1 秒不删）；
/// 3. `max_total_mb`：把剩下的总量从最旧的开始删到预算内，**不删多**（等于预算就停）。
///
/// 两档都为 0 ⇒ 空集合（默认关）。
pub fn select_expired(shots: &[Shot], policy: Policy, now: SystemTime) -> Vec<usize> {
    if policy.keep_days == 0 && policy.max_total_mb == 0 {
        return Vec::new();
    }
    let mut chosen = vec![false; shots.len()];
    let protected = protected_flags(shots, now);

    if policy.keep_days > 0 {
        let limit = Duration::from_secs(u64::from(policy.keep_days) * 86_400);
        for (i, shot) in shots.iter().enumerate() {
            if protected[i] {
                continue;
            }
            // 修改时间在"现在"之后（时钟回拨）当新图看，不当过期。
            let Ok(age) = now.duration_since(shot.modified) else {
                continue;
            };
            if age > limit {
                chosen[i] = true;
            }
        }
    }

    if policy.max_total_mb > 0 {
        let budget = policy.max_total_mb.saturating_mul(1024 * 1024);
        let mut total: u64 = shots
            .iter()
            .enumerate()
            .filter(|(i, _)| !chosen[*i])
            .map(|(_, s)| s.len)
            .sum();
        let mut order: Vec<usize> = (0..shots.len())
            .filter(|i| !chosen[*i] && !protected[*i])
            .collect();
        order.sort_by(|&a, &b| {
            shots[a]
                .modified
                .cmp(&shots[b].modified)
                .then_with(|| shots[a].name.cmp(&shots[b].name))
        });
        for i in order {
            if total <= budget {
                break;
            }
            total = total.saturating_sub(shots[i].len);
            chosen[i] = true;
        }
    }

    let mut out: Vec<usize> = (0..shots.len()).filter(|i| chosen[*i]).collect();
    out.sort_by(|&a, &b| {
        shots[a]
            .modified
            .cmp(&shots[b].modified)
            .then_with(|| shots[a].name.cmp(&shots[b].name))
    });
    out
}

/// 保底两档：最新 20 张、以及 24 小时内修改过的。
///
/// 最新 20 张按**全目录**排名算（不是只在本轮候选里算）：否则目录里超过 20 张时，
/// 排名第 21 张的老图会被"最新 20 张"这条自己的保护漏掉。
fn protected_flags(shots: &[Shot], now: SystemTime) -> Vec<bool> {
    let mut order: Vec<usize> = (0..shots.len()).collect();
    order.sort_by(|&a, &b| {
        shots[b]
            .modified
            .cmp(&shots[a].modified)
            .then_with(|| shots[b].name.cmp(&shots[a].name))
    });
    let mut out = vec![false; shots.len()];
    for (rank, &i) in order.iter().enumerate() {
        if rank < PROTECT_NEWEST {
            out[i] = true;
            continue;
        }
        out[i] = match now.duration_since(shots[i].modified) {
            Ok(age) => age < PROTECT_RECENT,
            // 修改时间在未来：时钟回拨或手工改过时间戳，当新图，不删。
            Err(_) => true,
        };
    }
    out
}

#[cfg(test)]
mod tests;
