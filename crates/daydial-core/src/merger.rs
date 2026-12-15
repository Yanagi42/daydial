//! Deterministic session debouncing (1.5s), anti-starvation hold (5s),
//! exact `t_switch` boundary preservation, short-glitch suppression,
//! AFK / Lock / DisplayOff cutoff & backfill, and local midnight splitting.

use chrono::{FixedOffset, Local, NaiveDate, TimeZone, Timelike};

use crate::model::{ActivitySegment, CollectorConfig, RawWindowSample, SegmentState};

/// Semantic identity of an ongoing activity.
/// Volatile title changes (e.g., build progress, unread badges) inside the same
/// app + project + domain keep the exact same `ActivityKey` and never split a segment.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ActivityKey {
    app_exe_lower: String,
    project_lower: Option<String>,
    domain_lower: Option<String>,
    browser_title_bucket: Option<String>,
    state: SegmentState,
}

impl ActivityKey {
    fn from_sample(s: &RawWindowSample) -> Self {
        let project_lower = s
            .project_hint
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.to_lowercase());
        let domain_lower = s
            .domain
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.to_ascii_lowercase());
        let browser_title_bucket = if s.is_browser && project_lower.is_none() && domain_lower.is_none() {
            normalize_title_bucket(&s.title)
        } else {
            None
        };
        Self {
            app_exe_lower: s.app_exe.trim().to_ascii_lowercase(),
            project_lower,
            domain_lower,
            browser_title_bucket,
            state: s.state,
        }
    }
}

fn normalize_title_bucket(title: &str) -> Option<String> {
    let mut s = title.trim();
    // Strip leading notification counters like "(3) " or "(99+) "
    if let Some(rest) = s.strip_prefix('(') {
        if let Some(idx) = rest.find(") ") {
            if rest[..idx].chars().all(|c| c.is_ascii_digit() || c == '+') {
                s = rest[idx + 2..].trim();
            }
        }
    }
    let s = s.trim_start_matches(['●', '•', '*', ' ']);
    if s.is_empty() {
        return None;
    }
    let base = s
        .split(" - ")
        .next()
        .or_else(|| s.split(" | ").next())
        .unwrap_or(s)
        .trim();
    if base.is_empty() {
        None
    } else {
        Some(base.chars().take(48).collect::<String>().to_lowercase())
    }
}

#[derive(Debug, Clone)]
struct ActiveSession {
    key: ActivityKey,
    segment: ActivitySegment,
    last_mono_ms: u64,
}

#[derive(Debug, Clone)]
struct PendingCandidate {
    key: ActivityKey,
    sample: RawWindowSample,
    first_pending_mono_ms: u64,
    candidate_since_mono_ms: u64,
    candidate_since_unix_secs: i64,
}

#[derive(Debug, Clone)]
pub struct SessionMerger {
    cfg: CollectorConfig,
    /// Optional fixed timezone offset (seconds east of UTC) for deterministic tests.
    /// `None` uses the system `Local` timezone.
    tz_offset_secs: Option<i32>,
    active: Option<ActiveSession>,
    pending: Option<PendingCandidate>,
    away_since: Option<(SegmentState, i64)>,
}

impl SessionMerger {
    pub fn new(cfg: CollectorConfig) -> Self {
        Self {
            cfg,
            tz_offset_secs: None,
            active: None,
            pending: None,
            away_since: None,
        }
    }

    /// Construct a merger with an explicit fixed UTC offset (e.g., `+8 * 3600`),
    /// useful for deterministic cross-midnight unit tests regardless of host TZ.
    pub fn with_tz_offset(cfg: CollectorConfig, tz_offset_secs: Option<i32>) -> Self {
        Self {
            cfg,
            tz_offset_secs,
            active: None,
            pending: None,
            away_since: None,
        }
    }

    pub fn config(&self) -> &CollectorConfig {
        &self.cfg
    }

    pub fn update_config(&mut self, cfg: CollectorConfig) {
        self.cfg = cfg;
    }

