#![allow(unused_imports)]

use super::super::*;

/// 生产码源码：`mod.rs` + 各子模块拼起来（O1.2 把年限、聚合、区间、设备等大块分文件拆出去了）。
///
/// 每份文件都在自己的 `#[cfg(test)]` 之前切一刀再拼 —— 扫描口径与拆分前那份单文件完全一致
/// （拆分前就是"整份文件切在 `#[cfg(test)]`"）。新拆出一个文件时，这里和它下面的扫描型
/// 用例都必须跟着加，否则守卫会漏扫（拆完不补 = 判据守着一份已经搬空的文件）。
pub(super) fn prod_src() -> String {
    let mut out = String::new();
    for f in [
        include_str!("../mod.rs"),
        include_str!("../app_detail.rs"),
        include_str!("../day_detail.rs"),
        include_str!("../device_detail.rs"),
        include_str!("../years.rs"),
        include_str!("../aggregates.rs"),
        include_str!("../range.rs"),
    ] {
        let s = f.replace("\r\n", "\n");
        let cut = s.find("#[cfg(test)]").unwrap_or(s.len());
        out.push_str(&s[..cut]);
        out.push('\n');
    }
    out
}

/// 上面那些"库头合法、页坏"夹具的守门人：`rows.flatten()` 一旦回到取行处，
/// 榜会短一截、趋势全是 0，而交回的数组看起来是"读全了"。
///
/// 圈这几处：三个榜的单库读数、每日／每小时共用的 `read_pairs`、
/// 设备详情的两条 helper，以及它们都要问的登记表 `device_ids_of_identity_checked`。
///
/// **实测过的"只有这条守得住"**（别把它当冗余删掉）：
/// - 应用榜的取行 —— 它前面那句 `SUM(seconds)` 与聚合读同一批页，坏页先撞聚合，取行轮不到出声。
///   探针实测：把 `flatten()` 折回放回设备榜 ⇒ 行为用例红；放回应用榜 ⇒ 只有这条红。
///
/// 登记表的扫描（`device_ids_of_identity_checked`）原先也只有这一条守着：详情那份夹具只把
/// `device_counts` 铺到后半段，而 `devices` 就一两行住在合法页里，取行换回 `flatten()` 时
/// 行为用例照绿（第 212 轮探针实测）。**这一轮它有第二只眼睛了**：
/// `the_device_kind_question_names_the_year_it_cannot_ask` 把 `devices` 自己铺到后半段，
/// 同一个探针现在两条一起红（已现量）。形状判据仍留着 —— 它管的是"以后新加一处取行也得
/// 走这条路"，那不在任何行为夹具的射程里。
///
/// `registered_kind`（类型那一格背后的那一问）本轮也从四道折收进三态，由上面那条行为用例与
/// `the_device_detail_readers_ask_the_three_state_rulers` 一起守。留在**这条**判据之外的
/// 只剩 `get_hourly_stats`：它是 `hourly_stats_totals` 的薄包装，自己不再有取行可折，
/// 归另一条"三个二元组口子必须是薄包装"的判据管。
/// 把一份年度库的 WAL 边车（`-wal` / `-shm`）清干净。
///
/// 为什么这几条"刷坏页"的夹具都要它：生产场景是**拷来的一份 `.db`**，本来就没有边车；
/// 而夹具是先用真连接写完再刷字节的，那份 `-wal` 还躺在旁边。留着它，"库头合法、读到
/// 一半坏页"与"整份不是数据库"这两臂到底走哪一条，就由开库时 WAL 回不回得来决定 ——
/// 同一份字节上偶发换臂。现量：整道门禁第一跑红的正是这条用例换到了后者
/// （`… focusflow_2027.db 打不开: file is not a database`），而单跑与整包重跑都不复现。
/// 只在"问出来确实是本来就没有"时放过，别的结局直接红 —— 这条腿不许替夹具圆场。
pub(super) fn strip_db_sidecars(path: &std::path::Path) {
    for suffix in ["-wal", "-shm"] {
        let p = format!("{}{}", path.display(), suffix);
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) => assert!(
                crate::data_location::is_confirmed_absent(&e),
                "边车问不出在不在（不是「本来就没有」）: {p} {e}"
            ),
        }
    }
}

/// 给区间那一问铺一段数据：只建 `daily_counts` 与 `key_counts`，别的维度各自另说。
/// 一格 = `(日期, 当日次数, 当日秒数, 这一天的键名榜)`。
pub(super) type DaySeed<'a> = (chrono::NaiveDate, i64, i64, &'a [(&'a str, i64)]);

pub(super) fn seed_daily_keys(year: i32, rows: &[DaySeed<'_>]) {
    let conn = crate::db::connection::open_rw(&paths::year_db_path(year)).unwrap();
    crate::db::connection::ensure_schema(&conn, year).unwrap();
    for (date, count, seconds, keys) in rows {
        let dk = day_key_of_date(*date);
        conn.execute(
            "INSERT OR REPLACE INTO daily_counts (date_key, count, seconds) VALUES (?1, ?2, ?3)",
            rusqlite::params![dk, count, seconds],
        )
        .unwrap();
        for (name, n) in keys.iter() {
            conn.execute(
                "INSERT OR REPLACE INTO key_counts (date_key, key_name, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![dk, name, n],
            )
            .unwrap();
        }
    }
    invalidate_years_cache();
}
