//! 可选输入法统计增补：水杉输入法（Metasequoia IME）的本地输入统计。
//!
//! 目的：UI Automation 读不到文本的自绘/Qt 控件（例如微信桌面版 `Weixin.exe`）里，
//! 只要用户通过水杉输入法上屏，水杉 Server 自己会把「提交了多少个汉字」写进它的
//! 本地 `stats_daily.cjk`。这里只读这张表，不读输入法日志、词库、用户词、剪贴板或任何原文。
//!
//! 口径与边界：
//! * 只有配置 `[hanzi] ime_stats = metasequoia` 才启用；默认关闭。可用 `[hanzi] ime_stats_db`
//!   指定 `stats.db`；未指定时依次找注册表 `HKLM\Software\Metasequoia\MetasequoiaIME\DataDir`
//!   和 `%LOCALAPPDATA%\metasequoiaime\stats.db`。
//! * 数据库只读打开；不改水杉设置、不写它的库。
//! * 只取本地「今天」的 `stats_daily.cjk`。每次轮询的增量为正时才可能增补；换日时新一天
//!   的行从 0 重新累计，首笔按新行当前值计；日期回退（时钟/时区拨回）只重建基线，
//!   不把旧日已计过的累计再算一次；读取失败超过 2 秒则恢复后重建基线（不补旧账）。
//! * 水杉统计只统计字符提交事件里的 CJK 表意文字：4E00–9FFF、3400–4DBF、F900–FAFF、
//!   20000–2FA1F。它不含 U+3005 々、U+3007 〇、U+30000 起的扩展 G/H 等；这些在降级路径
//!   少计（主路径 UIA 不改）。水杉未开启「输入统计」时它不写行，增补就没有来源。

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local};
use rusqlite::{Connection, OpenFlags, OptionalExtension};

/// 读取失败超过这么久后，下一次成功不把空档里的累计一次算成增补（保守，不补旧账）。
const REBASELINE_AFTER_ERROR: Duration = Duration::from_secs(2);
/// 连续读取失败的日志最小间隔。
const ERROR_LOG_GAP: Duration = Duration::from_secs(30);

/// 水杉输入统计的只读增量器。
pub(crate) struct MetasequoiaCjk {
    path: PathBuf,
    last_day: Option<i64>,
    last_cjk: i64,
    /// 已经读到过的每一天的累计值：回拨时钟后回到已计过的日期时，只以这里为基线，
    /// 不能把它当成「跨日新行从 0 起」而把当天已计入的累计整笔再算一次。
    seen_days: HashMap<i64, i64>,
    /// 见过的最大日期：只有比它更新且从未见过的日期才是真正的新一天。
    max_day: Option<i64>,
    first_error_at: Option<Instant>,
    last_error_log: Option<Instant>,
}

impl MetasequoiaCjk {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            last_day: None,
            last_cjk: 0,
            seen_days: HashMap::new(),
            max_day: None,
            first_error_at: None,
            last_error_log: None,
        }
    }

    /// 轮询一次，返回自上次轮询以来新增的、水杉归类为汉字的提交字数；没有就是 0。
    ///
    /// 调用方必须**每一拍都调用**（不支持 UIA 的控制才把返回值记入统计，其他情况丢弃），
    /// 这样累计只在真正由水杉提交时增加，不会在切回某应用时把积压一起算进去。
    pub(crate) fn poll(&mut self) -> u64 {
        self.poll_at(local_day_key())
    }

    /// 可注入日期的轮询本体（单测跨日/回退用）。
    pub(crate) fn poll_at(&mut self, day_key: i64) -> u64 {
        let current = match self.read_day_cjk(day_key) {
            Ok(v) => v,
            Err(e) => {
                if self.first_error_at.is_none() {
                    self.first_error_at = Some(Instant::now());
                }
                if self
                    .last_error_log
                    .is_none_or(|t| t.elapsed() >= ERROR_LOG_GAP)
                {
                    self.last_error_log = Some(Instant::now());
                    tracing::debug!(
                        "读取水杉输入统计库失败（增补暂不可用，不影响 UIA 主路径）：{e}"
                    );
                }
                return 0;
            }
        };
        let had_long_error = self
            .first_error_at
            .is_some_and(|t| t.elapsed() >= REBASELINE_AFTER_ERROR);
        self.first_error_at = None;

        let delta = if had_long_error {
            // 缺口里可能积了多个应用的字，无法归属；只重建基线，不倒灌给当前应用。
            0
        } else {
            match self.last_day {
                None => 0,
                Some(prev) if prev == day_key => {
                    if current > self.last_cjk {
                        (current - self.last_cjk) as u64
                    } else {
                        if current < self.last_cjk {
                            tracing::debug!("水杉输入统计今日累计变小（重置/清理？），重建基线");
                        }
                        0
                    }
                }
                Some(prev) => {
                    let seen_before = self.seen_days.contains_key(&day_key);
                    let newer_than_all = self.max_day.is_none_or(|m| day_key > m);
                    if !seen_before && newer_than_all {
                        // 跨日：新一天的行从 0 开始。若跨日第一拍前已有提交，它都属于新一天，按当前值计。
                        current.max(0) as u64
                    } else {
                        // 日期回退（系统时钟/时区往西拨），或时钟恢复后回到已计过的日期：
                        // 目标日行里是已经计过的累计，不是新一天从 0 起的增量。只重建该日基线，
                        // 之后若停在同一日再有增长才按增量计。
                        tracing::debug!(
                            "水杉输入统计日期切到已见/更早日期（{} → {}，已见={seen_before}），只重建基线，不把已计累计再算一次",
                            prev,
                            day_key
                        );
                        0
                    }
                }
            }
        };
        self.seen_days.insert(day_key, current);
        self.max_day = Some(self.max_day.map_or(day_key, |m| m.max(day_key)));
        self.last_day = Some(day_key);
        self.last_cjk = current;
        delta
    }

    fn read_day_cjk(&self, day_key: i64) -> rusqlite::Result<i64> {
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_millis(120))?;
        let value: Option<i64> = conn
            .query_row(
                "SELECT cjk FROM stats_daily WHERE day_key = ?1",
                [day_key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.unwrap_or(0).max(0))
    }
}