    /// Earliest monotonic timestamp (ms) at which a pending debounce candidate will commit,
    /// allowing the collector worker thread to compute an exact `recv_timeout`.
    pub fn next_debounce_deadline_ms(&self) -> Option<u64> {
        let pend = self.pending.as_ref()?;
        let debounce_at = pend
            .candidate_since_mono_ms
            .saturating_add(self.cfg.debounce_ms as u64);
        let starve_at = pend
            .first_pending_mono_ms
            .saturating_add(self.cfg.max_debounce_hold_ms as u64);
        Some(debounce_at.min(starve_at))
    }

    /// Push a fresh foreground window observation. Returns any finalized,
    /// midnight-bounded `ActivitySegment`s ready to append to JSONL.
    pub fn push_sample(&mut self, sample: RawWindowSample) -> Vec<ActivitySegment> {
        let mut out = Vec::new();

        // If an away sample arrives directly via push_sample, delegate to hard stop.
        if sample.state.is_away() {
            return self.apply_hard_stop(sample.ts_unix_secs, sample.state);
        }

        // If we were previously in Locked / Idle / Sleep, close that away span first.
        if let Some((away_kind, away_start)) = self.away_since.take() {
            if sample.ts_unix_secs > away_start {
                self.emit_away_span(&mut out, away_kind, away_start, sample.ts_unix_secs);
            }
        }

        let key = ActivityKey::from_sample(&sample);

        // No active session yet -> start immediately on this sample.
        if self.active.is_none() {
            self.pending = None;
            self.active = Some(ActiveSession {
                key,
                segment: segment_from_sample(&sample, sample.ts_unix_secs),
                last_mono_ms: sample.monotonic_ms,
            });
            return out;
        }

        // Check if sample matches the active session's semantic key.
        let same_as_active = self.active.as_ref().is_some_and(|a| a.key == key);
        if same_as_active {
            // Transient flicker returned to the original window before debounce expired -> cancel pending!
            self.pending = None;
            if let Some(act) = self.active.as_mut() {
                act.last_mono_ms = sample.monotonic_ms;
                if sample.ts_unix_secs > act.segment.e {
                    act.segment.e = sample.ts_unix_secs;
                }
                if !sample.title.is_empty() {
                    act.segment.title = sample.title;
                }
                if sample.domain.is_some() {
                    act.segment.dom = sample.domain;
                    act.segment.src = sample.domain_source;
                }
                if sample.category_hint.is_some() {
                    act.segment.cat = sample.category_hint;
                }
            }
            self.rollover_active_midnight(&mut out);
            return out;
        }

        // Sample differs from active session -> handle debounce & anti-starvation.
        if self.cfg.debounce_ms == 0 {
            self.commit_direct(&mut out, key, sample);
            return out;
        }

        let now_mono = sample.monotonic_ms;
        let now_unix = sample.ts_unix_secs;
        let debounce_ms = self.cfg.debounce_ms as u64;
        let max_hold_ms = self.cfg.max_debounce_hold_ms.max(self.cfg.debounce_ms) as u64;

        enum Action {
            InsertNew,
            UpdateSameAndMaybeCommit(bool),
            ReplaceAndForceCommit,
            ReplaceOnly,
        }

        let action = match &self.pending {
            None => Action::InsertNew,
            Some(pend) => {
                let total_held = now_mono.saturating_sub(pend.first_pending_mono_ms);
                if pend.key == key {
                    let cand_held = now_mono.saturating_sub(pend.candidate_since_mono_ms);
                    Action::UpdateSameAndMaybeCommit(
                        cand_held >= debounce_ms || total_held >= max_hold_ms,
                    )
                } else if total_held >= max_hold_ms {
                    Action::ReplaceAndForceCommit
                } else {
                    Action::ReplaceOnly
                }
            }
        };

        match action {
            Action::InsertNew => {
                self.pending = Some(PendingCandidate {
                    key,
                    sample,
                    first_pending_mono_ms: now_mono,
                    candidate_since_mono_ms: now_mono,
                    candidate_since_unix_secs: now_unix,
                });
            }
            Action::UpdateSameAndMaybeCommit(should_commit) => {
                if let Some(pend) = self.pending.as_mut() {
                    if !sample.title.is_empty() {
                        pend.sample.title = sample.title;
                    }
                    if sample.domain.is_some() {
                        pend.sample.domain = sample.domain;
                        pend.sample.domain_source = sample.domain_source;
                    }
                    if sample.category_hint.is_some() {
                        pend.sample.category_hint = sample.category_hint;
                    }
                }
                if should_commit {
                    self.commit_pending(&mut out, now_mono, now_unix);
                }
            }
            Action::ReplaceOnly => {
                if let Some(pend) = self.pending.as_mut() {
                    pend.key = key;
                    pend.sample = sample;
                    pend.candidate_since_mono_ms = now_mono;
                    pend.candidate_since_unix_secs = now_unix;
                    // Keep `first_pending_mono_ms` intact so rapid tab churn hits the 5s cap!
                }
            }
            Action::ReplaceAndForceCommit => {
                if let Some(pend) = self.pending.as_mut() {
                    pend.key = key;
                    pend.sample = sample;
                    pend.candidate_since_mono_ms = now_mono;
                    pend.candidate_since_unix_secs = now_unix;
                }
                self.commit_pending(&mut out, now_mono, now_unix);
            }
        }

        out
    }

