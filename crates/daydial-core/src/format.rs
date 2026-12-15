//! Shared zero-dependency formatting helpers for duration, time-of-day,
//! bilingual selection, focus quality grades, and deep-focus deltas.

use core::fmt::Write;

/// Zero-allocation bilingual string selector.
#[inline]
pub const fn tr<'a>(is_en: bool, zh: &'a str, en: &'a str) -> &'a str {
    if is_en {
        en
    } else {
        zh
    }
}

/// Allocation-free duration writer (`0m`, `<1m`, `47m`, `6h 42m`) into any `fmt::Write`.
pub fn write_duration_into<W: Write>(out: &mut W, secs: u32) {
    if secs == 0 {
        let _ = out.write_str("0m");
        return;
    }
    if secs < 60 {
        let _ = out.write_str("<1m");
        return;
    }
    let total_mins = (secs + 30) / 60;
    let h = total_mins / 60;
    let m = total_mins % 60;
    if h > 0 {
        let _ = write!(out, "{h}h {m:02}m");
    } else {
        let _ = write!(out, "{m}m");
    }
}

/// Format duration following `docs/DESIGN.md` Section 2.3 (`6h 42m`, `1h 05m`, `47m`, `<1m`, `0m`).
pub fn fmt_duration(secs: u32) -> String {
    let mut out = String::with_capacity(8);
    write_duration_into(&mut out, secs);
    out
}

/// Compact badge duration (`0m`, `<1m`, `87m` under 100m, `1h 42m` at >= 100m).
pub fn fmt_duration_badge(secs: u32) -> String {
    if secs == 0 {
        return "0m".to_string();
    }
    if secs < 60 {
        return "<1m".to_string();
    }
    let total_mins = (secs + 30) / 60;
    if total_mins < 100 {
        format!("{total_mins}m")
    } else {
        format!("{}h {:02}m", total_mins / 60, total_mins % 60)
    }
}

/// Seconds -> `"MM:SS"` (or `"H:MM:SS"` when >= 60m) for live focus countdown display.
pub fn fmt_countdown_mmss(secs: u32) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Format seconds-of-day (`0..86400`) as `"HH:MM"`.
pub fn fmt_hhmm_sod(sod: u32) -> String {
    let clamped = sod.min(86_399);
    format!("{:02}:{:02}", clamped / 3600, (clamped % 3600) / 60)
}

/// Format a time window using an en-dash (`"09:42–11:09"`).
pub fn fmt_time_window_sod(start_sod: u32, end_sod: u32) -> String {
    format!("{}–{}", fmt_hhmm_sod(start_sod), fmt_hhmm_sod(end_sod))
}

/// Concise bilingual Focus Quality grade label (`docs/DESIGN.md` Section 4.3).
pub const fn focus_grade(score: u8, is_en: bool) -> &'static str {
    if is_en {
        if score >= 80 {
            "Deep Flow"
        } else if score >= 65 {
            "Steady"
        } else if score >= 45 {
            "Fragmented"
        } else {
            "Interrupted"
        }
    } else if score >= 80 {
        "高度专注"
    } else if score >= 65 {
        "稳健推进"
    } else if score >= 45 {
        "轻度碎片"
    } else {
        "频繁打断"
    }
}

/// Format a signed deep-focus delta (`"持平"` / `"flat"`, `"+30m"`, `"-1h 05m"`).
pub fn format_deep_delta(delta_secs: i64, is_en: bool) -> String {
    let abs_secs = delta_secs.unsigned_abs().min(u32::MAX as u64) as u32;
    if abs_secs < 60 {
        tr(is_en, "持平", "flat").to_string()
    } else if delta_secs > 0 {
        format!("+{}", fmt_duration(abs_secs))
    } else {
        format!("-{}", fmt_duration(abs_secs))
    }
}

