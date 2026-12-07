//! Deep-focus block detection (>=25m, <=90s grace), fragmentation & context-switch
//! diagnostics (with intra-project tool-hop exemption), transparent Focus Quality Index
//! (0..=100), cross-app Project & App breakdowns, and 20-week Rhythm / Chronotype engine.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate};

use crate::merger::local_day_start_unix;
use crate::model::{
    ActivitySegment, AppBreakdown, Category, ChronotypeHour, CollectorConfig, DailyCache,
    DailyCacheEntry, DailyPeriodCache, DaySummary, DeepFocusBlock, FocusCardData, FocusRole,
    HeatmapDay, LanguageMode, PeriodBar, PeriodScope, PeriodSummary, ProjectBreakdown,
    ReportScope, RhythmSummary, RulesConfig, SegmentState, SwitchTick, TimelineBlock,
    WeeklyTrendPoint,
};
use crate::privacy::Redactor;
use crate::rules::{RuleEngine, SegmentClassification};

/// Stack-allocated `YYYY-MM-DD` buffer avoiding `chrono`'s `StrftimeItems` format parser
/// and enabling zero-allocation `BTreeMap<String, _>` lookups via `as_str()`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct YmdBuf {
    buf: [u8; 10],
}

impl YmdBuf {
    #[inline]
    pub(crate) fn from_date(d: NaiveDate) -> Option<Self> {
        let y = d.year();
        if !(0..=9999).contains(&y) {
            return None;
        }
        let y = y as u32;
        let m = d.month();
        let day = d.day();
        let buf = [
            b'0' + ((y / 1000) % 10) as u8,
            b'0' + ((y / 100) % 10) as u8,
            b'0' + ((y / 10) % 10) as u8,
            b'0' + (y % 10) as u8,
            b'-',
            b'0' + ((m / 10) % 10) as u8,
            b'0' + (m % 10) as u8,
            b'-',
            b'0' + ((day / 10) % 10) as u8,
            b'0' + (day % 10) as u8,
        ];
        Some(Self { buf })
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        // SAFETY: `buf` contains exclusively ASCII digits and `'-'`.
        unsafe { std::str::from_utf8_unchecked(&self.buf) }
    }
}

/// Fast `YYYY-MM-DD` formatter avoiding `chrono`'s `StrftimeItems` parser.
#[inline]
pub(crate) fn format_ymd(d: NaiveDate) -> String {
    if let Some(ymd) = YmdBuf::from_date(d) {
        ymd.as_str().to_string()
    } else {
        d.format("%Y-%m-%d").to_string()
    }
}

/// Companion dev & AI assistant tools exempt from context-switch penalties during active
/// Deep Focus sessions (e.g., VS Code <-> Terminal <-> Docs.rs <-> Gemini/Claude).
const COMPANION_TOOL_EXES: [&str; 11] = [
    "windowsterminal.exe",
    "pwsh.exe",
    "powershell.exe",
    "cmd.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
    "warp.exe",
    "mintty.exe",
    "gemini.exe",
    "claude.exe",
    "chatgpt.exe",
];

const COMPANION_DOC_DOMAINS: [&str; 17] = [
    "docs.rs",
    "doc.rust-lang.org",
    "learn.microsoft.com",
    "developer.mozilla.org",
    "stackoverflow.com",
    "cppreference.com",
    "crates.io",
    "localhost",
    "127.0.0.1",
    "github.com",
    "gitlab.com",
    "chatgpt.com",
    "chat.openai.com",
    "claude.ai",
    "gemini.google.com",
    "perplexity.ai",
    "deepseek.com",
];

#[derive(Debug, Clone, Copy)]
struct NormalizedSeg<'a> {
    seg: &'a ActivitySegment,
    category: Category,
    category_id: &'a str,
    focus_role: FocusRole,
    project: Option<&'a str>,
    is_distraction: bool,
    is_companion: bool,
    in_deep_block: bool,
    start_ts: i64,
    end_ts: i64,
    start_sod: u32,
    end_sod: u32,
    dur: u32,
}

impl<'a> NormalizedSeg<'a> {
    /// True if this segment's resolved `CategoryDef.focus_role` is `FocusRole::Deep`
    /// and it is actively tracked (eligible to anchor and earn Deep Focus blocks).
    #[inline]
    fn is_active_focus(&self) -> bool {
        self.seg.state == SegmentState::Active && self.focus_role == FocusRole::Deep
    }

    /// True if this segment is a non-distraction companion tool or intra-project hop
    /// (e.g. `docs.rs`, Terminal, `gemini.exe`/`claude.ai`) during an active Deep Focus
    /// session (`in_deep_context == true`) that keeps flow alive without shattering deep blocks.
    #[inline]
    fn is_deep_companion_hop(&self, in_deep_context: bool, anchor_project: Option<&str>) -> bool {
        if !in_deep_context || self.seg.state != SegmentState::Active || self.is_distraction {
            return false;
        }
        if self.focus_role == FocusRole::Deep {
            return true;
        }
        if self.focus_role != FocusRole::Neutral {
            return false;
        }
        if let (Some(anchor), Some(proj)) = (anchor_project, self.project) {
            if anchor.eq_ignore_ascii_case(proj) {
                return true;
            }
            return false; // Distinct conflicting project is not a companion hop
        }
        let no_conflicting_project = self.project.is_none() || anchor_project.is_none();
        no_conflicting_project && self.is_companion
    }

    #[inline]
    fn effective_category_id(&self) -> &'a str {
        if self.category_id.trim().is_empty() {
            self.category.builtin_id()
        } else {
            self.category_id
        }
    }

    #[inline]
    fn is_counted_active(&self) -> bool {
        self.seg.state.is_counted_active()
    }
}

/// Analyze a single calendar day's segments into a complete `DaySummary`.
pub fn analyze_day(
    date: NaiveDate,
    segments: &[ActivitySegment],
    rules: &RuleEngine,
    cfg: &CollectorConfig,
) -> DaySummary {
    let mut summary = DaySummary {
        date: format_ymd(date),
        ..DaySummary::default()
    };
    if segments.is_empty() {
        return summary;
    }

    let day_start_ts = local_day_start_unix(date);
    let day_end_ts = day_start_ts + 86_400;

    // 1. Filter ignored apps, sort chronologically, clamp overlaps, and classify (zero segment clones).
    let mut raw_sorted: Vec<&ActivitySegment> = Vec::with_capacity(segments.len());
    let mut is_sorted = true;
    let mut last_key = (i64::MIN, i64::MIN);
    for s in segments {
        if s.e > s.s && (s.state.is_away() || !rules.is_ignored_app(&s.app)) {
            let k = (s.s, s.e);
            if k < last_key {
                is_sorted = false;
            }
            last_key = k;
            raw_sorted.push(s);
        }
    }
    if !is_sorted {
        raw_sorted.sort_by_key(|s| (s.s, s.e));
    }

    let mut norm: Vec<NormalizedSeg<'_>> = Vec::with_capacity(raw_sorted.len());
    let mut prev_end_ts = i64::MIN;

    for raw in raw_sorted {
        let mut s = raw.s;
        let e = raw.e;
        if s < prev_end_ts {
            s = prev_end_ts;
        }
        if e <= s {
            continue;
        }
        prev_end_ts = e;

        let (start_sod, end_sod) = compute_sod_bounds(s, e, day_start_ts, day_end_ts);
        let dur = (e - s).clamp(0, 86_400) as u32;
        if dur == 0 {
            continue;
        }
        let cls = rules.classify_borrowed(raw);
        let is_companion = !raw.state.is_away() && is_companion_dev_tool(raw);

        norm.push(NormalizedSeg {
            seg: raw,
            category: cls.category,
            category_id: cls.category_id,
            focus_role: cls.focus_role,
            project: cls.project,
            is_distraction: cls.is_distraction,
            is_companion,
            in_deep_block: false,
            start_ts: s,
            end_ts: e,
            start_sod,
            end_sod,
            dur,
        });
    }

    if norm.is_empty() {
        return summary;
    }

    // 2. Core durations, category distribution, and hourly active buckets.
    let mut cat_secs_arr = [0u32; 8];
    for item in &norm {
        if item.seg.state.is_away() {
            summary.away_secs = summary.away_secs.saturating_add(item.dur);
            continue;
        }
        summary.active_secs = summary.active_secs.saturating_add(item.dur);
        cat_secs_arr[item.category.index()] += item.dur;
        let cid = item.effective_category_id();
        if let Some(slot) = summary.category_id_secs.get_mut(cid) {
            *slot += item.dur;
        } else {
            summary.category_id_secs.insert(cid.to_string(), item.dur);
        }

        if item.is_active_focus() {
            summary.focus_work_secs = summary.focus_work_secs.saturating_add(item.dur);
        }
        match item.seg.state {
            SegmentState::PassiveMedia => {
                summary.passive_media_secs = summary.passive_media_secs.saturating_add(item.dur);
            }
            SegmentState::Meeting => {
                summary.meeting_secs = summary.meeting_secs.saturating_add(item.dur);
            }
            _ => {}
        }
        if item.is_distraction {
            summary.distraction_secs = summary.distraction_secs.saturating_add(item.dur);
        }
        distribute_hourly(&mut summary.hourly_active_secs, item.start_sod, item.end_sod);
    }
    for cat in Category::ALL {
        let secs = cat_secs_arr[cat.index()];
        if secs > 0 {
            summary.category_secs.insert(cat, secs);
        }
    }

    // 3. Context switches, intra-project & AI companion exemption, switch seismograph, & avg focus span
    //    (with 90s non-distraction grace tolerance aligned with Deep Focus block detection).
    let mut project_switches: HashMap<&str, u32> = HashMap::new();
    let mut app_switches: HashMap<String, u32> = HashMap::new();
    let mut focus_runs_sum: u64 = 0;
    let mut focus_runs_count: u64 = 0;
    let mut current_focus_run_secs: u32 = 0;
    let mut pending_neutral_grace_secs: u32 = 0;
    let mut prev_active: Option<&NormalizedSeg<'_>> = None;
    let mut in_deep_context = false;
    let mut active_anchor_project: Option<&str> = None;
    let grace_limit = cfg.deep_focus_grace_secs;

    for item in &norm {
        if !item.is_counted_active() {
            if current_focus_run_secs > 0
                && item.dur <= 60
                && pending_neutral_grace_secs.saturating_add(item.dur) <= grace_limit
            {
                pending_neutral_grace_secs = pending_neutral_grace_secs.saturating_add(item.dur);
            } else {
                if current_focus_run_secs > 0 {
                    focus_runs_sum += current_focus_run_secs as u64;
                    focus_runs_count += 1;
                    current_focus_run_secs = 0;
                }
                pending_neutral_grace_secs = 0;
                in_deep_context = false;
                active_anchor_project = None;
            }
            continue;
        }

        if let Some(prev) = prev_active {
            let gap = item.start_ts.saturating_sub(prev.end_ts);
            if gap > 120 {
                // Separate session after away/idle gap
                if current_focus_run_secs > 0 {
                    focus_runs_sum += current_focus_run_secs as u64;
                    focus_runs_count += 1;
                    current_focus_run_secs = 0;
                }
                pending_neutral_grace_secs = 0;
                if item.is_active_focus() {
                    current_focus_run_secs = item.dur;
                    in_deep_context = true;
                    active_anchor_project = item.project;
                } else {
                    in_deep_context = false;
                    active_anchor_project = None;
                }
            } else {
                let eval = evaluate_transition(prev, item, in_deep_context, active_anchor_project);
                match eval {
                    TransitionKind::SameContext => {
                        if item.is_active_focus()
                            || (in_deep_context
                                && current_focus_run_secs > 0
                                && pending_neutral_grace_secs == 0)
                        {
                            current_focus_run_secs = current_focus_run_secs.saturating_add(item.dur);
                            pending_neutral_grace_secs = 0;
                        }
                    }
                    TransitionKind::IntraProjectHop => {
                        summary.intra_project_hops += 1;
                        pending_neutral_grace_secs = 0;
                        if item.is_active_focus() || current_focus_run_secs > 0 {
                            current_focus_run_secs = current_focus_run_secs.saturating_add(item.dur);
                        }
                    }
                    TransitionKind::ContextSwitch { is_interruption } => {
                        summary.context_switches += 1;
                        if is_interruption {
                            summary.focus_interruptions += 1;
                        }
                        let is_distraction_tick = is_interruption || item.is_distraction;
                        summary.switch_ticks.push(SwitchTick {
                            sod: item.start_sod,
                            is_distraction: is_distraction_tick,
                        });
                        let hour_idx = (item.start_sod / 3600).min(23) as usize;
                        summary.hourly_switches[hour_idx] =
                            summary.hourly_switches[hour_idx].saturating_add(1);

                        if let Some(p) = item.project {
                            *project_switches.entry(p).or_insert(0) += 1;
                        } else if let Some(p) = prev.project {
                            if is_interruption {
                                *project_switches.entry(p).or_insert(0) += 1;
                            }
                        }
                        let app_key = app_group_key_cow(item.seg);
                        if let Some(slot) = app_switches.get_mut(app_key.as_ref()) {
                            *slot += 1;
                        } else {
                            app_switches.insert(app_key.into_owned(), 1);
                        }

                        // Evaluate focus run continuity with 90s non-distraction grace
                        if item.is_active_focus() {
                            let same_or_unanchored_project =
                                match (active_anchor_project, item.project) {
                                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                                    _ => true,
                                };
                            if pending_neutral_grace_secs > 0
                                && current_focus_run_secs > 0
                                && same_or_unanchored_project
                            {
                                // Returned to deep focus within 90s non-distraction grace!
                                current_focus_run_secs =
                                    current_focus_run_secs.saturating_add(item.dur);
                                pending_neutral_grace_secs = 0;
                                in_deep_context = true;
                            } else {
                                if current_focus_run_secs > 0 {
                                    focus_runs_sum += current_focus_run_secs as u64;
                                    focus_runs_count += 1;
                                }
                                current_focus_run_secs = item.dur;
                                pending_neutral_grace_secs = 0;
                                in_deep_context = true;
                                active_anchor_project = item.project;
                            }
                        } else if !item.is_distraction
                            && current_focus_run_secs > 0
                            && pending_neutral_grace_secs.saturating_add(item.dur) <= grace_limit
                        {
                            // Brief non-distraction neutral check inside 90s grace window
                            pending_neutral_grace_secs =
                                pending_neutral_grace_secs.saturating_add(item.dur);
                        } else {
                            if current_focus_run_secs > 0 {
                                focus_runs_sum += current_focus_run_secs as u64;
                                focus_runs_count += 1;
                                current_focus_run_secs = 0;
                            }
                            pending_neutral_grace_secs = 0;
                            in_deep_context = false;
                            active_anchor_project = None;
                        }
                    }
                }
            }
        } else if item.is_active_focus() {
            current_focus_run_secs = item.dur;
            pending_neutral_grace_secs = 0;
            in_deep_context = true;
            active_anchor_project = item.project;
        }

        if item.project.is_some() && item.is_active_focus() {
            active_anchor_project = item.project;
        }
        prev_active = Some(item);
    }
    if current_focus_run_secs > 0 {
        focus_runs_sum += current_focus_run_secs as u64;
        focus_runs_count += 1;
    }

    if focus_runs_count > 0 {
        summary.avg_focus_span_secs = (focus_runs_sum / focus_runs_count) as u32;
    }

    // 4. Deep Focus Block detection (>= deep_focus_min_secs, <= deep_focus_grace_secs interruption, >= 85% density).
    let deep_blocks = detect_deep_focus_blocks(&norm, cfg);
    for block in &deep_blocks {
        summary.deep_focus_secs = summary.deep_focus_secs.saturating_add(block.focus_secs);
    }
    // Single O(N + B) two-pointer sweep: tag `in_deep_block` and distribute hourly deep-focus seconds.
    if !deep_blocks.is_empty() {
        let mut blk_idx = 0usize;
        for item in &mut norm {
            while blk_idx < deep_blocks.len() && deep_blocks[blk_idx].end_ts <= item.start_ts {
                blk_idx += 1;
            }
            if blk_idx < deep_blocks.len()
                && item.seg.state == SegmentState::Active
                && !item.is_distraction
                && item.start_ts < deep_blocks[blk_idx].end_ts
                && item.end_ts > deep_blocks[blk_idx].start_ts
            {
                item.in_deep_block = true;
                distribute_hourly(&mut summary.hourly_deep_secs, item.start_sod, item.end_sod);
            }
        }
    }
    summary.longest_deep = deep_blocks.iter().max_by_key(|b| b.focus_secs).cloned();
    summary.deep_blocks = deep_blocks;

    // 5. Transparent Focus Quality Index (0..=100, retained for serde compatibility).
    let (score, deep_pts, span_pts, calm_pts) = compute_focus_score_with_interruptions(
        summary.active_secs,
        summary.deep_focus_secs,
        summary.avg_focus_span_secs,
        summary.context_switches,
        summary.focus_interruptions,
    );
    summary.focus_score = score;
    summary.score_deep_share_pts = deep_pts;
    summary.score_span_pts = span_pts;
    summary.score_calm_pts = calm_pts;

    // 6. Renderable Timeline Ribbon blocks (coalesced across <= merge_gap_secs).
    summary.timeline = build_timeline_blocks(&norm, &summary.switch_ticks, cfg.merge_gap_secs);

    // 7. Cross-app Project Breakdown.
    summary.projects =
        build_project_breakdowns(&norm, &project_switches, summary.active_secs, rules);

    // 8. App & Activity Breakdown.
    summary.apps = build_app_breakdowns(&norm, &app_switches);

    summary
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransitionKind {
    SameContext,
    IntraProjectHop,
    ContextSwitch { is_interruption: bool },
}

#[inline]
fn evaluate_transition(
    prev: &NormalizedSeg<'_>,
    curr: &NormalizedSeg<'_>,
    in_deep_context: bool,
    anchor_project: Option<&str>,
) -> TransitionKind {
    // Exact same app + project + category_id + state -> same continuous context
    if prev.seg.app.eq_ignore_ascii_case(&curr.seg.app)
        && prev.project == curr.project
        && prev.category == curr.category
        && prev.category_id == curr.category_id
        && prev.seg.state == curr.seg.state
    {
        return TransitionKind::SameContext;
    }

    let prev_focus =
        prev.is_active_focus() || prev.is_deep_companion_hop(in_deep_context, anchor_project);
    let curr_focus =
        curr.is_active_focus() || curr.is_deep_companion_hop(in_deep_context, anchor_project);

    // Intra-Project & AI Companion Tool-Hop Exemption:
    // Both are deep/companion work with no conflicting project -> tool hop, NOT fragmentation!
    if prev_focus && curr_focus && !prev.is_distraction && !curr.is_distraction {
        if let (Some(p1), Some(p2)) = (prev.project, curr.project) {
            if p1.eq_ignore_ascii_case(p2) {
                return TransitionKind::IntraProjectHop;
            }
        }
        // Hopping during active deep context to a companion terminal/docs/AI assistant tool
        let no_conflict_to_curr = match (anchor_project, curr.project) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => true,
        };
        if in_deep_context && no_conflict_to_curr && curr.is_companion {
            return TransitionKind::IntraProjectHop;
        }
        // Returning from a companion dev/AI tool right back into active deep work (same or unanchored project)
        if in_deep_context && no_conflict_to_curr && prev.is_companion && curr.is_active_focus() {
            return TransitionKind::IntraProjectHop;
        }
    }

    let is_interruption = prev_focus && curr.is_distraction;
    TransitionKind::ContextSwitch { is_interruption }
}