    /// Advance internal timers (call when debounce deadline fires or periodically during heartbeat).
    pub fn tick(&mut self, now_mono_ms: u64, now_unix_secs: i64) -> Vec<ActivitySegment> {
        let mut out = Vec::new();
        let debounce_ms = self.cfg.debounce_ms as u64;
        let max_hold_ms = self.cfg.max_debounce_hold_ms.max(self.cfg.debounce_ms) as u64;

        let should_commit = self.pending.as_ref().is_some_and(|pend| {
            now_mono_ms.saturating_sub(pend.candidate_since_mono_ms) >= debounce_ms
                || now_mono_ms.saturating_sub(pend.first_pending_mono_ms) >= max_hold_ms
        });

        if should_commit {
            self.commit_pending(&mut out, now_mono_ms, now_unix_secs);
            return out;
        }

        if let Some(act) = self.active.as_mut() {
            if now_unix_secs > act.segment.e {
                act.segment.e = now_unix_secs;
            }
            act.last_mono_ms = act.last_mono_ms.max(now_mono_ms);
        }
        self.rollover_active_midnight(&mut out);
        out
    }

    /// Hard-stop active tracking immediately on Lock / DisplayOff / Sleep.
    /// Drops any unsettled pending candidate, closes active segment cleanly at `ts_unix_secs`,
    /// and begins tracking the away span (`Locked` / `Sleep` / `Idle`) until resume.
    pub fn apply_hard_stop(&mut self, ts_unix_secs: i64, kind: SegmentState) -> Vec<ActivitySegment> {
        let mut out = Vec::new();
        self.pending = None;

        if let Some(mut act) = self.active.take() {
            act.segment.e = ts_unix_secs.max(act.segment.s);
            self.emit_active_segment(&mut out, act.segment);
        } else if let Some((prev_kind, prev_start)) = self.away_since.take() {
            if prev_kind != kind && ts_unix_secs > prev_start {
                self.emit_away_span(&mut out, prev_kind, prev_start, ts_unix_secs);
            } else if prev_kind == kind {
                // Keep original start timestamp if same away kind repeated
                self.away_since = Some((prev_kind, prev_start));
                return out;
            }
        }

        let away_kind = if kind.is_away() {
            kind
        } else {
            SegmentState::Locked
        };
        self.away_since = Some((away_kind, ts_unix_secs));
        out
    }