/// Format deep-focus delta relative to a named baseline (e.g. `"较昨日 +30m"` / `"+30m vs yesterday"`).
/// Returns `(label, is_non_negative)`.
pub fn format_deep_delta_vs(
    current_deep: u32,
    prev_deep: u32,
    basis_zh: &str,
    basis_en: &str,
    is_en: bool,
) -> (String, bool) {
    let delta = current_deep as i64 - prev_deep as i64;
    let abs_secs = delta.unsigned_abs().min(u32::MAX as u64) as u32;
    if abs_secs < 60 {
        let label = if is_en {
            format!("flat vs {basis_en}")
        } else {
            format!("较{basis_zh}持平")
        };
        (label, true)
    } else if delta > 0 {
        let dur = fmt_duration(abs_secs);
        let label = if is_en {
            format!("+{dur} vs {basis_en}")
        } else {
            format!("较{basis_zh} +{dur}")
        };
        (label, true)
    } else {
        let dur = fmt_duration(abs_secs);
        let label = if is_en {
            format!("-{dur} vs {basis_en}")
        } else {
            format!("较{basis_zh} -{dur}")
        };
        (label, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_and_countdown_formatters_cover_boundaries() {
        assert_eq!(fmt_duration(0), "0m");
        assert_eq!(fmt_duration(1), "<1m");
        assert_eq!(fmt_duration(59), "<1m");
        assert_eq!(fmt_duration(60), "1m");
        assert_eq!(fmt_duration(89), "1m");
        assert_eq!(fmt_duration(90), "2m");
        assert_eq!(fmt_duration(3600), "1h 00m");
        assert_eq!(fmt_duration(24_120), "6h 42m");

        let mut buf = String::new();
        write_duration_into(&mut buf, 3900);
        assert_eq!(buf, "1h 05m");

        assert_eq!(fmt_duration_badge(0), "0m");
        assert_eq!(fmt_duration_badge(45), "<1m");
        assert_eq!(fmt_duration_badge(5220), "87m");
        assert_eq!(fmt_duration_badge(99 * 60), "99m");
        assert_eq!(fmt_duration_badge(100 * 60), "1h 40m");

        assert_eq!(fmt_countdown_mmss(0), "00:00");
        assert_eq!(fmt_countdown_mmss(125), "02:05");
        assert_eq!(fmt_countdown_mmss(3661), "1:01:01");

        assert_eq!(fmt_hhmm_sod(0), "00:00");
        assert_eq!(fmt_hhmm_sod(9 * 3600 + 42 * 60), "09:42");
        assert_eq!(fmt_hhmm_sod(999_999), "23:59");
        assert_eq!(fmt_time_window_sod(9 * 3600 + 42 * 60, 11 * 3600 + 9 * 60), "09:42–11:09");
    }

    #[test]
    fn focus_grade_and_deep_delta_match_bilingual_contract() {
        assert_eq!(tr(false, "中文", "EN"), "中文");
        assert_eq!(tr(true, "中文", "EN"), "EN");

        assert_eq!(focus_grade(80, false), "高度专注");
        assert_eq!(focus_grade(65, false), "稳健推进");
        assert_eq!(focus_grade(45, false), "轻度碎片");
        assert_eq!(focus_grade(44, false), "频繁打断");
        assert_eq!(focus_grade(85, true), "Deep Flow");
        assert_eq!(focus_grade(70, true), "Steady");
        assert_eq!(focus_grade(50, true), "Fragmented");
        assert_eq!(focus_grade(10, true), "Interrupted");

        assert_eq!(format_deep_delta(30, false), "持平");
        assert_eq!(format_deep_delta(-59, true), "flat");
        assert_eq!(format_deep_delta(1800, true), "+30m");
        assert_eq!(format_deep_delta(-3900, false), "-1h 05m");

        assert_eq!(
            format_deep_delta_vs(5000, 5040, "昨日", "yesterday", false),
            ("较昨日持平".into(), true)
        );
        assert_eq!(
            format_deep_delta_vs(5000, 3200, "昨日", "yesterday", false),
            ("较昨日 +30m".into(), true)
        );
        assert_eq!(
            format_deep_delta_vs(3200, 5000, "昨日", "yesterday", true),
            ("-30m vs yesterday".into(), false)
        );
    }
}
