//! Deep-focus block detection (>=25m, <=90s grace), fragmentation & context-switch
//! diagnostics (with intra-project tool-hop exemption), transparent Focus Quality Index
//! (0..=100), cross-app Project & App breakdowns, and 20-week Rhythm / Chronotype engine.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate};

use crate::merger::local_day_start_unix;
use crate::model::{
    ActivitySegment, AppBreakdown, Category, ChronotypeHour, CollectorConfig, DailyCache,
    DailyCacheEntry, DailyPeriodCache, DayAnnotation, DaySummary, DeepFocusBlock, FocusCardData,
    FocusRole, HeatmapDay, LanguageMode, PeriodBar, PeriodScope, PeriodSummary, ProjectBreakdown,
    ReportScope, ReviewInsight, RhythmSummary, RulesConfig, SegmentState, SwitchTick,
    TimelineBlock, WeeklyTrendPoint,
};
use crate::privacy::Redactor;
use crate::report::{format_duration, format_duration_badge};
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

/// Terminal executables exempt as intra-project tool hops when actively classified as `Deep`.
const DEV_TERMINAL_EXES: [&str; 11] = [
    "windowsterminal.exe",
    "pwsh.exe",
    "powershell.exe",
    "cmd.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
    "warp.exe",
    "mintty.exe",
    "conhost.exe",
    "tabby.exe",
    "hyper.exe",
];

/// Code-forge / local dev hosts exempt as intra-project tool hops when classified as `Deep`.
const DEV_FORGE_DOMAINS: [&str; 4] = ["localhost", "127.0.0.1", "github.com", "gitlab.com"];

/// Standalone AI assistant desktop apps that qualify as neutral companion tools during active
/// Deep Focus sessions (never starting a Deep Focus block on their own).
const NEUTRAL_COMPANION_EXES: [&str; 3] = ["gemini.exe", "claude.exe", "chatgpt.exe"];

/// Reference documentation & AI assistant web domains that qualify as neutral companion tools
/// during active Deep Focus sessions (browser-only; never override user-downgraded code forges).
const NEUTRAL_COMPANION_DOMAINS: [&str; 13] = [
    "docs.rs",
    "doc.rust-lang.org",
    "learn.microsoft.com",
    "developer.mozilla.org",
    "stackoverflow.com",
    "cppreference.com",
    "crates.io",
    "chatgpt.com",
    "chat.openai.com",
    "claude.ai",
    "gemini.google.com",
    "perplexity.ai",
    "deepseek.com",
];

#[inline]
fn eq_opt_ci(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        (None, None) => true,
        _ => false,
    }
}

#[inline]
fn projects_conflict(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((a, b), (Some(x), Some(y)) if !x.eq_ignore_ascii_case(y))
}

#[inline]
fn domain_matches_list(dom: &str, list: &[&str]) -> bool {
    let mut d = dom.trim();
    if d.len() >= 4 && d.as_bytes()[..4].eq_ignore_ascii_case(b"www.") {
        d = &d[4..];
    }
    for &cand in list {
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
    false
}

/// True if `seg` is a neutral documentation or AI-assistant companion tool (browser-gated for
/// domain checks) allowed to sustain an already-active Deep Focus session.
#[inline]
pub fn is_neutral_companion_tool(seg: &ActivitySegment) -> bool {
    if seg.state.is_away() {
        return false;
    }
    if NEUTRAL_COMPANION_EXES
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
    if is_browser_exe_ci(&seg.app) {
        if let Some(dom) = effective_browser_domain(seg) {
            return domain_matches_list(dom, &NEUTRAL_COMPANION_DOMAINS);
        }
    }
    false
}

/// True if `seg` is an exempt dev/docs/AI companion tool for intra-project tool-hop detection
/// (includes terminals and browser code forges in addition to neutral docs/AI tools).
#[inline]
pub(crate) fn is_dev_tool_hop(seg: &ActivitySegment) -> bool {
    if seg.state.is_away() {
        return false;
    }
    if is_neutral_companion_tool(seg) {
        return true;
    }
    if DEV_TERMINAL_EXES
        .iter()
        .any(|&e| seg.app.eq_ignore_ascii_case(e))
    {
        return true;
    }
    if is_browser_exe_ci(&seg.app) {
        if let Some(dom) = effective_browser_domain(seg) {
            return domain_matches_list(dom, &DEV_FORGE_DOMAINS);
        }
    }
    false
}

/// Normalized browser site/domain string (browser-only) used by `SameContext` to distinguish
/// switching tabs between distinct websites inside the same browser process.
#[inline]
fn normalized_browser_domain(seg: &ActivitySegment) -> Option<&str> {
    if is_browser_exe_ci(&seg.app) {
        effective_browser_domain(seg)
    } else {
        None
    }
}

/// Zero-allocation read-only segment interface shared by `analyze_day` and `LiveMetricsTracker`
/// so offline and live focus/interruption analytics execute the exact same state machine.
trait AnalyticsSeg<'a>: Copy {
    fn start_ts(self) -> i64;
    fn end_ts(self) -> i64;
    fn dur(self) -> u32;
    fn state(self) -> SegmentState;
    fn category(self) -> Category;
    fn category_id(self) -> &'a str;
    fn focus_role(self) -> FocusRole;
    fn project(self) -> Option<&'a str>;
    fn app(self) -> &'a str;
    fn browser_domain(self) -> Option<&'a str>;
    fn is_distraction(self) -> bool;
    fn is_neutral_companion(self) -> bool;
    fn is_dev_tool_hop(self) -> bool;

    #[inline]
    fn is_active_focus(self) -> bool {
        self.state() == SegmentState::Active && self.focus_role() == FocusRole::Deep
    }

    #[inline]
    fn is_counted_active(self) -> bool {
        self.state().is_counted_active()
    }

    /// True if this segment sustains an already-active Deep Focus session without starting one
    /// on its own (same-project neutral work or browser-gated docs/AI assistant).
    #[inline]
    fn is_deep_companion_hop(self, in_deep_context: bool, anchor_project: Option<&str>) -> bool {
        if !in_deep_context || self.state() != SegmentState::Active || self.is_distraction() {
            return false;
        }
        if self.focus_role() == FocusRole::Deep {
            return true;
        }
        if self.focus_role() != FocusRole::Neutral {
            return false;
        }
        if let (Some(anchor), Some(proj)) = (anchor_project, self.project()) {
            return anchor.eq_ignore_ascii_case(proj);
        }
        !projects_conflict(anchor_project, self.project()) && self.is_neutral_companion()
    }
}

#[inline]
fn normalize_legacy_segment_state(
    raw_state: SegmentState,
    seg_cat: Option<Category>,
    classified_cat: Category,
    focus_role: FocusRole,
) -> SegmentState {
    if raw_state == SegmentState::PassiveMedia
        && classified_cat != Category::MediaMeeting
        && seg_cat != Some(Category::MediaMeeting)
        && focus_role == FocusRole::Deep
    {
        // Pre-v0.4 collector background-audio leak could stamp non-media coding/writing apps
        // (e.g. Windows Terminal / IDEs) as `passive_media`; heal them non-destructively at read time.
        SegmentState::Active
    } else {
        raw_state
    }
}

#[derive(Debug, Clone, Copy)]
struct NormalizedSeg<'a> {
    seg: &'a ActivitySegment,
    effective_state: SegmentState,
    category: Category,
    category_id: &'a str,
    focus_role: FocusRole,
    project: Option<&'a str>,
    browser_domain: Option<&'a str>,
    is_distraction: bool,
    is_neutral_companion: bool,
    is_dev_tool_hop: bool,
    in_deep_block: bool,
    start_ts: i64,
    end_ts: i64,
    start_sod: u32,
    end_sod: u32,
    dur: u32,
}

impl<'a> NormalizedSeg<'a> {
    #[inline]
    fn effective_category_id(&self) -> &'a str {
        if self.category_id.trim().is_empty() {
            self.category.builtin_id()
        } else {
            self.category_id
        }
    }
}

impl<'a> AnalyticsSeg<'a> for NormalizedSeg<'a> {
    #[inline]
    fn start_ts(self) -> i64 { self.start_ts }
    #[inline]
    fn end_ts(self) -> i64 { self.end_ts }
    #[inline]
    fn dur(self) -> u32 { self.dur }
    #[inline]
    fn state(self) -> SegmentState { self.effective_state }
    #[inline]
    fn category(self) -> Category { self.category }
    #[inline]
    fn category_id(self) -> &'a str { self.category_id }
    #[inline]
    fn focus_role(self) -> FocusRole { self.focus_role }
    #[inline]
    fn project(self) -> Option<&'a str> { self.project }
    #[inline]
    fn app(self) -> &'a str { self.seg.app.as_str() }
    #[inline]
    fn browser_domain(self) -> Option<&'a str> { self.browser_domain }
    #[inline]
    fn is_distraction(self) -> bool { self.is_distraction }
    #[inline]
    fn is_neutral_companion(self) -> bool { self.is_neutral_companion }
    #[inline]
    fn is_dev_tool_hop(self) -> bool { self.is_dev_tool_hop }
}

/// Generic directory/tool names excluded from automatic discovered-project title fallback
/// so coarse workspace roots or generic words never steal unrelated terminal/browser titles.
const DISCOVERED_PROJECT_STOPWORDS: &[&str] = &[
    "app",
    "web",
    "dev",
    "src",
    "doc",
    "docs",
    "tab",
    "new",
    "tmp",
    "temp",
    "main",
    "home",
    "user",
    "users",
    "agent-home",
    "desktop",
    "documents",
    "downloads",
    "projects",
    "repos",
    "workspace",
    "work",
    "test",
    "tests",
    "code",
    "file",
    "files",
    "page",
    "site",
    "blog",
    "note",
    "notes",
    "chat",
    "mail",
    "inbox",
    "settings",
    "config",
    "build",
    "dist",
    "target",
    "node",
    "rust",
    "python",
    "java",
    "windows",
    "system",
    "admin",
    "local",
    "localhost",
    "github",
    "gitlab",
    "google",
    "chrome",
    "edge",
    "brave",
    "firefox",
    "terminal",
    "powershell",
    "explorer",
];

#[inline]
fn is_discovered_project_candidate(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.chars().count() < 4 || trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    !DISCOVERED_PROJECT_STOPWORDS
        .iter()
        .any(|stop| trimmed.eq_ignore_ascii_case(stop))
}

#[inline]
fn is_discovered_title_fallback_app(app_exe: &str, is_distraction: bool) -> bool {
    if DEV_TERMINAL_EXES
        .iter()
        .any(|e| app_exe.eq_ignore_ascii_case(e))
        || is_browser_exe_ci(app_exe)
        || app_exe.eq_ignore_ascii_case("explorer.exe")
    {
        return true;
    }
    if is_distraction {
        return false;
    }
    const EXTRA_WORK_EXES: [&str; 16] = [
        "code.exe",
        "code - insiders.exe",
        "vscodium.exe",
        "cursor.exe",
        "windsurf.exe",
        "zed.exe",
        "trae.exe",
        "antigravity.exe",
        "obsidian.exe",
        "typora.exe",
        "notion.exe",
        "notepad++.exe",
        "sublime_text.exe",
        "gemini.exe",
        "claude.exe",
        "chatgpt.exe",
    ];
    EXTRA_WORK_EXES
        .iter()
        .any(|e| app_exe.eq_ignore_ascii_case(e))
}