/// Zero-allocation check for whether a segment is a companion dev/docs/AI tool.
#[inline]
pub(crate) fn is_companion_dev_tool(seg: &ActivitySegment) -> bool {
    if COMPANION_TOOL_EXES
        .iter()
        .any(|&e| seg.app.eq_ignore_ascii_case(e))
    {
        return true;
    }
    let name_trim = seg.name.trim();
    if name_trim.eq_ignore_ascii_case("gemini")
        || name_trim.eq_ignore_ascii_case("claude")
        || name_trim.eq_ignore_ascii_case("chatgpt")
    {
        return true;
    }
    if let Some(dom) = effective_browser_domain(seg) {
        let mut d = dom.trim();
        if d.len() >= 4 && d.as_bytes()[..4].eq_ignore_ascii_case(b"www.") {
            d = &d[4..];
        }
        for &cand in &COMPANION_DOC_DOMAINS {
            if d.eq_ignore_ascii_case(cand) {
                return true;
            }
            if d.len() > cand.len() + 1 {
                let split = d.len() - cand.len() - 1;
                if d.as_bytes()[split] == b'.' && d[split + 1..].eq_ignore_ascii_case(cand) {
                    return true;
                }
            }
        }
    }
    false
}

fn detect_deep_focus_blocks(norm: &[NormalizedSeg<'_>], cfg: &CollectorConfig) -> Vec<DeepFocusBlock> {
    let min_secs = cfg.deep_focus_min_secs.max(60);
    let grace_secs = cfg.deep_focus_grace_secs as i64;
    let away_grace_secs: i64 = 60;

    let mut blocks = Vec::new();
    let n = norm.len();
    let mut i = 0usize;

    while i < n {
        if !norm[i].is_active_focus() {
            i += 1;
            continue;
        }

        let start_idx = i;
        let mut last_focus_idx = i;
        let mut anchor_project: Option<&str> = norm[i].project;
        let mut j = i + 1;

        while j < n {
            // Look ahead from `last_focus_idx` through any non-focus / away / gap until next focus/companion segment
            let mut k = j;
            let mut non_focus_dur: i64 = 0;
            let mut away_or_gap_dur: i64 = 0;
            let mut bridged_ok = false;

            while k < n {
                let prev_end = norm[k - 1].end_ts;
                let gap = norm[k].start_ts.saturating_sub(prev_end);
                if gap > 0 {
                    away_or_gap_dur += gap;
                }
                if away_or_gap_dur > away_grace_secs || non_focus_dur > grace_secs {
                    break;
                }
                if norm[k].is_active_focus()
                    || norm[k].is_deep_companion_hop(true, anchor_project)
                {
                    bridged_ok = true;
                    break;
                }
                if norm[k].seg.state.is_away() {
                    away_or_gap_dur += norm[k].dur as i64;
                } else {
                    non_focus_dur += norm[k].dur as i64;
                }
                k += 1;
            }

            if bridged_ok {
                last_focus_idx = k;
                if norm[k].is_active_focus() && norm[k].project.is_some() {
                    anchor_project = norm[k].project;
                }
                j = k + 1;
            } else {
                break;
            }
        }

        // Evaluate candidate [start_idx ..= last_focus_idx]
        let slice = &norm[start_idx..=last_focus_idx];
        let start_ts = slice[0].start_ts;
        let end_ts = slice[slice.len() - 1].end_ts;
        let start_sod = slice[0].start_sod;
        let end_sod = slice[slice.len() - 1].end_sod;
        let total_span_secs = end_ts.saturating_sub(start_ts).clamp(0, 86_400) as u32;

        let mut focus_secs: u32 = 0;
        let mut interruption_count: u16 = 0;
        let mut proj_secs: HashMap<&str, u32> = HashMap::new();
        let mut cat_secs = [0u32; 8];
        let mut running_anchor: Option<&str> = slice[0].project;

        for seg in slice {
            if seg.is_active_focus() || seg.is_deep_companion_hop(true, running_anchor) {
                focus_secs = focus_secs.saturating_add(seg.dur);
                if seg.is_active_focus() && seg.project.is_some() {
                    running_anchor = seg.project;
                }
                if let Some(p) = seg.project {
                    *proj_secs.entry(p).or_insert(0) += seg.dur;
                }
                cat_secs[seg.category.index()] += seg.dur;
            } else if seg.is_counted_active() {
                interruption_count = interruption_count.saturating_add(1);
            }
        }

        let density = if total_span_secs > 0 {
            focus_secs as f64 / total_span_secs as f64
        } else {
            0.0
        };

        if focus_secs >= min_secs && density >= 0.85 {
            let primary_project = proj_secs
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(p, _)| p.to_string());
            let primary_category = Category::ALL
                .into_iter()
                .filter_map(|c| {
                    let s = cat_secs[c.index()];
                    (s > 0).then_some((c, s))
                })
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
                .map(|(c, _)| c)
                .unwrap_or(Category::Engineering);

            blocks.push(DeepFocusBlock {
                start_ts,
                end_ts,
                start_sod,
                end_sod,
                focus_secs,
                total_span_secs,
                primary_project,
                primary_category,
                interruption_count,
            });
        }

        i = last_focus_idx + 1;
    }

    blocks
}

// ============================================================================
// Lightweight Allocation-Free Live Day KPI Tracker (Daemon Collector Hot Path)
// ============================================================================

/// The 5 live headline KPIs persisted to `live_state.json` & pushed to Focus Capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveDayMetrics {
    pub active_secs: u32,
    pub deep_focus_secs: u32,
    pub longest_deep_secs: u32,
    pub context_switches: u32,
    pub focus_score: u8,
}

#[derive(Debug, Clone)]
struct LightSeg {
    start_ts: i64,
    end_ts: i64,
    dur: u32,
    state: SegmentState,
    category: Category,
    category_id: String,
    focus_role: FocusRole,
    project: Option<String>,
    app: String,
    is_distraction: bool,
    is_companion: bool,
}

#[derive(Debug, Clone, Copy)]
struct LightSegView<'a> {
    start_ts: i64,
    end_ts: i64,
    dur: u32,
    state: SegmentState,
    category: Category,
    category_id: &'a str,
    focus_role: FocusRole,
    project: Option<&'a str>,
    app: &'a str,
    is_distraction: bool,
    is_companion: bool,
}

impl<'a> LightSegView<'a> {
    #[inline]
    fn from_owned(s: &'a LightSeg) -> Self {
        Self {
            start_ts: s.start_ts,
            end_ts: s.end_ts,
            dur: s.dur,
            state: s.state,
            category: s.category,
            category_id: s.category_id.as_str(),
            focus_role: s.focus_role,
            project: s.project.as_deref(),
            app: s.app.as_str(),
            is_distraction: s.is_distraction,
            is_companion: s.is_companion,
        }
    }

    #[inline]
    fn is_active_focus(&self) -> bool {
        self.state == SegmentState::Active && self.focus_role == FocusRole::Deep
    }

    #[inline]
    fn is_counted_active(&self) -> bool {
        self.state.is_counted_active()
    }

    #[inline]
    fn is_deep_companion_hop(&self, in_deep_context: bool, anchor_project: Option<&str>) -> bool {
        if !in_deep_context || self.state != SegmentState::Active || self.is_distraction {
            return false;
        }
        if self.focus_role == FocusRole::Deep {
            return true;
        }
        if self.focus_role != FocusRole::Neutral {
            return false;
        }
        if let (Some(anchor), Some(proj)) = (anchor_project, self.project) {
            return anchor.eq_ignore_ascii_case(proj);
        }
        (self.project.is_none() || anchor_project.is_none()) && self.is_companion
    }
}

#[inline]
fn evaluate_light_transition(
    prev: LightSegView<'_>,
    curr: LightSegView<'_>,
    in_deep_context: bool,
    anchor_project: Option<&str>,
) -> TransitionKind {
    if prev.app.eq_ignore_ascii_case(curr.app)
        && prev.project == curr.project
        && prev.category == curr.category
        && prev.category_id == curr.category_id
        && prev.state == curr.state
    {
        return TransitionKind::SameContext;
    }

    let prev_focus =
        prev.is_active_focus() || prev.is_deep_companion_hop(in_deep_context, anchor_project);
    let curr_focus =
        curr.is_active_focus() || curr.is_deep_companion_hop(in_deep_context, anchor_project);

    if prev_focus && curr_focus && !prev.is_distraction && !curr.is_distraction {
        if let (Some(p1), Some(p2)) = (prev.project, curr.project) {
            if p1.eq_ignore_ascii_case(p2) {
                return TransitionKind::IntraProjectHop;
            }
        }
        let no_conflict = match (anchor_project, curr.project) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => true,
        };
        if in_deep_context && no_conflict && curr.is_companion {
            return TransitionKind::IntraProjectHop;
        }
        if in_deep_context && no_conflict && prev.is_companion && curr.is_active_focus() {
            return TransitionKind::IntraProjectHop;
        }
    }

    TransitionKind::ContextSwitch {
        is_interruption: prev_focus && curr.is_distraction,
    }
}

/// Zero-allocation calculation of `LiveDayMetrics` over pre-classified committed segments
/// plus an optional in-flight `tail` segment.
fn compute_light_metrics(
    committed: &[LightSeg],
    tail: Option<LightSegView<'_>>,
    cfg: &CollectorConfig,
) -> LiveDayMetrics {
    let n = committed.len() + usize::from(tail.is_some());
    if n == 0 {
        return LiveDayMetrics::default();
    }

    let get = |idx: usize| -> LightSegView<'_> {
        if idx < committed.len() {
            LightSegView::from_owned(&committed[idx])
        } else {
            tail.expect("tail index valid")
        }
    };

    let mut active_secs: u32 = 0;
    let mut context_switches: u32 = 0;
    let mut focus_interruptions: u32 = 0;
    let mut focus_runs_sum: u64 = 0;
    let mut focus_runs_count: u64 = 0;
    let mut current_focus_run_secs: u32 = 0;
    let mut pending_neutral_grace_secs: u32 = 0;
    let mut prev_active: Option<LightSegView<'_>> = None;
    let mut in_deep_context = false;
    let mut active_anchor_project: Option<&str> = None;
    let grace_limit = cfg.deep_focus_grace_secs;

    for idx in 0..n {
        let item = get(idx);
        if !item.state.is_away() {
            active_secs = active_secs.saturating_add(item.dur);
        }

        if !item.is_counted_active() {
            if current_focus_run_secs > 0
                && item.dur <= 60
                && pending_neutral_grace_secs.saturating_add(item.dur) <= grace_limit
            {
                pending_neutral_grace_secs = pending_neutral_grace_secs.saturating_add(item.dur);
            } else {
                if current_focus_run_secs > 0 {
                    focus_runs_sum += current_focus_run_secs as u64;
                    focus_runs_count += 1;
                    current_focus_run_secs = 0;
                }
                pending_neutral_grace_secs = 0;
                in_deep_context = false;
                active_anchor_project = None;
            }
            continue;
        }

        if let Some(prev) = prev_active {
            let gap = item.start_ts.saturating_sub(prev.end_ts);
            if gap > 120 {
                if current_focus_run_secs > 0 {
                    focus_runs_sum += current_focus_run_secs as u64;
                    focus_runs_count += 1;
                    current_focus_run_secs = 0;
                }
                pending_neutral_grace_secs = 0;
                if item.is_active_focus() {
                    current_focus_run_secs = item.dur;
                    in_deep_context = true;
                    active_anchor_project = item.project;
                } else {
                    in_deep_context = false;
                    active_anchor_project = None;
                }
            } else {
                match evaluate_light_transition(prev, item, in_deep_context, active_anchor_project)
                {
                    TransitionKind::SameContext => {
                        if item.is_active_focus()
                            || (in_deep_context
                                && current_focus_run_secs > 0
                                && pending_neutral_grace_secs == 0)
                        {
                            current_focus_run_secs = current_focus_run_secs.saturating_add(item.dur);
                            pending_neutral_grace_secs = 0;
                        }
                    }
                    TransitionKind::IntraProjectHop => {
                        pending_neutral_grace_secs = 0;
                        if item.is_active_focus() || current_focus_run_secs > 0 {
                            current_focus_run_secs = current_focus_run_secs.saturating_add(item.dur);
                        }
                    }
                    TransitionKind::ContextSwitch { is_interruption } => {
                        context_switches += 1;
                        if is_interruption {
                            focus_interruptions += 1;
                        }
                        if item.is_active_focus() {
                            let same_or_unanchored =
                                match (active_anchor_project, item.project) {
                                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                                    _ => true,
                                };
                            if pending_neutral_grace_secs > 0
                                && current_focus_run_secs > 0
                                && same_or_unanchored
                            {
                                current_focus_run_secs =
                                    current_focus_run_secs.saturating_add(item.dur);
                                pending_neutral_grace_secs = 0;
                                in_deep_context = true;
                            } else {
                                if current_focus_run_secs > 0 {
                                    focus_runs_sum += current_focus_run_secs as u64;
                                    focus_runs_count += 1;
                                }
                                current_focus_run_secs = item.dur;
                                pending_neutral_grace_secs = 0;
                                in_deep_context = true;
                                active_anchor_project = item.project;
                            }
                        } else if !item.is_distraction
                            && current_focus_run_secs > 0
                            && pending_neutral_grace_secs.saturating_add(item.dur) <= grace_limit
                        {
                            pending_neutral_grace_secs =
                                pending_neutral_grace_secs.saturating_add(item.dur);
                        } else {
                            if current_focus_run_secs > 0 {
                                focus_runs_sum += current_focus_run_secs as u64;
                                focus_runs_count += 1;
                                current_focus_run_secs = 0;
                            }
                            pending_neutral_grace_secs = 0;
                            in_deep_context = false;
                            active_anchor_project = None;
                        }
                    }
                }
            }
        } else if item.is_active_focus() {
            current_focus_run_secs = item.dur;
            pending_neutral_grace_secs = 0;
            in_deep_context = true;
            active_anchor_project = item.project;
        }

        if item.project.is_some() && item.is_active_focus() {
            active_anchor_project = item.project;
        }
        prev_active = Some(item);
    }
    if current_focus_run_secs > 0 {
        focus_runs_sum += current_focus_run_secs as u64;
        focus_runs_count += 1;
    }

    let avg_focus_span_secs = if focus_runs_count > 0 {
        (focus_runs_sum / focus_runs_count) as u32
    } else {
        0
    };

    // Deep Focus Block scan (stack-only, zero Vec/HashMap allocations)
    let min_secs = cfg.deep_focus_min_secs.max(60);
    let grace_secs = cfg.deep_focus_grace_secs as i64;
    let away_grace_secs: i64 = 60;
    let mut deep_focus_secs: u32 = 0;
    let mut longest_deep_secs: u32 = 0;
    let mut i = 0usize;

    while i < n {
        let seg_i = get(i);
        if !seg_i.is_active_focus() {
            i += 1;
            continue;
        }

        let start_idx = i;
        let mut last_focus_idx = i;
        let mut anchor_project = seg_i.project;
        let mut j = i + 1;

        while j < n {
            let mut k = j;
            let mut non_focus_dur: i64 = 0;
            let mut away_or_gap_dur: i64 = 0;
            let mut bridged_ok = false;

            while k < n {
                let prev_end = get(k - 1).end_ts;
                let seg_k = get(k);
                let gap = seg_k.start_ts.saturating_sub(prev_end);
                if gap > 0 {
                    away_or_gap_dur += gap;
                }
                if away_or_gap_dur > away_grace_secs || non_focus_dur > grace_secs {
                    break;
                }
                if seg_k.is_active_focus() || seg_k.is_deep_companion_hop(true, anchor_project) {
                    bridged_ok = true;
                    break;
                }
                if seg_k.state.is_away() {
                    away_or_gap_dur += seg_k.dur as i64;
                } else {
                    non_focus_dur += seg_k.dur as i64;
                }
                k += 1;
            }

            if bridged_ok {
                last_focus_idx = k;
                let seg_k = get(k);
                if seg_k.is_active_focus() && seg_k.project.is_some() {
                    anchor_project = seg_k.project;
                }
                j = k + 1;
            } else {
                break;
            }
        }

        let start_ts = get(start_idx).start_ts;
        let end_ts = get(last_focus_idx).end_ts;
        let total_span_secs = end_ts.saturating_sub(start_ts).clamp(0, 86_400) as u32;
        let mut focus_secs: u32 = 0;
        let mut running_anchor = get(start_idx).project;

        for m in start_idx..=last_focus_idx {
            let seg = get(m);
            if seg.is_active_focus() || seg.is_deep_companion_hop(true, running_anchor) {
                focus_secs = focus_secs.saturating_add(seg.dur);
                if seg.is_active_focus() && seg.project.is_some() {
                    running_anchor = seg.project;
                }
            }
        }

        let density = if total_span_secs > 0 {
            focus_secs as f64 / total_span_secs as f64
        } else {
            0.0
        };
        if focus_secs >= min_secs && density >= 0.85 {
            deep_focus_secs = deep_focus_secs.saturating_add(focus_secs);
            longest_deep_secs = longest_deep_secs.max(focus_secs);
        }

        i = last_focus_idx + 1;
    }

    let (focus_score, _, _, _) = compute_focus_score_with_interruptions(
        active_secs,
        deep_focus_secs,
        avg_focus_span_secs,
        context_switches,
        focus_interruptions,
    );

    LiveDayMetrics {
        active_secs,
        deep_focus_secs,
        longest_deep_secs,
        context_switches,
        focus_score,
    }
}

