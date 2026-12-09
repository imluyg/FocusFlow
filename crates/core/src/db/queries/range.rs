//! 区间内的一问：插件侧 `focusflow.query` 那一块（从 `db/queries/mod.rs` 抽出，逻辑未改）。
//!
//! 一行 = 一个维度（日/小时/键/设备/应用）× 一个量（次数/秒数）；「这一维这一量有没有那一列」
//! 在查库**之前**就判（`supports`/`unsupported_reason`），不支持的组合不许被 SQL 报错折成一片 0。
use super::*;

// ===== 区间内的一问：插件侧 `focusflow.query` 的那一块（方案 3.4 / 9.1）=====

/// 分行维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    /// 按本地日期一行（含首含尾，缺的那天补 0）
    Day,
    /// 按小时一行（0..23，跨天的同一小时合并）
    Hour,
    /// 按前台应用一行
    App,
    /// 按设备一行（别名优先，与设备页同一把尺子）
    Device,
    /// 按键名一行
    Key,
}

/// 要哪个量。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    /// 次数
    Count,
    /// 秒数
    Seconds,
}

impl GroupBy {
    /// 脚本里写的那个词。
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Hour => "hour",
            Self::App => "app",
            Self::Device => "device",
            Self::Key => "key",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "day" => Some(Self::Day),
            "hour" => Some(Self::Hour),
            "app" => Some(Self::App),
            "device" => Some(Self::Device),
            "key" => Some(Self::Key),
            _ => None,
        }
    }
}

impl Metric {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Seconds => "seconds",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "count" => Some(Self::Count),
            "seconds" => Some(Self::Seconds),
            _ => None,
        }
    }
}

/// 这一维 + 这一量在 schema 里到底有没有对应的那一列。
///
/// 写死在这里而不是"试一次看报不报错"：`key_counts` 只有 `count`、`app_usage` 只有 `seconds`、
/// `hourly_counts` 与 `device_counts` 只有 `count`，两列都有的只有 `daily_counts`。
/// 问一列表里没有的量，最坏的写法是让 SQL 报错后被折成一片 0 —— 那正是本仓反复在治的
/// 「读不出来被念成没有」。所以不支持的组合必须**在查库之前**就说出来。
pub fn supports(group: GroupBy, metric: Metric) -> bool {
    matches!(
        (group, metric),
        (GroupBy::Day, Metric::Count)
            | (GroupBy::Day, Metric::Seconds)
            | (GroupBy::Hour, Metric::Count)
            | (GroupBy::Key, Metric::Count)
            | (GroupBy::Device, Metric::Count)
            | (GroupBy::App, Metric::Seconds)
    )
}

/// 不支持的那一句：点名是哪一张表、哪一列没有，而不是只说"参数错"。
pub fn unsupported_reason(group: GroupBy, metric: Metric) -> String {
    let (table, cols) = match group {
        GroupBy::Day => ("daily_counts", "count 与 seconds 两列都有"),
        GroupBy::Hour => ("hourly_counts", "只有 count"),
        GroupBy::App => ("app_usage", "只有 seconds"),
        GroupBy::Device => ("device_counts", "只有 count"),
        GroupBy::Key => ("key_counts", "只有 count"),
    };
    format!(
        "group_by={} 这一维落在 {table}（{cols}），而 metric={} 问的是表里没有的那一列：这次没有查库",
        group.keyword(),
        metric.keyword()
    )
}

/// 按日那一侧的截断：`limit > 0` 时留窗口里**最近**的 `limit` 格（标签仍升序）。
///
/// 不能复用榜那条 `take()`：榜是降序、取前 N 对；按日是升序，取前 N 取到的正是**最旧**
/// 那一段（90 天窗口 + limit=30 交回 9 月），而 `total` 仍是全窗口 —— 读的人只会以为
/// 自己看的是最近 30 天。
fn take_recent(rows: Vec<(String, i64)>, limit: usize) -> Vec<(String, i64)> {
    if limit == 0 || rows.len() <= limit {
        return rows;
    }
    let cut = rows.len() - limit;
    rows.into_iter().skip(cut).collect()
}

/// 区间读数：分行 + 窗口总数 + 这一轮没读全的地方。
#[derive(Debug, Clone, Default)]
pub struct RangeRows {
    /// `(标签, 数值)`。榜那一侧已按次数/时长降序并截到 limit；按日那一侧按标签升序、
    /// `limit > 0` 时只留**窗口里最近**的 limit 天；按小时那一侧恒为 0..23 二十四格
    /// （不受 limit 影响 —— 它是一圈，没有"尾巴"可截）。
    pub rows: Vec<(String, i64)>,
    /// 整个窗口的合计（**不受 limit 影响**：截掉的是榜的尾巴/最近 N 天之外的日子，
    /// 不是漏掉的数）
    pub total: i64,
    /// 每项形如「N 年库X读不出来: 原因」；非空 ⇒ 上面的数只是下界
    pub unreadable: Vec<String>,
}

