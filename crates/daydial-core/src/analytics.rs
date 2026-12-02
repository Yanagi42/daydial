//! Deep-focus block detection (>=25m, <=90s grace), fragmentation & context-switch
//! diagnostics (with intra-project tool-hop exemption), transparent Focus Quality Index
//! (0..=100), cross-app Project & App breakdowns, and 20-week Rhythm / Chronotype engine.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate};

use crate::merger::local_day_start_unix;
use crate::model::{
    ActivitySegment, AppBreakdown, Category, ChronotypeHour, ClassifiedSegment, CollectorConfig,
    DailyCache, DailyCacheEntry, DaySummary, DeepFocusBlock, FocusCardData, FocusRole, HeatmapDay,
    LanguageMode, PeriodBar, PeriodScope, PeriodSummary, ProjectBreakdown, ReportScope,
    RhythmSummary, RulesConfig, SegmentState, SwitchTick, TimelineBlock, WeeklyTrendPoint,
};
use crate::privacy::Redactor;
use crate::rules::{default_categories, RuleEngine};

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

#[derive(Debug, Clone)]
struct NormalizedSeg {
    cls: ClassifiedSegment,
    start_ts: i64,
    end_ts: i64,
    start_sod: u32,
    end_sod: u32,
    dur: u32,
}

impl NormalizedSeg {
    /// True if this segment's resolved `CategoryDef.focus_role` is `FocusRole::Deep`
    /// and it is actively tracked (eligible to anchor and earn Deep Focus blocks).
    fn is_active_focus(&self) -> bool {
        self.cls.segment.state == SegmentState::Active && self.cls.focus_role == FocusRole::Deep
    }

    /// True if this segment is a non-distraction companion tool or intra-project hop
    /// (e.g. `docs.rs`, Terminal, `gemini.exe`/`claude.ai`) during an active Deep Focus
    /// session (`in_deep_context == true`) that keeps flow alive without shattering deep blocks.
    fn is_deep_companion_hop(&self, in_deep_context: bool, anchor_project: Option<&str>) -> bool {
        if !in_deep_context
            || self.cls.segment.state != SegmentState::Active
            || self.cls.is_distraction
        {
            return false;
        }
        if self.cls.focus_role == FocusRole::Deep {
            return true;
        }
        if self.cls.focus_role != FocusRole::Neutral {
            return false;
        }
        if let (Some(anchor), Some(proj)) = (anchor_project, self.cls.project.as_deref()) {
            if anchor.eq_ignore_ascii_case(proj) {
                return true;
            }
            return false; // Distinct conflicting project is not a companion hop
        }
        let no_conflicting_project = self.cls.project.is_none() || anchor_project.is_none();
        no_conflicting_project && is_companion_dev_tool(&self.cls.segment)
    }