    /// Backfill-cutoff the active segment to `last_input_ts` when transitioning into `Idle`,
    /// ensuring the idle wait tail (e.g. 5 minutes) is NEVER billed to the foreground app.
    pub fn apply_idle_cutoff(&mut self, last_input_ts: i64, now_ts: i64) -> Vec<ActivitySegment> {
        let mut out = Vec::new();
        self.pending = None;

        let cutoff = if let Some(mut act) = self.active.take() {
            let clamped = last_input_ts.clamp(act.segment.s, now_ts.max(act.segment.s));
            act.segment.e = clamped;
            self.emit_active_segment(&mut out, act.segment);
            clamped
        } else {
            last_input_ts.min(now_ts)
        };

        if let Some((prev_kind, prev_start)) = self.away_since {
            if prev_kind == SegmentState::Idle {
                self.away_since = Some((prev_kind, prev_start));
                return out;
            }
            if cutoff > prev_start {
                self.emit_away_span(&mut out, prev_kind, prev_start, cutoff);
            }
        }
        self.away_since = Some((SegmentState::Idle, cutoff));
        out
    }

    /// Flush all open state on clean daemon shutdown.
    pub fn flush(&mut self, now_ts: i64) -> Vec<ActivitySegment> {
        let mut out = Vec::new();
        self.pending = None;
        if let Some(mut act) = self.active.take() {
            act.segment.e = now_ts.max(act.segment.s);
            self.emit_active_segment(&mut out, act.segment);
        }
        if let Some((away_kind, away_start)) = self.away_since.take() {
            if now_ts > away_start {
                self.emit_away_span(&mut out, away_kind, away_start, now_ts);
            }
        }
        out
    }

    /// Snapshot of the currently active segment (for `live_state.json` & Focus Capsule).
    pub fn current_segment(&self, now_ts: i64) -> Option<ActivitySegment> {
        self.active.as_ref().map(|act| {
            let mut seg = act.segment.clone();
            seg.e = now_ts.max(seg.e).max(seg.s);
            seg
        })
    }

    fn commit_direct(&mut self, out: &mut Vec<ActivitySegment>, key: ActivityKey, sample: RawWindowSample) {
        let t_switch = sample.ts_unix_secs;
        let mono = sample.monotonic_ms;
        if let Some(mut act) = self.active.take() {
            act.segment.e = t_switch.max(act.segment.s);
            self.emit_active_segment(out, act.segment);
        }
        self.pending = None;
        self.active = Some(ActiveSession {
            key,
            segment: segment_from_sample(&sample, t_switch),
            last_mono_ms: mono,
        });
    }

    fn commit_pending(&mut self, out: &mut Vec<ActivitySegment>, now_mono_ms: u64, now_unix_secs: i64) {
        let Some(pend) = self.pending.take() else {
            return;
        };
        let t_switch = pend.candidate_since_unix_secs;

        if let Some(mut act) = self.active.take() {
            act.segment.e = t_switch.max(act.segment.s);
            self.emit_active_segment(out, act.segment);
        }

        let mut next_seg = segment_from_sample(&pend.sample, t_switch);
        next_seg.e = now_unix_secs.max(t_switch);
        self.active = Some(ActiveSession {
            key: pend.key,
            segment: next_seg,
            last_mono_ms: now_mono_ms,
        });
        self.rollover_active_midnight(out);
    }

    fn emit_active_segment(&self, out: &mut Vec<ActivitySegment>, seg: ActivitySegment) {
        let dur = seg.e.saturating_sub(seg.s);
        if dur <= 0 || dur < self.cfg.min_segment_secs as i64 {
            return;
        }
        let parts = self.split_midnight(seg);
        for part in parts {
            if part.e > part.s {
                out.push(part);
            }
        }
    }

    fn emit_away_span(&self, out: &mut Vec<ActivitySegment>, kind: SegmentState, start: i64, end: i64) {
        let dur = end.saturating_sub(start);
        if dur <= 0 || dur < self.cfg.min_segment_secs as i64 {
            return;
        }
        let seg = ActivitySegment {
            v: ActivitySegment::SCHEMA_VERSION,
            s: start,
            e: end,
            app: "__system__".into(),
            name: "System".into(),
            title: String::new(),
            proj: None,
            dom: None,
            src: None,
            cat: Some(crate::model::Category::IdleAfk),
            cat_id: None,
            note: None,
            manual: false,
            state: kind,
            path_id: None,
        };
        for part in self.split_midnight(seg) {
            if part.e > part.s {
                out.push(part);
            }
        }
    }

