//! 内置页面的性能探针（P6 复测；`#[ignore]`，手动跑）。
//!
//! ```text
//! cargo test -p focusflow-core --test panel_perf -- --ignored --nocapture
//! ```
//!
//! 量的是「每一页出这一帧」的墙钟耗时（`Panel::view`），口径与迁移前的面板预算一致：
//! 记账本主列表 p95 ≤ 1.25 ms（`docs/plugin-native-accounting-plan.md` 的判据），其余页面各 ≤ 5 ms。
//! 数据是合成的：2,000 条账（跨 24 个月、6 个分类各带子分类）、20 条定时任务、200 条番茄会话。

use std::time::{Duration, Instant};

use focusflow_core::accounting;
use focusflow_core::panels::{Panel, Registry};
use focusflow_core::paths;
use focusflow_core::pomodoro::{self, Session};
use focusflow_core::scheduler;

const ROUNDS: usize = 80;
const WARMUP: usize = 8;

/// 升序样本的百分位（最近秩法，p 用 0..1）。
fn pct(sorted: &[Duration], p: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    let rank = ((n as f64 - 1.0) * p).round() as usize;
    sorted[rank.min(n - 1)].as_secs_f64() * 1000.0
}

/// 跑一轮：先热 `WARMUP` 次，再连量 `ROUNDS` 次，返回 (p50, p95)，单位 ms。
fn bench(name: &str, panel: &mut dyn Panel) -> (f64, f64) {
    for _ in 0..WARMUP {
        std::hint::black_box(panel.view());
    }
    let mut samples: Vec<Duration> = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        let t = Instant::now();
        std::hint::black_box(panel.view());
        samples.push(t.elapsed());
    }
    samples.sort_unstable();
    let (p50, p95) = (pct(&samples, 0.50), pct(&samples, 0.95));
    println!("PANEL_PERF {name:<22} p50={p50:7.3} ms  p95={p95:7.3} ms");
    (p50, p95)
}

fn seed_accounting(rows: usize) {
    for (i, cat) in ["餐饮", "交通", "购物", "游戏", "房租", "医疗"]
        .iter()
        .enumerate()
    {
        accounting::add_category(cat, "both", &[format!("{cat}子1"), format!("{cat}子2")]);
        let _ = i;
    }
    let today = chrono::Local::now().date_naive();
    for i in 0..rows {
        let cat = ["餐饮", "交通", "购物", "游戏", "房租", "医疗"][i % 6];
        let sub = format!("{cat}子{}", i % 2 + 1);
        let day = today - chrono::Duration::days((i % 720) as i64);
        let date = day.format("%Y-%m-%d").to_string();
        accounting::add_expense_outcome(
            if i % 5 == 0 { "收入" } else { "支出" },
            &format!("条目{i}"),
            Some("测试渠道"),
            &date,
            (i % 500) as f64 + 0.5,
            Some(cat),
            Some(&sub),
            None,
        )
        .expect("种一条账");
    }
}

fn seed_scheduler(n: usize) {
    // 白名单里的目标：config.ini 的 [scheduler] allow_extra 之外的自定义 exe 会被校验拒掉。
    let exe = "C:\\Windows\\System32\\notepad.exe";
    for i in 0..n {
        scheduler::add_task(&format!("任务{i}"), exe, "", "daily", "09:00", true)
            .expect("种一条定时任务");
    }
}

fn seed_pomodoro(n: usize) {
    let today = chrono::Local::now().date_naive();
    for i in 0..n {
        let day = today - chrono::Duration::days((i % 90) as i64);
        let start = format!("{} 09:{:02}:00", day.format("%Y-%m-%d"), i % 60);
        let end = format!("{} 09:{:02}:00", day.format("%Y-%m-%d"), i % 60 + 25);
        pomodoro::save_session(&Session {
            id: 0,
            rtype: "work".to_string(),
            start_time: start,
            end_time: end,
            planned_seconds: 1500,
            actual_seconds: 1500,
            key_count: (i % 200) as i64,
            created_at: String::new(),
        })
        .expect("种一条番茄会话");
    }
}

#[test]
#[ignore = "perf 探针：cargo test -p focusflow-core --test panel_perf -- --ignored --nocapture"]
fn panel_perf_full_pass() {
    let _lock = paths::test_app_dir_lock();
    let _dir = paths::test_app_dir("panel_perf");
    accounting::init_db().expect("建记账库");
    pomodoro::init_db().expect("建番茄库");
    scheduler::init_db().expect("建调度库");
    seed_accounting(2_000);
    seed_scheduler(20);
    seed_pomodoro(200);

    let mut reg = Registry::builtin();
    let mut out: Vec<(&str, f64, f64)> = Vec::new();

    // 记账本：主列表 + 五个子页（子页由动作 id 切过去，与真点击同一条路）。
    let (p50, p95) = bench("accounting_main", reg.get("accounting").expect("记账页"));
    out.push(("accounting_main", p50, p95));
    for (name, action) in [
        ("accounting_stats", "open_stats"),
        ("accounting_profit", "cat_profit"),
        ("accounting_budget", "open_budget"),
        ("accounting_templates", "open_tpl"),
        ("accounting_manage", "open_manage"),
    ] {
        let page = reg.get("accounting").expect("记账页");
        page.action(action);
        let (p50, p95) = bench(name, page);
        out.push((name, p50, p95));
    }

    for id in ["pomodoro", "scheduler", "edge_history"] {
        let (p50, p95) = bench(id, reg.get(id).expect("这一页注册过"));
        out.push((id, p50, p95));
    }

    // 预算：记账主列表 p95 ≤ 1.25 ms（P4 判据），其余各页 ≤ 5 ms。
    let main = out
        .iter()
        .find(|(n, _, _)| *n == "accounting_main")
        .unwrap()
        .2;
    assert!(
        main <= 1.25,
        "记账本主列表 p95 {main:.3} ms 超过 1.25 ms 预算"
    );
    for (name, _, p95) in &out {
        assert!(*p95 <= 5.0, "{name} 的 p95 {p95:.3} ms 超过 5 ms 预算");
    }
    println!("PANEL_PERF_OK pages={}", out.len());
}