/// Pre-scan the day's already-attributed segments (`seg.proj` or rule-assigned projects) to build
/// a weak-priority cross-app title fallback table `(alias_lower, canonical_name, is_ascii)` sorted
/// longest-first without mutating `rules.json` or historical JSONL files.
fn build_discovered_title_aliases(
    segments: &[ActivitySegment],
    rules: &RuleEngine,
) -> Vec<(String, String, bool)> {
    let mut totals: HashMap<String, (String, u32)> = HashMap::new();
    for seg in segments {
        if seg.e <= seg.s || seg.state.is_away() || rules.is_ignored_app(&seg.app) {
            continue;
        }
        if seg.proj.as_deref() == Some("") {
            continue;
        }
        let raw_proj = seg
            .proj
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let canon = match raw_proj {
            Some(p) => rules.resolve_project_alias_ref(p),
            None => continue,
        };
        if !is_discovered_project_candidate(canon) {
            continue;
        }
        let lower = canon.to_lowercase();
        let dur = seg.duration_secs();
        totals
            .entry(lower)
            .and_modify(|(best_name, best_secs)| {
                if dur > *best_secs {
                    *best_name = canon.to_string();
                }
                *best_secs = best_secs.saturating_add(dur);
            })
            .or_insert_with(|| (canon.to_string(), dur));
    }

    let mut out: Vec<(String, String, bool)> = totals
        .into_iter()
        .map(|(lower, (canon, _))| {
            let is_ascii = lower.is_ascii();
            (lower, canon, is_ascii)
        })
        .collect();
    out.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Extract effective last-write-wins per-span project overrides from `annotations`.
/// Returns `(start_unix, end_unix, Some(project) | None_for_explicit_clear)`.
fn extract_project_override_spans(
    annotations: &[DayAnnotation],
) -> Vec<(i64, i64, Option<String>)> {
    if annotations.is_empty() {
        return Vec::new();
    }
    let resolved;
    let active = if annotations
        .iter()
        .any(|a| matches!(a, DayAnnotation::UndoOffline { .. }))
    {
        resolved = crate::storage::resolve_offline_undos(annotations);
        resolved.as_slice()
    } else {
        annotations
    };

    let mut spans: Vec<(i64, i64, Option<String>)> = Vec::new();
    for ann in active {
        match ann {
            DayAnnotation::OfflineActivity { s, e, .. } if *e > *s => {
                // Offline segments carry their own `manual: true` project and supersede earlier overrides.
                let mut next = Vec::with_capacity(spans.len() + 1);
                for (os, oe, proj) in spans {
                    if oe <= *s || os >= *e {
                        next.push((os, oe, proj));
                    } else {
                        if os < *s {
                            next.push((os, *s, proj.clone()));
                        }
                        if oe > *e {
                            next.push((*e, oe, proj));
                        }
                    }
                }
                spans = next;
            }
            DayAnnotation::SegmentOverride {
                s,
                e,
                project: Some(raw),
                ..
            } if *e > *s => {
                let mut next = Vec::with_capacity(spans.len() + 2);
                for (os, oe, proj) in spans {
                    if oe <= *s || os >= *e {
                        next.push((os, oe, proj));
                    } else {
                        if os < *s {
                            next.push((os, *s, proj.clone()));
                        }
                        if oe > *e {
                            next.push((*e, oe, proj));
                        }
                    }
                }
                let trimmed = raw.trim();
                let target = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                next.push((*s, *e, target));
                spans = next;
            }
            _ => {}
        }
    }
    spans
}

fn normalize_day_inner<'a>(
    date: NaiveDate,
    segments: &'a [ActivitySegment],
    rules: &'a RuleEngine,
    extra_aliases: &'a [(String, String, bool)],
    project_overrides: &'a [(i64, i64, Option<String>)],
) -> Vec<NormalizedSeg<'a>> {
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

    let mut norm: Vec<NormalizedSeg<'a>> = Vec::with_capacity(raw_sorted.len());
    let mut prev_end_ts = i64::MIN;

    for raw in raw_sorted {
        let mut s = raw.s;
        let mut e = raw.e;
        // Clamp real unix timestamps overlapping `[day_start_ts, day_end_ts]` so an unsplit
        // cross-midnight live segment never bills yesterday's time into today's metrics.
        if !(raw.s >= 0 && raw.e <= 86_400 * 30) && e > day_start_ts && s < day_end_ts {
            s = s.clamp(day_start_ts, day_end_ts);
            e = e.clamp(day_start_ts, day_end_ts);
        }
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
        let explicitly_cleared = raw.proj.as_deref() == Some("");

        // Precedence for project:
        // (1) Explicit per-segment `SegmentOverride.project` (beats `MatchRule.assign_project`;
        //     `Some("")` clears ownership completely)
        // (2) RuleEngine classification (`assign_project` > `seg.proj` > configured `title_aliases`)
        // (3) Weak fallback: discovered project cross-app title scan for terminal/browser/explorer
        let project: Option<&'a str> = if raw.state.is_away() {
            None
        } else if let Some((_, _, ov_proj)) = project_overrides
            .iter()
            .rev()
            .find(|&&(os, oe, _)| os < e && oe > s)
        {
            ov_proj
                .as_deref()
                .map(|p| rules.resolve_project_alias_ref(p))
        } else if let Some(p) = cls.project {
            Some(p)
        } else if !explicitly_cleared
            && !extra_aliases.is_empty()
            && is_discovered_title_fallback_app(&raw.app, cls.is_distraction)
        {
            rules.infer_project_from_title_with_extra(&raw.title, extra_aliases)
        } else {
            None
        };

        let is_neutral_companion = is_neutral_companion_tool(raw);
        let is_dev_hop = is_neutral_companion || is_dev_tool_hop(raw);
        let browser_domain = normalized_browser_domain(raw);
        let effective_state = normalize_legacy_segment_state(
            raw.state,
            raw.cat,
            cls.category,
            cls.focus_role,
        );

        norm.push(NormalizedSeg {
            seg: raw,
            effective_state,
            category: cls.category,
            category_id: cls.category_id,
            focus_role: cls.focus_role,
            project,
            browser_domain,
            is_distraction: cls.is_distraction,
            is_neutral_companion,
            is_dev_tool_hop: is_dev_hop,
            in_deep_block: false,
            start_ts: s,
            end_ts: e,
            start_sod,
            end_sod,
            dur,
        });
    }

    norm
}

/// Materialize the same intervals and classifications used by the dashboard (with annotations).
pub fn effective_segments_with_overrides(
    date: NaiveDate,
    segments: &[ActivitySegment],
    annotations: &[DayAnnotation],
    rules: &RuleEngine,
) -> Vec<ActivitySegment> {
    let has_seg_anns = annotations.iter().any(|a| {
        matches!(
            a,
            DayAnnotation::OfflineActivity { .. }
                | DayAnnotation::UndoOffline { .. }
                | DayAnnotation::SegmentOverride { .. }
        )
    });
    let owned_segs: Vec<ActivitySegment>;
    let eff_slice: &[ActivitySegment] = if has_seg_anns {
        owned_segs = crate::storage::apply_day_annotations(segments.to_vec(), annotations);
        &owned_segs
    } else {
        segments
    };
    let extra_aliases = build_discovered_title_aliases(eff_slice, rules);
    let project_overrides = extract_project_override_spans(annotations);
    normalize_day_inner(date, eff_slice, rules, &extra_aliases, &project_overrides)
        .into_iter()
        .map(|item| {
            let explicitly_cleared = item.seg.proj.as_deref() == Some("")
                || project_overrides
                    .iter()
                    .rev()
                    .find(|&&(os, oe, _)| os < item.end_ts && oe > item.start_ts)
                    .is_some_and(|(_, _, ov)| ov.is_none());
            let mut seg = item.seg.clone();
            seg.s = item.start_ts;
            seg.e = item.end_ts;
            seg.state = item.effective_state;
            seg.proj = match item.project {
                Some(p) => Some(p.to_owned()),
                None if explicitly_cleared => Some(String::new()),
                None => None,
            };
            seg.cat = Some(item.category);
            seg.cat_id = Some(item.effective_category_id().to_owned());
            seg.dom = item.browser_domain.map(str::to_owned);
            seg
        })
        .collect()
}

/// Materialize the same intervals and classifications used by the dashboard.
pub fn effective_segments(
    date: NaiveDate,
    segments: &[ActivitySegment],
    rules: &RuleEngine,
) -> Vec<ActivitySegment> {
    effective_segments_with_overrides(date, segments, &[], rules)
}

/// Analyze a single calendar day's segments into a complete `DaySummary`.
/// Thin wrapper around `analyze_day_with_overrides` passing `&[]` annotations.
pub fn analyze_day(
    date: NaiveDate,
    segments: &[ActivitySegment],
    rules: &RuleEngine,
    cfg: &CollectorConfig,
) -> DaySummary {
    analyze_day_with_overrides(date, segments, &[], rules, cfg)
}