    /// If the currently open active segment crosses local midnight, flush the completed
    /// pre-midnight day(s) immediately and advance the open segment's start to today's midnight.
    fn rollover_active_midnight(&mut self, out: &mut Vec<ActivitySegment>) {
        let Some(act) = self.active.as_ref() else {
            return;
        };
        if act.segment.e <= act.segment.s {
            return;
        }
        // Fast path (99.99% of calls): still within the same local calendar day -> zero clones!
        let next_mid = match self.tz_offset_secs {
            Some(off) => FixedOffset::east_opt(off)
                .map(|o| next_fixed_midnight_unix(act.segment.s, o))
                .unwrap_or(i64::MAX),
            None => next_local_midnight_unix(act.segment.s),
        };
        if act.segment.e <= next_mid {
            return;
        }
        let parts = self.split_midnight(act.segment.clone());
        if parts.len() <= 1 {
            return;
        }
        let mut iter = parts.into_iter();
        let Some(mut prev) = iter.next() else {
            return;
        };
        for next in iter {
            if prev.e > prev.s {
                out.push(prev);
            }
            prev = next;
        }
        if let Some(act_mut) = self.active.as_mut() {
            act_mut.segment = prev;
        }
    }

    fn split_midnight(&self, seg: ActivitySegment) -> Vec<ActivitySegment> {
        match self.tz_offset_secs {
            Some(off) => split_at_midnight_with_offset(seg, off),
            None => split_at_local_midnight(seg),
        }
    }
}

fn segment_from_sample(sample: &RawWindowSample, start_unix: i64) -> ActivitySegment {
    ActivitySegment {
        v: ActivitySegment::SCHEMA_VERSION,
        s: start_unix,
        e: sample.ts_unix_secs.max(start_unix),
        app: sample.app_exe.clone(),
        name: sample.app_name.clone(),
        title: sample.title.clone(),
        proj: sample.project_hint.clone(),
        dom: sample.domain.clone(),
        src: sample.domain_source,
        cat: sample.category_hint,
        cat_id: None,
        note: None,
        manual: false,
        state: sample.state,
        path_id: None,
    }
}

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