    fn effective_category_id(&self) -> &str {
        self.cls
            .category_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.cls.category.builtin_id())
    }

    fn is_counted_active(&self) -> bool {
        self.cls.segment.state.is_counted_active()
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
        date: date.format("%Y-%m-%d").to_string(),
        ..DaySummary::default()
    };
    if segments.is_empty() {
        return summary;
    }

    let day_start_ts = local_day_start_unix(date);
    let day_end_ts = day_start_ts + 86_400;

    // 1. Filter ignored apps, sort chronologically, clamp overlaps, and classify.
    let mut raw_sorted: Vec<&ActivitySegment> = segments
        .iter()
        .filter(|s| s.e > s.s && (s.state.is_away() || !rules.is_ignored_app(&s.app)))
        .collect();
    raw_sorted.sort_by_key(|s| (s.s, s.e));

    let mut norm: Vec<NormalizedSeg> = Vec::with_capacity(raw_sorted.len());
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
        let mut cls = rules.classify(raw);
        cls.segment.s = s;
        cls.segment.e = e;

        norm.push(NormalizedSeg {
            cls,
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
    for item in &norm {
        if item.cls.segment.state.is_away() {
            summary.away_secs = summary.away_secs.saturating_add(item.dur);
            continue;
        }
        summary.active_secs = summary.active_secs.saturating_add(item.dur);
        *summary.category_secs.entry(item.cls.category).or_insert(0) += item.dur;
        *summary
            .category_id_secs
            .entry(item.effective_category_id().to_string())
            .or_insert(0) += item.dur;

        if item.is_active_focus() {
            summary.focus_work_secs = summary.focus_work_secs.saturating_add(item.dur);
        }
        match item.cls.segment.state {
            SegmentState::PassiveMedia => {
                summary.passive_media_secs = summary.passive_media_secs.saturating_add(item.dur);
            }
            SegmentState::Meeting => {
                summary.meeting_secs = summary.meeting_secs.saturating_add(item.dur);
            }
            _ => {}
        }
        if item.cls.is_distraction {
            summary.distraction_secs = summary.distraction_secs.saturating_add(item.dur);
        }
        distribute_hourly(&mut summary.hourly_active_secs, item.start_sod, item.end_sod);
    }

    // 3. Context switches, intra-project & AI companion exemption, switch seismograph, & avg focus span
    //    (with 90s non-distraction grace tolerance aligned with Deep Focus block detection).
    let mut project_switches: HashMap<String, u32> = HashMap::new();
    let mut app_switches: HashMap<String, u32> = HashMap::new();
    let mut focus_runs: Vec<u32> = Vec::new();
    let mut current_focus_run_secs: u32 = 0;
    let mut pending_neutral_grace_secs: u32 = 0;
    let mut prev_active: Option<&NormalizedSeg> = None;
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
                    focus_runs.push(current_focus_run_secs);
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
                    focus_runs.push(current_focus_run_secs);
                    current_focus_run_secs = 0;
                }
                pending_neutral_grace_secs = 0;
                if item.is_active_focus() {
                    current_focus_run_secs = item.dur;
                    in_deep_context = true;
                    active_anchor_project = item.cls.project.as_deref();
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
                        let is_distraction_tick = is_interruption || item.cls.is_distraction;
                        summary.switch_ticks.push(SwitchTick {
                            sod: item.start_sod,
                            is_distraction: is_distraction_tick,
                        });
                        let hour_idx = (item.start_sod / 3600).min(23) as usize;
                        summary.hourly_switches[hour_idx] =
                            summary.hourly_switches[hour_idx].saturating_add(1);

                        if let Some(p) = item.cls.project.as_deref() {
                            *project_switches.entry(p.to_string()).or_insert(0) += 1;
                        } else if let Some(p) = prev.cls.project.as_deref() {
                            if is_interruption {
                                *project_switches.entry(p.to_string()).or_insert(0) += 1;
                            }
                        }
                        let app_key = app_group_key(&item.cls);
                        *app_switches.entry(app_key).or_insert(0) += 1;

                        // Evaluate focus run continuity with 90s non-distraction grace
                        if item.is_active_focus() {
                            let same_or_unanchored_project = match (
                                active_anchor_project,
                                item.cls.project.as_deref(),
                            ) {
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
                                    focus_runs.push(current_focus_run_secs);
                                }
                                current_focus_run_secs = item.dur;
                                pending_neutral_grace_secs = 0;
                                in_deep_context = true;
                                active_anchor_project = item.cls.project.as_deref();
                            }
                        } else if !item.cls.is_distraction
                            && current_focus_run_secs > 0
                            && pending_neutral_grace_secs.saturating_add(item.dur) <= grace_limit
                        {
                            // Brief non-distraction neutral check inside 90s grace window
                            pending_neutral_grace_secs =
                                pending_neutral_grace_secs.saturating_add(item.dur);
                        } else {
                            if current_focus_run_secs > 0 {
                                focus_runs.push(current_focus_run_secs);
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
            active_anchor_project = item.cls.project.as_deref();
        }

        if item.cls.project.is_some() && item.is_active_focus() {
            active_anchor_project = item.cls.project.as_deref();
        }
        prev_active = Some(item);
    }
    if current_focus_run_secs > 0 {
        focus_runs.push(current_focus_run_secs);
    }

    if !focus_runs.is_empty() {
        let total: u64 = focus_runs.iter().map(|&v| v as u64).sum();
        summary.avg_focus_span_secs = (total / focus_runs.len() as u64) as u32;
    }

    // 4. Deep Focus Block detection (>= deep_focus_min_secs, <= deep_focus_grace_secs interruption, >= 85% density).
    let deep_blocks = detect_deep_focus_blocks(&norm, cfg);
    for block in &deep_blocks {
        summary.deep_focus_secs = summary.deep_focus_secs.saturating_add(block.focus_secs);
    }
    // Attribute exact hourly deep-focus seconds from active non-distraction segments inside qualified deep blocks.
    for item in &norm {
        if item.cls.segment.state == SegmentState::Active
            && !item.cls.is_distraction
            && overlaps_any_deep_block(item.start_ts, item.end_ts, &deep_blocks)
        {
            distribute_hourly(&mut summary.hourly_deep_secs, item.start_sod, item.end_sod);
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
    summary.timeline = build_timeline_blocks(
        &norm,
        &summary.deep_blocks,
        &summary.switch_ticks,
        cfg.merge_gap_secs,
    );

    // 7. Cross-app Project Breakdown.
    summary.projects = build_project_breakdowns(
        &norm,
        &summary.deep_blocks,
        &project_switches,
        summary.active_secs,
        rules,
    );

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

fn evaluate_transition(
    prev: &NormalizedSeg,
    curr: &NormalizedSeg,
    in_deep_context: bool,
    anchor_project: Option<&str>,
) -> TransitionKind {
    // Exact same app + project + category_id + state -> same continuous context
    if prev.cls.segment.app.eq_ignore_ascii_case(&curr.cls.segment.app)
        && prev.cls.project == curr.cls.project
        && prev.cls.category == curr.cls.category
        && prev.cls.category_id == curr.cls.category_id
        && prev.cls.segment.state == curr.cls.segment.state
    {
        return TransitionKind::SameContext;
    }

    let prev_focus =
        prev.is_active_focus() || prev.is_deep_companion_hop(in_deep_context, anchor_project);
    let curr_focus =
        curr.is_active_focus() || curr.is_deep_companion_hop(in_deep_context, anchor_project);

    // Intra-Project & AI Companion Tool-Hop Exemption:
    // Both are deep/companion work with no conflicting project -> tool hop, NOT fragmentation!
    if prev_focus && curr_focus && !prev.cls.is_distraction && !curr.cls.is_distraction {
        if let (Some(p1), Some(p2)) = (prev.cls.project.as_deref(), curr.cls.project.as_deref()) {
            if p1.eq_ignore_ascii_case(p2) {
                return TransitionKind::IntraProjectHop;
            }
        }
        // Hopping during active deep context to a companion terminal/docs/AI assistant tool
        let no_conflict_to_curr = match (anchor_project, curr.cls.project.as_deref()) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => true,
        };
        if in_deep_context && no_conflict_to_curr && is_companion_dev_tool(&curr.cls.segment) {
            return TransitionKind::IntraProjectHop;
        }
        // Returning from a companion dev/AI tool right back into active deep work (same or unanchored project)
        let no_conflict_return = match (anchor_project, curr.cls.project.as_deref()) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => true,
        };
        if in_deep_context
            && no_conflict_return
            && is_companion_dev_tool(&prev.cls.segment)
            && curr.is_active_focus()
        {
            return TransitionKind::IntraProjectHop;
        }
    }

    let is_interruption = prev_focus && curr.cls.is_distraction;
    TransitionKind::ContextSwitch { is_interruption }
}

fn is_companion_dev_tool(seg: &ActivitySegment) -> bool {
    let app_lower = seg.app.to_ascii_lowercase();
    if COMPANION_TOOL_EXES.iter().any(|&e| e == app_lower) {
        return true;
    }
    let name_lower = seg.name.trim().to_ascii_lowercase();
    if matches!(name_lower.as_str(), "gemini" | "claude" | "chatgpt") {
        return true;
    }
    if let Some(dom) = effective_browser_domain(seg) {
        let dl = dom.trim().to_ascii_lowercase();
        let dl = dl.strip_prefix("www.").unwrap_or(&dl);
        if COMPANION_DOC_DOMAINS
            .iter()
            .any(|&d| dl == d || dl.ends_with(&format!(".{d}")))
        {
            return true;
        }
    }
    false
}

fn detect_deep_focus_blocks(norm: &[NormalizedSeg], cfg: &CollectorConfig) -> Vec<DeepFocusBlock> {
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
        let mut anchor_project: Option<&str> = norm[i].cls.project.as_deref();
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
                if norm[k].cls.segment.state.is_away() {
                    away_or_gap_dur += norm[k].dur as i64;
                } else {
                    non_focus_dur += norm[k].dur as i64;
                }
                k += 1;
            }

            if bridged_ok {
                last_focus_idx = k;
                if norm[k].is_active_focus() && norm[k].cls.project.is_some() {
                    anchor_project = norm[k].cls.project.as_deref();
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
        let mut cat_secs: HashMap<Category, u32> = HashMap::new();
        let mut running_anchor: Option<&str> = slice[0].cls.project.as_deref();

        for seg in slice {
            if seg.is_active_focus() || seg.is_deep_companion_hop(true, running_anchor) {
                focus_secs = focus_secs.saturating_add(seg.dur);
                if seg.is_active_focus() && seg.cls.project.is_some() {
                    running_anchor = seg.cls.project.as_deref();
                }
                if let Some(p) = seg.cls.project.as_deref() {
                    *proj_secs.entry(p).or_insert(0) += seg.dur;
                }
                *cat_secs.entry(seg.cls.category).or_insert(0) += seg.dur;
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
            let primary_category = cat_secs
                .into_iter()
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

fn overlaps_any_deep_block(start_ts: i64, end_ts: i64, blocks: &[DeepFocusBlock]) -> bool {
    blocks
        .iter()
        .any(|b| start_ts < b.end_ts && end_ts > b.start_ts)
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
    norm: &[NormalizedSeg],
    deep_blocks: &[DeepFocusBlock],
    switch_ticks: &[SwitchTick],
    merge_gap_secs: u32,
) -> Vec<TimelineBlock> {
    let mut out: Vec<TimelineBlock> = Vec::new();
    let merge_gap = merge_gap_secs.max(3);

    for item in norm {
        // Keep away blocks only if >= 60s so tiny micro-gaps don't clutter timeline.
        if item.cls.segment.state.is_away() && item.dur < 60 {
            continue;
        }
        let is_deep = item.cls.segment.state == SegmentState::Active
            && !item.cls.is_distraction
            && overlaps_any_deep_block(item.start_ts, item.end_ts, deep_blocks);
        let display_app = friendly_app_with_site(&item.cls.segment);

        let can_merge = out.last().is_some_and(|last| {
            let gap = item.start_sod.saturating_sub(last.end_sod);
            gap <= merge_gap
                && last.category == item.cls.category
                && last.category_id == item.cls.category_id
                && last.state == item.cls.segment.state
                && last.project == item.cls.project
                && last.app_exe.eq_ignore_ascii_case(&item.cls.segment.app)
                && last.is_deep_focus == is_deep
        });

        if can_merge {
            if let Some(last) = out.last_mut() {
                last.end_sod = last.end_sod.max(item.end_sod);
                last.duration_secs = last.end_sod.saturating_sub(last.start_sod);
                if last.title_sample.is_empty() && !item.cls.segment.title.is_empty() {
                    last.title_sample = item.cls.segment.title.clone();
                }
            }
        } else {
            out.push(TimelineBlock {
                start_sod: item.start_sod,
                end_sod: item.end_sod,
                duration_secs: item.dur,
                category: item.cls.category,
                category_id: item.cls.category_id.clone(),
                state: item.cls.segment.state,
                app_name: display_app,
                app_exe: item.cls.segment.app.clone(),
                project: item.cls.project.clone(),
                domain: item.cls.segment.dom.clone(),
                title_sample: item.cls.segment.title.clone(),
                is_deep_focus: is_deep,
                is_distraction: item.cls.is_distraction,
                switches_inside: 0,
            });
        }
    }

    // Count switches falling inside each timeline block
    for block in &mut out {
        let count = switch_ticks
            .iter()
            .filter(|t| t.sod >= block.start_sod && t.sod <= block.end_sod)
            .count();
        block.switches_inside = count.min(u16::MAX as usize) as u16;
    }

    out
}

fn build_project_breakdowns(
    norm: &[NormalizedSeg],
    deep_blocks: &[DeepFocusBlock],
    project_switches: &HashMap<String, u32>,
    total_active_secs: u32,
    rules: &RuleEngine,
) -> Vec<ProjectBreakdown> {
    struct Acc {
        total_secs: u32,
        deep_secs: u32,
        cat_secs: HashMap<Category, u32>,
        cat_id_secs: HashMap<String, u32>,
        source_secs: HashMap<String, u32>,
    }

    let mut map: HashMap<String, Acc> = HashMap::new();

    for item in norm {
        if !item.is_counted_active() {
            continue;
        }
        let Some(proj) = item.cls.project.as_deref() else {
            continue;
        };
        let acc = map.entry(proj.to_string()).or_insert_with(|| Acc {
            total_secs: 0,
            deep_secs: 0,
            cat_secs: HashMap::new(),
            cat_id_secs: HashMap::new(),
            source_secs: HashMap::new(),
        });
        acc.total_secs = acc.total_secs.saturating_add(item.dur);
        if item.cls.segment.state == SegmentState::Active
            && !item.cls.is_distraction
            && overlaps_any_deep_block(item.start_ts, item.end_ts, deep_blocks)
        {
            acc.deep_secs = acc.deep_secs.saturating_add(item.dur);
        }
        *acc.cat_secs.entry(item.cls.category).or_insert(0) += item.dur;
        *acc.cat_id_secs
            .entry(item.effective_category_id().to_string())
            .or_insert(0) += item.dur;
        let src = friendly_source_label(&item.cls.segment);
        *acc.source_secs.entry(src).or_insert(0) += item.dur;
    }

    let denom = total_active_secs.max(1) as u64;
    let mut rows: Vec<ProjectBreakdown> = map
        .into_iter()
        .map(|(name, acc)| {
            let category = acc
                .cat_secs
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
                .map(|(c, _)| c)
                .or_else(|| {
                    rules
                        .project_meta(&name)
                        .map(|m| m.category)
                        .filter(|&c| c != Category::Uncategorized)
                })
                .unwrap_or(Category::Engineering);
            let category_id = acc
                .cat_id_secs
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(id, _)| id)
                .or_else(|| rules.project_meta(&name).and_then(|m| m.category_id.clone()))
                .or_else(|| Some(category.builtin_id().to_string()));
            let mut sources: Vec<(String, u32)> = acc.source_secs.into_iter().collect();
            sources.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let sources: Vec<String> = sources.into_iter().take(4).map(|(s, _)| s).collect();
            let share_pct = ((acc.total_secs as u64 * 100 + denom / 2) / denom).min(100) as u8;

            ProjectBreakdown {
                sensitive: rules.is_project_sensitive(&name),
                switches: *project_switches.get(&name).unwrap_or(&0),
                name,
                category,
                category_id,
                total_secs: acc.total_secs,
                deep_secs: acc.deep_secs,
                share_pct,
                sources,
            }
        })
        .collect();

    rows.sort_by(|a, b| b.total_secs.cmp(&a.total_secs).then_with(|| a.name.cmp(&b.name)));
    rows
}

fn build_app_breakdowns(
    norm: &[NormalizedSeg],
    app_switches: &HashMap<String, u32>,
) -> Vec<AppBreakdown> {
    struct Acc {
        app_exe: String,
        display_name: String,
        domain: Option<String>,
        total_secs: u32,
        run_count: u32,
        cat_secs: HashMap<Category, u32>,
        cat_id_secs: HashMap<String, u32>,
        distraction_secs: u32,
        passive_secs: u32,
        best_hint_secs: u32,
        best_hint: String,
        proj_secs: HashMap<String, u32>,
    }

    let mut map: HashMap<String, Acc> = HashMap::new();
    let mut prev_key: Option<String> = None;

    for item in norm {
        if !item.is_counted_active() {
            prev_key = None;
            continue;
        }
        let key = app_group_key(&item.cls);
        let display = friendly_app_with_site(&item.cls.segment);
        let eff_dom = if is_browser_exe(&item.cls.segment.app.to_ascii_lowercase()) {
            effective_browser_domain(&item.cls.segment).map(crate::rules::normalize_domain)
        } else {
            None
        };
        let is_new_run = prev_key.as_deref() != Some(key.as_str());

        let acc = map.entry(key.clone()).or_insert_with(|| Acc {
            app_exe: item.cls.segment.app.clone(),
            display_name: display,
            domain: eff_dom.clone(),
            total_secs: 0,
            run_count: 0,
            cat_secs: HashMap::new(),
            cat_id_secs: HashMap::new(),
            distraction_secs: 0,
            passive_secs: 0,
            best_hint_secs: 0,
            best_hint: String::new(),
            proj_secs: HashMap::new(),
        });

        if acc.domain.is_none() && eff_dom.is_some() {
            acc.domain = eff_dom;
        }
        acc.total_secs = acc.total_secs.saturating_add(item.dur);
        if is_new_run {
            acc.run_count = acc.run_count.saturating_add(1);
        }
        *acc.cat_secs.entry(item.cls.category).or_insert(0) += item.dur;
        *acc.cat_id_secs
            .entry(item.effective_category_id().to_string())
            .or_insert(0) += item.dur;
        if item.cls.is_distraction {
            acc.distraction_secs = acc.distraction_secs.saturating_add(item.dur);
        }
        if item.cls.segment.state.is_passive_or_meeting() {
            acc.passive_secs = acc.passive_secs.saturating_add(item.dur);
        }
        if !item.cls.segment.title.is_empty() && item.dur >= acc.best_hint_secs {
            acc.best_hint_secs = item.dur;
            acc.best_hint = extract_concise_hint(&item.cls.segment);
        }
        if let Some(p) = item.cls.project.as_deref() {
            *acc.proj_secs.entry(p.to_string()).or_insert(0) += item.dur;
        }

        prev_key = Some(key);
    }

    let mut rows: Vec<AppBreakdown> = map
        .into_iter()
        .map(|(key, acc)| {
            let category = acc
                .cat_secs
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
                .map(|(c, _)| c)
                .unwrap_or(Category::Uncategorized);
            let category_id = acc
                .cat_id_secs
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(id, _)| id)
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
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(p, _)| p);

            AppBreakdown {
                app_exe: acc.app_exe,
                display_name: acc.display_name,
                domain: acc.domain,
                category,
                category_id,
                total_secs: acc.total_secs,
                avg_span_secs,
                switches,
                is_distraction: acc.distraction_secs * 2 >= acc.total_secs.max(1),
                is_passive_media: acc.passive_secs * 2 >= acc.total_secs.max(1),
                top_hint: acc.best_hint,
                project,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        b.total_secs
            .cmp(&a.total_secs)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    rows
}

pub(crate) fn effective_browser_domain(seg: &ActivitySegment) -> Option<&str> {
    seg.dom
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .or_else(|| crate::rules::infer_domain_from_title(&seg.title))
}

fn app_group_key(cls: &ClassifiedSegment) -> String {
    let exe = cls.segment.app.to_ascii_lowercase();
    if is_browser_exe(&exe) {
        if let Some(dom) = effective_browser_domain(&cls.segment) {
            let site = friendly_site_name(dom);
            return format!("{exe}::{}", site.to_ascii_lowercase());
        }
    }
    exe
}

fn is_browser_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "msedge.exe"
            | "chrome.exe"
            | "firefox.exe"
            | "brave.exe"
            | "arc.exe"
            | "vivaldi.exe"
            | "opera.exe"
            | "zen.exe"
    )
}

fn friendly_site_name(dom: &str) -> String {
    let d = dom.trim().to_ascii_lowercase();
    let d = d.strip_prefix("www.").unwrap_or(&d);
    match d {
        "github.com" => "GitHub".into(),
        "gitlab.com" => "GitLab".into(),
        "docs.rs" => "Docs.rs".into(),
        "learn.microsoft.com" => "Microsoft Learn".into(),
        "developer.mozilla.org" => "MDN".into(),
        "stackoverflow.com" => "Stack Overflow".into(),
        "bilibili.com" => "Bilibili".into(),
        "youtube.com" | "youtu.be" => "YouTube".into(),
        "zhihu.com" => "知乎".into(),
        "chatgpt.com" | "chat.openai.com" => "ChatGPT".into(),
        "claude.ai" => "Claude".into(),
        "gemini.google.com" => "Gemini".into(),
        "figma.com" => "Figma".into(),
        "notion.so" => "Notion".into(),
        "linear.app" => "Linear".into(),
        "linux.do" => "LINUX DO".into(),
        other => other.to_string(),
    }
}

pub(crate) fn friendly_app_with_site(seg: &ActivitySegment) -> String {
    let exe_lower = seg.app.to_ascii_lowercase();
    let base = if exe_lower == "daydial.exe" {
        "DayDial"
    } else if exe_lower == "trace.exe" {
        "Trace"
    } else if seg.name.trim().is_empty() {
        seg.app.as_str()
    } else {
        seg.name.as_str()
    };
    if is_browser_exe(&exe_lower) {
        if let Some(dom) = effective_browser_domain(seg) {
            return format!("{base} · {}", friendly_site_name(dom));
        }
    }
    base.to_string()
}

fn friendly_source_label(seg: &ActivitySegment) -> String {
    let exe = seg.app.to_ascii_lowercase();
    if exe == "daydial.exe" {
        return "DayDial".into();
    }
    if exe == "trace.exe" {
        return "Trace".into();
    }
    if matches!(
        exe.as_str(),
        "windowsterminal.exe" | "pwsh.exe" | "powershell.exe" | "cmd.exe" | "alacritty.exe" | "wezterm-gui.exe"
    ) {
        return "终端".into();
    }
    if is_browser_exe(&exe) {
        if let Some(dom) = effective_browser_domain(seg) {
            return friendly_site_name(dom);
        }
    }
    if seg.name.trim().is_empty() {
        seg.app.clone()
    } else {
        seg.name.clone()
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

/// Convert a computed `DaySummary` into a compact `DailyCacheEntry` for `cache/daily_summaries.json`.
pub fn summarize_for_cache(day: &DaySummary, file_len: u64, mtime_secs: i64) -> DailyCacheEntry {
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
        ribbon.sort_by_key(|&(s, e, _)| std::cmp::Reverse(e.saturating_sub(s)));
        ribbon.truncate(24);
        ribbon.sort_by_key(|&(s, _, _)| s);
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
    let anchor_str = anchor.format("%Y-%m-%d").to_string();
    let today_cache = summarize_for_cache(today, 0, 0);

    let mut heatmap = Vec::with_capacity(WINDOW_DAYS as usize);
    let mut day_entries: Vec<(NaiveDate, DailyCacheEntry)> = Vec::with_capacity(WINDOW_DAYS as usize);

    let mut total_active_secs: u64 = 0;
    let mut total_deep_secs: u64 = 0;
    let mut active_day_count: u64 = 0;

    for offset in 0..WINDOW_DAYS {
        let d = start_date + Duration::days(offset);
        let ds = d.format("%Y-%m-%d").to_string();
        let entry = if ds == today.date {
            today_cache.clone()
        } else {
            cache.days.get(&ds).cloned().unwrap_or_default()
        };

        total_active_secs += entry.active_secs as u64;
        total_deep_secs += entry.deep_focus_secs as u64;
        if entry.active_secs > 0 {
            active_day_count += 1;
        }

        let cell = HeatmapDay {
            date: ds,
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
        };
        heatmap.push(cell);
        day_entries.push((d, entry));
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
        .filter(|(d, e)| *d >= recent_start && e.active_secs > 0)
        .map(|(_, e)| e)
        .collect();
    if chrono_samples.is_empty() {
        chrono_samples = day_entries
            .iter()
            .filter(|(_, e)| e.active_secs > 0)
            .map(|(_, e)| e)
            .collect();
    }

    let mut chronotype = [ChronotypeHour::default(); 24];
    for (h, slot) in chronotype.iter_mut().enumerate() {
        slot.hour = h as u8;
    }

    if !chrono_samples.is_empty() {
        let denom = chrono_samples.len() as u64;
        for h in 0..24usize {
            let sum_active: u64 = chrono_samples
                .iter()
                .map(|e| e.hourly_active_secs[h] as u64)
                .sum();
            let sum_deep: u64 = chrono_samples
                .iter()
                .map(|e| e.hourly_deep_secs[h] as u64)
                .sum();
            let avg_active_mins = ((sum_active / denom) / 60).min(60) as u16;
            let avg_deep_mins = ((sum_deep / denom) / 60).min(60) as u16;

            // Proportional switch density estimate per active hour
            let sum_sw_x10: u64 = chrono_samples
                .iter()
                .map(|e| {
                    if e.active_secs == 0 || e.hourly_active_secs[h] == 0 {
                        0
                    } else {
                        let share = e.hourly_active_secs[h] as f64 / e.active_secs as f64;
                        (e.context_switches as f64 * share * 10.0).round() as u64
                    }
                })
                .sum();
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
    let weekly_trends = build_weekly_trends(anchor, &day_entries);

    let avg_daily_active_secs = if active_day_count > 0 {
        (total_active_secs / active_day_count).min(u32::MAX as u64) as u32
    } else {
        0
    };

    RhythmSummary {
        anchor_date: anchor_str,
        start_date: start_date.format("%Y-%m-%d").to_string(),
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
    day_entries: &[(NaiveDate, DailyCacheEntry)],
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

        for (d, e) in day_entries {
            if *d >= mon && *d <= sun {
                active_secs = active_secs.saturating_add(e.active_secs);
                deep_secs = deep_secs.saturating_add(e.deep_focus_secs);
                distraction_secs = distraction_secs.saturating_add(e.distraction_secs);
                if e.active_secs >= 300 {
                    score_sum += e.focus_score as u32;
                    score_days += 1;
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
        PeriodScope::Day => (anchor, anchor),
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
    const WEEKDAY_ZH: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

    let (cal_start, cal_end) = period_calendar_frame(scope, anchor);
    let (start_date, end_date) = period_date_range(scope, anchor, cap_today);
    let days_count = (end_date - start_date).num_days().max(0) as u32 + 1;

    let mut active_days: u32 = 0;
    let mut active_secs: u32 = 0;
    let mut deep_focus_secs: u32 = 0;
    let mut away_secs: u32 = 0;
    let mut context_switches: u32 = 0;
    let mut focus_interruptions: u32 = 0;
    let mut longest_deep_block: Option<DeepFocusBlock> = None;
    let mut longest_deep_date: Option<String> = None;

    struct ProjAcc {
        name: String,
        total_secs: u32,
        deep_secs: u32,
        switches: u32,
        cat_secs: HashMap<(Category, Option<String>), u32>,
        sources: Vec<String>,
        sensitive: bool,
    }

    struct AppAcc {
        app_exe: String,
        display_name: String,
        domain: Option<String>,
        total_secs: u32,
        weighted_span_num: u64,
        switches: u32,
        distraction_secs: u32,
        passive_secs: u32,
        cat_secs: HashMap<(Category, Option<String>), u32>,
        best_hint_secs: u32,
        best_hint: String,
        best_proj_secs: u32,
        project: Option<String>,
    }

    let mut proj_map: HashMap<String, ProjAcc> = HashMap::new();
    let mut app_map: HashMap<String, AppAcc> = HashMap::new();
    let mut daily_bars = Vec::new();

    let mut cur = cal_start;
    while cur <= cal_end {
        let ds = cur.format("%Y-%m-%d").to_string();
        let label = match scope {
            PeriodScope::Week => WEEKDAY_ZH[cur.weekday().num_days_from_monday() as usize].into(),
            PeriodScope::Month => cur.day().to_string(),
            PeriodScope::Day => format!("{:02}/{:02}", cur.month(), cur.day()),
        };

        let mut bar_active = 0u32;
        let mut bar_deep = 0u32;
        let mut bar_dist = 0u32;

        if cur <= end_date {
            if let Some(day) = day_summaries.get(&cur) {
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

                if let Some(ref best) = day.longest_deep {
                    let take = longest_deep_block
                        .as_ref()
                        .is_none_or(|prev| best.focus_secs >= prev.focus_secs);
                    if take {
                        longest_deep_block = Some(best.clone());
                        longest_deep_date = Some(ds.clone());
                    }
                }

                for p in &day.projects {
                    let key = p.name.trim().to_lowercase();
                    if key.is_empty() {
                        continue;
                    }
                    let entry = proj_map.entry(key).or_insert_with(|| ProjAcc {
                        name: p.name.clone(),
                        total_secs: 0,
                        deep_secs: 0,
                        switches: 0,
                        cat_secs: HashMap::new(),
                        sources: Vec::new(),
                        sensitive: p.sensitive || rules.is_project_sensitive(&p.name),
                    });
                    entry.total_secs = entry.total_secs.saturating_add(p.total_secs);
                    entry.deep_secs = entry.deep_secs.saturating_add(p.deep_secs);
                    entry.switches = entry.switches.saturating_add(p.switches);
                    entry.sensitive |= p.sensitive;
                    *entry
                        .cat_secs
                        .entry((p.category, p.category_id.clone()))
                        .or_insert(0) += p.total_secs;
                    for src in &p.sources {
                        if !entry.sources.contains(src) && entry.sources.len() < 6 {
                            entry.sources.push(src.clone());
                        }
                    }
                }

                for a in &day.apps {
                    let dom_key = a
                        .domain
                        .as_deref()
                        .map(|d| d.trim().to_ascii_lowercase())
                        .filter(|d| !d.is_empty());
                    let key = match &dom_key {
                        Some(d) => format!("{}::{d}", a.app_exe.to_ascii_lowercase()),
                        None => a.app_exe.to_ascii_lowercase(),
                    };
                    let entry = app_map.entry(key).or_insert_with(|| AppAcc {
                        app_exe: a.app_exe.clone(),
                        display_name: a.display_name.clone(),
                        domain: a.domain.clone(),
                        total_secs: 0,
                        weighted_span_num: 0,
                        switches: 0,
                        distraction_secs: 0,
                        passive_secs: 0,
                        cat_secs: HashMap::new(),
                        best_hint_secs: 0,
                        best_hint: String::new(),
                        best_proj_secs: 0,
                        project: None,
                    });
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
                        .entry((a.category, a.category_id.clone()))
                        .or_insert(0) += a.total_secs;
                    if !a.top_hint.trim().is_empty() && a.total_secs >= entry.best_hint_secs {
                        entry.best_hint_secs = a.total_secs;
                        entry.best_hint = a.top_hint.clone();
                    }
                    if let Some(ref proj) = a.project {
                        if a.total_secs >= entry.best_proj_secs {
                            entry.best_proj_secs = a.total_secs;
                            entry.project = Some(proj.clone());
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
            let (category, category_id) = match rules.project_meta(&acc.name) {
                Some(meta) => {
                    let cid = meta
                        .category_id
                        .clone()
                        .unwrap_or_else(|| meta.category.builtin_id().to_string());
                    (meta.category, Some(cid))
                }
                None => match dominant {
                    Some((c, cid)) => (c, cid.or_else(|| Some(c.builtin_id().to_string()))),
                    None => (Category::Engineering, Some("engineering".into())),
                },
            };
            ProjectBreakdown {
                name: acc.name,
                category,
                category_id,
                total_secs: acc.total_secs,
                deep_secs: acc.deep_secs,
                share_pct: deep_ratio_pct(acc.total_secs, active_secs),
                switches: acc.switches,
                sources: acc.sources,
                sensitive: acc.sensitive,
            }
        })
        .collect();
    projects.sort_by(|a, b| {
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
                .map(|((c, cid), _)| (c, cid.or_else(|| Some(c.builtin_id().to_string()))))
                .unwrap_or((Category::Uncategorized, Some("uncategorized".into())));
            let avg_span_secs = if acc.total_secs > 0 {
                (acc.weighted_span_num / acc.total_secs as u64) as u32
            } else {
                0
            };
            AppBreakdown {
                app_exe: acc.app_exe,
                display_name: acc.display_name,
                domain: acc.domain,
                category,
                category_id,
                total_secs: acc.total_secs,
                avg_span_secs,
                switches: acc.switches,
                is_distraction: acc.distraction_secs * 2 >= acc.total_secs.max(1),
                is_passive_media: acc.passive_secs * 2 >= acc.total_secs.max(1),
                top_hint: acc.best_hint,
                project: acc.project,
            }
        })
        .collect();
    apps.sort_by(|a, b| {
        b.total_secs
            .cmp(&a.total_secs)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });

    PeriodSummary {
        scope,
        start_date: start_date.format("%Y-%m-%d").to_string(),
        end_date: end_date.format("%Y-%m-%d").to_string(),
        days_count,
        active_days,
        active_secs,
        deep_focus_secs,
        away_secs,
        context_switches,
        focus_interruptions,
        longest_deep_block,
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
    let default_colors: BTreeMap<String, String> = default_categories()
        .into_iter()
        .map(|c| (c.id, c.color_key))
        .collect();

    let raw_card = match scope {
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
            let recent: Vec<&HeatmapDay> = if rhythm.heatmap.len() >= 7 {
                rhythm.heatmap[rhythm.heatmap.len() - 7..].iter().collect()
            } else {
                rhythm.heatmap.iter().collect()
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

                let active_secs: u32 = recent.iter().map(|d| d.active_secs).fold(0, u32::saturating_add);
                let deep_focus_secs: u32 = recent.iter().map(|d| d.deep_focus_secs).fold(0, u32::saturating_add);
                let context_switches: u32 = recent.iter().map(|d| d.context_switches).fold(0, u32::saturating_add);
                let deep_pct = deep_ratio_pct(deep_focus_secs, active_secs);
                let scored: Vec<u32> = recent
                    .iter()
                    .filter(|d| d.active_secs >= 300)
                    .map(|d| d.focus_score as u32)
                    .collect();
                let focus_score = if scored.is_empty() {
                    day.focus_score
                } else {
                    (scored.iter().sum::<u32>() / scored.len() as u32).min(100) as u8
                };

                let best_block_day = recent.iter().max_by_key(|d| d.longest_deep_secs).copied();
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
                let mut proj_totals: BTreeMap<String, u32> = BTreeMap::new();
                for d in &recent {
                    for (name, secs) in &d.top_projects {
                        *proj_totals.entry(name.clone()).or_insert(0) += *secs;
                    }
                }
                let mut proj_vec: Vec<(String, u32)> = proj_totals.into_iter().collect();
                proj_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

                let denom = active_secs.max(1) as u64;
                let mut top_projects = Vec::new();
                let mut top_project_category_ids = Vec::new();
                for (name, secs) in proj_vec.into_iter().take(3) {
                    let matched_proj = day
                        .projects
                        .iter()
                        .find(|p| p.name.eq_ignore_ascii_case(&name));
                    let cat = matched_proj.map_or(Category::Engineering, |p| p.category);
                    let cat_id = matched_proj
                        .and_then(|p| p.category_id.clone())
                        .or_else(|| Some(cat.builtin_id().to_string()));
                    let pct = ((secs as u64 * 100 + denom / 2) / denom).min(100) as u8;
                    top_projects.push((name, cat, secs, pct));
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
        redactor.redact_focus_card(&raw_card)
    } else {
        raw_card
    }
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
}
