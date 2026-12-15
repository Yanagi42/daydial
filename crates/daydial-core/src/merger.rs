//! Local calendar day boundary helpers and local midnight segment splitting.

use chrono::{Local, NaiveDate, TimeZone, Timelike};

use crate::model::ActivitySegment;

/// Hard upper bound on midnight-split parts to protect against corrupt extreme timestamps.
pub(crate) const MAX_MIDNIGHT_SPLIT_PARTS: usize = 366;

/// Split an `ActivitySegment` at every local midnight (`00:00:00` local time)
/// so each emitted piece belongs strictly to a single local calendar day `[0, 86400)`.
pub fn split_at_local_midnight(seg: ActivitySegment) -> Vec<ActivitySegment> {
    if seg.e <= seg.s {
        return Vec::new();
    }
    let first_mid = next_local_midnight_unix(seg.s);
    if seg.e <= first_mid {
        return vec![seg];
    }
    let mut parts = Vec::with_capacity(2);
    let mut cur_s = seg.s;
    let end = seg.e;
    let mut next_mid = first_mid;

    while cur_s < end {
        if end <= next_mid
            || next_mid <= cur_s
            || parts.len() + 1 >= MAX_MIDNIGHT_SPLIT_PARTS
        {
            let mut piece = seg;
            piece.s = cur_s;
            piece.e = end;
            parts.push(piece);
            break;
        }
        let mut piece = seg.clone();
        piece.s = cur_s;
        piece.e = next_mid;
        parts.push(piece);
        cur_s = next_mid;
        next_mid = next_local_midnight_unix(cur_s);
    }
    parts
}

/// Resolve the local calendar `NaiveDate` of a UTC unix timestamp.
pub fn local_date_of_unix(ts: i64) -> NaiveDate {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|dt| dt.date_naive())
        .unwrap_or_else(|| {
            chrono::DateTime::from_timestamp(ts, 0)
                .map(|dt| dt.date_naive())
                .unwrap_or_else(|| NaiveDate::from_ymd_opt(1970, 1, 1).expect("epoch date"))
        })
}

/// Compute local midnight (`00:00:00`) UTC unix seconds for a given `NaiveDate`.
pub fn local_day_start_unix(date: NaiveDate) -> i64 {
    let naive = date
        .and_hms_opt(0, 0, 0)
        .expect("00:00:00 is always valid");
    Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|| naive.and_utc().timestamp())
}

pub(crate) fn next_local_midnight_unix(ts: i64) -> i64 {
    if let Some(dt) = Local.timestamp_opt(ts, 0).single() {
        if let Some(next_date) = dt.date_naive().succ_opt() {
            let next_mid = local_day_start_unix(next_date);
            if next_mid > ts {
                return next_mid;
            }
        }
        let rem = 86_400i64 - dt.num_seconds_from_midnight() as i64;
        return ts.saturating_add(rem.max(1));
    }
    let rem = 86_400i64 - ts.rem_euclid(86_400);
    ts.saturating_add(rem.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::seg;

    #[test]
    fn split_at_local_midnight_handles_empty_same_day_and_exact_crossing() {
        let day1 = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let day2 = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        let mid2 = local_day_start_unix(day2);
        assert_eq!(local_date_of_unix(local_day_start_unix(day1) + 3600), day1);
        assert_eq!(local_date_of_unix(mid2), day2);

        // Degenerate range -> empty
        assert!(split_at_local_midnight(seg(mid2, mid2, "Code.exe")).is_empty());
        assert!(split_at_local_midnight(seg(mid2 + 10, mid2, "Code.exe")).is_empty());

        // Same-day fast path -> untouched single piece
        let same = split_at_local_midnight(seg(mid2 - 3600, mid2, "Code.exe"));
        assert_eq!(same.len(), 1);
        assert_eq!((same[0].s, same[0].e), (mid2 - 3600, mid2));

        // Crossing local midnight -> exact two day-bounded pieces
        let cross = split_at_local_midnight(seg(mid2 - 600, mid2 + 900, "Code.exe"));
        assert_eq!(cross.len(), 2);
        assert_eq!((cross[0].s, cross[0].e), (mid2 - 600, mid2));
        assert_eq!((cross[1].s, cross[1].e), (mid2, mid2 + 900));
        assert_eq!(local_date_of_unix(cross[0].s), day1);
        assert_eq!(local_date_of_unix(cross[1].s), day2);
    }

    #[test]
    fn midnight_splitter_handles_extreme_timestamps_without_overflow_or_unbounded_loops() {
        let near_max = seg(i64::MAX - 10, i64::MAX, "Code.exe");
        let parts_local = split_at_local_midnight(near_max.clone());
        assert_eq!(parts_local.len(), 1);
        assert_eq!((parts_local[0].s, parts_local[0].e), (i64::MAX - 10, i64::MAX));

        let multi_year = seg(1_700_000_000, 1_700_000_000 + 86_400 * 1000, "Code.exe");
        let capped_local = split_at_local_midnight(multi_year.clone());
        assert_eq!(capped_local.len(), MAX_MIDNIGHT_SPLIT_PARTS);
        assert_eq!(capped_local.first().unwrap().s, multi_year.s);
        assert_eq!(capped_local.last().unwrap().e, multi_year.e);
    }
}