/// Incremental pre-classified live KPI tracker for `daydial-collector`.
/// Eliminates cloning `today_committed`, re-classifying committed segments, and building
/// full `TimelineBlock`/`ProjectBreakdown`/`AppBreakdown` structures on every 15s checkpoint.
#[derive(Debug, Clone, Default)]
pub struct LiveMetricsTracker {
    committed: Vec<LightSeg>,
    last_end_ts: i64,
    last_raw_key: (i64, i64),
    cached_committed_only: Option<LiveDayMetrics>,
}

impl LiveMetricsTracker {
    pub fn new() -> Self {
        Self {
            committed: Vec::new(),
            last_end_ts: i64::MIN,
            last_raw_key: (i64::MIN, i64::MIN),
            cached_committed_only: None,
        }
    }

    pub fn clear(&mut self) {
        self.committed.clear();
        self.last_end_ts = i64::MIN;
        self.last_raw_key = (i64::MIN, i64::MIN);
        self.cached_committed_only = None;
    }

    pub fn invalidate_cache(&mut self) {
        self.cached_committed_only = None;
    }

    /// Rebuild compact pre-classified list from raw segments (used on startup seed or rule reload).
    pub fn rebuild(&mut self, segments: &[ActivitySegment], rules: &RuleEngine) {
        self.clear();
        if segments.is_empty() {
            return;
        }
        let mut raw_sorted: Vec<&ActivitySegment> = Vec::with_capacity(segments.len());
        let mut is_sorted = true;
        let mut last_key = (i64::MIN, i64::MIN);
        for s in segments {
            if s.e > s.s && (s.state.is_away() || !rules.is_ignored_app(&s.app)) {
                let k = (s.s, s.e);
                if k < last_key {
                    is_sorted = false;
                }
                last_key = k;
                raw_sorted.push(s);
            }
        }
        if !is_sorted {
            raw_sorted.sort_by_key(|s| (s.s, s.e));
        }

        self.committed.reserve(raw_sorted.len());
        let mut prev_end = i64::MIN;
        let mut max_raw_key = (i64::MIN, i64::MIN);
        for raw in raw_sorted {
            max_raw_key = (raw.s, raw.e);
            let s = raw.s.max(prev_end);
            let e = raw.e;
            if e <= s {
                continue;
            }
            let dur = (e - s).clamp(0, 86_400) as u32;
            if dur == 0 {
                continue;
            }
            prev_end = e;
            let cls = rules.classify_borrowed(raw);
            let is_companion = !raw.state.is_away() && is_companion_dev_tool(raw);
            self.committed.push(LightSeg {
                start_ts: s,
                end_ts: e,
                dur,
                state: raw.state,
                category: cls.category,
                category_id: cls.category_id.to_string(),
                focus_role: cls.focus_role,
                project: cls.project.map(str::to_string),
                app: raw.app.clone(),
                is_distraction: cls.is_distraction,
                is_companion,
            });
        }
        self.last_end_ts = prev_end;
        self.last_raw_key = max_raw_key;
    }

    /// Append a newly committed segment. Returns `false` if timestamps went backwards and
    /// caller should call `rebuild()` with the full slice.
    pub fn push_committed(&mut self, raw: &ActivitySegment, rules: &RuleEngine) -> bool {
        self.cached_committed_only = None;
        if raw.e <= raw.s {
            return true;
        }
        if !raw.state.is_away() && rules.is_ignored_app(&raw.app) {
            return true;
        }
        let raw_key = (raw.s, raw.e);
        if raw_key < self.last_raw_key {
            return false;
        }
        self.last_raw_key = raw_key;
        let s = raw.s.max(self.last_end_ts);
        let e = raw.e;
        if e <= s {
            return true;
        }
        let dur = (e - s).clamp(0, 86_400) as u32;
        if dur == 0 {
            return true;
        }
        self.last_end_ts = e;
        let cls = rules.classify_borrowed(raw);
        let is_companion = !raw.state.is_away() && is_companion_dev_tool(raw);
        self.committed.push(LightSeg {
            start_ts: s,
            end_ts: e,
            dur,
            state: raw.state,
            category: cls.category,
            category_id: cls.category_id.to_string(),
            focus_role: cls.focus_role,
            project: cls.project.map(str::to_string),
            app: raw.app.clone(),
            is_distraction: cls.is_distraction,
            is_companion,
        });
        true
    }

    /// Evaluate the exact 5 `LiveDayMetrics` (bit-for-bit identical to `analyze_day`),
    /// reusing pre-classified committed segments and an optional pre-classified active segment.
    pub fn evaluate(
        &mut self,
        current: Option<&ActivitySegment>,
        current_cls: Option<&SegmentClassification>,
        rules: &RuleEngine,
        cfg: &CollectorConfig,
    ) -> LiveDayMetrics {
        if let Some(cur) = current {
            if cur.e > cur.s && (cur.state.is_away() || !rules.is_ignored_app(&cur.app)) {
                let can_append_tail = (cur.s, cur.e) >= self.last_raw_key;
                if can_append_tail {
                    let s = cur.s.max(self.last_end_ts);
                    let e = cur.e;
                    if e > s {
                        let dur = (e - s).clamp(0, 86_400) as u32;
                        if dur > 0 {
                            let is_companion = !cur.state.is_away() && is_companion_dev_tool(cur);
                            let tail = if let Some(cls) = current_cls {
                                LightSegView {
                                    start_ts: s,
                                    end_ts: e,
                                    dur,
                                    state: cur.state,
                                    category: cls.category,
                                    category_id: cls
                                        .category_id
                                        .as_deref()
                                        .unwrap_or_else(|| cls.category.builtin_id()),
                                    focus_role: cls.focus_role,
                                    project: cls.project.as_deref(),
                                    app: cur.app.as_str(),
                                    is_distraction: cls.is_distraction,
                                    is_companion,
                                }
                            } else {
                                let cls = rules.classify_borrowed(cur);
                                LightSegView {
                                    start_ts: s,
                                    end_ts: e,
                                    dur,
                                    state: cur.state,
                                    category: cls.category,
                                    category_id: cls.category_id,
                                    focus_role: cls.focus_role,
                                    project: cls.project,
                                    app: cur.app.as_str(),
                                    is_distraction: cls.is_distraction,
                                    is_companion,
                                }
                            };
                            return compute_light_metrics(&self.committed, Some(tail), cfg);
                        }
                    }
                } else {
                    // Rare out-of-order active segment: build temporary sorted view
                    let mut tmp = self.committed.clone();
                    let cls = rules.classify_borrowed(cur);
                    let is_companion = !cur.state.is_away() && is_companion_dev_tool(cur);
                    tmp.push(LightSeg {
                        start_ts: cur.s,
                        end_ts: cur.e,
                        dur: (cur.e - cur.s).clamp(0, 86_400) as u32,
                        state: cur.state,
                        category: cls.category,
                        category_id: cls.category_id.to_string(),
                        focus_role: cls.focus_role,
                        project: cls.project.map(str::to_string),
                        app: cur.app.clone(),
                        is_distraction: cls.is_distraction,
                        is_companion,
                    });
                    tmp.sort_by_key(|x| (x.start_ts, x.end_ts));
                    let mut prev_end = i64::MIN;
                    tmp.retain_mut(|x| {
                        let ns = x.start_ts.max(prev_end);
                        if x.end_ts <= ns {
                            return false;
                        }
                        let dur = (x.end_ts - ns).clamp(0, 86_400) as u32;
                        if dur == 0 {
                            return false;
                        }
                        x.start_ts = ns;
                        x.dur = dur;
                        prev_end = x.end_ts;
                        true
                    });
                    return compute_light_metrics(&tmp, None, cfg);
                }
            }
        }

        if let Some(cached) = self.cached_committed_only {
            return cached;
        }
        let metrics = compute_light_metrics(&self.committed, None, cfg);
        self.cached_committed_only = Some(metrics);
        metrics
    }
}

/// One-shot lightweight live KPI helper (zero `TimelineBlock` / `ProjectBreakdown` / `AppBreakdown`).
pub fn compute_live_day_metrics(
    committed: &[ActivitySegment],
    current: Option<&ActivitySegment>,
    rules: &RuleEngine,
    cfg: &CollectorConfig,
) -> LiveDayMetrics {
    let mut tracker = LiveMetricsTracker::new();
    tracker.rebuild(committed, rules);
    tracker.evaluate(current, None, rules, cfg)
}

/// Clean factual Deep Focus percentage (`0..=100`, rounded) shared across UI, CLI, reports, and SVG cards.
pub fn deep_ratio_pct(deep_focus_secs: u32, active_secs: u32) -> u8 {
    if active_secs == 0 {
        return 0;
    }
    ((deep_focus_secs as u64 * 100 + active_secs as u64 / 2) / active_secs as u64).min(100) as u8
}

/// Transparent Focus Quality Index (`0..=100`, retained for serde compatibility).
/// Softened calm curve tolerates realistic multi-tool dev workflows up to ~45 neutral switches/hr.
pub fn compute_focus_score(
    active_secs: u32,
    deep_focus_secs: u32,
    avg_focus_span_secs: u32,
    context_switches: u32,
) -> (u8, u8, u8, u8) {
    compute_focus_score_with_interruptions(
        active_secs,
        deep_focus_secs,
        avg_focus_span_secs,
        context_switches,
        0,
    )
}

/// Interruption-aware Focus Quality Index (`0..=100`): penalizes genuine `focus_interruptions`
/// 2.5× more heavily than neutral context switches while tolerating realistic tool-switch cadence.
pub fn compute_focus_score_with_interruptions(
    active_secs: u32,
    deep_focus_secs: u32,
    avg_focus_span_secs: u32,
    context_switches: u32,
    focus_interruptions: u32,
) -> (u8, u8, u8, u8) {
    if active_secs < 300 {
        return (0, 0, 0, 0);
    }
    let deep_ratio = deep_focus_secs as f64 / active_secs as f64;
    let deep_pts = ((deep_ratio / 0.65).clamp(0.0, 1.0) * 45.0).round() as u8;

    let avg_span_mins = avg_focus_span_secs as f64 / 60.0;
    let span_pts = ((avg_span_mins / 45.0).clamp(0.0, 1.0) * 30.0).round() as u8;

    let active_hours = (active_secs as f64 / 3600.0).max(0.25);
    let neutral_switches = context_switches.saturating_sub(focus_interruptions);
    let weighted_switches = neutral_switches as f64 + (focus_interruptions as f64 * 2.5);
    let switches_per_hour = weighted_switches / active_hours;
    let calm_pts =
        ((1.0 - ((switches_per_hour - 8.0) / 37.0).clamp(0.0, 1.0)) * 25.0).round() as u8;

    let total = deep_pts.saturating_add(span_pts).saturating_add(calm_pts).min(100);
    (total, deep_pts, span_pts, calm_pts)
}