/// 本地日期区间内的一问，**含首含尾**。
///
/// 三条与既有读数同源的纪律，不是新立的：
/// · 年份清单按 `from.year()..=to.year()` 现算，跨年由这里合并（口径第 2 条），调用方不感知分库；
/// · 榜那一侧的排序走 [`crate::format::cmp_rank_desc`] 那一把唯一的尺子（同分按名字），
///   不然"谁进前 N"每进程一变；
/// · 缺读原样交回，不折成 0。
///
/// `limit = 0` 是"别截"。日期越界与跨度上限由调用方（宿主 API 那一层）先判。
///
/// `limit` 对三种形状的意思不同，这是**定死**的口径（插件文档里也这么写）：
/// · 榜（key/app/device）：按次数/时长降序取前 `limit` 行；
/// · 按日：取窗口里**最近**的 `limit` 天（标签仍升序）。旧写法与榜共用同一个"取前 N"，
///   而按日那一侧是升序 —— 取到的正是**最旧**那一段（90 天窗口 + limit=30 给出 9 月），
///   而 `total` 又是 90 天的和，读的人只会以为自己看的是最近一段；
/// · 按小时：`limit` 不生效，恒交 24 格。0..23 是一圈，没有"最近的 N 个小时"这种东西。
pub fn query_range(
    group: GroupBy,
    metric: Metric,
    from: chrono::NaiveDate,
    to: chrono::NaiveDate,
    limit: usize,
) -> RangeRows {
    let mut out = RangeRows::default();
    if !supports(group, metric) {
        out.unreadable.push(unsupported_reason(group, metric));
        return out;
    }
    // 两端反着传就翻正：走到这里的两端来自 `focusflow.query` 的已校验入口（那头会拒绝
    // `from > to`），这一句是给其它直接调用方的兜底 —— 反着传不该读成一张空榜。
    let (from, to) = if from <= to { (from, to) } else { (to, from) };
    let years: Vec<i32> = (from.year()..=to.year()).collect();
    let from_dk = day_key_of_date(from);
    let to_dk = day_key_of_date(to);
    let span = to_dk - from_dk + 1;
    // 一维一句条件，两界都在里面 —— 与"最近 N 天"那条走的是同一批 per-conn 读手
    let cond = "date_key >= ?1 AND date_key <= ?2";
    let params = [from_dk, to_dk];
    let take = |rows: Vec<(String, i64)>| -> Vec<(String, i64)> {
        if limit == 0 {
            rows
        } else {
            rows.into_iter().take(limit).collect()
        }
    };
    match group {
        GroupBy::Day | GroupBy::Hour => {
            let hourly = group == GroupBy::Hour;
            let (label, pairs, gaps) = if hourly {
                let (p, g) = read_window_years(
                    DOMAIN_HOURLY,
                    &years,
                    from_dk,
                    to_dk,
                    query_hourly_window_in_conn,
                );
                (DOMAIN_HOURLY, p, g)
            } else if metric == Metric::Seconds {
                let (p, g) = read_window_years(
                    DOMAIN_DAILY,
                    &years,
                    from_dk,
                    to_dk,
                    query_daily_seconds_window_in_conn,
                );
                (DOMAIN_DAILY, p, g)
            } else {
                let (p, g) = read_window_years(
                    DOMAIN_DAILY,
                    &years,
                    from_dk,
                    to_dk,
                    query_daily_window_in_conn,
                );
                (DOMAIN_DAILY, p, g)
            };
            // 先把窗口里每一格初始化成 0，再把读回来的行加上去。两维的"一格"不是一种东西：
            // 按日是**区间里的每一天**（缺的那一天 = 那天没数据），按小时是 **0..23 这一圈**
            // （跨天的同一小时已经由 SQL 的 GROUP BY hour 合并）。
            let mut map: HashMap<i64, i64> = HashMap::new();
            if hourly {
                for hour in 0..24 {
                    map.insert(hour, 0);
                }
            } else {
                for i in 0..span {
                    map.insert(from_dk + i, 0);
                }
            }
            for (key, value) in pairs {
                if let Some(slot) = map.get_mut(&key) {
                    *slot += value;
                }
            }
            let mut rows: Vec<(String, i64)> = map
                .iter()
                .filter_map(|(slot, value)| {
                    if hourly {
                        Some((format!("{slot:02}"), *value))
                    } else {
                        day_key_to_date(*slot).map(|d| (d.format("%Y-%m-%d").to_string(), *value))
                    }
                })
                .collect();
            rows.sort();
            out.total = rows.iter().map(|(_, v)| *v).sum();
            // 按日只留最近的 limit 天；按小时是一圈，恒交 24 格（见 take_recent 与函数头）
            out.rows = if hourly {
                rows
            } else {
                take_recent(rows, limit)
            };
            out.unreadable = gaps.into_iter().map(|(_, s)| s).collect();
            // `label` 只用来保证三行读手各自的域名串没写岔（缺读那句话里带着它）
            debug_assert!(!label.is_empty());
        }
        GroupBy::Key | GroupBy::App => {
            let rt = if group == GroupBy::Key {
                gather_rank_totals(&years, DOMAIN_KEYS, cond, &params, |conn, cond, params| {
                    query_stats_in_conn(conn, cond, params, true)
                })
            } else {
                gather_rank_totals(&years, DOMAIN_APPS, cond, &params, query_apps_in_conn)
            };
            let mut rows: Vec<(String, i64)> = rt.rows.into_iter().collect();
            rows.sort_by(|a, b| crate::format::cmp_rank_desc(&a.0, &a.1, &b.0, &b.1));
            out.total = rt.total;
            out.rows = take(rows);
            out.unreadable = rt.unreadable;
        }
        GroupBy::Device => {
            let dt = gather_device_totals(&years, cond, &params);
            let rows: Vec<(String, i64)> =
                dt.devices.into_iter().map(|d| (d.name, d.count)).collect();
            // `merge_device_rows` 已经按次数降序（同一把尺子），这里只截不断
            out.total = dt.total;
            out.rows = take(rows);
            out.unreadable = dt.unreadable;
        }
    }
    out
}