/// Split an `ActivitySegment` at every midnight in a fixed UTC offset (seconds east of UTC).
pub fn split_at_midnight_with_offset(seg: ActivitySegment, tz_offset_secs: i32) -> Vec<ActivitySegment> {
    if seg.e <= seg.s {
        return Vec::new();
    }
    let Some(offset) = FixedOffset::east_opt(tz_offset_secs) else {
        return vec![seg];
    };
    let first_mid = next_fixed_midnight_unix(seg.s, offset);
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
        next_mid = next_fixed_midnight_unix(cur_s, offset);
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

fn next_fixed_midnight_unix(ts: i64, offset: FixedOffset) -> i64 {
    if let Some(dt) = offset.timestamp_opt(ts, 0).single() {
        let rem = 86_400i64 - dt.num_seconds_from_midnight() as i64;
        return ts.saturating_add(rem.max(1));
    }
    let rem = 86_400i64 - ts.rem_euclid(86_400);
    ts.saturating_add(rem.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Category;

    fn sample(ts: i64, mono_ms: u64, app: &str, title: &str, proj: Option<&str>) -> RawWindowSample {
        RawWindowSample {
            ts_unix_secs: ts,
            monotonic_ms: mono_ms,
            app_exe: app.into(),
            app_name: app.into(),
            title: title.into(),
            project_hint: proj.map(Into::into),
            domain: None,
            domain_source: None,
            category_hint: None,
            is_browser: false,
            is_fullscreen: false,
            is_media_or_meeting: false,
            state: SegmentState::Active,
        }
    }

    #[test]
    fn transient_flicker_under_debounce_does_not_split_active_session() {
        let mut merger = SessionMerger::with_tz_offset(CollectorConfig::default(), Some(0));
        assert!(merger
            .push_sample(sample(1000, 0, "Code.exe", "a.rs", Some("trace")))
            .is_empty());

        // Brief 600ms Alt+Tab into WeChat, then back to Code.exe
        assert!(merger
            .push_sample(sample(1010, 10_000, "WeChat.exe", "Chat", None))
            .is_empty());
        assert!(merger
            .push_sample(sample(1011, 10_600, "Code.exe", "b.rs", Some("trace")))
            .is_empty());

        // Even after ticking 5s later, Code.exe stayed unbroken!
        assert!(merger.tick(16_000, 1016).is_empty());
        let cur = merger.current_segment(1020).expect("active");
        assert_eq!(cur.app, "Code.exe");
        assert_eq!(cur.s, 1000);
        assert_eq!(cur.e, 1020);
        assert_eq!(cur.title, "b.rs");
    }

    #[test]
    fn genuine_switch_preserves_exact_t_switch_boundary() {
        let mut merger = SessionMerger::with_tz_offset(CollectorConfig::default(), Some(0));
        merger.push_sample(sample(1000, 0, "Code.exe", "a.rs", Some("trace")));

        // Switch to Figma at t = 1100 (mono = 100_000)
        assert!(merger
            .push_sample(sample(1100, 100_000, "Figma.exe", "UI v2", Some("design")))
            .is_empty());
        assert_eq!(merger.next_debounce_deadline_ms(), Some(101_500));

        // Before 1.5s -> not committed
        assert!(merger.tick(101_400, 1101).is_empty());

        // At 1.5s -> Code.exe closes at EXACT t_switch = 1100, Figma starts at 1100!
        let emitted = merger.tick(101_500, 1102);
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].app, "Code.exe");
        assert_eq!(emitted[0].s, 1000);
        assert_eq!(emitted[0].e, 1100);

        let cur = merger.current_segment(1105).expect("figma active");
        assert_eq!(cur.app, "Figma.exe");
        assert_eq!(cur.s, 1100);
        assert_eq!(cur.e, 1105);
    }

    #[test]
    fn anti_starvation_cap_forces_commit_after_5s_churn() {
        let mut merger = SessionMerger::with_tz_offset(CollectorConfig::default(), Some(0));
        merger.push_sample(sample(1000, 0, "Code.exe", "main.rs", Some("trace")));

        // Flip between different apps every 1000ms (never letting 1500ms settle!)
        assert!(merger.push_sample(sample(1010, 10_000, "App1.exe", "1", None)).is_empty());
        assert!(merger.push_sample(sample(1011, 11_000, "App2.exe", "2", None)).is_empty());
        assert!(merger.push_sample(sample(1012, 12_000, "App3.exe", "3", None)).is_empty());
        assert!(merger.push_sample(sample(1013, 13_000, "App4.exe", "4", None)).is_empty());
        assert!(merger.push_sample(sample(1014, 14_000, "App5.exe", "5", None)).is_empty());

        // At 15_000ms (5000ms since first pending at 10_000ms), anti-starvation MUST commit!
        let emitted = merger.push_sample(sample(1015, 15_000, "App6.exe", "6", None));
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].app, "Code.exe");
        assert_eq!(emitted[0].s, 1000);
        assert_eq!(emitted[0].e, 1015);
        assert_eq!(merger.current_segment(1016).unwrap().app, "App6.exe");
    }

    #[test]
    fn idle_backfill_excludes_waiting_tail_and_emits_idle_span_on_resume() {
        let mut merger = SessionMerger::with_tz_offset(CollectorConfig::default(), Some(0));
        merger.push_sample(sample(1000, 0, "Code.exe", "main.rs", Some("trace")));

        // User stopped typing at 1200; idle timeout fired at 1500 (300s later)
        let closed = merger.apply_idle_cutoff(1200, 1500);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].app, "Code.exe");
        assert_eq!(closed[0].s, 1000);
        assert_eq!(closed[0].e, 1200); // 300s idle tail NOT billed!
        assert!(merger.current_segment(1500).is_none());

        // User returns at 1800 -> emits clean Idle span [1200, 1800]
        let resumed = merger.push_sample(sample(1800, 800_000, "Code.exe", "main.rs", Some("trace")));
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].state, SegmentState::Idle);
        assert_eq!(resumed[0].s, 1200);
        assert_eq!(resumed[0].e, 1800);
    }

    #[test]
    fn hard_stop_lock_and_midnight_split_are_exact() {
        // UTC+8 offset (+28800s):
        // 2026-12-01 00:00:00 +08:00 == 2026-11-30 16:00:00 UTC
        let tz = 8 * 3600;
        let midnight_utc = NaiveDate::from_ymd_opt(2026, 12, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp()
            - tz as i64;

        let mut merger = SessionMerger::with_tz_offset(CollectorConfig::default(), Some(tz));
        // Start 10 minutes before local midnight
        merger.push_sample(sample(midnight_utc - 600, 0, "Code.exe", "night.rs", Some("trace")));

        // Lock screen 15 minutes after local midnight
        let emitted = merger.apply_hard_stop(midnight_utc + 900, SegmentState::Locked);
        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[0].s, midnight_utc - 600);
        assert_eq!(emitted[0].e, midnight_utc);
        assert_eq!(emitted[1].s, midnight_utc);
        assert_eq!(emitted[1].e, midnight_utc + 900);

        // Unlock next morning -> emits Locked segment cleanly
        let back = merger.push_sample(sample(midnight_utc + 3600 * 8, 999_000, "Code.exe", "morning.rs", Some("trace")));
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].state, SegmentState::Locked);
        assert_eq!(back[0].cat, Some(Category::IdleAfk));
        assert_eq!(back[0].s, midnight_utc + 900);
        assert_eq!(back[0].e, midnight_utc + 3600 * 8);
    }

    #[test]
    fn short_glitch_under_min_segment_secs_is_suppressed() {
        let mut cfg = CollectorConfig::default();
        cfg.debounce_ms = 0;
        cfg.min_segment_secs = 2;
        let mut merger = SessionMerger::with_tz_offset(cfg, Some(0));
        merger.push_sample(sample(1000, 0, "Code.exe", "a.rs", Some("trace")));
        // 1-second blip -> dropped!
        let emitted = merger.push_sample(sample(1001, 1000, "WeChat.exe", "hi", None));
        assert!(emitted.is_empty());
    }

    #[test]
    fn midnight_splitters_handle_extreme_timestamps_without_overflow_or_unbounded_loops() {
        let near_max = ActivitySegment {
            v: 1,
            s: i64::MAX - 10,
            e: i64::MAX,
            app: "Code.exe".into(),
            name: "VS Code".into(),
            title: "main.rs".into(),
            proj: None,
            dom: None,
            src: None,
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        };
        let parts_local = split_at_local_midnight(near_max.clone());
        assert_eq!(parts_local.len(), 1);
        assert_eq!(parts_local[0].s, i64::MAX - 10);
        assert_eq!(parts_local[0].e, i64::MAX);

        let parts_fixed = split_at_midnight_with_offset(near_max.clone(), 8 * 3600);
        assert_eq!(parts_fixed.len(), 1);

        let multi_year = ActivitySegment {
            s: 1_700_000_000,
            e: 1_700_000_000 + 86_400 * 1000,
            ..near_max
        };
        let capped_local = split_at_local_midnight(multi_year.clone());
        assert_eq!(capped_local.len(), MAX_MIDNIGHT_SPLIT_PARTS);
        assert_eq!(capped_local.first().unwrap().s, multi_year.s);
        assert_eq!(capped_local.last().unwrap().e, multi_year.e);

        let capped_fixed = split_at_midnight_with_offset(multi_year.clone(), 0);
        assert_eq!(capped_fixed.len(), MAX_MIDNIGHT_SPLIT_PARTS);
        assert_eq!(capped_fixed.last().unwrap().e, multi_year.e);
    }
}