fn build_timeline_blocks(
    norm: &[NormalizedSeg<'_>],
    switch_ticks: &[SwitchTick],
    merge_gap_secs: u32,
) -> Vec<TimelineBlock> {
    let mut out: Vec<TimelineBlock> = Vec::with_capacity(norm.len().min(128));
    let merge_gap = merge_gap_secs.max(3);

    for item in norm {
        // Keep away blocks only if >= 60s so tiny micro-gaps don't clutter timeline.
        if item.seg.state.is_away() && item.dur < 60 {
            continue;
        }
        let is_deep = item.in_deep_block;

        let can_merge = out.last().is_some_and(|last| {
            let gap = item.start_sod.saturating_sub(last.end_sod);
            gap <= merge_gap
                && last.category == item.category
                && last.category_id.as_deref() == Some(item.category_id)
                && last.state == item.seg.state
                && last.project.as_deref() == item.project
                && last.app_exe.eq_ignore_ascii_case(&item.seg.app)
                && last.is_deep_focus == is_deep
                && last.is_manual == item.seg.manual
                && last.note.as_deref() == item.seg.note.as_deref()
        });

        if can_merge {
            if let Some(last) = out.last_mut() {
                last.end_sod = last.end_sod.max(item.end_sod);
                last.end_unix = last.end_unix.max(item.end_ts);
                last.duration_secs = last.end_sod.saturating_sub(last.start_sod);
                if last.title_sample.is_empty() && !item.seg.title.is_empty() {
                    last.title_sample = item.seg.title.clone();
                }
            }
        } else {
            let display_app = friendly_app_with_site(item.seg);
            out.push(TimelineBlock {
                start_sod: item.start_sod,
                end_sod: item.end_sod,
                start_unix: item.start_ts,
                end_unix: item.end_ts,
                duration_secs: item.dur,
                category: item.category,
                category_id: Some(item.category_id.to_string()),
                state: item.seg.state,
                app_name: display_app,
                app_exe: item.seg.app.clone(),
                project: item.project.map(str::to_string),
                domain: item.seg.dom.clone(),
                title_sample: item.seg.title.clone(),
                note: item.seg.note.clone(),
                is_manual: item.seg.manual,
                is_deep_focus: is_deep,
                is_distraction: item.is_distraction,
                switches_inside: 0,
            });
        }
    }

    // Count switches falling inside each timeline block via O(B log T) binary search
    if !switch_ticks.is_empty() {
        for block in &mut out {
            let lo = switch_ticks.partition_point(|t| t.sod < block.start_sod);
            let hi = switch_ticks[lo..].partition_point(|t| t.sod <= block.end_sod);
            block.switches_inside = hi.min(u16::MAX as usize) as u16;
        }
    }

    out
}

fn build_project_breakdowns(
    norm: &[NormalizedSeg<'_>],
    project_switches: &HashMap<&str, u32>,
    total_active_secs: u32,
    rules: &RuleEngine,
) -> Vec<ProjectBreakdown> {
    struct Acc<'a> {
        total_secs: u32,
        deep_secs: u32,
        cat_secs: [u32; 8],
        cat_id_secs: HashMap<&'a str, u32>,
        source_secs: HashMap<Cow<'a, str>, u32>,
    }

    let mut map: HashMap<&str, Acc<'_>> = HashMap::new();

    for item in norm {
        if !item.is_counted_active() {
            continue;
        }
        let Some(proj) = item.project else {
            continue;
        };
        let acc = map.entry(proj).or_insert_with(|| Acc {
            total_secs: 0,
            deep_secs: 0,
            cat_secs: [0u32; 8],
            cat_id_secs: HashMap::new(),
            source_secs: HashMap::new(),
        });
        acc.total_secs = acc.total_secs.saturating_add(item.dur);
        if item.in_deep_block {
            acc.deep_secs = acc.deep_secs.saturating_add(item.dur);
        }
        acc.cat_secs[item.category.index()] += item.dur;
        *acc.cat_id_secs
            .entry(item.effective_category_id())
            .or_insert(0) += item.dur;
        let src = friendly_source_label_cow(item.seg);
        *acc.source_secs.entry(src).or_insert(0) += item.dur;
    }

    let denom = total_active_secs.max(1) as u64;
    let mut rows: Vec<ProjectBreakdown> = map
        .into_iter()
        .map(|(name, acc)| {
            let meta = rules.project_meta(name);
            let category = Category::ALL
                .into_iter()
                .filter_map(|c| {
                    let s = acc.cat_secs[c.index()];
                    (s > 0).then_some((c, s))
                })
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
                .map(|(c, _)| c)
                .or_else(|| meta.map(|m| m.category).filter(|&c| c != Category::Uncategorized))
                .unwrap_or(Category::Engineering);
            let category_id = acc
                .cat_id_secs
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(id, _)| id.to_string())
                .or_else(|| meta.and_then(|m| m.category_id.clone()))
                .or_else(|| Some(category.builtin_id().to_string()));
            let mut sources: Vec<(Cow<'_, str>, u32)> = acc.source_secs.into_iter().collect();
            sources.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let sources: Vec<String> = sources
                .into_iter()
                .take(4)
                .map(|(s, _)| s.into_owned())
                .collect();
            let share_pct = ((acc.total_secs as u64 * 100 + denom / 2) / denom).min(100) as u8;

            ProjectBreakdown {
                sensitive: meta.is_some_and(|m| m.sensitive),
                switches: *project_switches.get(name).unwrap_or(&0),
                name: name.to_string(),
                category,
                category_id,
                total_secs: acc.total_secs,
                deep_secs: acc.deep_secs,
                share_pct,
                sources,
            }
        })
        .collect();

    rows.sort_unstable_by(|a, b| b.total_secs.cmp(&a.total_secs).then_with(|| a.name.cmp(&b.name)));
    rows
}

fn build_app_breakdowns(
    norm: &[NormalizedSeg<'_>],
    app_switches: &HashMap<String, u32>,
) -> Vec<AppBreakdown> {
    struct Acc<'a> {
        app_exe: &'a str,
        display_name: String,
        domain: Option<String>,
        total_secs: u32,
        run_count: u32,
        cat_secs: [u32; 8],
        cat_id_secs: HashMap<&'a str, u32>,
        distraction_secs: u32,
        passive_secs: u32,
        best_hint_secs: u32,
        best_hint_seg: Option<&'a ActivitySegment>,
        proj_secs: HashMap<&'a str, u32>,
    }

    let mut map: HashMap<String, Acc<'_>> = HashMap::new();
    let mut prev_key: Option<Cow<'_, str>> = None;

    for item in norm {
        if !item.is_counted_active() {
            prev_key = None;
            continue;
        }
        let key = app_group_key_cow(item.seg);
        let is_new_run = prev_key.as_deref() != Some(key.as_ref());

        let acc = if let Some(existing) = map.get_mut(key.as_ref()) {
            if existing.domain.is_none() && is_browser_exe_ci(&item.seg.app) {
                existing.domain =
                    effective_browser_domain(item.seg).map(crate::rules::normalize_domain);
            }
            existing
        } else {
            let display = friendly_app_with_site(item.seg);
            let eff_dom = if is_browser_exe_ci(&item.seg.app) {
                effective_browser_domain(item.seg).map(crate::rules::normalize_domain)
            } else {
                None
            };
            map.entry(key.clone().into_owned()).or_insert_with(|| Acc {
                app_exe: &item.seg.app,
                display_name: display,
                domain: eff_dom,
                total_secs: 0,
                run_count: 0,
                cat_secs: [0u32; 8],
                cat_id_secs: HashMap::new(),
                distraction_secs: 0,
                passive_secs: 0,
                best_hint_secs: 0,
                best_hint_seg: None,
                proj_secs: HashMap::new(),
            })
        };

        acc.total_secs = acc.total_secs.saturating_add(item.dur);
        if is_new_run {
            acc.run_count = acc.run_count.saturating_add(1);
        }
        acc.cat_secs[item.category.index()] += item.dur;
        *acc.cat_id_secs
            .entry(item.effective_category_id())
            .or_insert(0) += item.dur;
        if item.is_distraction {
            acc.distraction_secs = acc.distraction_secs.saturating_add(item.dur);
        }
        if item.seg.state.is_passive_or_meeting() {
            acc.passive_secs = acc.passive_secs.saturating_add(item.dur);
        }
        if !item.seg.title.is_empty() && item.dur >= acc.best_hint_secs {
            acc.best_hint_secs = item.dur;
            acc.best_hint_seg = Some(item.seg);
        }
        if let Some(p) = item.project {
            *acc.proj_secs.entry(p).or_insert(0) += item.dur;
        }

        prev_key = Some(key);
    }

    let mut rows: Vec<AppBreakdown> = map
        .into_iter()
        .map(|(key, acc)| {
            let category = Category::ALL
                .into_iter()
                .filter_map(|c| {
                    let s = acc.cat_secs[c.index()];
                    (s > 0).then_some((c, s))
                })
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
                .map(|(c, _)| c)
                .unwrap_or(Category::Uncategorized);
            let category_id = acc
                .cat_id_secs
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(id, _)| id.to_string())
                .or_else(|| Some(category.builtin_id().to_string()));
            let avg_span_secs = if acc.run_count > 0 {
                acc.total_secs / acc.run_count
            } else {
                acc.total_secs
            };
            let switches = app_switches
                .get(&key)
                .copied()
                .unwrap_or_else(|| acc.run_count.saturating_sub(1));
            let project = acc
                .proj_secs
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(p, _)| p.to_string());
            let top_hint = acc
                .best_hint_seg
                .map(extract_concise_hint)
                .unwrap_or_default();

            AppBreakdown {
                app_exe: acc.app_exe.to_string(),
                display_name: acc.display_name,
                domain: acc.domain,
                category,
                category_id,
                total_secs: acc.total_secs,
                avg_span_secs,
                switches,
                is_distraction: acc.distraction_secs * 2 >= acc.total_secs.max(1),
                is_passive_media: acc.passive_secs * 2 >= acc.total_secs.max(1),
                top_hint,
                project,
            }
        })
        .collect();

    rows.sort_unstable_by(|a, b| {
        b.total_secs
            .cmp(&a.total_secs)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    rows
}

#[inline]
pub(crate) fn effective_browser_domain(seg: &ActivitySegment) -> Option<&str> {
    seg.dom
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .or_else(|| crate::rules::infer_domain_from_title(&seg.title))
}

#[inline]
fn ascii_lower_cow(s: &str) -> Cow<'_, str> {
    if s.bytes().all(|b| !b.is_ascii_uppercase()) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.to_ascii_lowercase())
    }
}

fn app_group_key_cow(seg: &ActivitySegment) -> Cow<'_, str> {
    let exe = ascii_lower_cow(&seg.app);
    if is_browser_exe_ci(&exe) {
        if let Some(dom) = effective_browser_domain(seg) {
            let site = friendly_site_name_cow(dom);
            let mut key = String::with_capacity(exe.len() + 2 + site.len());
            key.push_str(&exe);
            key.push_str("::");
            key.push_str(&site.to_ascii_lowercase());
            return Cow::Owned(key);
        }
    }
    exe
}

#[inline]
fn is_browser_exe_ci(exe: &str) -> bool {
    exe.eq_ignore_ascii_case("msedge.exe")
        || exe.eq_ignore_ascii_case("chrome.exe")
        || exe.eq_ignore_ascii_case("firefox.exe")
        || exe.eq_ignore_ascii_case("brave.exe")
        || exe.eq_ignore_ascii_case("arc.exe")
        || exe.eq_ignore_ascii_case("vivaldi.exe")
        || exe.eq_ignore_ascii_case("opera.exe")
        || exe.eq_ignore_ascii_case("zen.exe")
}

fn friendly_site_name_cow(dom: &str) -> Cow<'_, str> {
    let norm = crate::rules::normalize_domain_cow(dom);
    let mapped = match norm.as_ref() {
        "github.com" => Some("GitHub"),
        "gitlab.com" => Some("GitLab"),
        "docs.rs" => Some("Docs.rs"),
        "learn.microsoft.com" => Some("Microsoft Learn"),
        "developer.mozilla.org" => Some("MDN"),
        "stackoverflow.com" => Some("Stack Overflow"),
        "bilibili.com" => Some("Bilibili"),
        "youtube.com" | "youtu.be" => Some("YouTube"),
        "zhihu.com" => Some("知乎"),
        "chatgpt.com" | "chat.openai.com" => Some("ChatGPT"),
        "claude.ai" => Some("Claude"),
        "gemini.google.com" => Some("Gemini"),
        "figma.com" => Some("Figma"),
        "notion.so" => Some("Notion"),
        "linear.app" => Some("Linear"),
        "linux.do" => Some("LINUX DO"),
        _ => None,
    };
    match mapped {
        Some(s) => Cow::Borrowed(s),
        None => norm,
    }
}

pub(crate) fn friendly_app_with_site(seg: &ActivitySegment) -> String {
    let base = if seg.app.eq_ignore_ascii_case("daydial.exe") {
        "DayDial"
    } else if seg.app.eq_ignore_ascii_case("trace.exe") {
        "Trace"
    } else if seg.app.eq_ignore_ascii_case(crate::model::OFFLINE_APP_EXE) {
        if seg.name.trim().is_empty() {
            "离线活动"
        } else {
            seg.name.as_str()
        }
    } else if seg.name.trim().is_empty() {
        seg.app.as_str()
    } else {
        seg.name.as_str()
    };
    if is_browser_exe_ci(&seg.app) {
        if let Some(dom) = effective_browser_domain(seg) {
            let site = friendly_site_name_cow(dom);
            let mut out = String::with_capacity(base.len() + 5 + site.len());
            out.push_str(base);
            out.push_str(" · ");
            out.push_str(&site);
            return out;
        }
    }
    base.to_string()
}

fn friendly_source_label_cow(seg: &ActivitySegment) -> Cow<'_, str> {
    if seg.app.eq_ignore_ascii_case("daydial.exe") {
        return Cow::Borrowed("DayDial");
    }
    if seg.app.eq_ignore_ascii_case("trace.exe") {
        return Cow::Borrowed("Trace");
    }
    if seg.app.eq_ignore_ascii_case(crate::model::OFFLINE_APP_EXE) {
        if seg.name.trim().is_empty() {
            return Cow::Borrowed("离线活动");
        }
        return Cow::Borrowed(seg.name.as_str());
    }
    if seg.app.eq_ignore_ascii_case("windowsterminal.exe")
        || seg.app.eq_ignore_ascii_case("pwsh.exe")
        || seg.app.eq_ignore_ascii_case("powershell.exe")
        || seg.app.eq_ignore_ascii_case("cmd.exe")
        || seg.app.eq_ignore_ascii_case("alacritty.exe")
        || seg.app.eq_ignore_ascii_case("wezterm-gui.exe")
    {
        return Cow::Borrowed("终端");
    }
    if is_browser_exe_ci(&seg.app) {
        if let Some(dom) = effective_browser_domain(seg) {
            return friendly_site_name_cow(dom);
        }
    }
    if seg.name.trim().is_empty() {
        Cow::Borrowed(seg.app.as_str())
    } else {
        Cow::Borrowed(seg.name.as_str())
    }
}

fn extract_concise_hint(seg: &ActivitySegment) -> String {
    let t = seg.title.trim();
    if t.is_empty() {
        return String::new();
    }
    let first = t
        .split(" - ")
        .next()
        .or_else(|| t.split(" — ").next())
        .or_else(|| t.split(" | ").next())
        .unwrap_or(t)
        .trim();
    first.chars().take(48).collect()
}

fn compute_sod_bounds(s: i64, e: i64, day_start_ts: i64, day_end_ts: i64) -> (u32, u32) {
    // Support synthetic small-epoch unit tests cleanly (timestamps < 1 year since epoch)
    if s >= 0 && e <= 86_400 * 30 {
        let ss = s.rem_euclid(86_400) as u32;
        let dur = (e - s).clamp(0, 86_400) as u32;
        return (ss, (ss + dur).min(86_400));
    }
    if e > day_start_ts && s < day_end_ts {
        let cs = s.clamp(day_start_ts, day_end_ts);
        let ce = e.clamp(day_start_ts, day_end_ts);
        return ((cs - day_start_ts) as u32, (ce - day_start_ts) as u32);
    }
    let ss = (s - day_start_ts).rem_euclid(86_400) as u32;
    let dur = (e - s).clamp(0, 86_400) as u32;
    (ss, (ss + dur).min(86_400))
}

fn distribute_hourly(buckets: &mut [u32; 24], start_sod: u32, end_sod: u32) {
    let mut cur = start_sod.min(86_400);
    let end = end_sod.min(86_400);
    while cur < end {
        let hour = (cur / 3600).min(23) as usize;
        let hour_end = ((hour as u32) + 1) * 3600;
        let seg_end = end.min(hour_end);
        let add = seg_end.saturating_sub(cur);
        buckets[hour] = buckets[hour].saturating_add(add).min(3600);
        cur = seg_end;
    }
}

/// Build compact `DailyPeriodCache` breakdown from a computed `DaySummary`.
pub(crate) fn period_detail_from_day(day: &DaySummary) -> DailyPeriodCache {
    DailyPeriodCache {
        away_secs: day.away_secs,
        focus_interruptions: day.focus_interruptions,
        longest_deep: day.longest_deep.clone(),
        projects: day.projects.clone(),
        apps: day.apps.clone(),
    }
}

/// Convert a computed `DaySummary` into a compact `DailyCacheEntry` for `cache/daily_summaries.json`.
pub fn summarize_for_cache(day: &DaySummary, file_len: u64, mtime_secs: i64) -> DailyCacheEntry {
    summarize_for_cache_inner(day, file_len, mtime_secs, true)
}

pub(crate) fn summarize_for_cache_inner(
    day: &DaySummary,
    file_len: u64,
    mtime_secs: i64,
    include_period_detail: bool,
) -> DailyCacheEntry {
    let (longest_deep_secs, longest_deep_start_sod, longest_deep_end_sod) = day
        .longest_deep
        .as_ref()
        .map_or((0, 0, 0), |b| (b.focus_secs, b.start_sod, b.end_sod));

    let top_projects = day
        .projects
        .iter()
        .take(5)
        .map(|p| (p.name.clone(), p.total_secs))
        .collect();

    let mini_ribbon = build_mini_ribbon(&day.timeline);
    let period_detail = include_period_detail.then(|| period_detail_from_day(day));

    DailyCacheEntry {
        file_len,
        mtime_secs,
        active_secs: day.active_secs,
        focus_work_secs: day.focus_work_secs,
        deep_focus_secs: day.deep_focus_secs,
        passive_media_secs: day.passive_media_secs,
        meeting_secs: day.meeting_secs,
        distraction_secs: day.distraction_secs,
        longest_deep_secs,
        longest_deep_start_sod,
        longest_deep_end_sod,
        context_switches: day.context_switches,
        avg_focus_span_secs: day.avg_focus_span_secs,
        focus_score: day.focus_score,
        hourly_active_secs: day.hourly_active_secs,
        hourly_deep_secs: day.hourly_deep_secs,
        category_secs: day.category_secs.clone(),
        top_projects,
        mini_ribbon,
        period_detail,
    }
}

