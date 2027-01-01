//! 本地时区的“一天从哪一刻开始”。
//!
//! DST 在零点跳变的时区里，某天的 00:00 并不存在（如 America/Havana 春季前拨）。
//! `from_local_datetime(&naive).single()` 返回 None，旧写法再调 `.earliest()` 仍是 None：
//! Edge 历史把当天整日报成读失败、补档永远补不回那一天；年度库的当日起始秒还会
//! 退成 UTC 的 00:00，在美洲时区与真实的本地零点差出几个小时。
//! 这里统一给出“该本地日期第一个真实存在的瞬间”。

use chrono::{DateTime, Duration, LocalResult, NaiveDate, TimeZone};

/// 给定本地日期，返回该日第一个真实存在的瞬间（时区 `tz`）。
///
/// - 00:00 存在：直接用它（回拨让 00:00 出现两次时取较早一次，那才是这一天开始）。
/// - 00:00 落在春季跳变缺口：向后找到第一个可解析的本地时刻（通常就是跳变后的 01:00）。
/// - 整天都不存在（如 Samoa 2011-12-30 被整日跳过）：继续找下一天，最多 7 天。
/// - 日期越界（`NaiveDate::MAX` 附近）返回 None。
pub(crate) fn local_day_start_in<Tz: TimeZone>(tz: &Tz, day: NaiveDate) -> Option<DateTime<Tz>> {
    let mut probe_day = day;
    for _ in 0..7 {
        let midnight = probe_day.and_hms_opt(0, 0, 0)?;
        match tz.from_local_datetime(&midnight) {
            LocalResult::Single(dt) => return Some(dt),
            LocalResult::Ambiguous(first, _) => return Some(first),
            LocalResult::None => {
                // 缺口从零点附近开始：逐秒找该日第一个可解析的本地时刻。
                for offset_secs in 1..86_400 {
                    let probe = midnight + Duration::seconds(offset_secs);
                    match tz.from_local_datetime(&probe) {
                        LocalResult::Single(dt) => return Some(dt),
                        LocalResult::Ambiguous(first, _) => return Some(first),
                        LocalResult::None => {}
                    }
                }
                probe_day = probe_day.succ_opt()?;
            }
        }
    }
    None
}