/// Analyze a single calendar day's segments together with `annotations/YYYY-MM-DD.jsonl`
/// records: honors `SegmentOverride.project` top priority (beating `MatchRule.assign_project`),
/// `Some("")` explicit project clear, discovered-project cross-app title fallback, and
/// `FocusSession` aggregation (without double-counting active screen time).
pub fn analyze_day_with_overrides(
    date: NaiveDate,
    segments: &[ActivitySegment],
    annotations: &[DayAnnotation],
    rules: &RuleEngine,
    cfg: &CollectorConfig,
) -> DaySummary {
    let mut summary = DaySummary {
        date: format_ymd(date),
        focus_sessions: crate::storage::extract_focus_sessions(annotations),
        ..DaySummary::default()
    };

    let has_seg_anns = annotations.iter().any(|a| {
        matches!(
            a,
            DayAnnotation::OfflineActivity { .. }
                | DayAnnotation::UndoOffline { .. }
                | DayAnnotation::SegmentOverride { .. }
        )
    });
    if segments.is_empty() && !has_seg_anns {
        return summary;
    }

    let owned_segs: Vec<ActivitySegment>;
    let eff_slice: &[ActivitySegment] = if has_seg_anns {
        owned_segs = crate::storage::apply_day_annotations(segments.to_vec(), annotations);
        &owned_segs
    } else {
        segments
    };
    if eff_slice.is_empty() {
        return summary;
    }

    let extra_aliases = build_discovered_title_aliases(eff_slice, rules);
    let project_overrides = extract_project_override_spans(annotations);
    let mut norm = normalize_day_inner(date, eff_slice, rules, &extra_aliases, &project_overrides);
    if norm.is_empty() {
        return summary;
    }

    // 2. Core durations, category distribution, and hourly active buckets.
    let mut cat_secs_arr = [0u32; 8];
    for item in &norm {
        if item.effective_state.is_away() {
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
        match item.effective_state {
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
    //    (single-bucket grace & cross-project boundaries aligned with Deep Focus block detection).
    let mut project_switches: HashMap<&str, u32> = HashMap::new();
    let mut app_switches: HashMap<String, u32> = HashMap::new();
    let mut project_entries = vec![false; norm.len()];
    let trans = scan_transitions_generic(
        norm.len(),
        |idx| norm[idx],
        cfg,
        |prev_idx, curr_idx, is_interruption| {
            let prev = &norm[prev_idx];
            let item = &norm[curr_idx];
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
            project_entries[curr_idx] = true;
            let app_key = app_group_key_cow(item.seg);
            if let Some(slot) = app_switches.get_mut(app_key.as_ref()) {
                *slot += 1;
            } else {
                app_switches.insert(app_key.into_owned(), 1);
            }
        },
    );
    summary.context_switches = trans.context_switches;
    summary.focus_interruptions = trans.focus_interruptions;
    summary.intra_project_hops = trans.intra_project_hops;
    summary.avg_focus_span_secs = trans.avg_focus_span_secs;

    // 4. Deep Focus Block detection (>= deep_focus_min_secs, single-bucket grace, >= 85% density,
    //    >= 50% core-deep ratio, sub-window trimming against toxic tails/prefixes) + exact `in_deep_block` tagging.
    let mut deep_blocks: Vec<DeepFocusBlock> = Vec::new();
    let mut deep_seg_flags: Vec<bool> = vec![false; norm.len()];
    scan_deep_focus_blocks_generic(
        norm.len(),
        |idx| norm[idx],
        cfg,
        |blk_l, blk_r, focus_secs, total_span_secs| {
            let start_ts = norm[blk_l].start_ts;
            let end_ts = norm[blk_r].end_ts;
            let start_sod = norm[blk_l].start_sod;
            let end_sod = norm[blk_r].end_sod;

            let mut interruption_count: u16 = 0;
            let mut in_break_run = false;
            let mut proj_secs: HashMap<&str, u32> = HashMap::new();
            let mut cat_secs = [0u32; 8];
            let mut running_anchor: Option<&str> = norm[blk_l].project;

            for idx in blk_l..=blk_r {
                let seg = &norm[idx];
                if seg.is_active_focus() || seg.is_deep_companion_hop(true, running_anchor) {
                    in_break_run = false;
                    deep_seg_flags[idx] = true;
                    if seg.is_active_focus() && seg.project.is_some() {
                        running_anchor = seg.project;
                    } else if running_anchor.is_none() && seg.project.is_some() {
                        running_anchor = seg.project;
                    }
                    if let Some(p) = seg.project {
                        *proj_secs.entry(p).or_insert(0) += seg.dur;
                    }
                    cat_secs[seg.category.index()] += seg.dur;
                } else if seg.is_counted_active() {
                    if !in_break_run {
                        interruption_count = interruption_count.saturating_add(1);
                        in_break_run = true;
                    }
                }
            }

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

            summary.deep_focus_secs = summary.deep_focus_secs.saturating_add(focus_secs);
            deep_blocks.push(DeepFocusBlock {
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
        },
    );
    for (item, is_deep) in norm.iter_mut().zip(deep_seg_flags.into_iter()) {
        if is_deep {
            item.in_deep_block = true;
            distribute_hourly(&mut summary.hourly_deep_secs, item.start_sod, item.end_sod);
            if !item.is_active_focus() {
                // Keep `deep_focus_secs <= focus_work_secs <= active_secs` invariant when a
                // neutral companion tool (e.g. Docs.rs / Gemini) is credited inside a Deep Block.
                summary.focus_work_secs = summary.focus_work_secs.saturating_add(item.dur);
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
    summary.apps = build_app_breakdowns(&norm, &app_switches, &project_entries);

    summary
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransitionKind {
    SameContext,
    IntraProjectHop,
    ContextSwitch { is_interruption: bool },
}

#[derive(Debug, Clone, Copy, Default)]
struct TransitionTotals {
    context_switches: u32,
    focus_interruptions: u32,
    intra_project_hops: u32,
    avg_focus_span_secs: u32,
}

#[inline]
fn evaluate_transition_generic<'a, S: AnalyticsSeg<'a>>(
    prev: S,
    curr: S,
    in_deep_context: bool,
    anchor_project: Option<&str>,
    in_grace_window: bool,
) -> TransitionKind {
    // Exact same app + project (case-insensitive) + category + state + distraction/companion flags
    // + browser site/domain -> same continuous context.
    let same_browser_site = !is_browser_exe_ci(prev.app())
        || eq_opt_ci(prev.browser_domain(), curr.browser_domain());
    if prev.app().eq_ignore_ascii_case(curr.app())
        && eq_opt_ci(prev.project(), curr.project())
        && prev.category() == curr.category()
        && prev.category_id() == curr.category_id()
        && prev.state() == curr.state()
        && prev.is_distraction() == curr.is_distraction()
        && prev.is_neutral_companion() == curr.is_neutral_companion()
        && same_browser_site
    {
        return TransitionKind::SameContext;
    }

    let prev_focus =
        prev.is_active_focus() || prev.is_deep_companion_hop(in_deep_context, anchor_project);
    let curr_focus =
        curr.is_active_focus() || curr.is_deep_companion_hop(in_deep_context, anchor_project);

    // Intra-Project & Dev/AI Companion Tool-Hop Exemption:
    // Both are deep/companion work with no conflicting project -> tool hop, NOT fragmentation!
    if prev_focus && curr_focus && !prev.is_distraction() && !curr.is_distraction() {
        if let (Some(p1), Some(p2)) = (prev.project(), curr.project()) {
            if p1.eq_ignore_ascii_case(p2) {
                return TransitionKind::IntraProjectHop;
            }
        }
        let no_conflict_to_curr = !projects_conflict(anchor_project, curr.project());
        if in_deep_context && no_conflict_to_curr && curr.is_dev_tool_hop() {
            return TransitionKind::IntraProjectHop;
        }
        if in_deep_context && no_conflict_to_curr && prev.is_dev_tool_hop() && curr.is_active_focus() {
            return TransitionKind::IntraProjectHop;
        }
    }

    // Count an interruption both when jumping directly from focus/companion into a distraction
    // AND when hopping through a brief neutral transition window (e.g. New Tab / Explorer)
    // while still inside an active Deep Focus grace window (avoiding double-counting distraction->distraction).
    let is_interruption = curr.is_distraction()
        && (prev_focus || (in_deep_context && in_grace_window && !prev.is_distraction()));
    TransitionKind::ContextSwitch { is_interruption }
}

/// Shared transition, interruption, and average-focus-span state machine used identically by
/// `analyze_day` and `LiveMetricsTracker` (zero allocations).
fn scan_transitions_generic<'a, S, G, F>(
    n: usize,
    get: G,
    cfg: &CollectorConfig,
    mut on_switch: F,
) -> TransitionTotals
where
    S: AnalyticsSeg<'a>,
    G: Fn(usize) -> S,
    F: FnMut(usize, usize, bool),
{
    let grace_limit = cfg.deep_focus_grace_secs;
    let away_grace = 60u32.min(grace_limit);

    let mut totals = TransitionTotals::default();
    let mut focus_runs_sum: u64 = 0;
    let mut focus_runs_count: u64 = 0;
    let mut current_focus_run_secs: u32 = 0;
    let mut pending_grace_secs: u32 = 0;
    let mut pending_away_or_gap_secs: u32 = 0;
    let mut prev_active: Option<(usize, S)> = None;
    let mut last_seg_end_ts: Option<i64> = None;
    let mut in_deep_context = false;
    let mut active_anchor_project: Option<&'a str> = None;

    macro_rules! close_focus_run {
        () => {
            if current_focus_run_secs > 0 {
                focus_runs_sum += current_focus_run_secs as u64;
                focus_runs_count += 1;
                current_focus_run_secs = 0;
            }
            pending_grace_secs = 0;
            pending_away_or_gap_secs = 0;
            in_deep_context = false;
            active_anchor_project = None;
        };
    }

    for idx in 0..n {
        let item = get(idx);

        // Charge any untracked gap since the previous segment (active or away) into the same
        // single-bucket grace budget used by Deep Focus detection.
        if let Some(last_end) = last_seg_end_ts {
            let gap = item.start_ts().saturating_sub(last_end);
            if gap > 0 {
                let gap_u32 = gap.min(u32::MAX as i64) as u32;
                let next_away = pending_away_or_gap_secs.saturating_add(gap_u32);
                let next_grace = pending_grace_secs.saturating_add(gap_u32);
                if next_away > away_grace || next_grace > grace_limit {
                    close_focus_run!();
                    prev_active = None;
                } else if current_focus_run_secs > 0 {
                    pending_away_or_gap_secs = next_away;
                    pending_grace_secs = next_grace;
                }
            }
        }
        last_seg_end_ts = Some(item.end_ts());

        if !item.is_counted_active() {
            let next_away = pending_away_or_gap_secs.saturating_add(item.dur());
            let next_grace = pending_grace_secs.saturating_add(item.dur());
            if current_focus_run_secs > 0 && next_away <= away_grace && next_grace <= grace_limit {
                pending_away_or_gap_secs = next_away;
                pending_grace_secs = next_grace;
            } else {
                close_focus_run!();
                prev_active = None;
            }
            continue;
        }

        if let Some((prev_idx, prev)) = prev_active {
            let in_grace = current_focus_run_secs > 0 && pending_grace_secs > 0;
            let eval = evaluate_transition_generic(
                prev,
                item,
                in_deep_context,
                active_anchor_project,
                in_grace,
            );
            match eval {
                TransitionKind::SameContext => {
                    if item.is_active_focus() {
                        current_focus_run_secs = current_focus_run_secs.saturating_add(item.dur());
                        pending_grace_secs = 0;
                        pending_away_or_gap_secs = 0;
                        in_deep_context = true;
                        if active_anchor_project.is_none() && item.project().is_some() {
                            active_anchor_project = item.project();
                        }
                    } else if pending_grace_secs == 0
                        && current_focus_run_secs > 0
                        && item.is_deep_companion_hop(in_deep_context, active_anchor_project)
                    {
                        current_focus_run_secs = current_focus_run_secs.saturating_add(item.dur());
                        pending_away_or_gap_secs = 0;
                    } else if current_focus_run_secs > 0 && pending_grace_secs > 0 {
                        // Still inside grace window on the same non-focus context: keep charging grace!
                        let next_grace = pending_grace_secs.saturating_add(item.dur());
                        if next_grace <= grace_limit {
                            pending_grace_secs = next_grace;
                        } else {
                            close_focus_run!();
                        }
                    }
                }
                TransitionKind::IntraProjectHop => {
                    totals.intra_project_hops += 1;
                    pending_grace_secs = 0;
                    pending_away_or_gap_secs = 0;
                    if item.is_active_focus() || current_focus_run_secs > 0 {
                        current_focus_run_secs = current_focus_run_secs.saturating_add(item.dur());
                    }
                    if item.is_active_focus() {
                        in_deep_context = true;
                        if active_anchor_project.is_none() && item.project().is_some() {
                            active_anchor_project = item.project();
                        }
                    } else if active_anchor_project.is_none()
                        && item.project().is_some()
                        && item.is_deep_companion_hop(in_deep_context, active_anchor_project)
                    {
                        active_anchor_project = item.project();
                    }
                }
                TransitionKind::ContextSwitch { is_interruption } => {
                    totals.context_switches += 1;
                    if is_interruption {
                        totals.focus_interruptions += 1;
                    }
                    on_switch(prev_idx, idx, is_interruption);

                    if item.is_active_focus() {
                        // Cross-project deep work and in-grace returns sustain the same continuous focus run.
                        if in_deep_context && current_focus_run_secs > 0 {
                            current_focus_run_secs =
                                current_focus_run_secs.saturating_add(item.dur());
                            pending_grace_secs = 0;
                            pending_away_or_gap_secs = 0;
                            if item.project().is_some() {
                                active_anchor_project = item.project();
                            }
                        } else {
                            if current_focus_run_secs > 0 {
                                focus_runs_sum += current_focus_run_secs as u64;
                                focus_runs_count += 1;
                            }
                            current_focus_run_secs = item.dur();
                            pending_grace_secs = 0;
                            pending_away_or_gap_secs = 0;
                            in_deep_context = true;
                            active_anchor_project = item.project();
                        }
                    } else if pending_grace_secs > 0
                        && current_focus_run_secs > 0
                        && item.is_deep_companion_hop(in_deep_context, active_anchor_project)
                    {
                        // Returned within grace directly to an active companion tool for this project
                        current_focus_run_secs = current_focus_run_secs.saturating_add(item.dur());
                        pending_grace_secs = 0;
                        pending_away_or_gap_secs = 0;
                        if active_anchor_project.is_none() && item.project().is_some() {
                            active_anchor_project = item.project();
                        }
                    } else if current_focus_run_secs > 0
                        && pending_grace_secs.saturating_add(item.dur()) <= grace_limit
                    {
                        // Brief non-focus / distraction detour within unified grace budget
                        pending_grace_secs = pending_grace_secs.saturating_add(item.dur());
                    } else {
                        close_focus_run!();
                    }
                }
            }
        } else if item.is_active_focus() {
            current_focus_run_secs = item.dur();
            pending_grace_secs = 0;
            pending_away_or_gap_secs = 0;
            in_deep_context = true;
            active_anchor_project = item.project();
        }

        prev_active = Some((idx, item));
    }

    if current_focus_run_secs > 0 {
        focus_runs_sum += current_focus_run_secs as u64;
        focus_runs_count += 1;
    }

    if focus_runs_count > 0 {
        totals.avg_focus_span_secs = (focus_runs_sum / focus_runs_count) as u32;
    }
    totals
}

/// Shared Deep Focus Block detector used identically by `analyze_day` and `LiveMetricsTracker`.
///
/// Enforces:
/// 1. Single-bucket grace (`away_or_gap <= min(60, grace)` and `away_or_gap + non_focus <= grace`),
///    bridging brief interruptions (including `<= grace` distractions) while recording interruptions;
/// 2. Cross-project deep work stays continuous within the same Deep Focus block (updating the
///    companion anchor project to the latest active deep project);
/// 3. Minimum duration (`focus_secs >= deep_focus_min_secs`), `>= 85%` density, and `>= 50%`
///    core-deep share (`core_focus_secs * 2 >= focus_secs`, blocking 2s-code + 3h-AI fabrication);
/// 4. Non-overlapping maximal qualifying sub-window extraction whenever a connected component fails
///    whole-block density or core-deep checks (eliminating "toxic tail/prefix" loss of valid blocks).
fn scan_deep_focus_blocks_generic<'a, S, G, F>(
    n: usize,
    get: G,
    cfg: &CollectorConfig,
    mut on_block: F,
) where
    S: AnalyticsSeg<'a>,
    G: Fn(usize) -> S,
    F: FnMut(usize, usize, u32, u32),
{
    let min_secs = cfg.deep_focus_min_secs.max(60);
    let grace_secs = cfg.deep_focus_grace_secs as i64;
    let away_grace_secs: i64 = 60i64.min(grace_secs);

    let mut i = 0usize;
    while i < n {
        let seg_i = get(i);
        if !seg_i.is_active_focus() {
            i += 1;
            continue;
        }

        let comp_start = i;
        let mut last_focus_idx = i;
        let mut anchor_project: Option<&'a str> = seg_i.project();
        let mut j = i + 1;

        while j < n {
            let mut k = j;
            let mut non_focus_dur: i64 = 0;
            let mut away_or_gap_dur: i64 = 0;
            let mut bridged_ok = false;

            while k < n {
                let prev_end = get(k - 1).end_ts();
                let seg_k = get(k);
                let gap = seg_k.start_ts().saturating_sub(prev_end);
                if gap > 0 {
                    away_or_gap_dur += gap;
                }
                if away_or_gap_dur > away_grace_secs
                    || away_or_gap_dur.saturating_add(non_focus_dur) > grace_secs
                {
                    break;
                }
                if seg_k.is_active_focus() || seg_k.is_deep_companion_hop(true, anchor_project) {
                    bridged_ok = true;
                    break;
                }
                if seg_k.state().is_away() {
                    away_or_gap_dur += seg_k.dur() as i64;
                } else {
                    non_focus_dur += seg_k.dur() as i64;
                }
                k += 1;
            }

            if bridged_ok {
                last_focus_idx = k;
                let seg_k = get(k);
                if seg_k.is_active_focus() && seg_k.project().is_some() {
                    anchor_project = seg_k.project();
                } else if anchor_project.is_none() && seg_k.project().is_some() {
                    anchor_project = seg_k.project();
                }
                j = k + 1;
            } else {
                break;
            }
        }

        // Fast path (99% of blocks, zero heap allocations): evaluate whole component first.
        let comp_span = get(last_focus_idx)
            .end_ts()
            .saturating_sub(get(comp_start).start_ts())
            .clamp(0, 86_400) as u32;
        let mut comp_focus: u32 = 0;
        let mut comp_core: u32 = 0;
        let mut running_anchor = get(comp_start).project();
        for m in comp_start..=last_focus_idx {
            let seg = get(m);
            if seg.is_active_focus() {
                comp_focus = comp_focus.saturating_add(seg.dur());
                comp_core = comp_core.saturating_add(seg.dur());
                if seg.project().is_some() {
                    running_anchor = seg.project();
                }
            } else if seg.is_deep_companion_hop(true, running_anchor) {
                comp_focus = comp_focus.saturating_add(seg.dur());
                if running_anchor.is_none() && seg.project().is_some() {
                    running_anchor = seg.project();
                }
            }
        }

        let qualifies = |focus: u32, core: u32, span: u32| -> bool {
            focus >= min_secs
                && span > 0
                && (focus as u64) * 100 >= (span as u64) * 85
                && core.saturating_mul(2) >= focus
        };

        if qualifies(comp_focus, comp_core, comp_span) {
            on_block(comp_start, last_focus_idx, comp_focus, comp_span);
        } else if comp_focus >= min_secs && comp_core.saturating_mul(2) >= min_secs {
            // Slow path: component has enough focus & core seconds overall, but failed whole-span
            // density (toxic tail/prefix) or companion ratio. Extract all non-overlapping maximal
            // qualifying sub-windows chronologically.
            let len = last_focus_idx - comp_start + 1;
            let mut pref_focus = Vec::with_capacity(len + 1);
            let mut pref_core = Vec::with_capacity(len + 1);
            let mut is_core = Vec::with_capacity(len);
            let mut is_elig = Vec::with_capacity(len);
            pref_focus.push(0u32);
            pref_core.push(0u32);
            let mut acc_f = 0u32;
            let mut acc_c = 0u32;
            let mut scan_anchor = get(comp_start).project();
            for offset in 0..len {
                let seg = get(comp_start + offset);
                let core = seg.is_active_focus();
                let elig = core || seg.is_deep_companion_hop(true, scan_anchor);
                if core && seg.project().is_some() {
                    scan_anchor = seg.project();
                } else if elig && scan_anchor.is_none() && seg.project().is_some() {
                    scan_anchor = seg.project();
                }
                if elig {
                    acc_f = acc_f.saturating_add(seg.dur());
                }
                if core {
                    acc_c = acc_c.saturating_add(seg.dur());
                }
                is_core.push(core);
                is_elig.push(elig);
                pref_focus.push(acc_f);
                pref_core.push(acc_c);
            }

            let mut extracted: Vec<(usize, usize, u32, u32)> = Vec::new();
            let mut stack: Vec<(usize, usize)> = vec![(0, len - 1)];
            while let Some((lo, hi)) = stack.pop() {
                if lo > hi {
                    continue;
                }
                let avail_f = pref_focus[hi + 1] - pref_focus[lo];
                let avail_c = pref_core[hi + 1] - pref_core[lo];
                if avail_f < min_secs || avail_c.saturating_mul(2) < min_secs {
                    continue;
                }

                let mut best: Option<(usize, usize, u32, u32)> = None;
                for l in lo..=hi {
                    if !is_core[l] {
                        continue;
                    }
                    let max_possible_f = pref_focus[hi + 1] - pref_focus[l];
                    if max_possible_f < min_secs {
                        break;
                    }
                    if let Some((_, _, bf, _)) = best {
                        if max_possible_f < bf {
                            break;
                        }
                    }
                    let l_start = get(comp_start + l).start_ts();
                    for r in (l..=hi).rev() {
                        if !is_elig[r] {
                            continue;
                        }
                        let f = pref_focus[r + 1] - pref_focus[l];
                        if f < min_secs {
                            break;
                        }
                        if let Some((_, _, bf, _)) = best {
                            if f < bf {
                                break;
                            }
                        }
                        let c = pref_core[r + 1] - pref_core[l];
                        let span = get(comp_start + r)
                            .end_ts()
                            .saturating_sub(l_start)
                            .clamp(0, 86_400) as u32;
                        if qualifies(f, c, span) {
                            let better = match best {
                                None => true,
                                Some((_, _, bf, bspan)) => {
                                    f > bf || (f == bf && span > bspan)
                                }
                            };
                            if better {
                                best = Some((l, r, f, span));
                            }
                            break;
                        }
                    }
                }

                if let Some((bl, br, bf, bspan)) = best {
                    // Recompute exact `(focus, core)` anchored at `comp_start + bl` so sub-blocks
                    // never depend on an earlier project anchor outside `[bl..=br]`.
                    let abs_l = comp_start + bl;
                    let abs_r = comp_start + br;
                    let mut exact_f = 0u32;
                    let mut exact_c = 0u32;
                    let mut sub_anchor = get(abs_l).project();
                    for m in abs_l..=abs_r {
                        let seg = get(m);
                        if seg.is_active_focus() {
                            exact_f = exact_f.saturating_add(seg.dur());
                            exact_c = exact_c.saturating_add(seg.dur());
                            if seg.project().is_some() {
                                sub_anchor = seg.project();
                            }
                        } else if seg.is_deep_companion_hop(true, sub_anchor) {
                            exact_f = exact_f.saturating_add(seg.dur());
                            if sub_anchor.is_none() && seg.project().is_some() {
                                sub_anchor = seg.project();
                            }
                        }
                    }
                    if qualifies(exact_f, exact_c, bspan) {
                        extracted.push((abs_l, abs_r, exact_f, bspan));
                    } else if qualifies(bf, pref_core[br + 1] - pref_core[bl], bspan) {
                        // Fallback when a leading unanchored companion depended on prior anchor:
                        // skip to next range split.
                        if br + 1 <= hi {
                            stack.push((br + 1, hi));
                        }
                        if bl > lo {
                            stack.push((lo, bl - 1));
                        }
                        continue;
                    }
                    if br + 1 <= hi {
                        stack.push((br + 1, hi));
                    }
                    if bl > lo {
                        stack.push((lo, bl - 1));
                    }
                }
            }

            extracted.sort_unstable_by_key(|&(l, _, _, _)| l);
            for (bl, br, bf, bspan) in extracted {
                on_block(bl, br, bf, bspan);
            }
        }

        i = last_focus_idx + 1;
    }
}

// ============================================================================
// Lightweight Allocation-Free Live Day KPI Tracker (Daemon Collector Hot Path)
// ============================================================================

/// The live headline KPIs persisted to `live_state.json` & pushed to Focus Capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveDayMetrics {
    pub active_secs: u32,
    pub deep_focus_secs: u32,
    pub longest_deep_secs: u32,
    pub context_switches: u32,
    pub focus_score: u8,
    /// True iff the live `current` tail segment is credited inside a qualifying Deep Focus block.
    pub current_in_deep_block: bool,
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
    browser_domain: Option<String>,
    is_distraction: bool,
    is_neutral_companion: bool,
    is_dev_tool_hop: bool,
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
    browser_domain: Option<&'a str>,
    is_distraction: bool,
    is_neutral_companion: bool,
    is_dev_tool_hop: bool,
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
            browser_domain: s.browser_domain.as_deref(),
            is_distraction: s.is_distraction,
            is_neutral_companion: s.is_neutral_companion,
            is_dev_tool_hop: s.is_dev_tool_hop,
        }
    }
}

impl<'a> AnalyticsSeg<'a> for LightSegView<'a> {
    #[inline]
    fn start_ts(self) -> i64 { self.start_ts }
    #[inline]
    fn end_ts(self) -> i64 { self.end_ts }
    #[inline]
    fn dur(self) -> u32 { self.dur }
    #[inline]
    fn state(self) -> SegmentState { self.state }
    #[inline]
    fn category(self) -> Category { self.category }
    #[inline]
    fn category_id(self) -> &'a str { self.category_id }
    #[inline]
    fn focus_role(self) -> FocusRole { self.focus_role }
    #[inline]
    fn project(self) -> Option<&'a str> { self.project }
    #[inline]
    fn app(self) -> &'a str { self.app }
    #[inline]
    fn browser_domain(self) -> Option<&'a str> { self.browser_domain }
    #[inline]
    fn is_distraction(self) -> bool { self.is_distraction }
    #[inline]
    fn is_neutral_companion(self) -> bool { self.is_neutral_companion }
    #[inline]
    fn is_dev_tool_hop(self) -> bool { self.is_dev_tool_hop }
}

/// Calculation of `LiveDayMetrics` sharing the exact transition and Deep Focus algorithms
/// with `analyze_day` (zero allocations on steady-state fast paths).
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
    for idx in 0..n {
        let item = get(idx);
        if !item.state.is_away() {
            active_secs = active_secs.saturating_add(item.dur);
        }
    }

    let trans = scan_transitions_generic(n, get, cfg, |_, _, _| {});

    let mut deep_focus_secs: u32 = 0;
    let mut longest_deep_secs: u32 = 0;
    let mut current_in_deep_block = false;
    let tail_idx = tail.map(|_| n - 1);
    scan_deep_focus_blocks_generic(n, get, cfg, |first_i, last_i, focus_secs, _| {
        deep_focus_secs = deep_focus_secs.saturating_add(focus_secs);
        longest_deep_secs = longest_deep_secs.max(focus_secs);
        if let Some(ti) = tail_idx {
            if ti >= first_i && ti <= last_i {
                current_in_deep_block = true;
            }
        }
    });

    let (focus_score, _, _, _) = compute_focus_score_with_interruptions(
        active_secs,
        deep_focus_secs,
        trans.avg_focus_span_secs,
        trans.context_switches,
        trans.focus_interruptions,
    );

    LiveDayMetrics {
        active_secs,
        deep_focus_secs,
        longest_deep_secs,
        context_switches: trans.context_switches,
        focus_score,
        current_in_deep_block,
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
            let is_neutral_companion = is_neutral_companion_tool(raw);
            let is_dev_hop = is_neutral_companion || is_dev_tool_hop(raw);
            let browser_domain = normalized_browser_domain(raw).map(str::to_string);
            let effective_state = normalize_legacy_segment_state(
                raw.state,
                raw.cat,
                cls.category,
                cls.focus_role,
            );
            self.committed.push(LightSeg {
                start_ts: s,
                end_ts: e,
                dur,
                state: effective_state,
                category: cls.category,
                category_id: cls.category_id.to_string(),
                focus_role: cls.focus_role,
                project: cls.project.map(str::to_string),
                app: raw.app.clone(),
                browser_domain,
                is_distraction: cls.is_distraction,
                is_neutral_companion,
                is_dev_tool_hop: is_dev_hop,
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
        let is_neutral_companion = is_neutral_companion_tool(raw);
        let is_dev_hop = is_neutral_companion || is_dev_tool_hop(raw);
        let browser_domain = normalized_browser_domain(raw).map(str::to_string);
        let effective_state = normalize_legacy_segment_state(
            raw.state,
            raw.cat,
            cls.category,
            cls.focus_role,
        );
        self.committed.push(LightSeg {
            start_ts: s,
            end_ts: e,
            dur,
            state: effective_state,
            category: cls.category,
            category_id: cls.category_id.to_string(),
            focus_role: cls.focus_role,
            project: cls.project.map(str::to_string),
            app: raw.app.clone(),
            browser_domain,
            is_distraction: cls.is_distraction,
            is_neutral_companion,
            is_dev_tool_hop: is_dev_hop,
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
                            let is_neutral_companion = is_neutral_companion_tool(cur);
                            let is_dev_hop = is_neutral_companion || is_dev_tool_hop(cur);
                            let browser_domain = normalized_browser_domain(cur);
                            let tail = if let Some(cls) = current_cls {
                                let eff_state = normalize_legacy_segment_state(
                                    cur.state,
                                    cur.cat,
                                    cls.category,
                                    cls.focus_role,
                                );
                                LightSegView {
                                    start_ts: s,
                                    end_ts: e,
                                    dur,
                                    state: eff_state,
                                    category: cls.category,
                                    category_id: cls
                                        .category_id
                                        .as_deref()
                                        .unwrap_or_else(|| cls.category.builtin_id()),
                                    focus_role: cls.focus_role,
                                    project: cls.project.as_deref(),
                                    app: cur.app.as_str(),
                                    browser_domain,
                                    is_distraction: cls.is_distraction,
                                    is_neutral_companion,
                                    is_dev_tool_hop: is_dev_hop,
                                }
                            } else {
                                let cls = rules.classify_borrowed(cur);
                                let eff_state = normalize_legacy_segment_state(
                                    cur.state,
                                    cur.cat,
                                    cls.category,
                                    cls.focus_role,
                                );
                                LightSegView {
                                    start_ts: s,
                                    end_ts: e,
                                    dur,
                                    state: eff_state,
                                    category: cls.category,
                                    category_id: cls.category_id,
                                    focus_role: cls.focus_role,
                                    project: cls.project,
                                    app: cur.app.as_str(),
                                    browser_domain,
                                    is_distraction: cls.is_distraction,
                                    is_neutral_companion,
                                    is_dev_tool_hop: is_dev_hop,
                                }
                            };
                            return compute_light_metrics(&self.committed, Some(tail), cfg);
                        }
                    }
                } else {
                    // Rare out-of-order active segment: build temporary sorted view
                    let mut tmp = self.committed.clone();
                    let cls = rules.classify_borrowed(cur);
                    let is_neutral_companion = is_neutral_companion_tool(cur);
                    let is_dev_hop = is_neutral_companion || is_dev_tool_hop(cur);
                    let browser_domain = normalized_browser_domain(cur).map(str::to_string);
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
                        browser_domain,
                        is_distraction: cls.is_distraction,
                        is_neutral_companion,
                        is_dev_tool_hop: is_dev_hop,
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
        if item.effective_state.is_away() && item.dur < 60 {
            continue;
        }
        let is_deep = item.in_deep_block;

        let can_merge = out.last().is_some_and(|last| {
            let gap = item.start_sod.saturating_sub(last.end_sod);
            gap <= merge_gap
                && !last.is_manual
                && !item.seg.manual
                && last.category == item.category
                && last.category_id.as_deref() == Some(item.category_id)
                && last.state == item.effective_state
                && last.project.as_deref() == item.project
                && last.app_exe.eq_ignore_ascii_case(&item.seg.app)
                && last.is_deep_focus == is_deep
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
                state: item.effective_state,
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

    // Count switches falling inside each timeline block `[start_sod, end_sod)` via O(B log T)
    // binary search so boundary switch ticks are attributed once (to the entered block) rather than twice.
    if !switch_ticks.is_empty() {
        for block in &mut out {
            let lo = switch_ticks.partition_point(|t| t.sod < block.start_sod);
            let hi = switch_ticks[lo..].partition_point(|t| t.sod < block.end_sod);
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

fn dominant_project(usage: &BTreeMap<String, (u32, u32)>) -> Option<String> {
    usage.iter().max_by(|(a, x), (b, y)| x.0.cmp(&y.0).then_with(|| b.cmp(a)))
        .map(|(name, _)| name.clone())
}

fn build_app_breakdowns(
    norm: &[NormalizedSeg<'_>],
    app_switches: &HashMap<String, u32>,
    project_entries: &[bool],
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
        proj_secs: HashMap<&'a str, (u32, u32)>,
    }

    let mut map: HashMap<String, Acc<'_>> = HashMap::new();
    let mut prev_key: Option<Cow<'_, str>> = None;

    for (item, &entered) in norm.iter().zip(project_entries) {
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
            let usage = acc.proj_secs.entry(p).or_default();
            usage.0 += item.dur;
            usage.1 += u32::from(entered);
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
            let project_usage = acc.proj_secs.into_iter().map(|(p, v)| (p.to_owned(), v)).collect();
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
                project: dominant_project(&project_usage),
                project_usage,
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
        .or_else(|| {
            if crate::rules::is_browser_exe_ci(&seg.app) {
                crate::rules::infer_domain_from_title(&seg.title)
            } else {
                None
            }
        })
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
    crate::rules::is_browser_exe_ci(exe)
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
        project_usage: BTreeMap<String, (u32, u32)>,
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
                            project_usage: BTreeMap::new(),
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
                    for (name, &(secs, switches)) in &a.project_usage {
                        let u = entry.project_usage.entry(name.clone()).or_default();
                        u.0 += secs;
                        u.1 += switches;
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
                project: dominant_project(&acc.project_usage),
                project_usage: acc.project_usage,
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
        prev_period_deep_secs: None,
    }
}

/// Build a concise, factual one-line review insight for View 1 (`Today`), including
/// deep-focus comparison against yesterday (or prior week when available). Every project
/// name passes through `redactor` so Privacy Mode (`P`) and Sensitive Project Locks never leak.
pub fn build_today_insight(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    period_week: Option<&PeriodSummary>,
    lang: LanguageMode,
    redactor: &mut Redactor,
) -> ReviewInsight {
    let is_en = matches!(lang, LanguageMode::En);

    // Seed project order so aliases stay consistent with the dashboard
    if redactor.has_active_redaction() {
        let names: Vec<&str> = day.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(names);
    }

    let (deep_delta_label, delta_positive): (Option<String>, Option<bool>) =
        if let Some(prev_deep) = day.prev_day_deep_secs {
            let delta = day.deep_focus_secs as i64 - prev_deep as i64;
            let abs_secs = delta.unsigned_abs().min(u32::MAX as u64) as u32;
            if abs_secs < 60 {
                (
                    Some(if is_en {
                        "flat vs yesterday".into()
                    } else {
                        "较昨日持平".into()
                    }),
                    Some(true),
                )
            } else if delta > 0 {
                (
                    Some(if is_en {
                        format!("+{} vs yesterday", format_duration(abs_secs))
                    } else {
                        format!("较昨日 +{}", format_duration(abs_secs))
                    }),
                    Some(true),
                )
            } else {
                (
                    Some(if is_en {
                        format!("-{} vs yesterday", format_duration(abs_secs))
                    } else {
                        format!("较昨日 -{}", format_duration(abs_secs))
                    }),
                    Some(false),
                )
            }
        } else if let Some((wk_deep, prev_wk_deep)) =
            period_week.and_then(|w| w.prev_period_deep_secs.map(|p| (w.deep_focus_secs, p)))
        {
            let delta = wk_deep as i64 - prev_wk_deep as i64;
            let abs_secs = delta.unsigned_abs().min(u32::MAX as u64) as u32;
            if abs_secs < 60 {
                (
                    Some(if is_en {
                        "flat vs last week".into()
                    } else {
                        "较上周持平".into()
                    }),
                    Some(true),
                )
            } else if delta > 0 {
                (
                    Some(if is_en {
                        format!("+{} vs last week", format_duration(abs_secs))
                    } else {
                        format!("较上周 +{}", format_duration(abs_secs))
                    }),
                    Some(true),
                )
            } else {
                (
                    Some(if is_en {
                        format!("-{} vs last week", format_duration(abs_secs))
                    } else {
                        format!("较上周 -{}", format_duration(abs_secs))
                    }),
                    Some(false),
                )
            }
        } else {
            (None, None)
        };

    if day.active_secs == 0 {
        return ReviewInsight {
            headline: if is_en {
                "No tracked activity yet — keep tracking or log an offline session to review your day.".into()
            } else {
                "今日暂无活跃记录，保持后台追踪或补录离线活动即可生成复盘。".into()
            },
            deep_delta_label,
            is_positive: false,
        };
    }

    let deep_pct = deep_ratio_pct(day.deep_focus_secs, day.active_secs);
    let top_proj = day.projects.first().map(|p| redactor.project(&p.name));
    let rounds = day.focus_sessions.completed_rounds;

    let headline = if day.deep_focus_secs > 0 {
        let deep_s = format_duration(day.deep_focus_secs);
        let longest_s = day
            .longest_deep
            .as_ref()
            .map(|b| format_duration_badge(b.focus_secs));

        if is_en {
            let mut parts = vec![format!("{deep_s} deep focus ({deep_pct}%)")];
            if let Some(ref p) = top_proj {
                parts.push(format!("led by {p}"));
            }
            if let Some(ref l) = longest_s {
                parts.push(format!("longest {l}"));
            }
            if rounds > 0 {
                parts.push(format!("{rounds} focus sprints"));
            }
            parts.join(" · ")
        } else {
            let mut parts = vec![format!("今日深度专注 {deep_s}（占 {deep_pct}%）")];
            if let Some(ref p) = top_proj {
                parts.push(format!("主投入 {p}"));
            }
            if let Some(ref l) = longest_s {
                parts.push(format!("最长连续 {l}"));
            }
            if rounds > 0 {
                parts.push(format!("完成 {rounds} 轮冲刺"));
            }
            parts.join(" · ")
        }
    } else if day.focus_interruptions >= 3 {
        let act_s = format_duration(day.active_secs);
        if is_en {
            format!(
                "{act_s} active with no 25m+ deep block yet ({} interruptions) — try a focus sprint.",
                day.focus_interruptions
            )
        } else {
            format!(
                "今日活跃 {act_s} 暂未形成 ≥25m 深度块（分心打断 {} 次），可尝试开启专注冲刺。",
                day.focus_interruptions
            )
        }
    } else if rhythm.golden_window_focus_pct > 0 {
        let act_s = format_duration(day.active_secs);
        if is_en {
            format!(
                "{act_s} active so far; your peak deep-focus window is {:02}:00–{:02}:00.",
                rhythm.golden_window_start_hour, rhythm.golden_window_end_hour
            )
        } else {
            format!(
                "今日活跃 {act_s} 暂未形成连续深度块，历史高效时段 {:02}:00–{:02}:00。",
                rhythm.golden_window_start_hour, rhythm.golden_window_end_hour
            )
        }
    } else {
        let act_s = format_duration(day.active_secs);
        if is_en {
            format!("{act_s} active today; sustain 25m+ uninterrupted work to log a deep block.")
        } else {
            format!("今日活跃 {act_s}，持续 25 分钟无打断即可形成首个深度专注块。")
        }
    };

    let is_positive = delta_positive.unwrap_or(day.deep_focus_secs > 0 && deep_pct >= 40);
    ReviewInsight {
        headline,
        deep_delta_label,
        is_positive,
    }
}

/// Build the unified `FocusCardData` consumed by BOTH View 4 Direct2D/WIC PNG and `card_svg`.
pub fn build_focus_card_data(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    scope: ReportScope,
    privacy_mode: bool,
) -> FocusCardData {
    build_focus_card_data_in_lang(day, rhythm, scope, privacy_mode, LanguageMode::Auto)
}

/// Language-aware variant of `build_focus_card_data` so `--lang en` / English mode
/// emits `Project Alpha` aliases on SVG/PNG focus cards instead of defaulting to Chinese.
pub fn build_focus_card_data_in_lang(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    scope: ReportScope,
    privacy_mode: bool,
    lang: LanguageMode,
) -> FocusCardData {
    let mut raw_card = build_unredacted_focus_card_data(day, rhythm, scope, lang);
    if privacy_mode {
        let mut redactor = Redactor::new(true, lang);
        let names: Vec<&str> = day.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(names);
        redactor.redact_focus_card_in_place(&mut raw_card);
    }
    raw_card
}

fn build_unredacted_focus_card_data(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    scope: ReportScope,
    lang: LanguageMode,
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

    match scope {
        ReportScope::Daily => {
            let date_label = if lang.is_en() {
                format_date_with_weekday_en(&day.date)
            } else {
                format_date_with_weekday_zh(&day.date)
            };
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
                privacy_mode: false,
                sensitive_redacted_count: 0,
                redacted: false,
                period_bars: Vec::new(),
                is_custom_range: false,
                timeline_blocks: day.timeline.clone(),
                deep_blocks: day.deep_blocks.clone(),
                top_projects,
                top_project_category_ids,
                category_colors: default_colors,
                language: lang,
            }
        }
        ReportScope::Weekly | ReportScope::Custom => {
            let recent = rhythm.week_to_date();

            if recent.is_empty() {
                let mut fallback =
                    build_unredacted_focus_card_data(day, rhythm, ReportScope::Daily, lang);
                fallback.scope = scope;
                fallback.is_custom_range = scope == ReportScope::Custom;
                fallback
            } else {
                let first_date = &recent[0].date;
                let last_date = &recent[recent.len() - 1].date;
                let date_label = format!("{}–{}", short_mmdd(first_date), short_mmdd(last_date));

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
                    privacy_mode: false,
                    sensitive_redacted_count: 0,
                    redacted: false,
                    is_custom_range: scope == ReportScope::Custom,
                    period_bars: recent
                        .iter()
                        .map(|d| PeriodBar {
                            date: d.date.clone(),
                            label: short_mmdd(&d.date),
                            active_secs: d.active_secs,
                            deep_secs: d.deep_focus_secs,
                            distraction_secs: 0,
                            is_today: d.date == day.date,
                        })
                        .collect(),
                    timeline_blocks: Vec::new(),
                    deep_blocks: Vec::new(),
                    top_projects,
                    top_project_category_ids,
                    category_colors: default_colors,
                    language: lang,
                }
            }
        }
    }
}

/// Use all projects in the selected calendar period, including the long tail
/// that never appeared in any individual day's top five.
pub fn build_period_card(
    period: &PeriodSummary,
    rules: &RulesConfig,
    privacy_mode: bool,
) -> FocusCardData {
    build_period_card_in_lang(period, rules, privacy_mode, LanguageMode::Auto)
}

/// Language-aware variant of `build_period_card`.
pub fn build_period_card_in_lang(
    period: &PeriodSummary,
    rules: &RulesConfig,
    privacy_mode: bool,
    lang: LanguageMode,
) -> FocusCardData {
    let day = DaySummary {
        active_secs: period.active_secs,
        deep_focus_secs: period.deep_focus_secs,
        longest_deep: period.longest_deep_block.clone(),
        context_switches: period.context_switches,
        projects: period.projects.clone(),
        ..DaySummary::default()
    };
    let mut card = build_focus_card_data_with_rules_in_lang(
        &day,
        &RhythmSummary::default(),
        rules,
        ReportScope::Daily,
        privacy_mode,
        lang,
    );
    card.scope = if period.scope == PeriodScope::Custom {
        ReportScope::Custom
    } else {
        ReportScope::Weekly
    };
    card.is_custom_range = period.scope == PeriodScope::Custom;
    if let Some(d) = &period.longest_deep_date {
        card.longest_deep_window = format!("{} {}", short_mmdd(d), card.longest_deep_window);
    }
    card.date_label = format!("{} – {}", period.start_date, period.end_date);
    card.period_bars = period.daily_bars.iter()
        .filter(|bar| bar.date <= period.end_date)
        .cloned()
        .collect();
    card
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
    build_focus_card_data_with_rules_in_lang(
        day,
        rhythm,
        rules,
        scope,
        privacy_mode,
        LanguageMode::Auto,
    )
}

/// Language-aware variant of `build_focus_card_data_with_rules`.
/// Uses `Redactor::for_export` so projects marked `sensitive == true` in `rules` are
/// automatically anonymized even when global `privacy_mode == false`, recording the
/// exact count in `FocusCardData.sensitive_redacted_count`.
pub fn build_focus_card_data_with_rules_in_lang(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    rules: &RulesConfig,
    scope: ReportScope,
    privacy_mode: bool,
    lang: LanguageMode,
) -> FocusCardData {
    let mut card = build_unredacted_focus_card_data(day, rhythm, scope, lang);
    apply_card_category_colors(&mut card, rules);
    let mut redactor = Redactor::for_export(privacy_mode, lang, rules);
    if redactor.has_active_redaction() {
        let names: Vec<&str> = day.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(names);
        redactor.redact_focus_card_in_place(&mut card);
    }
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

pub fn format_date_with_weekday_en(date_str: &str) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
        let wk = match d.weekday() {
            chrono::Weekday::Mon => "Mon",
            chrono::Weekday::Tue => "Tue",
            chrono::Weekday::Wed => "Wed",
            chrono::Weekday::Thu => "Thu",
            chrono::Weekday::Fri => "Fri",
            chrono::Weekday::Sat => "Sat",
            chrono::Weekday::Sun => "Sun",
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
    fn project_usage_keeps_both_projects_in_one_app_across_rollups() {
        let d = test_date();
        let t = local_day_start_unix(d);
        let rules = RuleEngine::from_config(Default::default());
        let day = analyze_day(d, &[
            mk_seg(t, 540, 600, "Code.exe", "VS Code", Some("Alpha"), None, SegmentState::Active),
            mk_seg(t, 660, 690, "Code.exe", "VS Code", Some("Beta"), None, SegmentState::Active)
        ], &rules, &Default::default());
        assert_eq!(day.apps[0].usage(Some("Alpha")).0, 3600);
        let days = BTreeMap::from([(d, day)]);
        for scope in [PeriodScope::Week, PeriodScope::Month] {
            let p = compute_period_summary(scope, d, d, &days, &rules);
            assert_eq!(p.apps[0].usage(Some("Beta")).0, 1800);
            assert_eq!(p.apps[0].usage(None).0, 5400);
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

    fn mk_seg_sec(
        day_start: i64,
        start_sec: i64,
        end_sec: i64,
        app: &str,
        name: &str,
        title: &str,
        proj: Option<&str>,
        dom: Option<&str>,
        state: SegmentState,
    ) -> ActivitySegment {
        ActivitySegment {
            v: 1,
            s: day_start + start_sec,
            e: day_start + end_sec,
            app: app.into(),
            name: name.into(),
            title: title.into(),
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

    fn assert_live_matches_day(
        date: NaiveDate,
        segs: &[ActivitySegment],
        engine: &RuleEngine,
        cfg: &CollectorConfig,
        label: &str,
    ) {
        let day = analyze_day(date, segs, engine, cfg);
        let live = compute_live_day_metrics(segs, None, engine, cfg);
        assert_eq!(live.active_secs, day.active_secs, "{label}: active_secs");
        assert_eq!(live.deep_focus_secs, day.deep_focus_secs, "{label}: deep_focus_secs");
        assert_eq!(
            live.longest_deep_secs,
            day.longest_deep.as_ref().map_or(0, |b| b.focus_secs),
            "{label}: longest_deep_secs"
        );
        assert_eq!(live.context_switches, day.context_switches, "{label}: context_switches");
        assert_eq!(live.focus_score, day.focus_score, "{label}: focus_score");
    }

    #[test]
    fn toxic_tail_and_prefix_never_erase_qualifying_deep_block() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // 1. 40m Code followed by 20 alternating 60s WeChat + 10s Code (same component, low total density)
        let mut tail_segs = vec![mk_seg_sec(
            d0,
            32_400,
            34_800,
            "Code.exe",
            "VS Code",
            "main.rs",
            Some("alpha"),
            None,
            SegmentState::Active,
        )];
        let mut cur = 34_800;
        for _ in 0..20 {
            tail_segs.push(mk_seg_sec(
                d0,
                cur,
                cur + 60,
                "WeChat.exe",
                "WeChat",
                "WeChat",
                None,
                None,
                SegmentState::Active,
            ));
            cur += 60;
            tail_segs.push(mk_seg_sec(
                d0,
                cur,
                cur + 10,
                "Code.exe",
                "VS Code",
                "main.rs",
                Some("alpha"),
                None,
                SegmentState::Active,
            ));
            cur += 10;
        }
        let s_tail = analyze_day(date, &tail_segs, &engine, &cfg);
        assert_eq!(s_tail.deep_blocks.len(), 1);
        assert!(
            s_tail.deep_focus_secs >= 2_400,
            "toxic tail must never erase a 40m deep block (got {})",
            s_tail.deep_focus_secs
        );
        assert_live_matches_day(date, &tail_segs, &engine, &cfg, "toxic-tail");

        // 2. Symmetric toxic prefix before a clean 40m Code block
        let mut prefix_segs = Vec::new();
        let mut pcur = 32_400;
        for _ in 0..20 {
            prefix_segs.push(mk_seg_sec(
                d0,
                pcur,
                pcur + 10,
                "Code.exe",
                "VS Code",
                "main.rs",
                Some("alpha"),
                None,
                SegmentState::Active,
            ));
            pcur += 10;
            prefix_segs.push(mk_seg_sec(
                d0,
                pcur,
                pcur + 60,
                "WeChat.exe",
                "WeChat",
                "WeChat",
                None,
                None,
                SegmentState::Active,
            ));
            pcur += 60;
        }
        prefix_segs.push(mk_seg_sec(
            d0,
            pcur,
            pcur + 2_400,
            "Code.exe",
            "VS Code",
            "main.rs",
            Some("alpha"),
            None,
            SegmentState::Active,
        ));
        let s_pref = analyze_day(date, &prefix_segs, &engine, &cfg);
        assert_eq!(s_pref.deep_blocks.len(), 1);
        assert!(
            s_pref.deep_focus_secs >= 2_400,
            "toxic prefix must never erase a 40m deep block (got {})",
            s_pref.deep_focus_secs
        );
        assert_live_matches_day(date, &prefix_segs, &engine, &cfg, "toxic-prefix");
    }

    #[test]
    fn same_context_distinguishes_browser_sites_and_distraction_flags() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // Code(10m) -> Edge docs.rs (10m companion) -> Edge zhihu.com (10m distraction in same ResearchWeb category)
        let segs = vec![
            mk_seg_sec(
                d0,
                31_800,
                32_400,
                "Code.exe",
                "VS Code",
                "main.rs",
                Some("alpha"),
                None,
                SegmentState::Active,
            ),
            mk_seg_sec(
                d0,
                32_400,
                33_000,
                "msedge.exe",
                "Edge",
                "tokio - Rust - docs.rs",
                None,
                Some("docs.rs"),
                SegmentState::Active,
            ),
            mk_seg_sec(
                d0,
                33_000,
                33_600,
                "msedge.exe",
                "Edge",
                "知乎 - 有问题，就会有答案",
                None,
                Some("zhihu.com"),
                SegmentState::Active,
            ),
        ];
        let s = analyze_day(date, &segs, &engine, &cfg);
        assert_eq!(s.context_switches, 1, "docs.rs -> zhihu.com must not be SameContext");
        assert_eq!(s.focus_interruptions, 1, "docs.rs -> zhihu.com must count as interruption");
        assert_eq!(s.avg_focus_span_secs, 1_200, "zhihu.com must not be added to focus span");
        assert_live_matches_day(date, &segs, &engine, &cfg, "docs-to-zhihu");

        // Edge meet.google.com (MediaMeeting neutral) -> Edge bilibili.com (MediaMeeting distraction)
        let segs2 = vec![
            mk_seg_sec(
                d0,
                36_000,
                36_600,
                "msedge.exe",
                "Edge",
                "Weekly Sync - meet.google.com",
                None,
                Some("meet.google.com"),
                SegmentState::Active,
            ),
            mk_seg_sec(
                d0,
                36_600,
                37_200,
                "msedge.exe",
                "Edge",
                "Bilibili Video",
                None,
                Some("bilibili.com"),
                SegmentState::Active,
            ),
        ];
        let s2 = analyze_day(date, &segs2, &engine, &cfg);
        assert_eq!(s2.context_switches, 1, "meet -> bilibili must not be SameContext");
        assert_live_matches_day(date, &segs2, &engine, &cfg, "meet-to-bilibili");
    }

    #[test]
    fn neutral_detour_interruption_away_reset_and_repeated_grace_charging() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // 1. Code(30m) -> Explorer(15s, neutral) -> WeChat(20s, distraction) -> Code(10m)
        // Total detour = 35s <= 90s: bridged under Policy 1, interruption fires on Explorer->WeChat,
        // interruption_count counts 1 contiguous detour run, and neither Explorer nor WeChat enters hourly_deep_secs.
        let segs = vec![
            mk_seg_sec(d0, 32_400, 34_200, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 34_200, 34_215, "explorer.exe", "Explorer", "Downloads", None, None, SegmentState::Active),
            mk_seg_sec(d0, 34_215, 34_235, "WeChat.exe", "WeChat", "WeChat", None, None, SegmentState::Active),
            mk_seg_sec(d0, 34_235, 34_835, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
        ];
        let s = analyze_day(date, &segs, &engine, &cfg);
        assert_eq!(s.focus_interruptions, 1, "brief neutral detour into distraction must count interruption");
        assert_eq!(s.deep_blocks.len(), 1);
        assert_eq!(s.deep_blocks[0].focus_secs, 2_400);
        assert_eq!(s.deep_blocks[0].interruption_count, 1, "contiguous detour counts as 1 event, not 2 segments");
        assert_eq!(s.hourly_deep_secs.iter().sum::<u32>(), 2_400);
        assert_eq!(s.avg_focus_span_secs, 2_400);
        assert_live_matches_day(date, &segs, &engine, &cfg, "neutral-detour-interruption");

        // 2. 75s Locked (> 60s away grace) clears prev_active:
        // unlock -> WeChat is NOT an interruption; unlock -> Code restores in_deep_context so Code->docs.rs is exempted.
        let segs_unlock_wc = vec![
            mk_seg_sec(d0, 32_400, 33_000, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 33_000, 33_075, "LockApp.exe", "Locked", "", None, None, SegmentState::Locked),
            mk_seg_sec(d0, 33_075, 33_135, "WeChat.exe", "WeChat", "WeChat", None, None, SegmentState::Active),
        ];
        let s_wc = analyze_day(date, &segs_unlock_wc, &engine, &cfg);
        assert_eq!(s_wc.focus_interruptions, 0, "unlocking after >60s away into WeChat is not an interruption");

        let segs_unlock_code = vec![
            mk_seg_sec(d0, 32_400, 33_000, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 33_000, 33_075, "LockApp.exe", "Locked", "", None, None, SegmentState::Locked),
            mk_seg_sec(d0, 33_075, 33_675, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 33_675, 33_975, "msedge.exe", "Edge", "docs.rs", None, Some("docs.rs"), SegmentState::Active),
        ];
        let s_code = analyze_day(date, &segs_unlock_code, &engine, &cfg);
        assert_eq!(s_code.context_switches, 0);
        assert_eq!(s_code.intra_project_hops, 1, "returning to Code after away must restore in_deep_context");

        // 3. Repeated SameContext neutral segments inside grace keep charging grace (50s + 50s = 100s > 90s -> splits!)
        let segs_rep = vec![
            mk_seg_sec(d0, 32_400, 34_200, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 34_200, 34_250, "explorer.exe", "Explorer", "Dir1", None, None, SegmentState::Active),
            mk_seg_sec(d0, 34_250, 34_300, "explorer.exe", "Explorer", "Dir2", None, None, SegmentState::Active),
            mk_seg_sec(d0, 34_300, 36_100, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
        ];
        let s_rep = analyze_day(date, &segs_rep, &engine, &cfg);
        assert_eq!(s_rep.deep_blocks.len(), 2, "50s+50s=100s > 90s must split deep blocks");
        assert_eq!(s_rep.avg_focus_span_secs, 1_800, "50s+50s=100s > 90s must split avg_focus_span");
        assert_live_matches_day(date, &segs_rep, &engine, &cfg, "repeated-same-context-grace");
    }

    #[test]
    fn single_bucket_grace_policy1_and_policy2_cross_project_continuity() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // 1. Single-bucket grace: 60s Locked + 60s WeChat = 120s > 90s -> splits (neither 20m side hits 25m)
        let split_segs = vec![
            mk_seg_sec(d0, 32_400, 33_600, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 33_600, 33_660, "LockApp.exe", "Locked", "", None, None, SegmentState::Locked),
            mk_seg_sec(d0, 33_660, 33_720, "WeChat.exe", "WeChat", "WeChat", None, None, SegmentState::Active),
            mk_seg_sec(d0, 33_720, 34_920, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
        ];
        let s_split = analyze_day(date, &split_segs, &engine, &cfg);
        assert!(s_split.deep_blocks.is_empty(), "60s away + 60s distraction = 120s > 90s must split");
        assert_eq!(s_split.avg_focus_span_secs, 1_200);
        assert_live_matches_day(date, &split_segs, &engine, &cfg, "single-bucket-split");

        // 2. Single-bucket grace: 30s Locked + 60s WeChat = 90s <= 90s -> bridges under Policy 1!
        let bridge_segs = vec![
            mk_seg_sec(d0, 32_400, 33_600, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 33_600, 33_630, "LockApp.exe", "Locked", "", None, None, SegmentState::Locked),
            mk_seg_sec(d0, 33_630, 33_690, "WeChat.exe", "WeChat", "WeChat", None, None, SegmentState::Active),
            mk_seg_sec(d0, 33_690, 34_890, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
        ];
        let s_bridge = analyze_day(date, &bridge_segs, &engine, &cfg);
        assert_eq!(s_bridge.deep_blocks.len(), 1);
        assert_eq!(s_bridge.deep_focus_secs, 2_400);
        assert_eq!(s_bridge.focus_interruptions, 1);
        assert_eq!(s_bridge.avg_focus_span_secs, 2_400, "Policy 1 bridges brief <=90s distraction");
        assert_live_matches_day(date, &bridge_segs, &engine, &cfg, "single-bucket-bridge");

        // 3. Policy 2: cross-project deep work stays one continuous span + companion credited keeps
        // `deep_focus_secs <= focus_work_secs <= active_secs`.
        let cross_proj = vec![
            mk_seg_sec(d0, 32_400, 33_300, "Code.exe", "VS Code", "a.rs", Some("proj-a"), None, SegmentState::Active),
            mk_seg_sec(d0, 33_300, 34_200, "Code.exe", "VS Code", "b.rs", Some("proj-b"), None, SegmentState::Active),
            mk_seg_sec(d0, 34_200, 34_500, "msedge.exe", "Edge", "Claude", None, Some("claude.ai"), SegmentState::Active),
        ];
        let s_cross = analyze_day(date, &cross_proj, &engine, &cfg);
        assert_eq!(s_cross.deep_blocks.len(), 1, "Policy 2 merges cross-project deep work into 1 block");
        assert_eq!(s_cross.deep_focus_secs, 2_100);
        assert_eq!(s_cross.longest_deep.as_ref().unwrap().focus_secs, 2_100);
        assert_eq!(s_cross.avg_focus_span_secs, 2_100);
        assert_eq!(s_cross.context_switches, 1, "project switch is still counted in context_switches");
        assert_eq!(s_cross.focus_interruptions, 0);
        assert!(s_cross.deep_focus_secs <= s_cross.focus_work_secs);
        assert!(s_cross.focus_work_secs <= s_cross.active_secs);
        assert_live_matches_day(date, &cross_proj, &engine, &cfg, "policy2-cross-project");
    }

    #[test]
    fn companion_guardrails_prevent_fabrication_and_non_browser_false_positives() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // 1. 2s Code + 60m Gemini must NOT fabricate a Deep Focus block (<50% core deep)
        let fake_segs = vec![
            mk_seg_sec(d0, 32_400, 32_402, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 32_402, 36_002, "msedge.exe", "Edge", "Gemini", None, Some("gemini.google.com"), SegmentState::Active),
        ];
        let s_fake = analyze_day(date, &fake_segs, &engine, &cfg);
        assert_eq!(s_fake.deep_focus_secs, 0);
        assert!(s_fake.deep_blocks.is_empty());
        assert_live_matches_day(date, &fake_segs, &engine, &cfg, "2s-code-60m-gemini");

        // 2. Non-browser windows containing site keywords in title must NOT trigger web-domain
        // inference or companion rules (Notepad "GitHub", VS Code "bilibili_api.rs", WeChat "GitHub 群")
        let notepad_segs = vec![
            mk_seg_sec(d0, 32_400, 33_600, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 33_600, 34_200, "notepad.exe", "Notepad", "GitHub release notes.txt", None, None, SegmentState::Active),
        ];
        let s_np = analyze_day(date, &notepad_segs, &engine, &cfg);
        assert_eq!(s_np.deep_focus_secs, 0);
        assert!(s_np.deep_blocks.is_empty());

        let code_bili = mk_seg_sec(d0, 32_400, 34_200, "Code.exe", "VS Code", "bilibili_api.rs - alpha", Some("alpha"), None, SegmentState::Active);
        let cls_code = engine.classify(&code_bili);
        assert_eq!(cls_code.category, Category::Engineering);
        assert!(!cls_code.is_distraction, "VS Code editing bilibili_api.rs must not be misclassified as bilibili.com");

        let wechat_gh = mk_seg_sec(d0, 34_200, 34_500, "WeChat.exe", "WeChat", "GitHub 讨论群", None, None, SegmentState::Active);
        let cls_wc = engine.classify(&wechat_gh);
        assert_eq!(cls_wc.category, Category::CommsChat);
        assert!(cls_wc.is_distraction, "WeChat group named GitHub must stay a distraction");

        // 3. User-downgraded github.com (Uncategorized / Neutral) must NOT keep earning deep time as companion
        let mut rcfg = crate::rules::default_rules_config();
        rcfg.rules.insert(
            0,
            crate::model::MatchRule {
                id: "downgrade-github".into(),
                priority: 200,
                enabled: true,
                builtin: false,
                match_app: Vec::new(),
                match_domain: vec!["github.com".into()],
                match_title_contains: Vec::new(),
                exclude_app: Vec::new(),
                exclude_domain: Vec::new(),
                exclude_title_contains: Vec::new(),
                assign_category: Category::Uncategorized,
                category_id: Some("uncategorized".into()),
                assign_project: None,
                mark_distraction: Some(false),
            },
        );
        let downgraded_engine = RuleEngine::from_config(rcfg);
        let gh_segs = vec![
            mk_seg_sec(d0, 32_400, 33_600, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d0, 33_600, 34_200, "msedge.exe", "Edge", "GitHub", None, Some("github.com"), SegmentState::Active),
        ];
        let s_gh = analyze_day(date, &gh_segs, &downgraded_engine, &cfg);
        assert_eq!(s_gh.deep_focus_secs, 0, "user-downgraded github.com must not earn companion deep focus");
    }

    #[test]
    fn cross_midnight_clamping_and_timeline_switch_half_open_boundaries() {
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        let d2_start = local_day_start_unix(d2);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // Unsplit cross-midnight segment (23:30 prev day .. 00:20 d2) must clamp to 20m on d2
        let cross_segs = vec![ActivitySegment {
            v: 1,
            s: d2_start - 1_800,
            e: d2_start + 1_200,
            app: "Code.exe".into(),
            name: "VS Code".into(),
            title: "main.rs".into(),
            proj: Some("daydial".into()),
            dom: None,
            src: None,
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
        }];
        let s_cross = analyze_day(d2, &cross_segs, &engine, &cfg);
        assert_eq!(s_cross.active_secs, 1_200, "cross-midnight segment must clamp to day bounds");
        assert_eq!(s_cross.deep_focus_secs, 0, "20m clamped segment must not qualify as 25m deep block");

        // Half-open [start_sod, end_sod) attribution avoids double-counting boundary switch ticks
        let boundary_segs = vec![
            mk_seg_sec(d2_start, 32_400, 33_000, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
            mk_seg_sec(d2_start, 33_000, 33_300, "WeChat.exe", "WeChat", "WeChat", None, None, SegmentState::Active),
            mk_seg_sec(d2_start, 33_300, 33_900, "Code.exe", "VS Code", "a.rs", Some("p"), None, SegmentState::Active),
        ];
        let s_b = analyze_day(d2, &boundary_segs, &engine, &cfg);
        let total_block_switches: u32 = s_b.timeline.iter().map(|b| b.switches_inside as u32).sum();
        assert_eq!(
            total_block_switches,
            s_b.switch_ticks.len() as u32,
            "boundary switch ticks must be counted exactly once across timeline blocks"
        );
    }

    #[test]
    fn adjacent_manual_offline_entries_stay_separate_so_each_can_be_undone() {
        let dir = std::env::temp_dir().join(format!(
            "daydial-analytics-manual-sep-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = crate::storage::DataStore::open(crate::storage::DataDir::resolve(
            Some(dir.clone()),
            false,
        ));
        let date = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(date);

        let a1 = crate::model::DayAnnotation::OfflineActivity {
            v: 1,
            id: "off-a".into(),
            s: d0 + 36_000,
            e: d0 + 37_800,
            title: "白板讨论".into(),
            category: Category::MediaMeeting,
            category_id: Some("media_meeting".into()),
            project: Some("daydial".into()),
            note: None,
            created_at: d0 + 37_801,
        };
        let a2 = crate::model::DayAnnotation::OfflineActivity {
            v: 1,
            id: "off-b".into(),
            s: d0 + 37_800,
            e: d0 + 39_600,
            title: "客户电话".into(),
            category: Category::MediaMeeting,
            category_id: Some("media_meeting".into()),
            project: Some("daydial".into()),
            note: None,
            created_at: d0 + 39_601,
        };
        store.append_day_annotation(date, &a1).unwrap();
        store.append_day_annotation(date, &a2).unwrap();

        let segs = store.read_day_segments_effective(date).unwrap();
        let summary = analyze_day(date, &segs, &RuleEngine::with_builtins(), &CollectorConfig::default());
        let manual_blocks: Vec<_> = summary.timeline.iter().filter(|b| b.is_manual).collect();
        assert_eq!(manual_blocks.len(), 2, "adjacent manual offline entries must not merge");
        assert_eq!(manual_blocks[0].title_sample, "白板讨论");
        assert_eq!(manual_blocks[1].title_sample, "客户电话");

        // Undoing the second timeline block succeeds and preserves the first intact
        store
            .undo_offline(date, manual_blocks[1].start_unix, manual_blocks[1].end_unix)
            .expect("second manual block must undo cleanly");
        let after = store.read_day_segments_effective(date).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].title, "白板讨论");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn focus_card_in_en_lang_emits_english_aliases_and_preserves_them_in_svg() {
        let day = DaySummary {
            date: "2026-12-12".into(),
            active_secs: 3600,
            deep_focus_secs: 2400,
            projects: vec![ProjectBreakdown {
                name: "secret-client".into(),
                category: Category::Engineering,
                category_id: Some("engineering".into()),
                total_secs: 3600,
                deep_secs: 2400,
                share_pct: 100,
                switches: 0,
                sources: vec!["VS Code".into()],
                sensitive: false,
            }],
            ..DaySummary::default()
        };
        let card = build_focus_card_data_in_lang(
            &day,
            &RhythmSummary::default(),
            ReportScope::Daily,
            true,
            LanguageMode::En,
        );
        assert!(card.redacted);
        assert_eq!(card.top_projects[0].0, "Project Alpha");
        let svg = crate::card_svg::render_focus_card_svg(&card, crate::model::ThemeMode::Obsidian);
        assert!(svg.contains("Project Alpha"));
        assert!(!svg.contains("secret-client"));
        assert!(!svg.contains("项目 A"));
    }

    #[test]
    fn discovered_project_cross_app_title_fallback_recovers_2026_12_12_daydial_scenario() {
        // Reproduces the 2026-12-12 root cause: `rules.json` has empty `projects`/`project_aliases`,
        // Brave discovered `daydial` from GitHub, while Windows Terminal / Brave forum / Explorer
        // had `proj: None` with titles containing `DayDial`.
        let date = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins(); // empty projects & project_aliases!
        let cfg = CollectorConfig::default();

        let segs = vec![
            ActivitySegment {
                v: 1,
                s: d0 + 9 * 3600,
                e: d0 + 9 * 3600 + 656, // 10m56s from GitHub
                app: "brave.exe".into(),
                name: "Brave".into(),
                title: "Yanagi42/daydial - GitHub".into(),
                proj: Some("daydial".into()),
                dom: Some("github.com".into()),
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
            ActivitySegment {
                v: 1,
                s: d0 + 10 * 3600,
                e: d0 + 10 * 3600 + 2572, // 42m52s terminal CJK+ASCII title
                app: "windowsterminal.exe".into(),
                name: "Windows Terminal".into(),
                title: "DayDial专注时间统计复盘".into(),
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
                s: d0 + 11 * 3600,
                e: d0 + 11 * 3600 + 239, // 3m59s terminal with Braille spinner + workspace
                app: "windowsterminal.exe".into(),
                name: "Windows Terminal".into(),
                title: "⠋ 检查 daydial 项目缺陷 | agent-home".into(),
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
                s: d0 + 12 * 3600,
                e: d0 + 12 * 3600 + 323, // 5m23s Brave forum post
                app: "brave.exe".into(),
                name: "Brave".into(),
                title: "【开源】DayDial: 轻量本地专注统计 - LINUX DO".into(),
                proj: None,
                dom: Some("linux.do".into()),
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
            ActivitySegment {
                v: 1,
                s: d0 + 13 * 3600,
                e: d0 + 13 * 3600 + 6, // 6s Explorer folder
                app: "explorer.exe".into(),
                name: "Explorer".into(),
                title: "daydial-launch-posts - 文件资源管理器".into(),
                proj: None,
                dom: None,
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
            // Stopword/unrelated segment must NOT steal attribution
            ActivitySegment {
                v: 1,
                s: d0 + 14 * 3600,
                e: d0 + 14 * 3600 + 600,
                app: "windowsterminal.exe".into(),
                name: "Windows Terminal".into(),
                title: "PowerShell — agent-home".into(),
                proj: None,
                dom: None,
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
        ];

        let summary = analyze_day(date, &segs, &engine, &cfg);
        let daydial = summary
            .projects
            .iter()
            .find(|p| p.name == "daydial")
            .expect("daydial project must be present");
        // 656 + 2572 + 239 + 323 + 6 = 3796s (1h 03m 16s!)
        assert_eq!(daydial.total_secs, 3796);
    }

    #[test]
    fn segment_override_project_beats_match_rule_and_focus_session_never_double_counts() {
        let date = test_date();
        let d0 = local_day_start_unix(date);
        let mut rules_cfg = crate::rules::default_rules_config();
        rules_cfg.rules.push(crate::model::MatchRule {
            id: "usr-force-proj".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["Code.exe".into()],
            match_domain: vec![],
            match_title_contains: vec!["override-me".into()],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("rule-proj".into()),
            mark_distraction: Some(false),
        });
        let engine = RuleEngine::from_config(rules_cfg);
        let cfg = CollectorConfig::default();

        let segs = vec![
            ActivitySegment {
                v: 1,
                s: d0 + 3600,
                e: d0 + 5400, // 30m
                app: "Code.exe".into(),
                name: "VS Code".into(),
                title: "override-me.rs".into(),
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
                s: d0 + 5400,
                e: d0 + 7200, // 30m
                app: "Code.exe".into(),
                name: "VS Code".into(),
                title: "override-me.rs".into(),
                proj: None,
                dom: None,
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
        ];

        let anns = vec![
            // First 30m: override project to `manual-proj` (must beat MatchRule.assign_project!)
            DayAnnotation::SegmentOverride {
                v: 1,
                s: d0 + 3600,
                e: d0 + 5400,
                category: None,
                category_id: None,
                project: Some("manual-proj".into()),
                note: None,
                updated_at: d0 + 7300,
            },
            // Second 30m: explicit clear `Some("")` (must remove `rule-proj` completely!)
            DayAnnotation::SegmentOverride {
                v: 1,
                s: d0 + 5400,
                e: d0 + 7200,
                category: None,
                category_id: None,
                project: Some(String::new()),
                note: None,
                updated_at: d0 + 7301,
            },
            // Focus session overlapping the active work: must NOT add to `active_secs`!
            DayAnnotation::FocusSession {
                v: 1,
                id: "fs-1".into(),
                s: d0 + 3600,
                e: d0 + 5100,
                planned_secs: 1500,
                actual_secs: 1500,
                distractions: 1,
                completed: true,
                project: Some("manual-proj".into()),
            },
        ];

        let summary = analyze_day_with_overrides(date, &segs, &anns, &engine, &cfg);
        assert_eq!(summary.active_secs, 3600, "FocusSession must never double-count active_secs");
        assert_eq!(summary.projects.len(), 1);
        assert_eq!(summary.projects[0].name, "manual-proj");
        assert_eq!(summary.projects[0].total_secs, 1800);
        assert_eq!(summary.focus_sessions.completed_rounds, 1);
        assert_eq!(summary.focus_sessions.total_planned_secs, 1500);
        assert_eq!(summary.focus_sessions.total_distractions, 1);
    }

    #[test]
    fn build_today_insight_computes_deltas_and_respects_redactor() {
        let day = DaySummary {
            date: "2026-12-12".into(),
            active_secs: 20_000,
            deep_focus_secs: 12_000,
            prev_day_deep_secs: Some(10_200), // +30m vs yesterday
            longest_deep: Some(DeepFocusBlock {
                start_ts: 0,
                end_ts: 4200,
                start_sod: 36_000,
                end_sod: 40_200,
                focus_secs: 4200,
                total_span_secs: 4200,
                primary_project: Some("top-secret-proj".into()),
                primary_category: Category::Engineering,
                interruption_count: 0,
            }),
            projects: vec![ProjectBreakdown {
                name: "top-secret-proj".into(),
                category: Category::Engineering,
                category_id: Some("engineering".into()),
                total_secs: 14_000,
                deep_secs: 12_000,
                share_pct: 70,
                switches: 2,
                sources: vec!["VS Code".into()],
                sensitive: true,
            }],
            ..DaySummary::default()
        };

        let mut r_open = Redactor::new(false, LanguageMode::Zh);
        let ins_open = build_today_insight(&day, &RhythmSummary::default(), None, LanguageMode::Zh, &mut r_open);
        assert!(ins_open.is_positive);
        assert_eq!(ins_open.deep_delta_label.as_deref(), Some("较昨日 +30m"));
        assert!(ins_open.headline.contains("top-secret-proj"));

        let mut r_priv = Redactor::new(true, LanguageMode::En);
        let ins_priv = build_today_insight(&day, &RhythmSummary::default(), None, LanguageMode::En, &mut r_priv);
        assert!(ins_priv.is_positive);
        assert_eq!(ins_priv.deep_delta_label.as_deref(), Some("+30m vs yesterday"));
        assert!(ins_priv.headline.contains("Project Alpha"));
        assert!(!ins_priv.headline.contains("top-secret-proj"));
    }

    #[test]
    fn effective_segments_with_overrides_preserves_sensitive_override_and_clear_over_rules_in_csv() {
        use crate::model::{MatchRule, ProjectMeta};
        use crate::report::export_segments_csv_with_rules;
        use crate::rules::default_rules_config;

        let date = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(date);

        let mut rules_cfg = default_rules_config();
        rules_cfg.projects.push(ProjectMeta {
            name: "PublicWorkspace".into(),
            category: Category::Engineering,
            category_id: None,
            sensitive: false,
            aliases: vec!["public-ws".into()],
        });
        rules_cfg.projects.push(ProjectMeta {
            name: "SecretAcquisition".into(),
            category: Category::Engineering,
            category_id: None,
            sensitive: true,
            aliases: vec!["secret-acq".into()],
        });
        // High-priority rule assigning all Code.exe activity to non-sensitive `PublicWorkspace`
        rules_cfg.rules.push(MatchRule {
            id: "usr-code-public".into(),
            priority: 500,
            enabled: true,
            builtin: false,
            match_app: vec!["Code.exe".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            assign_category: Category::Engineering,
            category_id: None,
            assign_project: Some("PublicWorkspace".into()),
            mark_distraction: Some(false),
        });
        let engine = RuleEngine::from_config(rules_cfg.clone());

        let raw = vec![
            ActivitySegment {
                v: 1,
                s: d0 + 3600,
                e: d0 + 5400,
                app: "Code.exe".into(),
                name: "VS Code".into(),
                title: "TermSheet_Confidential.md - PublicWorkspace - Visual Studio Code".into(),
                proj: Some("PublicWorkspace".into()),
                dom: Some("dealroom.secret-corp.internal".into()),
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
            ActivitySegment {
                v: 1,
                s: d0 + 5400,
                e: d0 + 7200,
                app: "Code.exe".into(),
                name: "VS Code".into(),
                title: "notes - public-ws - Visual Studio Code".into(),
                proj: Some("PublicWorkspace".into()),
                dom: None,
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            },
        ];

        let anns = vec![
            // Reassign first segment to sensitive project (alias) + confidential note WITHOUT category override
            DayAnnotation::SegmentOverride {
                v: 1,
                s: d0 + 3600,
                e: d0 + 5400,
                category: None,
                category_id: None,
                project: Some("secret-acq".into()),
                note: Some("Signed NDA valuation table".into()),
                updated_at: d0 + 8000,
            },
            // Explicitly clear project on second segment (must not resurrect rule or title alias)
            DayAnnotation::SegmentOverride {
                v: 1,
                s: d0 + 5400,
                e: d0 + 7200,
                category: None,
                category_id: None,
                project: Some(String::new()),
                note: None,
                updated_at: d0 + 8001,
            },
        ];

        let eff = effective_segments_with_overrides(date, &raw, &anns, &engine);
        assert_eq!(eff.len(), 2);
        assert_eq!(eff[0].proj.as_deref(), Some("SecretAcquisition"));
        assert_eq!(eff[1].proj.as_deref(), Some(""));

        let mut redactor = Redactor::for_export(false, LanguageMode::En, &rules_cfg);
        let csv = export_segments_csv_with_rules(&eff, &engine, &mut redactor);
        assert!(csv.contains("Project Alpha"), "expected redacted sensitive project label:\n{csv}");
        for secret in [
            "SecretAcquisition",
            "secret-acq",
            "TermSheet_Confidential",
            "dealroom.secret-corp.internal",
            "Signed NDA valuation table",
        ] {
            assert!(
                !csv.to_lowercase().contains(&secret.to_lowercase()),
                "CSV leaked sensitive token `{secret}`:\n{csv}"
            );
        }
        // Second row had project explicitly cleared -> empty project column, not PublicWorkspace
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(
            !lines[2].contains(",PublicWorkspace,"),
            "explicitly cleared project must not resurrect rule/alias project: {}",
            lines[2]
        );
    }

    #[test]
    fn legacy_non_media_passive_media_segments_heal_to_active_deep_focus_with_tracker_parity() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(date);
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // Simulate pre-v0.4 collector background-audio leak chopping a 35-minute Windows Terminal
        // coding stretch into alternating Active and PassiveMedia chunks.
        let segs = vec![
            mk_seg(d0, 600, 608, "WindowsTerminal.exe", "Windows Terminal", Some("daydial"), None, SegmentState::Active),
            mk_seg(d0, 608, 616, "WindowsTerminal.exe", "Windows Terminal", Some("daydial"), None, SegmentState::PassiveMedia),
            mk_seg(d0, 616, 625, "WindowsTerminal.exe", "Windows Terminal", Some("daydial"), None, SegmentState::Active),
            mk_seg(d0, 625, 635, "WindowsTerminal.exe", "Windows Terminal", Some("daydial"), None, SegmentState::PassiveMedia),
        ];

        let summary = analyze_day(date, &segs, &engine, &cfg);
        assert_eq!(summary.deep_focus_secs, 35 * 60);
        assert_eq!(summary.passive_media_secs, 0);
        assert_eq!(summary.deep_blocks.len(), 1);
        assert_eq!(summary.timeline.len(), 1, "healed adjacent terminal segments should coalesce cleanly");
        assert!(summary.timeline[0].is_deep_focus);
        assert_eq!(summary.timeline[0].state, SegmentState::Active);

        let mut tracker = LiveMetricsTracker::new();
        tracker.rebuild(&segs[..3], &engine);
        let live = tracker.evaluate(Some(&segs[3]), None, &engine, &cfg);
        assert_eq!(live.deep_focus_secs, summary.deep_focus_secs);
        assert_eq!(live.longest_deep_secs, 35 * 60);
        assert!(live.current_in_deep_block);
    }
}