/// Condense a day's timeline into <= 24 clean visual spans for View 2 Day Spotlight mini ribbon.
pub fn build_mini_ribbon(timeline: &[TimelineBlock]) -> Vec<(u32, u32, Category)> {
    let mut ribbon: Vec<(u32, u32, Category)> = Vec::new();
    for tb in timeline {
        if tb.state.is_away() || tb.category.is_idle() || tb.duration_secs < 120 {
            continue;
        }
        if let Some(last) = ribbon.last_mut() {
            if last.2 == tb.category && tb.start_sod.saturating_sub(last.1) <= 300 {
                last.1 = last.1.max(tb.end_sod);
                continue;
            }
        }
        ribbon.push((tb.start_sod, tb.end_sod, tb.category));
    }
    if ribbon.len() > 24 {
        ribbon.sort_unstable_by_key(|&(s, e, _)| std::cmp::Reverse(e.saturating_sub(s)));
        ribbon.truncate(24);
        ribbon.sort_unstable_by_key(|&(s, _, _)| s);
    }
    ribbon
}

/// Intensity tier `0..=4` for View 2's 20-week Emerald Focus Heatmap (`docs/DESIGN.md` Section 4.4).
pub fn heatmap_intensity_level(deep_focus_secs: u32) -> u8 {
    match deep_focus_secs {
        0 => 0,
        1..=5_399 => 1,      // >0 .. <1.5h
        5_400..=10_799 => 2, // 1.5h .. <3.0h
        10_800..=16_199 => 3, // 3.0h .. <4.5h
        _ => 4,              // >=4.5h
    }
}

/// Default daily deep-focus goal for streak calculation (`2h = 7200s`).
pub const DEFAULT_DAILY_DEEP_GOAL_SECS: u32 = 7_200;

/// Build the complete 20-week (140-day) `RhythmSummary` from `DailyCache` + live `today` summary,
/// using the default `2h` daily deep-focus streak goal.
pub fn build_rhythm(anchor: NaiveDate, cache: &DailyCache, today: &DaySummary) -> RhythmSummary {
    build_rhythm_with_goal(anchor, cache, today, DEFAULT_DAILY_DEEP_GOAL_SECS)
}

/// Build the complete 20-week (140-day) `RhythmSummary` honoring `cfg.daily_deep_goal_secs`.
pub fn compute_rhythm_summary(
    anchor: NaiveDate,
    cache: &DailyCache,
    today: &DaySummary,
    cfg: &CollectorConfig,
) -> RhythmSummary {
    build_rhythm_with_goal(anchor, cache, today, cfg.daily_deep_goal_secs)
}

/// Build the complete 20-week (140-day) `RhythmSummary` with an explicit daily deep-focus streak goal
/// (clamped to `>= 600s` / 10 minutes).
pub fn build_rhythm_with_goal(
    anchor: NaiveDate,
    cache: &DailyCache,
    today: &DaySummary,
    daily_deep_goal_secs: u32,
) -> RhythmSummary {
    const WINDOW_DAYS: i64 = 140;
    let streak_min_deep_secs: u32 = daily_deep_goal_secs.max(600);

    let start_date = anchor - Duration::days(WINDOW_DAYS - 1);
    let anchor_str = format_ymd(anchor);
    let today_cache = summarize_for_cache_inner(today, 0, 0, false);

    let mut heatmap = Vec::with_capacity(WINDOW_DAYS as usize);
    let mut day_entries: Vec<(NaiveDate, Option<&DailyCacheEntry>)> =
        Vec::with_capacity(WINDOW_DAYS as usize);

    let mut total_active_secs: u64 = 0;
    let mut total_deep_secs: u64 = 0;
    let mut active_day_count: u64 = 0;

    for offset in 0..WINDOW_DAYS {
        let d = start_date + Duration::days(offset);
        let ymd_buf = YmdBuf::from_date(d);
        let ds_fallback;
        let ds_ref: &str = match &ymd_buf {
            Some(b) => b.as_str(),
            None => {
                ds_fallback = d.format("%Y-%m-%d").to_string();
                &ds_fallback
            }
        };

        let entry_opt: Option<&DailyCacheEntry> = if ds_ref == today.date {
            Some(&today_cache)
        } else {
            cache.days.get(ds_ref)
        };

        let cell = if let Some(entry) = entry_opt {
            total_active_secs += entry.active_secs as u64;
            total_deep_secs += entry.deep_focus_secs as u64;
            if entry.active_secs > 0 {
                active_day_count += 1;
            }
            HeatmapDay {
                date: ds_ref.to_string(),
                weekday_mon0: d.weekday().num_days_from_monday() as u8,
                active_secs: entry.active_secs,
                deep_focus_secs: entry.deep_focus_secs,
                longest_deep_secs: entry.longest_deep_secs,
                longest_deep_start_sod: entry.longest_deep_start_sod,
                longest_deep_end_sod: entry.longest_deep_end_sod,
                context_switches: entry.context_switches,
                focus_score: entry.focus_score,
                intensity_level: heatmap_intensity_level(entry.deep_focus_secs),
                top_projects: entry.top_projects.clone(),
                mini_ribbon: entry.mini_ribbon.clone(),
            }
        } else {
            HeatmapDay {
                date: ds_ref.to_string(),
                weekday_mon0: d.weekday().num_days_from_monday() as u8,
                active_secs: 0,
                deep_focus_secs: 0,
                longest_deep_secs: 0,
                longest_deep_start_sod: 0,
                longest_deep_end_sod: 0,
                context_switches: 0,
                focus_score: 0,
                intensity_level: 0,
                top_projects: Vec::new(),
                mini_ribbon: Vec::new(),
            }
        };
        heatmap.push(cell);
        day_entries.push((d, entry_opt));
    }

    // Streaks (consecutive days with deep_focus_secs >= configured daily_deep_goal_secs)
    let mut longest_streak_days: u32 = 0;
    let mut running: u32 = 0;
    for cell in &heatmap {
        if cell.deep_focus_secs >= streak_min_deep_secs {
            running += 1;
            if running > longest_streak_days {
                longest_streak_days = running;
            }
        } else {
            running = 0;
        }
    }

    // Current streak: count backwards from anchor (or anchor - 1 if today is still building)
    let mut current_streak_days: u32 = 0;
    if let Some(last) = heatmap.last() {
        let end_idx = if last.deep_focus_secs >= streak_min_deep_secs {
            heatmap.len()
        } else {
            heatmap.len().saturating_sub(1)
        };
        for cell in heatmap[..end_idx].iter().rev() {
            if cell.deep_focus_secs >= streak_min_deep_secs {
                current_streak_days += 1;
            } else {
                break;
            }
        }
    }
    longest_streak_days = longest_streak_days.max(current_streak_days);

    // Personal best day by deep_focus_secs (tie-break: focus_score, then most recent date)
    let personal_best = heatmap
        .iter()
        .filter(|d| d.deep_focus_secs > 0)
        .max_by(|a, b| {
            a.deep_focus_secs
                .cmp(&b.deep_focus_secs)
                .then_with(|| a.focus_score.cmp(&b.focus_score))
                .then_with(|| a.date.cmp(&b.date))
        })
        .cloned();

    // 24h Chronotype (average across active days in last 30 days, falling back to full window)
    let recent_start = anchor - Duration::days(29);
    let mut chrono_samples: Vec<&DailyCacheEntry> = day_entries
        .iter()
        .filter_map(|(d, e)| (*d >= recent_start).then_some(*e).flatten())
        .filter(|e| e.active_secs > 0)
        .collect();
    if chrono_samples.is_empty() {
        chrono_samples = day_entries
            .iter()
            .filter_map(|(_, e)| *e)
            .filter(|e| e.active_secs > 0)
            .collect();
    }

    let mut chronotype = [ChronotypeHour::default(); 24];
    for (h, slot) in chronotype.iter_mut().enumerate() {
        slot.hour = h as u8;
    }

    if !chrono_samples.is_empty() {
        let denom = chrono_samples.len() as u64;
        for h in 0..24usize {
            let mut sum_active: u64 = 0;
            let mut sum_deep: u64 = 0;
            let mut sum_sw_x10: u64 = 0;
            for e in &chrono_samples {
                let ha = e.hourly_active_secs[h];
                sum_active += ha as u64;
                sum_deep += e.hourly_deep_secs[h] as u64;
                if e.active_secs > 0 && ha > 0 {
                    let share = ha as f64 / e.active_secs as f64;
                    sum_sw_x10 += (e.context_switches as f64 * share * 10.0).round() as u64;
                }
            }
            let avg_active_mins = ((sum_active / denom) / 60).min(60) as u16;
            let avg_deep_mins = ((sum_deep / denom) / 60).min(60) as u16;

            chronotype[h] = ChronotypeHour {
                hour: h as u8,
                avg_active_mins,
                avg_deep_mins,
                avg_switches_x10: (sum_sw_x10 / denom).min(u16::MAX as u64) as u16,
            };
        }
    }

    // Golden Chronotype 3-hour window maximizing average deep focus minutes
    let mut best_start: usize = 9;
    let mut best_deep_sum: u32 = 0;
    let mut best_active_sum: u32 = 0;
    for h in 0..=21usize {
        let deep_sum = (h..h + 3)
            .map(|k| chronotype[k].avg_deep_mins as u32)
            .sum::<u32>();
        let active_sum = (h..h + 3)
            .map(|k| chronotype[k].avg_active_mins as u32)
            .sum::<u32>();
        if deep_sum > best_deep_sum {
            best_deep_sum = deep_sum;
            best_active_sum = active_sum;
            best_start = h;
        }
    }
    let golden_window_focus_pct = if best_active_sum > 0 {
        ((best_deep_sum * 100) / best_active_sum).min(100) as u8
    } else {
        0
    };

    // Last 8 ISO weeks Deep vs Normal vs Distraction trends
    let weekly_trends = build_weekly_trends(anchor, start_date, &day_entries);

    let avg_daily_active_secs = if active_day_count > 0 {
        (total_active_secs / active_day_count).min(u32::MAX as u64) as u32
    } else {
        0
    };

    RhythmSummary {
        anchor_date: anchor_str,
        start_date: format_ymd(start_date),
        current_streak_days,
        longest_streak_days,
        personal_best,
        golden_window_start_hour: best_start as u8,
        golden_window_end_hour: (best_start + 3) as u8,
        golden_window_focus_pct,
        total_active_secs: total_active_secs.min(u32::MAX as u64) as u32,
        total_deep_secs: total_deep_secs.min(u32::MAX as u64) as u32,
        avg_daily_active_secs,
        heatmap,
        chronotype,
        weekly_trends,
    }
}

fn build_weekly_trends(
    anchor: NaiveDate,
    start_date: NaiveDate,
    day_entries: &[(NaiveDate, Option<&DailyCacheEntry>)],
) -> Vec<WeeklyTrendPoint> {
    let anchor_mon = anchor - Duration::days(anchor.weekday().num_days_from_monday() as i64);
    let mut trends = Vec::with_capacity(8);
    let mut prev_score: Option<u8> = None;

    for w_idx in (0..8i64).rev() {
        let mon = anchor_mon - Duration::days(w_idx * 7);
        let sun = mon + Duration::days(6);
        let iso = mon.iso_week();

        let mut deep_secs: u32 = 0;
        let mut active_secs: u32 = 0;
        let mut distraction_secs: u32 = 0;
        let mut score_sum: u32 = 0;
        let mut score_days: u32 = 0;

        let lo_off = (mon - start_date).num_days().max(0) as usize;
        let hi_off = ((sun - start_date).num_days() + 1).clamp(0, day_entries.len() as i64) as usize;
        if lo_off < hi_off {
            for (_, entry_opt) in &day_entries[lo_off..hi_off] {
                if let Some(e) = entry_opt {
                    active_secs = active_secs.saturating_add(e.active_secs);
                    deep_secs = deep_secs.saturating_add(e.deep_focus_secs);
                    distraction_secs = distraction_secs.saturating_add(e.distraction_secs);
                    if e.active_secs >= 300 {
                        score_sum += e.focus_score as u32;
                        score_days += 1;
                    }
                }
            }
        }

        let normal_secs = active_secs
            .saturating_sub(deep_secs)
            .saturating_sub(distraction_secs);
        let focus_score = if score_days > 0 {
            (score_sum / score_days).min(100) as u8
        } else {
            0
        };
        let delta_score = prev_score.map(|p| (focus_score as i16 - p as i16).clamp(-100, 100) as i8);
        prev_score = Some(focus_score);

        trends.push(WeeklyTrendPoint {
            iso_week_label: format!("W{:02}", iso.week()),
            date_range: format!(
                "{:02}/{:02}–{:02}/{:02}",
                mon.month(),
                mon.day(),
                sun.month(),
                sun.day()
            ),
            deep_secs,
            normal_secs,
            distraction_secs,
            focus_score,
            delta_score,
        });
    }

    trends
}

fn last_day_of_month(year: i32, month: u32) -> NaiveDate {
    let (ny, nm) = if month >= 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_next = NaiveDate::from_ymd_opt(ny, nm, 1).expect("valid first of next month");
    first_next - Duration::days(1)
}

/// Full calendar frame `(cal_start, cal_end)` for a `PeriodScope` containing `anchor`:
/// - `Day`: `(anchor, anchor)`
/// - `Week`: calendar Monday..=Sunday containing `anchor` (7 days)
/// - `Month`: calendar 1st..=last day of `anchor`'s month (28–31 days)
pub fn period_calendar_frame(scope: PeriodScope, anchor: NaiveDate) -> (NaiveDate, NaiveDate) {
    match scope {
        PeriodScope::Day | PeriodScope::Custom => (anchor, anchor),
        PeriodScope::Week => {
            let days_from_mon = anchor.weekday().num_days_from_monday() as i64;
            let mon = anchor - Duration::days(days_from_mon);
            (mon, mon + Duration::days(6))
        }
        PeriodScope::Month => {
            let first =
                NaiveDate::from_ymd_opt(anchor.year(), anchor.month(), 1).unwrap_or(anchor);
            let last = last_day_of_month(anchor.year(), anchor.month());
            (first, last)
        }
    }
}

/// Active calendar aggregation range `(start_date, end_date)` containing `anchor`,
/// capped at `cap_today` (never earlier than `anchor`).
pub fn period_date_range(
    scope: PeriodScope,
    anchor: NaiveDate,
    cap_today: NaiveDate,
) -> (NaiveDate, NaiveDate) {
    let (cal_start, cal_end) = period_calendar_frame(scope, anchor);
    let eff_cap = cap_today.max(anchor);
    (cal_start, cal_end.min(eff_cap))
}

/// Zero-copy borrowed per-day view consumed by `compute_period_summary_from_views`
/// so period rollups can read seamlessly from live `DaySummary` OR cached `DailyCacheEntry`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DayPeriodView<'a> {
    pub active_secs: u32,
    pub deep_focus_secs: u32,
    pub distraction_secs: u32,
    pub away_secs: u32,
    pub context_switches: u32,
    pub focus_interruptions: u32,
    pub longest_deep: Option<&'a DeepFocusBlock>,
    pub projects: &'a [ProjectBreakdown],
    pub apps: &'a [AppBreakdown],
}

impl<'a> DayPeriodView<'a> {
    #[inline]
    pub(crate) fn from_day(day: &'a DaySummary) -> Self {
        Self {
            active_secs: day.active_secs,
            deep_focus_secs: day.deep_focus_secs,
            distraction_secs: day.distraction_secs,
            away_secs: day.away_secs,
            context_switches: day.context_switches,
            focus_interruptions: day.focus_interruptions,
            longest_deep: day.longest_deep.as_ref(),
            projects: &day.projects,
            apps: &day.apps,
        }
    }

    #[inline]
    pub(crate) fn from_cache(entry: &'a DailyCacheEntry, detail: &'a DailyPeriodCache) -> Self {
        Self {
            active_secs: entry.active_secs,
            deep_focus_secs: entry.deep_focus_secs,
            distraction_secs: entry.distraction_secs,
            away_secs: detail.away_secs,
            context_switches: entry.context_switches,
            focus_interruptions: detail.focus_interruptions,
            longest_deep: detail.longest_deep.as_ref(),
            projects: &detail.projects,
            apps: &detail.apps,
        }
    }
}