pub(crate) fn local_day_key() -> i64 {
    let local = Local::now();
    i64::from(local.year()) * 10_000 + i64::from(local.month()) * 100 + i64::from(local.day())
}

/// 只有连续两拍都停在**同一个**「UIA 不支持文本读取」的应用时，才把水杉该拍的增量
/// 归给这个应用。切换后的第一拍可能夹着上一个应用迟到的统计，宁可少计一拍也不重复归属。
pub(crate) fn should_credit_ime_delta(
    previous_unreadable_app: Option<&str>,
    current_unreadable_app: &str,
    delta: u64,
) -> bool {
    delta > 0 && previous_unreadable_app == Some(current_unreadable_app)
}

/// 水杉增量在「轮询拍」与「读拍」之间的暂存：空闲拍只累加，等下一次真正的读拍
/// （NoPattern 才使用）一次取走；暂停时清空（暂停期间的增量不补记）。
#[derive(Debug, Default)]
pub(crate) struct ImePending(u64);

impl ImePending {
    pub(crate) fn add(&mut self, delta: u64) {
        self.0 = self.0.saturating_add(delta);
    }

    pub(crate) fn take(&mut self) -> u64 {
        std::mem::take(&mut self.0)
    }

    pub(crate) fn clear(&mut self) {
        self.0 = 0;
    }
}

/// 从配置打开增补；未配置/值不是 metasequoia/找不到库时返回 None（不报错、不阻止主采集）。
pub(crate) fn open_from_config() -> Option<MetasequoiaCjk> {
    let cfg = crate::config::instance();
    let mode = cfg.get_or("hanzi", "ime_stats", "");
    if !mode.trim().eq_ignore_ascii_case("metasequoia") {
        return None;
    }
    let explicit = cfg.get_or("hanzi", "ime_stats_db", "");
    match locate_stats_db(&explicit) {
        Some(path) => {
            tracing::info!(
                "汉字统计增补已启用：水杉输入法每日 CJK 计数（只读 {}；仅补 UIA 不支持的控件，不读原文）",
                path.display()
            );
            Some(MetasequoiaCjk::new(path))
        }
        None => {
            tracing::warn!(
                "配置了 [hanzi] ime_stats = metasequoia，但找不到水杉输入统计 stats.db（可设 [hanzi] ime_stats_db）；增补未启用，UIA 主路径不受影响"
            );
            None
        }
    }
}

fn locate_stats_db(explicit: &str) -> Option<PathBuf> {
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        let p = PathBuf::from(explicit);
        return p.is_file().then_some(p);
    }
    #[cfg(windows)]
    if let Some(p) = registry_stats_db() {
        return Some(p);
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("metasequoiaime").join("stats.db");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(windows)]
fn registry_stats_db() -> Option<PathBuf> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};
    use winreg::RegKey;
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"SOFTWARE\Metasequoia\MetasequoiaIME", KEY_READ)
        .ok()?;
    let data_dir: String = key.get_value("DataDir").ok()?;
    let p = PathBuf::from(data_dir.trim()).join("stats.db");
    p.is_file().then_some(p)
}
