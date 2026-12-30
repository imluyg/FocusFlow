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
}