/// Aggregate analyzed daily summaries into a multi-day `PeriodSummary` (`Week` or `Month`).
/// Produces a full calendar `daily_bars` strip (7 Mon–Sun bars for `Week`, 28–31 bars for `Month`)
/// while aggregating metrics, projects, and apps across `start_date..=end_date` (capped at `cap_today`).
pub fn compute_period_summary(
    scope: PeriodScope,
    anchor: NaiveDate,
    cap_today: NaiveDate,
    day_summaries: &BTreeMap<NaiveDate, DaySummary>,
    rules: &RuleEngine,
) -> PeriodSummary {
    compute_period_summary_from_lookup(scope, anchor, cap_today, rules, |d| {
        day_summaries.get(&d).map(DayPeriodView::from_day)
    })
}

/// Aggregate analyzed daily summaries across an arbitrary inclusive date range `[start_date, end_date]`.
pub fn compute_range_summary(
    start_date: NaiveDate,
    end_date: NaiveDate,
    day_summaries: &BTreeMap<NaiveDate, DaySummary>,
    rules: &RuleEngine,
) -> PeriodSummary {
    let (s, e) = if start_date <= end_date {
        (start_date, end_date)
    } else {
        (end_date, start_date)
    };
    compute_range_summary_from_lookup(PeriodScope::Custom, s, e, s, e, e, rules, |d| {
        day_summaries.get(&d).map(DayPeriodView::from_day)
    })
}