/// 把一段结束于 `timestamp`、长为 `span_secs` 的连续活跃时间，按 `tz` 里事件所在本地
/// 日期的**真实日界**切成两段：`(日界前秒数, 日界后秒数, 日界前那一段所属的本地日期)`。
///
/// 没有跨日界时前一段为 0，第三个返回值就是事件当天的日期。
///
/// 不能用 `day_key * 86400 - 当前 UTC 偏移` 反推午夜：夏令时恰在零点的时区，零点的
/// 偏移与事件时的偏移不同，旧算法会把前一天 23:59:xx 按新偏移解释成当天 00:59:xx，
/// 整段都记到新一天。这里走 [`local_day_start_in`]，与其余本地日界口径同源。
pub(crate) fn split_active_span_at_local_midnight<Tz: TimeZone>(
    tz: &Tz,
    timestamp: i64,
    span_secs: i64,
) -> Option<(i64, i64, NaiveDate)> {
    let event = tz.timestamp_opt(timestamp, 0).single()?;
    let event_day = event.date_naive();
    if span_secs <= 0 {
        return Some((0, 0, event_day));
    }
    let span_start = timestamp.checked_sub(span_secs)?;
    let day_start = local_day_start_in(tz, event_day)?.timestamp();
    let before = day_start.saturating_sub(span_start).clamp(0, span_secs);
    // 前一段从 span_start 起算；跨过被整日跳过的日期（如 Samoa 2011-12-30）时，
    // 它真正属于 span_start 所在的本地日期，而不是机械地用 event_day - 1。
    let before_day = if before > 0 {
        tz.timestamp_opt(span_start, 0).single()?.date_naive()
    } else {
        event_day
    };
    Some((before, span_secs - before, before_day))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    /// 假时区：2026-03-29 的 00:00–01:00 不存在（春季前拨一小时），其余按 UTC+0。
    #[derive(Clone)]
    struct MidnightGap;

    impl TimeZone for MidnightGap {
        type Offset = FixedOffset;

        fn from_offset(_offset: &Self::Offset) -> Self {
            MidnightGap
        }

        fn offset_from_local_date(&self, local: &NaiveDate) -> LocalResult<Self::Offset> {
            self.offset_from_local_datetime(&local.and_hms_opt(12, 0, 0).unwrap())
        }

        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> LocalResult<Self::Offset> {
            let gap_start = NaiveDate::from_ymd_opt(2026, 3, 29)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap();
            let gap_end = gap_start + Duration::hours(1);
            let offset = FixedOffset::east_opt(0).unwrap();
            if *local >= gap_start && *local < gap_end {
                LocalResult::None
            } else {
                LocalResult::Single(offset)
            }
        }

        fn offset_from_utc_date(&self, utc: &NaiveDate) -> Self::Offset {
            self.offset_from_utc_datetime(&utc.and_hms_opt(12, 0, 0).unwrap())
        }

        fn offset_from_utc_datetime(&self, _utc: &chrono::NaiveDateTime) -> Self::Offset {
            FixedOffset::east_opt(0).unwrap()
        }
    }

    /// 假时区：2026-03-29 零点整从 UTC+0 前拨到 UTC+1，时钟从 00:00 直接跳到 01:00。
    /// 与 `MidnightGap` 不同，它真的换了偏移，所以跨零点前后同一秒的 UTC 时刻会被
    /// 解释成不同日期 —— 正是旧切分算法会算错的那类时区。
    #[derive(Clone)]
    struct MidnightShift;

    impl TimeZone for MidnightShift {
        type Offset = FixedOffset;

        fn from_offset(_offset: &Self::Offset) -> Self {
            MidnightShift
        }

        fn offset_from_local_date(&self, local: &NaiveDate) -> LocalResult<Self::Offset> {
            self.offset_from_local_datetime(&local.and_hms_opt(12, 0, 0).unwrap())
        }

        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> LocalResult<Self::Offset> {
            let day = NaiveDate::from_ymd_opt(2026, 3, 29).unwrap();
            let gap_start = day.and_hms_opt(0, 0, 0).unwrap();
            let gap_end = day.and_hms_opt(1, 0, 0).unwrap();
            if *local >= gap_start && *local < gap_end {
                LocalResult::None
            } else if *local >= gap_end {
                LocalResult::Single(FixedOffset::east_opt(3600).unwrap())
            } else {
                LocalResult::Single(FixedOffset::east_opt(0).unwrap())
            }
        }

        fn offset_from_utc_date(&self, utc: &NaiveDate) -> Self::Offset {
            self.offset_from_utc_datetime(&utc.and_hms_opt(12, 0, 0).unwrap())
        }

        fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> Self::Offset {
            let transition = NaiveDate::from_ymd_opt(2026, 3, 29)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap();
            if *utc >= transition {
                FixedOffset::east_opt(3600).unwrap()
            } else {
                FixedOffset::east_opt(0).unwrap()
            }
        }
    }

    #[test]
    fn a_missing_midnight_uses_the_first_real_instant_of_that_day() {
        let day = NaiveDate::from_ymd_opt(2026, 3, 29).unwrap();
        let naive = day.and_hms_opt(0, 0, 0).unwrap();
        assert!(
            MidnightGap.from_local_datetime(&naive).single().is_none(),
            "夹具前提：这一天的 00:00 确实不存在"
        );
        let start = local_day_start_in(&MidnightGap, day).expect("缺口日仍应有一天起点");
        assert_eq!(
            start.naive_local(),
            day.and_hms_opt(1, 0, 0).unwrap(),
            "00:00 不存在时应取跳变后的 01:00（该日第一个真实瞬间）"
        );
        // 前一天结束在同一个瞬间：相邻两天的区间不重不漏。
        let prev_end =
            local_day_start_in(&MidnightGap, NaiveDate::from_ymd_opt(2026, 3, 30).unwrap())
                .unwrap();
        assert_eq!(
            prev_end.timestamp() - start.timestamp(),
            23 * 3600,
            "这一天只有 23 小时"
        );
    }

    #[test]
    fn an_ordinary_midnight_is_unchanged() {
        let day = NaiveDate::from_ymd_opt(2026, 3, 30).unwrap();
        let start = local_day_start_in(&MidnightGap, day).unwrap();
        assert_eq!(start.naive_local(), day.and_hms_opt(0, 0, 0).unwrap());
    }

    /// 零点切换 DST 的时区：跨过真实日界的一段活跃时间必须对半切开，
    /// 而不是按「当前偏移反推的 00:00」把整段记到新一天。
    /// 旧公式在事件时刻用新偏移把前 10 秒解释成当天 00:59:50，整 20 秒都进新一天。
    #[test]
    fn an_active_span_splits_at_the_real_first_instant_of_the_day() {
        let day = NaiveDate::from_ymd_opt(2026, 3, 29).unwrap();
        let start = local_day_start_in(&MidnightShift, day)
            .expect("换偏的日子仍应有一天起点")
            .timestamp();
        let transition = day.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp();
        assert_eq!(start, transition, "夹具前提：真实日界就是 UTC 零点");
        let (before, after, before_day) =
            split_active_span_at_local_midnight(&MidnightShift, start + 10, 20)
                .expect("这一段应能切分");
        assert_eq!((before, after), (10, 10), "日界前 10 秒、日界后 10 秒");
        assert_eq!(
            before_day,
            day.pred_opt().unwrap(),
            "日界前那一段归前一天，不能挂到不存在 00:00 的当天"
        );

        // 对照腿：整段都在日界之后，不许被凭空切开。
        let (before, after, before_day) =
            split_active_span_at_local_midnight(&MidnightShift, start + 120, 60)
                .expect("这一段应能切分");
        assert_eq!((before, after), (0, 60));
        assert_eq!(before_day, day);
    }
}