pub(crate) fn compute_period_summary_from_lookup<'a, F>(
    scope: PeriodScope,
    anchor: NaiveDate,
    cap_today: NaiveDate,
    rules: &RuleEngine,
    lookup: F,
) -> PeriodSummary
where
    F: FnMut(NaiveDate) -> Option<DayPeriodView<'a>>,
{
    let (cal_start, cal_end) = period_calendar_frame(scope, anchor);
    let (start_date, end_date) = period_date_range(scope, anchor, cap_today);
    compute_range_summary_from_lookup(
        scope, start_date, end_date, cal_start, cal_end, anchor, rules, lookup,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_range_summary_from_lookup<'a, F>(
    scope: PeriodScope,
    start_date: NaiveDate,
    end_date: NaiveDate,
    cal_start: NaiveDate,
    cal_end: NaiveDate,
    anchor: NaiveDate,
    rules: &RuleEngine,
    mut lookup: F,
) -> PeriodSummary
where
    F: FnMut(NaiveDate) -> Option<DayPeriodView<'a>>,
{
    const WEEKDAY_ZH: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

    let days_count = (end_date - start_date).num_days().max(0) as u32 + 1;

    let mut active_days: u32 = 0;
    let mut active_secs: u32 = 0;
    let mut deep_focus_secs: u32 = 0;
    let mut away_secs: u32 = 0;
    let mut context_switches: u32 = 0;
    let mut focus_interruptions: u32 = 0;
    let mut longest_deep_block: Option<&'a DeepFocusBlock> = None;
    let mut longest_deep_date: Option<String> = None;

    struct ProjAcc<'a> {
        name: &'a str,
        total_secs: u32,
        deep_secs: u32,
        switches: u32,
        cat_secs: HashMap<(Category, Option<&'a str>), u32>,
        sources: Vec<&'a str>,
        sensitive: bool,
    }

    struct AppAcc<'a> {
        app_exe: &'a str,
        display_name: &'a str,
        domain: Option<&'a str>,
        total_secs: u32,
        weighted_span_num: u64,
        switches: u32,
        distraction_secs: u32,
        passive_secs: u32,
        cat_secs: HashMap<(Category, Option<&'a str>), u32>,
        best_hint_secs: u32,
        best_hint: &'a str,
        best_proj_secs: u32,
        project: Option<&'a str>,
    }

    let mut proj_map: HashMap<String, ProjAcc<'a>> = HashMap::new();
    let mut app_map: HashMap<String, AppAcc<'a>> = HashMap::new();
    let total_cal_days = ((cal_end - cal_start).num_days().max(0) + 1) as usize;
    let mut daily_bars = Vec::with_capacity(total_cal_days);

    let mut cur = cal_start;
    while cur <= cal_end {
        let ds = format_ymd(cur);
        let label = match scope {
            PeriodScope::Week => WEEKDAY_ZH[cur.weekday().num_days_from_monday() as usize].into(),
            PeriodScope::Month => cur.day().to_string(),
            PeriodScope::Day | PeriodScope::Custom => format!("{:02}/{:02}", cur.month(), cur.day()),
        };

        let mut bar_active = 0u32;
        let mut bar_deep = 0u32;
        let mut bar_dist = 0u32;

        if cur <= end_date {
            if let Some(day) = lookup(cur) {
                bar_active = day.active_secs;
                bar_deep = day.deep_focus_secs;
                bar_dist = day.distraction_secs;

                if day.active_secs > 0 {
                    active_days += 1;
                }
                active_secs = active_secs.saturating_add(day.active_secs);
                deep_focus_secs = deep_focus_secs.saturating_add(day.deep_focus_secs);
                away_secs = away_secs.saturating_add(day.away_secs);
                context_switches = context_switches.saturating_add(day.context_switches);
                focus_interruptions = focus_interruptions.saturating_add(day.focus_interruptions);

                if let Some(best) = day.longest_deep {
                    let take = longest_deep_block
                        .is_none_or(|prev| best.focus_secs >= prev.focus_secs);
                    if take {
                        longest_deep_block = Some(best);
                        longest_deep_date = Some(ds.clone());
                    }
                }

                for p in day.projects {
                    let key_trimmed = p.name.trim();
                    if key_trimmed.is_empty() {
                        continue;
                    }
                    let key_cow = if key_trimmed.is_ascii()
                        && key_trimmed.bytes().all(|b| !b.is_ascii_uppercase())
                    {
                        Cow::Borrowed(key_trimmed)
                    } else {
                        Cow::Owned(key_trimmed.to_lowercase())
                    };
                    let entry = if let Some(existing) = proj_map.get_mut(key_cow.as_ref()) {
                        existing
                    } else {
                        proj_map
                            .entry(key_cow.into_owned())
                            .or_insert_with(|| ProjAcc {
                                name: p.name.as_str(),
                                total_secs: 0,
                                deep_secs: 0,
                                switches: 0,
                                cat_secs: HashMap::new(),
                                sources: Vec::new(),
                                sensitive: p.sensitive || rules.is_project_sensitive(&p.name),
                            })
                    };
                    entry.total_secs = entry.total_secs.saturating_add(p.total_secs);
                    entry.deep_secs = entry.deep_secs.saturating_add(p.deep_secs);
                    entry.switches = entry.switches.saturating_add(p.switches);
                    entry.sensitive |= p.sensitive;
                    *entry
                        .cat_secs
                        .entry((p.category, p.category_id.as_deref()))
                        .or_insert(0) += p.total_secs;
                    for src in &p.sources {
                        let s = src.as_str();
                        if !entry.sources.contains(&s) && entry.sources.len() < 6 {
                            entry.sources.push(s);
                        }
                    }
                }

                for a in day.apps {
                    let exe_cow = ascii_lower_cow(&a.app_exe);
                    let key_cow: Cow<'_, str> = match a
                        .domain
                        .as_deref()
                        .map(str::trim)
                        .filter(|d| !d.is_empty())
                    {
                        Some(d) => {
                            let d_cow = ascii_lower_cow(d);
                            let mut k = String::with_capacity(exe_cow.len() + 2 + d_cow.len());
                            k.push_str(&exe_cow);
                            k.push_str("::");
                            k.push_str(&d_cow);
                            Cow::Owned(k)
                        }
                        None => exe_cow,
                    };
                    let entry = if let Some(existing) = app_map.get_mut(key_cow.as_ref()) {
                        existing
                    } else {
                        app_map.entry(key_cow.into_owned()).or_insert_with(|| AppAcc {
                            app_exe: a.app_exe.as_str(),
                            display_name: a.display_name.as_str(),
                            domain: a.domain.as_deref(),
                            total_secs: 0,
                            weighted_span_num: 0,
                            switches: 0,
                            distraction_secs: 0,
                            passive_secs: 0,
                            cat_secs: HashMap::new(),
                            best_hint_secs: 0,
                            best_hint: "",
                            best_proj_secs: 0,
                            project: None,
                        })
                    };
                    entry.total_secs = entry.total_secs.saturating_add(a.total_secs);
                    entry.weighted_span_num = entry
                        .weighted_span_num
                        .saturating_add(a.avg_span_secs as u64 * a.total_secs as u64);
                    entry.switches = entry.switches.saturating_add(a.switches);
                    if a.is_distraction {
                        entry.distraction_secs = entry.distraction_secs.saturating_add(a.total_secs);
                    }
                    if a.is_passive_media {
                        entry.passive_secs = entry.passive_secs.saturating_add(a.total_secs);
                    }
                    *entry
                        .cat_secs
                        .entry((a.category, a.category_id.as_deref()))
                        .or_insert(0) += a.total_secs;
                    if !a.top_hint.trim().is_empty() && a.total_secs >= entry.best_hint_secs {
                        entry.best_hint_secs = a.total_secs;
                        entry.best_hint = a.top_hint.as_str();
                    }
                    if let Some(proj) = a.project.as_deref() {
                        if a.total_secs >= entry.best_proj_secs {
                            entry.best_proj_secs = a.total_secs;
                            entry.project = Some(proj);
                        }
                    }
                }
            }
        }

        daily_bars.push(PeriodBar {
            date: ds,
            label,
            active_secs: bar_active,
            deep_secs: bar_deep,
            distraction_secs: bar_dist,
            is_today: cur == anchor,
        });

        cur += Duration::days(1);
    }

    let mut projects: Vec<ProjectBreakdown> = proj_map
        .into_values()
        .map(|acc| {
            let dominant = acc
                .cat_secs
                .into_iter()
                .max_by(|(k1, v1), (k2, v2)| v1.cmp(v2).then_with(|| k2.0.cmp(&k1.0)))
                .map(|(k, _)| k);
            let (category, category_id) = match rules.project_meta(acc.name) {
                Some(meta) => {
                    let cid = meta
                        .category_id
                        .clone()
                        .unwrap_or_else(|| meta.category.builtin_id().to_string());
                    (meta.category, Some(cid))
                }
                None => match dominant {
                    Some((c, cid)) => (
                        c,
                        Some(cid.unwrap_or_else(|| c.builtin_id()).to_string()),
                    ),
                    None => (Category::Engineering, Some("engineering".into())),
                },
            };
            ProjectBreakdown {
                name: acc.name.to_string(),
                category,
                category_id,
                total_secs: acc.total_secs,
                deep_secs: acc.deep_secs,
                share_pct: deep_ratio_pct(acc.total_secs, active_secs),
                switches: acc.switches,
                sources: acc.sources.into_iter().map(str::to_string).collect(),
                sensitive: acc.sensitive,
            }
        })
        .collect();
    projects.sort_unstable_by(|a, b| {
        b.total_secs
            .cmp(&a.total_secs)
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut apps: Vec<AppBreakdown> = app_map
        .into_values()
        .map(|acc| {
            let (category, category_id) = acc
                .cat_secs
                .into_iter()
                .max_by(|(k1, v1), (k2, v2)| v1.cmp(v2).then_with(|| k2.0.cmp(&k1.0)))
                .map(|((c, cid), _)| (c, Some(cid.unwrap_or_else(|| c.builtin_id()).to_string())))
                .unwrap_or((Category::Uncategorized, Some("uncategorized".into())));
            let avg_span_secs = if acc.total_secs > 0 {
                (acc.weighted_span_num / acc.total_secs as u64) as u32
            } else {
                0
            };
            AppBreakdown {
                app_exe: acc.app_exe.to_string(),
                display_name: acc.display_name.to_string(),
                domain: acc.domain.map(str::to_string),
                category,
                category_id,
                total_secs: acc.total_secs,
                avg_span_secs,
                switches: acc.switches,
                is_distraction: acc.distraction_secs * 2 >= acc.total_secs.max(1),
                is_passive_media: acc.passive_secs * 2 >= acc.total_secs.max(1),
                top_hint: acc.best_hint.to_string(),
                project: acc.project.map(str::to_string),
            }
        })
        .collect();
    apps.sort_unstable_by(|a, b| {
        b.total_secs
            .cmp(&a.total_secs)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });

    PeriodSummary {
        scope,
        start_date: format_ymd(start_date),
        end_date: format_ymd(end_date),
        days_count,
        active_days,
        active_secs,
        deep_focus_secs,
        away_secs,
        context_switches,
        focus_interruptions,
        longest_deep_block: longest_deep_block.cloned(),
        longest_deep_date,
        daily_bars,
        projects,
        apps,
    }
}

/// Build the unified `FocusCardData` consumed by BOTH View 4 Direct2D/WIC PNG and `card_svg`.
pub fn build_focus_card_data(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    scope: ReportScope,
    privacy_mode: bool,
) -> FocusCardData {
    let mut default_colors = BTreeMap::new();
    for (id, color) in [
        ("engineering", "steel"),
        ("design_writing", "amber"),
        ("research_web", "violet"),
        ("comms_chat", "coral"),
        ("media_meeting", "slate"),
        ("uncategorized", "muted"),
    ] {
        default_colors.insert(id.to_string(), color.to_string());
    }

    let mut raw_card = match scope {
        ReportScope::Daily => {
            let date_label = format_date_with_weekday_zh(&day.date);
            let deep_pct = deep_ratio_pct(day.deep_focus_secs, day.active_secs);
            let (longest_deep_secs, longest_deep_window) = match &day.longest_deep {
                Some(b) => (b.focus_secs, format_time_window(b.start_sod, b.end_sod)),
                None => (0, "—".to_string()),
            };
            let top_projects = day
                .projects
                .iter()
                .take(3)
                .map(|p| (p.name.clone(), p.category, p.total_secs, p.share_pct))
                .collect();
            let top_project_category_ids = day
                .projects
                .iter()
                .take(3)
                .map(|p| p.category_id.clone())
                .collect();

            FocusCardData {
                scope,
                date_label,
                active_secs: day.active_secs,
                deep_focus_secs: day.deep_focus_secs,
                deep_pct,
                longest_deep_secs,
                longest_deep_window,
                focus_score: day.focus_score,
                context_switches: day.context_switches,
                privacy_mode,
                timeline_blocks: day.timeline.clone(),
                deep_blocks: day.deep_blocks.clone(),
                top_projects,
                top_project_category_ids,
                category_colors: default_colors,
            }
        }
        ReportScope::Weekly => {
            let recent: &[HeatmapDay] = if rhythm.heatmap.len() >= 7 {
                &rhythm.heatmap[rhythm.heatmap.len() - 7..]
            } else {
                &rhythm.heatmap
            };

            if recent.is_empty() {
                let mut fallback = build_focus_card_data(day, rhythm, ReportScope::Daily, false);
                fallback.scope = ReportScope::Weekly;
                fallback
            } else {
                let first_date = &recent[0].date;
                let last_date = &recent[recent.len() - 1].date;
                let date_label = format!(
                    "近 7 日 · {}–{}",
                    short_mmdd(first_date),
                    short_mmdd(last_date)
                );

                let active_secs: u32 = recent
                    .iter()
                    .map(|d| d.active_secs)
                    .fold(0, u32::saturating_add);
                let deep_focus_secs: u32 = recent
                    .iter()
                    .map(|d| d.deep_focus_secs)
                    .fold(0, u32::saturating_add);
                let context_switches: u32 = recent
                    .iter()
                    .map(|d| d.context_switches)
                    .fold(0, u32::saturating_add);
                let deep_pct = deep_ratio_pct(deep_focus_secs, active_secs);
                let (score_sum, score_cnt) =
                    recent.iter().fold((0u32, 0u32), |(sum, cnt), d| {
                        if d.active_secs >= 300 {
                            (sum + d.focus_score as u32, cnt + 1)
                        } else {
                            (sum, cnt)
                        }
                    });
                let focus_score = if score_cnt == 0 {
                    day.focus_score
                } else {
                    (score_sum / score_cnt).min(100) as u8
                };

                let best_block_day = recent.iter().max_by_key(|d| d.longest_deep_secs);
                let (longest_deep_secs, longest_deep_window) = match best_block_day {
                    Some(d) if d.longest_deep_secs > 0 => (
                        d.longest_deep_secs,
                        format!(
                            "{} {}",
                            short_mmdd(&d.date),
                            format_time_window(d.longest_deep_start_sod, d.longest_deep_end_sod)
                        ),
                    ),
                    _ => (0, "—".to_string()),
                };

                // Aggregate top 3 projects across the 7 days
                let mut proj_totals: BTreeMap<&str, u32> = BTreeMap::new();
                for d in recent {
                    for (name, secs) in &d.top_projects {
                        *proj_totals.entry(name.as_str()).or_insert(0) += *secs;
                    }
                }
                let mut proj_vec: Vec<(&str, u32)> = proj_totals.into_iter().collect();
                proj_vec.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

                let denom = active_secs.max(1) as u64;
                let mut top_projects = Vec::with_capacity(3);
                let mut top_project_category_ids = Vec::with_capacity(3);
                for (name, secs) in proj_vec.into_iter().take(3) {
                    let matched_proj = day
                        .projects
                        .iter()
                        .find(|p| p.name.eq_ignore_ascii_case(name));
                    let cat = matched_proj.map_or(Category::Engineering, |p| p.category);
                    let cat_id = matched_proj
                        .and_then(|p| p.category_id.clone())
                        .or_else(|| Some(cat.builtin_id().to_string()));
                    let pct = ((secs as u64 * 100 + denom / 2) / denom).min(100) as u8;
                    top_projects.push((name.to_string(), cat, secs, pct));
                    top_project_category_ids.push(cat_id);
                }

                FocusCardData {
                    scope,
                    date_label,
                    active_secs,
                    deep_focus_secs,
                    deep_pct,
                    longest_deep_secs,
                    longest_deep_window,
                    focus_score,
                    context_switches,
                    privacy_mode,
                    timeline_blocks: day.timeline.clone(),
                    deep_blocks: day.deep_blocks.clone(),
                    top_projects,
                    top_project_category_ids,
                    category_colors: default_colors,
                }
            }
        }
    };

    if privacy_mode {
        let mut redactor = Redactor::new(true, LanguageMode::Auto);
        let names: Vec<&str> = day.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(names);
        redactor.redact_focus_card_in_place(&mut raw_card);
    }
    raw_card
}

/// Populate `card.category_colors` from a live `RulesConfig` (including custom categories)
/// so SVG and Direct2D Focus Cards render custom swatches accurately.
pub fn apply_card_category_colors(card: &mut FocusCardData, rules: &RulesConfig) {
    for c in &rules.categories {
        card.category_colors
            .insert(c.id.clone(), c.color_key.clone());
    }
}

/// Build `FocusCardData` and attach live custom category swatch colors from `rules`.
pub fn build_focus_card_data_with_rules(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    rules: &RulesConfig,
    scope: ReportScope,
    privacy_mode: bool,
) -> FocusCardData {
    let mut card = build_focus_card_data(day, rhythm, scope, privacy_mode);
    apply_card_category_colors(&mut card, rules);
    card
}

pub fn format_hhmm(sod: u32) -> String {
    let clamped = sod.min(86_399);
    let h = clamped / 3600;
    let m = (clamped % 3600) / 60;
    format!("{h:02}:{m:02}")
}

pub fn format_time_window(start_sod: u32, end_sod: u32) -> String {
    format!("{}–{}", format_hhmm(start_sod), format_hhmm(end_sod))
}

pub fn format_date_with_weekday_zh(date_str: &str) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
        let wk = match d.weekday() {
            chrono::Weekday::Mon => "周一",
            chrono::Weekday::Tue => "周二",
            chrono::Weekday::Wed => "周三",
            chrono::Weekday::Thu => "周四",
            chrono::Weekday::Fri => "周五",
            chrono::Weekday::Sat => "周六",
            chrono::Weekday::Sun => "周日",
        };
        format!("{date_str} · {wk}")
    } else {
        date_str.to_string()
    }
}

fn short_mmdd(date_str: &str) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
        format!("{:02}/{:02}", d.month(), d.day())
    } else {
        date_str.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_date() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
    }

    fn mk_seg(
        day_start: i64,
        start_min: i64,
        end_min: i64,
        app: &str,
        name: &str,
        proj: Option<&str>,
        dom: Option<&str>,
        state: SegmentState,
    ) -> ActivitySegment {
        ActivitySegment {
            v: 1,
            s: day_start + start_min * 60,
            e: day_start + end_min * 60,
            app: app.into(),
            name: name.into(),
            title: format!("{name} work"),
            proj: proj.map(Into::into),
            dom: dom.map(Into::into),
            src: None,
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state,
        }
    }

    #[test]
    fn intra_project_tool_hop_exemption_keeps_deep_focus_alive_and_zero_switches() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // 09:42..11:09 (87m) on `time-trace` hopping VS Code <-> Terminal <-> Docs.rs <-> VS Code
        let segs = vec![
            mk_seg(d0, 582, 612, "Code.exe", "VS Code", Some("time-trace"), None, SegmentState::Active),
            mk_seg(d0, 612, 622, "WindowsTerminal.exe", "Windows Terminal", Some("time-trace"), None, SegmentState::Active),
            mk_seg(d0, 622, 634, "msedge.exe", "Edge", Some("time-trace"), Some("docs.rs"), SegmentState::Active),
            mk_seg(d0, 634, 669, "Code.exe", "VS Code", Some("time-trace"), None, SegmentState::Active),
        ];

        let summary = analyze_day(date, &segs, &engine, &cfg);
        assert_eq!(summary.active_secs, 87 * 60);
        assert_eq!(summary.deep_focus_secs, 87 * 60);
        assert_eq!(summary.deep_blocks.len(), 1);
        assert_eq!(summary.longest_deep.as_ref().unwrap().focus_secs, 87 * 60);
        assert_eq!(summary.longest_deep.as_ref().unwrap().primary_project.as_deref(), Some("time-trace"));
        assert_eq!(summary.context_switches, 0);
        assert_eq!(summary.intra_project_hops, 3);
        assert!(summary.focus_score >= 95);
    }

    #[test]
    fn deep_focus_grace_bridges_brief_interruption_but_splits_long_distraction() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default(); // grace = 90s, min = 1500s (25m)

        // 20m code + 60s WeChat (within 90s grace!) + 20m code => ONE 40m Deep Focus Block!
        let segs_bridged = vec![
            mk_seg(d0, 600, 620, "Code.exe", "VS Code", Some("trace"), None, SegmentState::Active),
            mk_seg(d0, 620, 621, "WeChat.exe", "WeChat", None, None, SegmentState::Active),
            mk_seg(d0, 621, 641, "Code.exe", "VS Code", Some("trace"), None, SegmentState::Active),
        ];
        let s1 = analyze_day(date, &segs_bridged, &engine, &cfg);
        assert_eq!(s1.deep_blocks.len(), 1);
        assert_eq!(s1.deep_blocks[0].focus_secs, 40 * 60);
        assert_eq!(s1.deep_blocks[0].interruption_count, 1);
        assert_eq!(s1.focus_interruptions, 1);

        // 20m code + 5m WeChat (> 90s grace!) + 20m code => NEITHER half reaches 25m -> 0 Deep Blocks!
        let segs_split = vec![
            mk_seg(d0, 600, 620, "Code.exe", "VS Code", Some("trace"), None, SegmentState::Active),
            mk_seg(d0, 620, 625, "WeChat.exe", "WeChat", None, None, SegmentState::Active),
            mk_seg(d0, 625, 645, "Code.exe", "VS Code", Some("trace"), None, SegmentState::Active),
        ];
        let s2 = analyze_day(date, &segs_split, &engine, &cfg);
        assert_eq!(s2.deep_blocks.len(), 0);
        assert_eq!(s2.deep_focus_secs, 0);
        assert!(s2.focus_score < s1.focus_score);
    }

    #[test]
    fn focus_score_bounds_and_monotonicity() {
        assert_eq!(compute_focus_score(200, 200, 200, 0).0, 0);
        let (high, d_h, s_h, c_h) = compute_focus_score(24_000, 18_000, 3_000, 10);
        let (low, _, _, _) = compute_focus_score(24_000, 3_600, 420, 180);
        assert!(high <= 100);
        assert_eq!(high, d_h + s_h + c_h);
        assert!(high > low);
        assert!(high >= 85);
        assert!(low <= 30);
    }

    #[test]
    fn rhythm_summary_computes_140_days_streaks_chronotype_and_8_weeks() {
        let anchor = test_date();
        let mut cache = DailyCache {
            v: 1,
            rules_hash: "abc".into(),
            days: BTreeMap::new(),
        };
        for offset in 1..=14i64 {
            let d = anchor - Duration::days(offset);
            let mut ha = [0u32; 24];
            let mut hd = [0u32; 24];
            ha[9] = 3200;
            ha[10] = 3500;
            ha[11] = 3000;
            hd[9] = 3000;
            hd[10] = 3300;
            hd[11] = 2700;
            cache.days.insert(
                d.format("%Y-%m-%d").to_string(),
                DailyCacheEntry {
                    active_secs: 18_000,
                    deep_focus_secs: if offset <= 5 { 12_000 } else { 3_600 },
                    focus_score: 80,
                    hourly_active_secs: ha,
                    hourly_deep_secs: hd,
                    ..DailyCacheEntry::default()
                },
            );
        }

        let today = DaySummary {
            date: anchor.format("%Y-%m-%d").to_string(),
            active_secs: 20_000,
            deep_focus_secs: 14_000,
            focus_score: 85,
            ..DaySummary::default()
        };

        let rhythm = build_rhythm(anchor, &cache, &today);
        assert_eq!(rhythm.heatmap.len(), 140);
        assert_eq!(rhythm.weekly_trends.len(), 8);
        assert_eq!(rhythm.current_streak_days, 6); // today + 5 previous days >= 2h
        assert_eq!(rhythm.golden_window_start_hour, 9);
        assert_eq!(rhythm.golden_window_end_hour, 12);
        assert!(rhythm.personal_best.is_some());
    }

    #[test]
    fn editing_github_rule_or_project_category_updates_timeline_apps_and_projects() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let cfg = CollectorConfig::default();

        let segs = vec![
            mk_seg(
                d0,
                600,
                630,
                "msedge.exe",
                "Edge",
                Some("time-trace"),
                Some("github.com"),
                SegmentState::Active,
            ),
            ActivitySegment {
                v: 1,
                s: d0 + 630 * 60,
                e: d0 + 645 * 60,
                app: "msedge.exe".into(),
                name: "Edge".into(),
                title: "Issues · GitHub - Microsoft Edge".into(),
                proj: Some("time-trace".into()),
                dom: None, // Browser UIA OFF, title-only GitHub segment
                src: None,
                cat: Some(Category::Engineering),
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
        ];

        // 1. Default classification -> Engineering
        let mut engine = RuleEngine::with_builtins();
        let s1 = analyze_day(date, &segs, &engine, &cfg);
        assert_eq!(s1.apps.len(), 1);
        assert_eq!(s1.apps[0].display_name, "Edge · GitHub");
        assert_eq!(s1.apps[0].category, Category::Engineering);
        assert_eq!(s1.projects[0].category, Category::Engineering);
        assert!(s1.timeline.iter().all(|t| t.category == Category::Engineering));

        // 2. User changes `github.com` rule category -> ResearchWeb
        assert!(engine.set_rule_category("builtin-web-code-forges", Category::ResearchWeb));
        let s2 = analyze_day(date, &segs, &engine, &cfg);
        assert_eq!(s2.apps[0].display_name, "Edge · GitHub");
        assert_eq!(s2.apps[0].category, Category::ResearchWeb);
        assert_eq!(s2.projects[0].category, Category::ResearchWeb);
        assert!(s2.timeline.iter().all(|t| t.category == Category::ResearchWeb));

        // 3. Reset rule, then change ProjectMeta category override -> DesignWriting
        assert!(engine.reset_builtin_rule("builtin-web-code-forges"));
        engine.upsert_project_meta(crate::model::ProjectMeta {
            name: "time-trace".into(),
            category: Category::DesignWriting,
            category_id: Some("design_writing".into()),
            sensitive: false,
            aliases: vec![],
        });
        let s3 = analyze_day(date, &segs, &engine, &cfg);
        assert_eq!(s3.apps[0].category, Category::DesignWriting);
        assert_eq!(s3.apps[0].domain.as_deref(), Some("github.com"));
        assert_eq!(s3.projects[0].category, Category::DesignWriting);
        assert!(s3.timeline.iter().all(|t| t.category == Category::DesignWriting));
    }

    #[test]
    fn custom_deep_category_earns_deep_focus_blocks_and_custom_distraction_triggers_interruptions() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let cfg = CollectorConfig::default();

        let mut rules = crate::rules::default_rules_config();
        let study = crate::rules::create_custom_category(&mut rules, "学习", "teal", FocusRole::Deep);
        let gaming = crate::rules::create_custom_category(
            &mut rules,
            "游戏娱乐",
            "coral",
            FocusRole::Distraction,
        );
        crate::rules::quick_assign_app_category(
            &mut rules,
            "Anki.exe",
            None,
            Category::Uncategorized,
            Some(&study.id),
        );
        crate::rules::quick_assign_app_category(
            &mut rules,
            "Steam.exe",
            None,
            Category::Uncategorized,
            Some(&gaming.id),
        );

        let engine = RuleEngine::from_config(rules.clone());
        // 35m in custom Deep category "学习" (Anki.exe) + 10m in custom Distraction "游戏娱乐" (Steam.exe)
        let segs = vec![
            mk_seg(
                d0,
                600,
                635,
                "Anki.exe",
                "Anki",
                Some("algorithms"),
                None,
                SegmentState::Active,
            ),
            mk_seg(
                d0,
                635,
                645,
                "Steam.exe",
                "Steam",
                None,
                None,
                SegmentState::Active,
            ),
        ];

        let summary = analyze_day(date, &segs, &engine, &cfg);
        assert_eq!(summary.deep_blocks.len(), 1);
        assert_eq!(summary.deep_focus_secs, 35 * 60);
        assert_eq!(summary.distraction_secs, 10 * 60);
        assert_eq!(summary.focus_interruptions, 1);
        assert_eq!(summary.category_id_secs.get(&study.id), Some(&(35 * 60)));
        assert_eq!(summary.category_id_secs.get(&gaming.id), Some(&(10 * 60)));

        let anki_app = summary.apps.iter().find(|a| a.app_exe == "Anki.exe").unwrap();
        assert_eq!(anki_app.category_id.as_deref(), Some(study.id.as_str()));
        assert_eq!(anki_app.domain, None);
        assert!(!anki_app.is_distraction);

        let steam_app = summary.apps.iter().find(|a| a.app_exe == "Steam.exe").unwrap();
        assert_eq!(steam_app.category_id.as_deref(), Some(gaming.id.as_str()));
        assert!(steam_app.is_distraction);

        let card = build_focus_card_data_with_rules(
            &summary,
            &RhythmSummary::default(),
            &rules,
            ReportScope::Daily,
            false,
        );
        assert_eq!(card.category_colors.get(&study.id).map(String::as_str), Some("teal"));
        assert_eq!(card.top_project_category_ids[0].as_deref(), Some(study.id.as_str()));
    }

    #[test]
    fn terminal_gemini_companion_continuity_90s_grace_and_trace_ignore() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // A. Windows Terminal <-> Gemini desktop AI assistant (both proj: None) stays 1 unbroken Deep Block
        let segs_ai = vec![
            mk_seg(d0, 600, 620, "WindowsTerminal.exe", "Windows Terminal", None, None, SegmentState::Active),
            mk_seg(d0, 620, 632, "gemini.exe", "Gemini", None, None, SegmentState::Active),
            mk_seg(d0, 632, 647, "WindowsTerminal.exe", "Windows Terminal", None, None, SegmentState::Active),
        ];
        let s_ai = analyze_day(date, &segs_ai, &engine, &cfg);
        assert_eq!(s_ai.deep_blocks.len(), 1);
        assert_eq!(s_ai.deep_focus_secs, 47 * 60);
        assert_eq!(s_ai.context_switches, 0);
        assert_eq!(s_ai.intra_project_hops, 2);
        assert_eq!(s_ai.avg_focus_span_secs, 47 * 60);
        assert_eq!(deep_ratio_pct(s_ai.deep_focus_secs, s_ai.active_secs), 100);

        // B. Standalone AI assistant without an active Deep session does NOT fabricate a Deep Block
        let segs_ai_only = vec![
            mk_seg(d0, 700, 730, "gemini.exe", "Gemini", None, None, SegmentState::Active),
        ];
        let s_ai_only = analyze_day(date, &segs_ai_only, &engine, &cfg);
        assert_eq!(s_ai_only.deep_blocks.len(), 0);
        assert_eq!(s_ai_only.deep_focus_secs, 0);

        // C. 90s non-distraction grace preserves avg_focus_span across a brief 45s explorer glance
        let segs_grace = vec![
            ActivitySegment {
                v: 1,
                s: d0 + 600 * 60,
                e: d0 + 620 * 60,
                app: "Code.exe".into(),
                name: "VS Code".into(),
                title: "main.rs - trace".into(),
                proj: Some("trace".into()),
                dom: None,
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
            ActivitySegment {
                v: 1,
                s: d0 + 620 * 60,
                e: d0 + 620 * 60 + 45,
                app: "explorer.exe".into(),
                name: "Explorer".into(),
                title: "Downloads".into(),
                proj: None,
                dom: None,
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
            ActivitySegment {
                v: 1,
                s: d0 + 620 * 60 + 45,
                e: d0 + 640 * 60 + 45,
                app: "Code.exe".into(),
                name: "VS Code".into(),
                title: "main.rs - trace".into(),
                proj: Some("trace".into()),
                dom: None,
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
        ];
        let s_grace = analyze_day(date, &segs_grace, &engine, &cfg);
        assert_eq!(s_grace.deep_blocks.len(), 1);
        assert_eq!(s_grace.deep_focus_secs, 40 * 60);
        assert_eq!(s_grace.avg_focus_span_secs, 40 * 60);

        // D. trace.exe is ignored even when loaded from a legacy RulesConfig with empty ignore_apps
        let mut legacy_rules = crate::rules::default_rules_config();
        legacy_rules.ignore_apps.clear();
        let legacy_engine = RuleEngine::from_config(legacy_rules);
        let segs_trace = vec![
            mk_seg(d0, 600, 620, "Code.exe", "VS Code", Some("trace"), None, SegmentState::Active),
            mk_seg(d0, 620, 625, "trace.exe", "Trace", None, None, SegmentState::Active),
            mk_seg(d0, 625, 645, "Code.exe", "VS Code", Some("trace"), None, SegmentState::Active),
        ];
        let s_trace = analyze_day(date, &segs_trace, &legacy_engine, &cfg);
        assert_eq!(s_trace.active_secs, 40 * 60);
        assert_eq!(s_trace.context_switches, 0);
        assert!(!s_trace.apps.iter().any(|a| a.app_exe.eq_ignore_ascii_case("trace.exe")));

        // E. Softened calm_pts curve tolerates neutral switching while penalizing genuine distractions
        let (neutral_25_hr, _, _, c_neutral) =
            compute_focus_score_with_interruptions(3_600, 2_700, 1_800, 25, 0);
        let (distracted_25_hr, _, _, c_distracted) =
            compute_focus_score_with_interruptions(3_600, 2_700, 1_800, 25, 10);
        assert!(c_neutral > c_distracted);
        assert!(neutral_25_hr > distracted_25_hr);
        assert!(neutral_25_hr >= 75);
    }

    #[test]
    fn rhythm_streak_honors_configurable_daily_deep_goal_1h_vs_3h() {
        let anchor = test_date();
        let mut cache = DailyCache {
            v: 1,
            rules_hash: "goal-test".into(),
            days: BTreeMap::new(),
        };
        // Last 5 days have: offset 1..=2 => 3.5h (12600s), offset 3..=4 => 1.5h (5400s), offset 5 => 2.5h (9000s)
        let deep_by_offset = [(1, 12_600), (2, 12_600), (3, 5_400), (4, 5_400), (5, 9_000)];
        for (offset, deep) in deep_by_offset {
            let d = anchor - Duration::days(offset);
            cache.days.insert(
                d.format("%Y-%m-%d").to_string(),
                DailyCacheEntry {
                    active_secs: 18_000,
                    deep_focus_secs: deep,
                    focus_score: 80,
                    ..DailyCacheEntry::default()
                },
            );
        }
        let today = DaySummary {
            date: anchor.format("%Y-%m-%d").to_string(),
            active_secs: 18_000,
            deep_focus_secs: 11_400, // 3h 10m
            focus_score: 84,
            ..DaySummary::default()
        };

        // At 1h (3600s) goal: all 6 consecutive days qualify!
        let mut cfg_1h = CollectorConfig::default();
        cfg_1h.daily_deep_goal_secs = 3_600;
        let r_1h = compute_rhythm_summary(anchor, &cache, &today, &cfg_1h);
        assert_eq!(r_1h.current_streak_days, 6);
        assert_eq!(r_1h.longest_streak_days, 6);

        // At default 2h (7200s) goal: today + offset 1 + offset 2 = 3 days (broken at offset 3 = 1.5h)
        let r_2h = build_rhythm(anchor, &cache, &today);
        assert_eq!(r_2h.current_streak_days, 3);
        assert_eq!(r_2h.longest_streak_days, 3);

        // At 3h (10800s) goal: today + offset 1 + offset 2 = 3 days, offset 5 (2.5h) doesn't qualify
        let mut cfg_3h = CollectorConfig::default();
        cfg_3h.daily_deep_goal_secs = 10_800;
        let r_3h = compute_rhythm_summary(anchor, &cache, &today, &cfg_3h);
        assert_eq!(r_3h.current_streak_days, 3);

        // At 4h (14400s) goal: 0 days qualify
        let mut cfg_4h = CollectorConfig::default();
        cfg_4h.daily_deep_goal_secs = 14_400;
        let r_4h = compute_rhythm_summary(anchor, &cache, &today, &cfg_4h);
        assert_eq!(r_4h.current_streak_days, 0);
        assert_eq!(r_4h.longest_streak_days, 0);
    }

    #[test]
    fn period_summary_aggregates_calendar_week_and_month_capped_at_today() {
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // Anchor on Wed 2026-11-18, cap_today = Thu 2026-11-19
        let mon = NaiveDate::from_ymd_opt(2026, 11, 16).unwrap();
        let wed = NaiveDate::from_ymd_opt(2026, 11, 18).unwrap();
        let thu = NaiveDate::from_ymd_opt(2026, 11, 19).unwrap();
        let fri = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap(); // beyond cap_today!

        let mut days = BTreeMap::new();
        for (d, mins_code, mins_chat) in [(mon, 50i64, 5i64), (wed, 75, 10), (thu, 40, 0), (fri, 90, 0)] {
            let d0 = local_day_start_unix(d);
            let mut segs = vec![mk_seg(
                d0,
                600,
                600 + mins_code,
                "Code.exe",
                "VS Code",
                Some("time-trace"),
                None,
                SegmentState::Active,
            )];
            if mins_chat > 0 {
                segs.push(mk_seg(
                    d0,
                    600 + mins_code,
                    600 + mins_code + mins_chat,
                    "WeChat.exe",
                    "微信",
                    None,
                    None,
                    SegmentState::Active,
                ));
            }
            days.insert(d, analyze_day(d, &segs, &engine, &cfg));
        }

        // Week summary: Mon 11-16..Sun 11-22 (7 daily_bars), capped at Thu 11-19 (4 elapsed days, Fri excluded!)
        let week = compute_period_summary(PeriodScope::Week, wed, thu, &days, &engine);
        assert_eq!(week.scope, PeriodScope::Week);
        assert_eq!(week.start_date, "2026-11-16");
        assert_eq!(week.end_date, "2026-11-19");
        assert_eq!(week.days_count, 4);
        assert_eq!(week.active_days, 3);
        assert_eq!(week.daily_bars.len(), 7);
        assert_eq!(week.daily_bars[0].label, "周一");
        assert!(week.daily_bars[2].is_today); // Wed = anchor
        assert_eq!(week.daily_bars[4].active_secs, 0); // Fri excluded by cap_today!
        assert_eq!(week.active_secs, (55 + 85 + 40) * 60);
        assert_eq!(week.deep_focus_secs, (50 + 75 + 40) * 60);
        assert_eq!(week.longest_deep_date.as_deref(), Some("2026-11-18"));
        assert_eq!(week.longest_deep_block.as_ref().unwrap().focus_secs, 75 * 60);
        assert_eq!(week.projects.len(), 1);
        assert_eq!(week.projects[0].name, "time-trace");
        assert_eq!(week.projects[0].total_secs, (50 + 75 + 40) * 60);
        assert_eq!(week.apps.len(), 2);
        assert_eq!(week.apps[0].app_exe, "Code.exe");
        assert_eq!(week.apps[1].app_exe, "WeChat.exe");

        // Month summary: Nov 2026 has 30 daily_bars, capped at Thu 11-19 (19 elapsed days)
        let month = compute_period_summary(PeriodScope::Month, wed, thu, &days, &engine);
        assert_eq!(month.scope, PeriodScope::Month);
        assert_eq!(month.start_date, "2026-11-01");
        assert_eq!(month.end_date, "2026-11-19");
        assert_eq!(month.days_count, 19);
        assert_eq!(month.daily_bars.len(), 30);
        assert_eq!(month.daily_bars[0].label, "1");
        assert_eq!(month.daily_bars[29].label, "30");
        assert_eq!(month.active_secs, week.active_secs);
    }

    #[test]
    fn live_metrics_tracker_matches_analyze_day_across_complex_sessions() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let d0 = local_day_start_unix(date);
        let cfg = CollectorConfig::default();

        // Include custom Deep and custom Distraction categories + ignored app
        let mut rcfg = crate::rules::default_rules_config();
        let deep_cat = crate::rules::create_custom_category(
            &mut rcfg,
            "系统架构",
            "teal",
            FocusRole::Deep,
        );
        let dist_cat = crate::rules::create_custom_category(
            &mut rcfg,
            "摸鱼资讯",
            "rose",
            FocusRole::Distraction,
        );
        rcfg.rules.push(crate::model::MatchRule {
            id: "usr-arch".into(),
            priority: 300,
            enabled: true,
            builtin: false,
            match_app: vec!["figma.exe".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            assign_category: Category::DesignWriting,
            category_id: Some(deep_cat.id.clone()),
            assign_project: Some("daydial-rs".into()),
            mark_distraction: None,
        });
        rcfg.rules.push(crate::model::MatchRule {
            id: "usr-news".into(),
            priority: 300,
            enabled: true,
            builtin: false,
            match_app: vec![],
            match_domain: vec!["news.ycombinator.com".into()],
            match_title_contains: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            assign_category: Category::ResearchWeb,
            category_id: Some(dist_cat.id.clone()),
            assign_project: None,
            mark_distraction: None,
        });
        let engine = RuleEngine::from_config(rcfg.clone());

        let timeline = vec![
            // Deep focus block 1 with intra-project hop, companion AI hop, 60s neutral grace, custom deep
            mk_seg(d0, 540, 560, "Code.exe", "VS Code", Some("daydial-rs"), None, SegmentState::Active),
            mk_seg(d0, 560, 565, "WindowsTerminal.exe", "Terminal", Some("daydial-rs"), None, SegmentState::Active),
            mk_seg(d0, 565, 566, "WeChat.exe", "微信", None, None, SegmentState::Active), // 60s brief non-focus
            mk_seg(d0, 566, 575, "figma.exe", "Figma", Some("daydial-rs"), None, SegmentState::Active),
            mk_seg(d0, 575, 578, "gemini.exe", "Gemini", None, None, SegmentState::Active),
            mk_seg(d0, 578, 595, "Code.exe", "VS Code", Some("daydial-rs"), None, SegmentState::Active),
            // Ignored self-app in the middle
            mk_seg(d0, 595, 597, "daydial.exe", "DayDial", None, None, SegmentState::Active),
            // Custom distraction interruption
            mk_seg(d0, 597, 605, "msedge.exe", "Edge", None, Some("news.ycombinator.com"), SegmentState::Active),
            // Away gap
            mk_seg(d0, 605, 620, "__system__", "锁屏", None, None, SegmentState::Locked),
            // Second deep block + overlapping segment
            mk_seg(d0, 620, 660, "Code.exe", "VS Code", Some("alpha"), None, SegmentState::Active),
            mk_seg(d0, 655, 675, "Code.exe", "VS Code", Some("alpha"), None, SegmentState::Active),
            // Passive media
            mk_seg(d0, 675, 695, "wemeetapp.exe", "腾讯会议", None, None, SegmentState::PassiveMedia),
        ];

        let assert_matches = |label: &str, tracker: &mut LiveMetricsTracker, committed: &[ActivitySegment], cur: Option<&ActivitySegment>, eng: &RuleEngine| {
            let mut full = committed.to_vec();
            if let Some(c) = cur {
                if c.duration_secs() > 0 {
                    full.push(c.clone());
                }
            }
            let expected = analyze_day(date, &full, eng, &cfg);
            let cur_cls = cur.map(|c| eng.classify_meta(c));
            let got = tracker.evaluate(cur, cur_cls.as_ref(), eng, &cfg);
            assert_eq!(got.active_secs, expected.active_secs, "{label}: active_secs");
            assert_eq!(got.deep_focus_secs, expected.deep_focus_secs, "{label}: deep_focus_secs");
            assert_eq!(
                got.longest_deep_secs,
                expected.longest_deep.as_ref().map_or(0, |b| b.focus_secs),
                "{label}: longest_deep_secs"
            );
            assert_eq!(got.context_switches, expected.context_switches, "{label}: context_switches");
            assert_eq!(got.focus_score, expected.focus_score, "{label}: focus_score");
        };

        // 1. Step-by-step incremental push + live active tail evaluation
        let mut tracker = LiveMetricsTracker::new();
        let mut committed = Vec::new();
        for (idx, seg) in timeline.iter().enumerate() {
            // Simulate partial active segment at midpoint before commit
            let mut partial = seg.clone();
            partial.e = (seg.s + seg.e) / 2;
            assert_matches(&format!("step-{idx}-partial"), &mut tracker, &committed, Some(&partial), &engine);

            // Commit full segment
            let ok = tracker.push_committed(seg, &engine);
            committed.push(seg.clone());
            if !ok {
                tracker.rebuild(&committed, &engine);
            }
            assert_matches(&format!("step-{idx}-committed"), &mut tracker, &committed, None, &engine);
        }

        // 2. Out-of-order segment triggers fallback cleanly and matches analyze_day
        let ooo = mk_seg(d0, 550, 555, "notepad.exe", "Notepad", None, None, SegmentState::Active);
        assert_matches("ooo-active", &mut tracker, &committed, Some(&ooo), &engine);
        assert!(!tracker.push_committed(&ooo, &engine));
        committed.push(ooo);
        tracker.rebuild(&committed, &engine);
        assert_matches("ooo-rebuilt", &mut tracker, &committed, None, &engine);

        // 3. Rule reload rebuild equivalence
        let mut rcfg2 = rcfg;
        crate::rules::add_ignored_app(&mut rcfg2, "figma.exe");
        let engine2 = RuleEngine::from_config(rcfg2);
        tracker.rebuild(&committed, &engine2);
        assert_matches("post-rule-reload", &mut tracker, &committed, None, &engine2);

        // 4. Full demo day dataset equivalence
        let demo_segs = crate::demo::build_demo_today_segments(date);
        let demo_engine = RuleEngine::from_config(crate::demo::build_demo_rules_config());
        let one_shot = compute_live_day_metrics(&demo_segs, None, &demo_engine, &cfg);
        let demo_expected = analyze_day(date, &demo_segs, &demo_engine, &cfg);
        assert_eq!(one_shot.active_secs, demo_expected.active_secs);
        assert_eq!(one_shot.deep_focus_secs, demo_expected.deep_focus_secs);
        assert_eq!(
            one_shot.longest_deep_secs,
            demo_expected.longest_deep.as_ref().map_or(0, |b| b.focus_secs)
        );
        assert_eq!(one_shot.context_switches, demo_expected.context_switches);
        assert_eq!(one_shot.focus_score, demo_expected.focus_score);
    }

    #[test]
    fn compute_range_summary_aggregates_arbitrary_cross_month_span() {
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();
        let d1 = NaiveDate::from_ymd_opt(2026, 11, 29).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let d3 = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();

        let mut days = BTreeMap::new();
        for (idx, d) in [(1, d1), (2, d2), (3, d3)] {
            let s0 = local_day_start_unix(d);
            let segs = vec![mk_seg(
                s0,
                600,
                600 + 30 * idx,
                "Code.exe",
                "VS Code",
                Some("daydial"),
                None,
                SegmentState::Active,
            )];
            days.insert(d, analyze_day(d, &segs, &engine, &cfg));
        }

        let range = compute_range_summary(d1, d3, &days, &engine);
        assert_eq!(range.scope, PeriodScope::Custom);
        assert_eq!(range.start_date, "2026-11-29");
        assert_eq!(range.end_date, "2026-12-02");
        assert_eq!(range.days_count, 4);
        assert_eq!(range.active_days, 3);
        assert_eq!(range.daily_bars.len(), 4);
        assert_eq!(range.daily_bars[0].label, "11/29");
        assert_eq!(range.daily_bars[3].label, "12/02");
        assert_eq!(range.active_secs, (30 + 60 + 90) * 60);
        assert_eq!(range.projects.len(), 1);
        assert_eq!(range.projects[0].name, "daydial");
    }
}
