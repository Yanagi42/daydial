//! Reusable DayDial Direct2D instrument widgets, shared formatting helpers, hit-test registry,
//! `PanelUiState`, Floating Category Picker Popover, and the unified 3:2 Shareable Focus Card
//! renderer (shared by View 4 live preview and 3× `1440×960` WIC PNG export).

use std::f32::consts::PI;
use std::time::Instant;

use chrono::{Datelike, NaiveDate};
use daydial_core::analytics::{build_focus_card_data_with_rules, period_date_range};
use daydial_core::model::{
    CapsuleDisplayMode, Category, DashboardSnapshot, DashboardTab, FocusCardData, FocusRole,
    PeriodScope, ReportScope, ReportVerbosity, SearchHit, ThemeMode,
};
use daydial_core::rules::default_categories;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    draw_arc_rad, draw_dashed_line, draw_line, draw_ring_gauge, draw_round_line, draw_text,
    fill_circle, fill_rect, fill_round_rect, hit_rect, pop_clip, push_clip, rect_f, snap_half,
    stroke_circle, stroke_round_rect, with_solid_brush, D2DFactories, DashFonts, Fonts,
};
use crate::theme::{ColorF, Theme};

// ============================================================================
// Shared Bilingual Tabular Formatters
// ============================================================================

/// Tabular duration string: `"6h 42m"`, `"47m"`, `"<1m"`, `"0m"`.
pub fn fmt_duration(secs: u32) -> String {
    if secs == 0 {
        return "0m".to_string();
    }
    if secs < 60 {
        return "<1m".to_string();
    }
    let total_mins = (secs + 30) / 60;
    let h = total_mins / 60;
    let m = total_mins % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}m")
    }
}

/// Compact badge duration used on timeline deep-focus brackets (`"87m"` under 100m, else `"1h 42m"`).
pub fn fmt_duration_badge(secs: u32) -> String {
    let mins = (secs + 30) / 60;
    if mins < 100 {
        format!("{mins}m")
    } else {
        format!("{}h {:02}m", mins / 60, mins % 60)
    }
}

/// Seconds-of-day `[0..86400]` -> `"HH:MM"`.
pub fn fmt_sod_hhmm(sod: u32) -> String {
    let clamped = sod.min(86_399);
    let h = clamped / 3600;
    let m = (clamped % 3600) / 60;
    format!("{h:02}:{m:02}")
}

/// Time window formatted with en-dash (`"10:15–11:42"`).
pub fn fmt_sod_range(start_sod: u32, end_sod: u32) -> String {
    format!("{}–{}", fmt_sod_hhmm(start_sod), fmt_sod_hhmm(end_sod))
}

pub fn fmt_weekday_zh(date_str: &str) -> &'static str {
    let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
        return "";
    };
    match d.weekday() {
        chrono::Weekday::Mon => "周一",
        chrono::Weekday::Tue => "周二",
        chrono::Weekday::Wed => "周三",
        chrono::Weekday::Thu => "周四",
        chrono::Weekday::Fri => "周五",
        chrono::Weekday::Sat => "周六",
        chrono::Weekday::Sun => "周日",
    }
}

/// Date navigator label: `"今日 · 12月1日"`, `"昨日 · 11月30日"`, or `"11月28日 · 周五"`.
pub fn fmt_date_nav_zh(date_str: &str, today_str: &str) -> String {
    let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
        return date_str.to_string();
    };
    let md = format!("{}月{}日", d.month(), d.day());
    if let Ok(today) = NaiveDate::parse_from_str(today_str, "%Y-%m-%d") {
        let diff = today.signed_duration_since(d).num_days();
        if diff == 0 {
            return format!("今日 · {md}");
        } else if diff == 1 {
            return format!("昨日 · {md}");
        }
    }
    format!("{md} · {}", fmt_weekday_zh(date_str))
}

/// Period-aware Date Navigator label (`Day` -> `"今日 · 12月1日"`, `Week` -> `"11月30日–12月1日"`
/// or compact `"11/30–12/01"` at narrow widths, `Month` -> `"2026年12月"`).
pub fn fmt_period_nav_zh(
    scope: PeriodScope,
    date_str: &str,
    today_str: &str,
    compact: bool,
) -> String {
    match scope {
        PeriodScope::Day => fmt_date_nav_zh(date_str, today_str),
        PeriodScope::Week => {
            let Ok(anchor) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
                return date_str.to_string();
            };
            let today = NaiveDate::parse_from_str(today_str, "%Y-%m-%d").unwrap_or(anchor);
            let (s, e) = period_date_range(PeriodScope::Week, anchor, today);
            if compact {
                format!("{:02}/{:02}–{:02}/{:02}", s.month(), s.day(), e.month(), e.day())
            } else if s.month() == e.month() {
                format!("{}月{}日–{}日", s.month(), s.day(), e.day())
            } else {
                format!("{}月{}日–{}月{}日", s.month(), s.day(), e.month(), e.day())
            }
        }
        PeriodScope::Month => {
            let Ok(anchor) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
                return date_str.to_string();
            };
            format!("{}年{}月", anchor.year(), anchor.month())
        }
        PeriodScope::Custom => date_str.to_string(),
    }
}

/// Concise Focus Quality grade label (`docs/DESIGN.md` Section 4.3).
pub const fn focus_grade_zh(score: u8) -> &'static str {
    if score >= 80 {
        "高度专注"
    } else if score >= 65 {
        "稳健推进"
    } else if score >= 45 {
        "轻度碎片"
    } else {
        "频繁打断"
    }
}

/// Builds a `FocusCardData` snapshot for View 4 preview & PNG/SVG export via `daydial-core`'s
/// unified `build_focus_card_data_with_rules` (populating custom category swatches & applying
/// zero-leak `Redactor` when `privacy_mode` is true).
pub fn build_focus_card_data(
    snapshot: &DashboardSnapshot,
    scope: ReportScope,
    privacy_mode: bool,
) -> FocusCardData {
    build_focus_card_data_with_rules(
        &snapshot.day,
        &snapshot.rhythm,
        &snapshot.rules,
        scope,
        privacy_mode,
    )
}

// ============================================================================
// Category Picker & View 3 Mode Types
// ============================================================================

/// Right-hand sub-tab inside View 3 (`项目与规则`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectsRightMode {
    #[default]
    Rules,
    Categories,
}

/// Bottom-left settings card sub-tab inside View 3 (`采集设置` | `浮条与提醒`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsCardMode {
    #[default]
    Collector,
    Capsule,
}

/// Semantic target for the unified Floating Category Picker Popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CategoryPickerTarget {
    TodayApp {
        app_exe: String,
        domain: Option<String>,
        display_name: String,
    },
    /// Non-destructive per-segment override targeting `[start_unix, end_unix)` on `date`.
    Segment {
        date: String,
        start_unix: i64,
        end_unix: i64,
        label: String,
    },
    Project(String),
    Rule(String),
}

/// Which surface currently owns the panel's single native Win32 `EDIT` control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineEditKind {
    Rule,
    Category,
    Search,
    OfflineLog,
    SegmentNote,
}

/// Active Floating Category Picker Popover state anchored to a clicked category pill.
#[derive(Debug, Clone, PartialEq)]
pub struct CategoryPickerState {
    pub target: CategoryPickerTarget,
    pub anchor: D2D_RECT_F,
    pub current_cat_id: String,
}

// ============================================================================
// Typed Hit-Test Registry & Shared `PanelUiState`
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitId {
    // Top Chrome & Window Mode Transitions
    Tab(DashboardTab),
    ExpandToFull(DashboardTab),
    CollapseToPopover,
    PopoverListMode(bool),
    PopoverAppQuickCat(usize),
    PeriodScope(PeriodScope),
    DatePrev,
    DateNext,
    DateJumpToday,
    TogglePrivacy,
    ToggleTheme,
    ToggleSearch,
    ExportQuick,
    ExportMenuMarkdown,
    ExportMenuPng,
    ExportMenuSvg,
    ExportMenuJson,

    // View 1: Today
    KpiScoreCard,
    TimelineRangeToggle,
    TimelineCategoryFilter(Category),
    TimelineBlock(usize),
    TodayPopoverQuickCat,
    TodayPopoverSegmentCat,
    TodayPopoverSegmentNote,
    ToggleOfflineLog,
    AfkReturnLog,
    AfkReturnDismiss,
    OfflineLogPreset(u8),
    OfflineLogStartDelta(i32),
    OfflineLogEndDelta(i32),
    OfflineLogDur(u32),
    OfflineLogCycleCat,
    OfflineLogCycleProject,
    OfflineLogSave,
    OfflineLogCancel,
    SegmentNoteSave,
    SegmentNoteCancel,
    SearchDays(u32),
    SearchClose,
    SearchResultClick(usize),
    ProjectSortToggle(bool),
    ProjectRow(usize),
    AppSortToggle(bool),
    AppClearFilter,
    AppRow(usize),
    TodayAppQuickCat(usize),
    EnableBrowserUiaPrompt,
    DismissBrowserUiaPrompt,
    EmptyJumpToday,
    EmptySwitchDemo,
    EmptyToggleAutostart,
    EmptyOpenDemo,

    // View 2: Rhythm
    HeatmapMetric(u8),
    HeatmapDay(String),
    SpotlightOpenDay(String),
    ChronoHour(u8),
    WeeklyModeToggle(bool),
    WeeklyBar(usize),

    // View 3: Projects & Rules + Custom Category Manager + Data Hygiene Settings
    AddProject,
    ProjectCycleCat(usize),
    ProjectToggleSensitive(usize),
    ToggleBrowserUia,
    ToggleMediaAfkGuard,
    SetAfkTimeout(u32),
    SettingsDeepGoal(u32),
    SettingsToggleRecordTitles,
    SettingsRemoveIgnoredApp(String),
    SettingsCardMode(SettingsCardMode),
    SettingsAdvancedMode(bool),
    SettingsToggleCapsuleVisible,
    SettingsCapsuleDisplayMode(CapsuleDisplayMode),
    SettingsDistractionNudge(u32),
    SettingsStretchNudge(u32),
    SettingsToggleTempSurface,
    StartFocusTimer(u32),
    OpenDataDir,
    OpenGithubRepo,
    OpenGithubIssues,
    RuleFilterCat(Option<Category>),
    RuleFilterDistraction,
    ToggleRuleEditor,
    RuleEditorCycleCat,
    RuleEditorCycleProject,
    RuleEditorToggleDistraction,
    RuleEditorSave,
    RuleEditorCancel,
    RuleCycleCat(usize),
    RuleToggleDistraction(usize),
    RuleDeleteOrReset(usize),
    ProjectsRightMode(ProjectsRightMode),
    CategoryAddNew,
    CategoryEditRow(String),
    CategoryCycleRole(String),
    CategoryDelete(String),
    CategoryReset(String),
    CategoryEditorColor(String),
    CategoryEditorRole(FocusRole),
    CategoryEditorSave,
    CategoryEditorCancel,

    // Unified Floating Category Picker Popover (top Z-layer)
    CatPickerSelect(String),
    CatPickerManage,
    CatPickerIgnoreApp,

    // View 4: Share & Reports
    ShareCardScope(ReportScope),
    ShareCardTheme(Option<ThemeMode>),
    ShareExportPng,
    ShareExportSvg,
    ShareExportJson,
    ReportScopeToggle(ReportScope),
    ReportVerbosityToggle(ReportVerbosity),
    CopyMarkdown,
    SaveMarkdown,

    /// Escape hatch for view-specific controls.
    Custom(u32, usize),
}

#[derive(Debug, Clone)]
pub struct HitRegion {
    pub rect: D2D_RECT_F,
    pub id: HitId,
}

#[derive(Debug, Default)]
pub struct HitRegistry {
    regions: Vec<HitRegion>,
}

impl HitRegistry {
    pub fn clear(&mut self) {
        self.regions.clear();
    }

    pub fn push(&mut self, rect: D2D_RECT_F, id: HitId) {
        self.regions.push(HitRegion { rect, id });
    }

    /// Reverse-order hit test so topmost popovers/overlays take priority over cards underneath.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<&HitId> {
        self.regions
            .iter()
            .rev()
            .find(|r| hit_rect(&r.rect, x, y))
            .map(|r| &r.id)
    }

    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }
}

/// Interactive per-view state shared cleanly between `panel/mod.rs` and `panel/{today,rhythm,projects,share}.rs`.
#[derive(Debug)]
pub struct PanelUiState {
    // Global pointer & feedback
    pub mouse_dip: Option<(f32, f32)>,
    pub hover_hit: Option<HitId>,
    pub toast_is_privacy: bool,
    pub toast_until: Option<Instant>,
    pub copied_flash_until: Option<Instant>,
    pub export_menu_open: bool,

    // Unified Floating Category Picker Popover
    pub cat_picker: Option<CategoryPickerState>,
    pub cat_picker_bounds: Option<D2D_RECT_F>,

    // Tray Popover state
    pub popover_show_projects: bool,
    pub popover_scroll: f32,

    // View 1: Today (Day / Week / Month rollup + ribbon drag-to-measure)
    pub period_scope: PeriodScope,
    pub timeline_24h: bool,
    pub timeline_cat_filter: Option<Category>,
    pub selected_project: Option<String>,
    pub selected_app: Option<(String, Option<String>)>,
    pub browser_uia_tip_dismissed: bool,
    pub hovered_timeline_idx: Option<usize>,
    pub pinned_timeline_idx: Option<usize>,
    pub timeline_ribbon_rect: Option<D2D_RECT_F>,
    pub timeline_drag_anchor_x: Option<f32>,
    pub timeline_drag_cur_x: Option<f32>,
    pub timeline_dragging: bool,
    pub hovered_kpi_score: bool,
    pub project_sort_deep: bool,
    pub app_sort_interrupts: bool,
    pub project_scroll: f32,
    pub app_scroll: f32,

    // View 2: Rhythm
    pub heatmap_metric: u8, // 0 = Deep Focus, 1 = Total Active, 2 = Focus Score
    pub hovered_heatmap_date: Option<String>,
    pub selected_heatmap_date: Option<String>,
    pub weekly_show_score: bool,
    pub hovered_chrono_hour: Option<u8>,
    pub hovered_week_idx: Option<usize>,

    // View 3: Projects, Rules & Category Manager
    pub settings_advanced_open: bool,
    pub projects_right_mode: ProjectsRightMode,
    pub settings_card_mode: SettingsCardMode,
    pub project_list_scroll: f32,
    pub rules_scroll: f32,
    pub categories_scroll: f32,
    pub rule_cat_filter: Option<Category>,
    pub rule_distraction_only: bool,
    pub rule_editor_open: bool,
    pub rule_editor_edit_id: Option<String>,
    pub rule_editor_pattern: String,
    pub rule_editor_cat: Category,
    pub rule_editor_cat_id: Option<String>,
    pub rule_editor_distraction: bool,
    pub rule_editor_project: String,
    pub rule_editor_edit_rect: Option<D2D_RECT_F>,
    /// Inline Category Editor state (reuses `rule_editor_edit_rect` & `rule_editor_pattern`
    /// so `panel_host`'s single native Win32 `EDIT` control works with zero new windows!).
    pub cat_editor_open: bool,
    pub cat_editor_id: Option<String>,
    pub cat_editor_color: String,
    pub cat_editor_role: FocusRole,

    // View 4: Share & Reports
    pub card_scope: ReportScope,
    pub card_theme_override: Option<ThemeMode>,
    pub report_scope: ReportScope,
    pub report_verbosity: ReportVerbosity,
    pub report_scroll: f32,

    // Cross-Day History Search Overlay (`Ctrl+F`)
    pub search_open: bool,
    pub search_query: String,
    pub search_days: u32, // 30, 90, or 0 (all)
    pub search_hits: Vec<SearchHit>,
    pub search_scroll: f32,
    pub search_edit_rect: Option<D2D_RECT_F>,
    pub search_card_bounds: Option<D2D_RECT_F>,

    // Append-Only Offline Activity Log Sheet + Non-Intrusive AFK Return Banner
    pub offline_log_open: bool,
    pub offline_log_start_sod: u32,
    pub offline_log_end_sod: u32,
    pub offline_log_title: String,
    pub offline_log_cat: Category,
    pub offline_log_cat_id: Option<String>,
    pub offline_log_project: String,
    pub offline_log_edit_rect: Option<D2D_RECT_F>,
    pub offline_log_card_bounds: Option<D2D_RECT_F>,
    pub afk_banner_dismissed_span: Option<(i64, i64)>,

    // Per-Segment Text Note Popover (opened from pinned timeline scrubber)
    pub seg_note_open: bool,
    pub seg_note_date: String,
    pub seg_note_start_unix: i64,
    pub seg_note_end_unix: i64,
    pub seg_note_label: String,
    pub seg_note_text: String,
    pub seg_note_edit_rect: Option<D2D_RECT_F>,
    pub seg_note_card_bounds: Option<D2D_RECT_F>,
}

impl Default for PanelUiState {
    fn default() -> Self {
        Self {
            mouse_dip: None,
            hover_hit: None,
            toast_is_privacy: false,
            toast_until: None,
            copied_flash_until: None,
            export_menu_open: false,
            cat_picker: None,
            cat_picker_bounds: None,
            popover_show_projects: false,
            popover_scroll: 0.0,
            period_scope: PeriodScope::Day,
            timeline_24h: false,
            timeline_cat_filter: None,
            selected_project: None,
            selected_app: None,
            browser_uia_tip_dismissed: false,
            hovered_timeline_idx: None,
            pinned_timeline_idx: None,
            timeline_ribbon_rect: None,
            timeline_drag_anchor_x: None,
            timeline_drag_cur_x: None,
            timeline_dragging: false,
            hovered_kpi_score: false,
            project_sort_deep: false,
            app_sort_interrupts: false,
            project_scroll: 0.0,
            app_scroll: 0.0,
            heatmap_metric: 0,
            hovered_heatmap_date: None,
            selected_heatmap_date: None,
            weekly_show_score: false,
            hovered_chrono_hour: None,
            hovered_week_idx: None,
            settings_advanced_open: false,
            projects_right_mode: ProjectsRightMode::Rules,
            settings_card_mode: SettingsCardMode::Collector,
            project_list_scroll: 0.0,
            rules_scroll: 0.0,
            categories_scroll: 0.0,
            rule_cat_filter: None,
            rule_distraction_only: false,
            rule_editor_open: false,
            rule_editor_edit_id: None,
            rule_editor_pattern: String::new(),
            rule_editor_cat: Category::Engineering,
            rule_editor_cat_id: None,
            rule_editor_distraction: false,
            rule_editor_project: String::new(),
            rule_editor_edit_rect: None,
            cat_editor_open: false,
            cat_editor_id: None,
            cat_editor_color: "teal".to_string(),
            cat_editor_role: FocusRole::Deep,
            card_scope: ReportScope::Daily,
            card_theme_override: None,
            report_scope: ReportScope::Daily,
            report_verbosity: ReportVerbosity::Compact,
            report_scroll: 0.0,
            search_open: false,
            search_query: String::new(),
            search_days: 30,
            search_hits: Vec::new(),
            search_scroll: 0.0,
            search_edit_rect: None,
            search_card_bounds: None,
            offline_log_open: false,
            offline_log_start_sod: 14 * 3600,
            offline_log_end_sod: 14 * 3600 + 30 * 60,
            offline_log_title: String::new(),
            offline_log_cat: Category::MediaMeeting,
            offline_log_cat_id: Some("media_meeting".to_string()),
            offline_log_project: String::new(),
            offline_log_edit_rect: None,
            offline_log_card_bounds: None,
            afk_banner_dismissed_span: None,
            seg_note_open: false,
            seg_note_date: String::new(),
            seg_note_start_unix: 0,
            seg_note_end_unix: 0,
            seg_note_label: String::new(),
            seg_note_text: String::new(),
            seg_note_edit_rect: None,
            seg_note_card_bounds: None,
        }
    }
}

impl PanelUiState {
    pub fn is_hovered(&self, r: &D2D_RECT_F) -> bool {
        self.mouse_dip
            .map(|(mx, my)| hit_rect(r, mx, my))
            .unwrap_or(false)
    }

    pub fn is_copied_flash_active(&self) -> bool {
        self.copied_flash_until
            .map(|t| Instant::now() < t)
            .unwrap_or(false)
    }

    /// Returns the topmost inline text editor and its target DIP rect (if open & laid out).
    pub fn active_inline_edit(&self) -> Option<(InlineEditKind, D2D_RECT_F)> {
        if self.search_open {
            return self.search_edit_rect.map(|r| (InlineEditKind::Search, r));
        }
        if self.offline_log_open {
            return self
                .offline_log_edit_rect
                .map(|r| (InlineEditKind::OfflineLog, r));
        }
        if self.seg_note_open {
            return self
                .seg_note_edit_rect
                .map(|r| (InlineEditKind::SegmentNote, r));
        }
        if self.cat_editor_open {
            return self
                .rule_editor_edit_rect
                .map(|r| (InlineEditKind::Category, r));
        }
        if self.rule_editor_open {
            return self
                .rule_editor_edit_rect
                .map(|r| (InlineEditKind::Rule, r));
        }
        None
    }

    /// Reads the text buffer currently owned by the active native Win32 `EDIT` control.
    pub fn active_inline_text(&self) -> &str {
        if self.search_open {
            &self.search_query
        } else if self.offline_log_open {
            &self.offline_log_title
        } else if self.seg_note_open {
            &self.seg_note_text
        } else {
            &self.rule_editor_pattern
        }
    }

    /// Updates the text buffer currently owned by the active native Win32 `EDIT` control.
    pub fn set_active_inline_text(&mut self, text: String) {
        if self.search_open {
            self.search_query = text;
            self.search_scroll = 0.0;
        } else if self.offline_log_open {
            self.offline_log_title = text;
        } else if self.seg_note_open {
            self.seg_note_text = text;
        } else {
            self.rule_editor_pattern = text;
        }
    }

    /// True whenever any modal floating sheet/overlay is active above the underlying view.
    pub fn has_blocking_modal(&self) -> bool {
        self.search_open || self.offline_log_open || self.seg_note_open
    }

    /// True whenever any inline/modal text editor wants the native Win32 `EDIT` control.
    pub fn active_text_editor_open(&self) -> bool {
        self.rule_editor_open
            || self.cat_editor_open
            || self.search_open
            || self.offline_log_open
            || self.seg_note_open
    }

    pub fn close_cat_picker(&mut self) {
        self.cat_picker = None;
        self.cat_picker_bounds = None;
    }

    /// Closes and clears editors that may hold sensitive plaintext (segment notes, custom rule
    /// patterns, category names, offline titles) while leaving the `Ctrl+F` search overlay intact
    /// so it can be re-rendered in redacted Privacy Mode.
    pub fn close_sensitive_editors(&mut self) {
        self.rule_editor_open = false;
        self.rule_editor_edit_id = None;
        self.rule_editor_pattern.clear();
        self.cat_editor_open = false;
        self.cat_editor_id = None;
        self.rule_editor_edit_rect = None;
        self.offline_log_open = false;
        self.offline_log_title.clear();
        self.offline_log_edit_rect = None;
        self.offline_log_card_bounds = None;
        self.seg_note_open = false;
        self.seg_note_label.clear();
        self.seg_note_text.clear();
        self.seg_note_edit_rect = None;
        self.seg_note_card_bounds = None;
    }

    pub fn close_inline_editors(&mut self) {
        self.rule_editor_open = false;
        self.rule_editor_edit_id = None;
        self.cat_editor_open = false;
        self.cat_editor_id = None;
        self.rule_editor_edit_rect = None;
        self.search_open = false;
        self.search_edit_rect = None;
        self.search_card_bounds = None;
        self.offline_log_open = false;
        self.offline_log_edit_rect = None;
        self.offline_log_card_bounds = None;
        self.seg_note_open = false;
        self.seg_note_edit_rect = None;
        self.seg_note_card_bounds = None;
    }

    pub fn clear_timeline_drag(&mut self) {
        self.timeline_drag_anchor_x = None;
        self.timeline_drag_cur_x = None;
        self.timeline_dragging = false;
    }

    /// Returns ordered `(x0, x1)` in DIP when a ribbon drag spans at least `6.0 DIP`.
    pub fn timeline_drag_span_x(&self) -> Option<(f32, f32)> {
        let (a, b) = (self.timeline_drag_anchor_x?, self.timeline_drag_cur_x?);
        let (x0, x1) = if a <= b { (a, b) } else { (b, a) };
        if x1 - x0 >= 6.0 {
            Some((x0, x1))
        } else {
            None
        }
    }
}

// ============================================================================
// Instrument Direct2D Widgets
// ============================================================================

/// 14 DIP (at `scale = 1.0`) Swiss Precision Chronometer brand emblem (`docs/DESIGN.md` 1.4).
#[allow(clippy::too_many_arguments)]
pub fn draw_daydial_brand_mark_scaled(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    scale: f32,
    is_dark: bool,
    privacy_mode: bool,
    is_idle: bool,
) {
    let s = scale.max(0.5);
    let bezel = ColorF::rgb(24, 25, 28);
    let face = ColorF::rgb(245, 244, 240);
    let track = ColorF::rgb(220, 217, 207);
    let arc_col = if privacy_mode {
        ColorF::rgb(184, 115, 20)
    } else if is_idle {
        ColorF::rgb(140, 141, 148)
    } else {
        ColorF::rgb(27, 122, 94)
    };
    let jewel = if is_dark {
        ColorF::rgb(224, 164, 75)
    } else {
        ColorF::rgb(184, 115, 20)
    };

    // 1. Anodized obsidian bezel + subtle specular rim on dark header
    fill_circle(rt, cx, cy, 7.0 * s, bezel);
    if is_dark {
        stroke_circle(
            rt,
            cx,
            cy,
            6.75 * s,
            ColorF::rgba(255, 255, 255, 0.14),
            0.75 * s,
        );
    }

    // 2. Warm archival paper dial face
    fill_circle(rt, cx, cy, 5.4 * s, face);

    // 3. Quiet 360° stone track
    stroke_circle(rt, cx, cy, 3.65 * s, track, 1.35 * s);

    // 4. 235° clockwise Chronometer focus arc starting at 12 o'clock
    if (s - 1.0).abs() < 0.01 {
        if let Some(geo) = &factories.brand_focus_arc_geo {
            unsafe {
                let mut prev = Matrix3x2 {
                    M11: 1.0,
                    M12: 0.0,
                    M21: 0.0,
                    M22: 1.0,
                    M31: 0.0,
                    M32: 0.0,
                };
                rt.GetTransform(&mut prev);
                let shifted = Matrix3x2 {
                    M11: prev.M11,
                    M12: prev.M12,
                    M21: prev.M21,
                    M22: prev.M22,
                    M31: prev.M31 + cx * prev.M11 + cy * prev.M21,
                    M32: prev.M32 + cx * prev.M12 + cy * prev.M22,
                };
                rt.SetTransform(&shifted);
                with_solid_brush(rt, arc_col.to_d2d(), |b| {
                    rt.DrawGeometry(geo, b, 1.5, factories.stroke_round_cap.as_ref());
                });
                rt.SetTransform(&prev);
            }
        } else {
            draw_arc_rad(
                factories,
                rt,
                cx,
                cy,
                3.65,
                1.5,
                -0.5 * PI,
                235.0_f32.to_radians(),
                arc_col,
            );
        }
    } else {
        draw_arc_rad(
            factories,
            rt,
            cx,
            cy,
            3.65 * s,
            1.5 * s,
            -0.5 * PI,
            235.0_f32.to_radians(),
            arc_col,
        );
    }

    // 5. 12 o'clock cardinal index tick
    draw_line(
        rt,
        cx,
        cy - 4.7 * s,
        cx,
        cy - 3.6 * s,
        bezel,
        0.9 * s,
    );

    // 6. Chronograph Amber tip at 235° arc end + deep-ink center pivot
    let end_rad = -0.5 * PI + 235.0_f32.to_radians();
    let tx = cx + 3.65 * s * end_rad.cos();
    let ty = cy + 3.65 * s * end_rad.sin();
    fill_circle(rt, tx, ty, 0.9 * s, jewel);
    fill_circle(rt, cx, cy, 1.0 * s, bezel);
}

pub fn draw_daydial_brand_mark(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    is_dark: bool,
    privacy_mode: bool,
    is_idle: bool,
) {
    draw_daydial_brand_mark_scaled(factories, rt, cx, cy, 1.0, is_dark, privacy_mode, is_idle);
}

/// Crisp T1 instrument card (`surface` + pixel-snapped `1.0 DIP` hairline border).
pub fn draw_card(rt: &ID2D1RenderTarget, r: D2D_RECT_F, radius: f32, theme: &Theme) {
    fill_round_rect(rt, r, radius, theme.surface);
    let sr = D2D_RECT_F {
        left: snap_half(r.left),
        top: snap_half(r.top),
        right: snap_half(r.right) - 1.0,
        bottom: snap_half(r.bottom) - 1.0,
    };
    stroke_round_rect(rt, sr, radius, theme.border, 1.0);
}

/// Crisp T2 recessed well / segmented track / code ledger (`surface_subtle` + `1.0 DIP` border).
pub fn draw_inset_well(rt: &ID2D1RenderTarget, r: D2D_RECT_F, radius: f32, theme: &Theme) {
    fill_round_rect(rt, r, radius, theme.surface_subtle);
    let sr = D2D_RECT_F {
        left: snap_half(r.left),
        top: snap_half(r.top),
        right: snap_half(r.right) - 1.0,
        bottom: snap_half(r.bottom) - 1.0,
    };
    stroke_round_rect(rt, sr, radius, theme.border, 1.0);
}

/// Pixel-snapped horizontal hairline divider.
pub fn draw_h_divider(rt: &ID2D1RenderTarget, x0: f32, x1: f32, y: f32, color: ColorF) {
    let sy = snap_half(y);
    draw_line(rt, x0, sy, x1, sy, color, 1.0);
}

/// Pixel-snapped vertical hairline divider.
pub fn draw_v_divider(rt: &ID2D1RenderTarget, x: f32, y0: f32, y1: f32, color: ColorF) {
    let sx = snap_half(x);
    draw_line(rt, sx, y0, sx, y1, color, 1.0);
}

/// Small semantic pill badge / status chip (`radius = 4.0`).
#[allow(clippy::too_many_arguments)]
pub fn draw_pill_badge(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    r: D2D_RECT_F,
    text: &str,
    bg: ColorF,
    fg: ColorF,
    border: Option<ColorF>,
) {
    fill_round_rect(rt, r, 4.0, bg);
    if let Some(bc) = border {
        stroke_round_rect(rt, r, 4.0, bc, 0.9);
    }
    draw_text(rt, text, &fonts.ui_micro_center, r, fg);
}

/// Ghost toolbar / utility button (`radius = 6.0`).
pub fn draw_ghost_button(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    label: &str,
    active: bool,
    hovered: bool,
) {
    if active {
        fill_round_rect(rt, r, 6.0, theme.accent_soft);
        stroke_round_rect(rt, r, 6.0, theme.accent.with_alpha(0.55), 0.9);
    } else if hovered {
        fill_round_rect(rt, r, 6.0, theme.hover);
    }
    let fg = if active {
        theme.accent
    } else if hovered {
        theme.text
    } else {
        theme.sub
    };
    draw_text(rt, label, &fonts.ui_small_center, r, fg);
}

/// Solid Emerald primary CTA button (`radius = 6.0`).
pub fn draw_primary_button(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    label: &str,
    hovered: bool,
) {
    let bg = if hovered {
        theme.accent.with_alpha(0.90)
    } else {
        theme.accent
    };
    fill_round_rect(rt, r, 6.0, bg);
    let fg = if theme.is_dark {
        ColorF::rgb(12, 18, 16)
    } else {
        ColorF::rgb(255, 255, 255)
    };
    draw_text(rt, label, &fonts.ui_reg_center, r, fg);
}

/// Secondary bordered surface button (`radius = 6.0`).
pub fn draw_secondary_button(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    label: &str,
    hovered: bool,
) {
    fill_round_rect(
        rt,
        r,
        6.0,
        if hovered { theme.hover } else { theme.surface },
    );
    stroke_round_rect(
        rt,
        r,
        6.0,
        if hovered {
            theme.accent.with_alpha(0.45)
        } else {
            theme.border
        },
        1.0,
    );
    draw_text(rt, label, &fonts.ui_small_center, r, theme.text);
}

/// Braun recessed segmented control; returns per-segment rects for easy `HitRegistry` registration.
#[allow(clippy::too_many_arguments)]
pub fn draw_segmented_control(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    items: &[&str],
    active_idx: usize,
    mouse_dip: Option<(f32, f32)>,
) -> Vec<D2D_RECT_F> {
    if items.is_empty() {
        return Vec::new();
    }
    fill_round_rect(rt, r, 6.0, theme.surface_subtle);
    stroke_round_rect(rt, r, 6.0, theme.border, 0.9);

    let pad = 2.0;
    let inner_w = (r.right - r.left - pad * 2.0).max(1.0);
    let inner_h = (r.bottom - r.top - pad * 2.0).max(1.0);
    let seg_w = inner_w / items.len() as f32;
    let mut out = Vec::with_capacity(items.len());

    for (i, label) in items.iter().enumerate() {
        let sr = rect_f(r.left + pad + i as f32 * seg_w, r.top + pad, seg_w, inner_h);
        let is_act = i == active_idx;
        let is_hov = mouse_dip.map(|(mx, my)| hit_rect(&sr, mx, my)).unwrap_or(false);
        if is_act {
            fill_round_rect(rt, sr, 4.5, theme.surface);
            stroke_round_rect(rt, sr, 4.5, theme.border, 0.8);
        } else if is_hov {
            fill_round_rect(rt, sr, 4.5, theme.text.with_alpha(0.04));
        }
        draw_text(
            rt,
            label,
            &fonts.ui_micro_center,
            sr,
            if is_act {
                theme.text
            } else if is_hov {
                theme.sub
            } else {
                theme.muted
            },
        );
        out.push(sr);
    }
    out
}

/// Braun tactile pill toggle switch (`36 × 18 DIP` recommended).
pub fn draw_toggle_switch(
    rt: &ID2D1RenderTarget,
    r: D2D_RECT_F,
    on: bool,
    hovered: bool,
    theme: &Theme,
) {
    let h = (r.bottom - r.top).max(12.0);
    let rad = h * 0.5;
    let track_col = if on {
        theme.accent
    } else if hovered {
        theme.hover
    } else {
        theme.surface_subtle
    };
    fill_round_rect(rt, r, rad, track_col);
    if !on {
        stroke_round_rect(rt, r, rad, theme.border, 1.0);
    }
    let knob_r = (h - 6.0) * 0.5;
    let knob_cx = if on {
        r.right - rad
    } else {
        r.left + rad
    };
    let knob_cy = r.top + rad;
    let knob_col = if on {
        ColorF::rgb(255, 255, 255)
    } else {
        theme.muted
    };
    fill_circle(rt, knob_cx, knob_cy, knob_r, knob_col);
}

// ============================================================================
// Crisp Geometric Micro-Icons
// ============================================================================

/// Minimal geometric padlock icon centered at `(cx, cy)` (~`8 × 9 DIP` at `scale = 1.0`).
pub fn draw_lock_icon(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    scale: f32,
    color: ColorF,
) {
    let s = scale.max(0.6);
    draw_arc_rad(
        factories,
        rt,
        cx,
        cy - 1.4 * s,
        2.1 * s,
        1.25 * s,
        PI,
        PI,
        color,
    );
    let body = rect_f(cx - 3.3 * s, cy - 1.1 * s, 6.6 * s, 5.2 * s);
    fill_round_rect(rt, body, 1.2 * s, color);
}

/// Minimal geometric sun (when dark -> switch to light) or crescent moon (when light -> switch to dark).
pub fn draw_theme_icon(
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    is_dark: bool,
    color: ColorF,
    bg_cutout: ColorF,
) {
    if is_dark {
        fill_circle(rt, cx, cy, 2.3, color);
        for (dx, dy) in [(0.0, -4.4), (0.0, 4.4), (-4.4, 0.0), (4.4, 0.0)] {
            draw_line(
                rt,
                cx + dx * 0.72,
                cy + dy * 0.72,
                cx + dx,
                cy + dy,
                color,
                1.1,
            );
        }
    } else {
        fill_circle(rt, cx, cy, 4.0, color);
        fill_circle(rt, cx + 1.8, cy - 1.2, 3.2, bg_cutout);
    }
}

/// Minimal geometric magnifying glass icon centered at `(cx, cy)`.
pub fn draw_search_icon(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    color: ColorF,
) {
    stroke_circle(rt, cx - 1.2, cy - 1.2, 3.6, color, 1.25);
    draw_round_line(factories, rt, cx + 1.5, cy + 1.5, cx + 4.4, cy + 4.4, color, 1.35);
}

/// Minimal export arrow-up-right icon centered at `(cx, cy)`.
pub fn draw_export_icon(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    color: ColorF,
) {
    draw_round_line(factories, rt, cx - 3.0, cy + 3.0, cx + 3.0, cy - 3.0, color, 1.25);
    draw_round_line(factories, rt, cx - 0.5, cy - 3.0, cx + 3.0, cy - 3.0, color, 1.25);
    draw_round_line(factories, rt, cx + 3.0, cy - 3.0, cx + 3.0, cy + 0.5, color, 1.25);
}

/// Crisp diagonal expand icon (`⤢`) centered at `(cx, cy)`.
pub fn draw_expand_icon(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    color: ColorF,
) {
    // Top-right corner arrow
    draw_round_line(factories, rt, cx + 0.8, cy - 0.8, cx + 4.2, cy - 4.2, color, 1.25);
    draw_round_line(factories, rt, cx + 1.0, cy - 4.2, cx + 4.2, cy - 4.2, color, 1.25);
    draw_round_line(factories, rt, cx + 4.2, cy - 4.2, cx + 4.2, cy - 1.0, color, 1.25);
    // Bottom-left corner arrow
    draw_round_line(factories, rt, cx - 0.8, cy + 0.8, cx - 4.2, cy + 4.2, color, 1.25);
    draw_round_line(factories, rt, cx - 4.2, cy + 1.0, cx - 4.2, cy + 4.2, color, 1.25);
    draw_round_line(factories, rt, cx - 4.2, cy + 4.2, cx - 1.0, cy + 4.2, color, 1.25);
}

/// Crisp inward collapse-to-popover icon (`⤡`) centered at `(cx, cy)`.
pub fn draw_collapse_icon(
    _factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    color: ColorF,
) {
    // Outer soft frame corner + bottom-right dock target
    stroke_round_rect(rt, rect_f(cx - 5.0, cy - 4.5, 10.0, 9.0), 2.0, color.with_alpha(0.65), 1.1);
    fill_round_rect(rt, rect_f(cx + 0.2, cy - 0.3, 3.6, 3.6), 1.0, color);
}

/// Crisp 2-track horizontal sliders icon for Settings/Rules centered at `(cx, cy)`.
pub fn draw_settings_icon(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    color: ColorF,
    bg_cutout: ColorF,
) {
    draw_round_line(factories, rt, cx - 4.8, cy - 2.6, cx + 4.8, cy - 2.6, color, 1.2);
    fill_circle(rt, cx - 1.6, cy - 2.6, 2.0, bg_cutout);
    stroke_circle(rt, cx - 1.6, cy - 2.6, 1.7, color, 1.2);

    draw_round_line(factories, rt, cx - 4.8, cy + 2.6, cx + 4.8, cy + 2.6, color, 1.2);
    fill_circle(rt, cx + 1.8, cy + 2.6, 2.0, bg_cutout);
    stroke_circle(rt, cx + 1.8, cy + 2.6, 1.7, color, 1.2);
}

/// Crisp minimal play triangle centered at `(cx, cy)` for focus quick-start.
pub fn draw_play_icon(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    color: ColorF,
) {
    draw_round_line(factories, rt, cx - 2.2, cy - 3.2, cx + 3.2, cy, color, 1.35);
    draw_round_line(factories, rt, cx + 3.2, cy, cx - 2.2, cy + 3.2, color, 1.35);
    draw_round_line(factories, rt, cx - 2.2, cy + 3.2, cx - 2.2, cy - 3.2, color, 1.35);
}

/// Crisp vector `<` or `>` chevron centered at `(cx, cy)`.
pub fn draw_chevron(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    left: bool,
    color: ColorF,
) {
    let dir = if left { 1.0 } else { -1.0 };
    draw_round_line(
        factories,
        rt,
        cx + 1.8 * dir,
        cy - 3.5,
        cx - 1.8 * dir,
        cy,
        color,
        1.3,
    );
    draw_round_line(
        factories,
        rt,
        cx - 1.8 * dir,
        cy,
        cx + 1.8 * dir,
        cy + 3.5,
        color,
        1.3,
    );
}

/// Crisp vector checkmark (`✓`) centered at `(cx, cy)` (zero font-fallback dependency).
pub fn draw_checkmark(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    color: ColorF,
) {
    draw_round_line(factories, rt, cx - 3.5, cy + 0.2, cx - 1.0, cy + 2.8, color, 1.45);
    draw_round_line(factories, rt, cx - 1.0, cy + 2.8, cx + 3.8, cy - 2.8, color, 1.45);
}

// ============================================================================
// Unified Floating Category Picker Popover (Top Z-Layer)
// ============================================================================

/// Renders the Swiss T3/T4 Floating Category Picker Popover anchored cleanly to `ui.cat_picker`,
/// auto-flipping up/left near viewport edges so it never overflows `1040×680` or `880×580`.
/// Registers `HitId::CatPickerSelect(id)` and `HitId::CatPickerManage` on top of all view hits.
#[allow(clippy::too_many_arguments)]
pub fn draw_category_picker_popover(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    window_w: f32,
    window_h: f32,
    snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let Some(picker) = ui.cat_picker.clone() else {
        ui.cat_picker_bounds = None;
        return;
    };

    let fallback_cats;
    let cats = if snapshot.rules.categories.is_empty() {
        fallback_cats = default_categories();
        &fallback_cats[..]
    } else {
        &snapshot.rules.categories[..]
    };

    let show_ignore_app = matches!(picker.target, CategoryPickerTarget::TodayApp { .. });
    let pop_w = 216.0_f32.min((window_w - 24.0).max(168.0));
    let row_h = 28.0_f32;
    let pad_t = 6.0_f32;
    let div_h = 9.0_f32;
    let foot_h = 28.0_f32;
    let ignore_h = if show_ignore_app { 26.0_f32 } else { 0.0 };
    let pad_b = 6.0_f32;

    let max_pop_h = (window_h - 68.0).max(140.0);
    let max_rows = (((max_pop_h - pad_t - div_h - foot_h - ignore_h - pad_b) / row_h).floor() as usize)
        .max(1)
        .min(cats.len());
    let visible_cats = &cats[..max_rows];
    let pop_h = pad_t + visible_cats.len() as f32 * row_h + div_h + foot_h + ignore_h + pad_b;

    // Auto-flip X (left-aligned to anchor, flip right-aligned near right edge)
    let raw_x = if picker.anchor.left + pop_w <= window_w - 12.0 {
        picker.anchor.left
    } else {
        picker.anchor.right - pop_w
    };
    let px = raw_x.clamp(12.0, (window_w - pop_w - 12.0).max(12.0));

    // Auto-flip Y (below anchor by default; flip upward if near bottom edge)
    let raw_y = if picker.anchor.bottom + 4.0 + pop_h <= window_h - 12.0 {
        picker.anchor.bottom + 4.0
    } else {
        picker.anchor.top - 4.0 - pop_h
    };
    let py = raw_y.clamp(52.0, (window_h - pop_h - 12.0).max(52.0));

    let pop_r = rect_f(px, py, pop_w, pop_h);
    ui.cat_picker_bounds = Some(pop_r);

    // 2-layer crisp Swiss elevation shadow
    fill_round_rect(
        rt,
        rect_f(px + 2.0, py + 5.0, pop_w, pop_h),
        8.0,
        ColorF::rgba(0, 0, 0, 0.28 * theme.shadow_alpha),
    );
    fill_round_rect(
        rt,
        rect_f(px + 1.0, py + 2.0, pop_w, pop_h),
        8.0,
        ColorF::rgba(0, 0, 0, 0.14 * theme.shadow_alpha),
    );
    // Opaque chassis undercoat prevents underlying row pills from bleeding through `tooltip_bg`
    fill_round_rect(rt, pop_r, 8.0, theme.surface);
    fill_round_rect(rt, pop_r, 8.0, theme.tooltip_bg);
    stroke_round_rect(rt, pop_r, 8.0, theme.border, 1.0);

    // Category rows
    let mut ry = py + pad_t;
    for cat in visible_cats {
        let rr = rect_f(px + 5.0, ry, pop_w - 10.0, row_h);
        let is_active = cat.id.eq_ignore_ascii_case(&picker.current_cat_id);
        let is_hov = ui.is_hovered(&rr);

        if is_hov {
            fill_round_rect(rt, rr, 5.0, theme.hover);
        } else if is_active {
            fill_round_rect(rt, rr, 5.0, theme.palette_soft(&cat.color_key));
        }

        // 8px diameter swatch dot
        let dot_col = theme.palette_color(&cat.color_key);
        fill_circle(rt, rr.left + 11.0, ry + row_h * 0.5, 4.0, dot_col);

        // Optional right checkmark (active item)
        let mut right_edge = rr.right - 6.0;
        if is_active {
            draw_checkmark(
                factories,
                rt,
                right_edge - 6.0,
                ry + row_h * 0.5,
                theme.accent,
            );
            right_edge -= 17.0;
        }

        // Subtle role tag (`深度` emerald / `分心` coral; neutral omitted for visual calm)
        match cat.focus_role {
            FocusRole::Deep => {
                let tag_w = 28.0;
                let tag_r = rect_f(right_edge - tag_w, ry + 6.0, tag_w, 16.0);
                draw_pill_badge(rt, fonts, tag_r, "深度", theme.accent_soft, theme.accent, None);
                right_edge -= tag_w + 5.0;
            }
            FocusRole::Distraction => {
                let tag_w = 28.0;
                let tag_r = rect_f(right_edge - tag_w, ry + 6.0, tag_w, 16.0);
                draw_pill_badge(rt, fonts, tag_r, "分心", theme.danger_soft, theme.danger, None);
                right_edge -= tag_w + 5.0;
            }
            FocusRole::Neutral => {}
        }

        // Category display name
        let name_l = rr.left + 21.0;
        let name_w = (right_edge - name_l - 4.0).max(40.0);
        draw_text(
            rt,
            &cat.name,
            &fonts.ui_small,
            rect_f(name_l, ry, name_w, row_h),
            if is_active || is_hov {
                theme.text
            } else {
                theme.sub
            },
        );

        hits.push(rr, HitId::CatPickerSelect(cat.id.clone()));
        ry += row_h;
    }

    // Hairline divider
    let div_y = ry + 4.0;
    draw_h_divider(rt, px + 8.0, px + pop_w - 8.0, div_y, theme.grid);

    // Footer action 1: `+ 管理自定义分类…`
    let foot_y = ry + div_h;
    let foot_r = rect_f(px + 5.0, foot_y, pop_w - 10.0, foot_h);
    let foot_hov = ui.is_hovered(&foot_r);
    if foot_hov {
        fill_round_rect(rt, foot_r, 5.0, theme.accent_soft);
    }
    draw_text(
        rt,
        "+ 管理自定义分类…",
        &fonts.ui_small,
        rect_f(foot_r.left + 8.0, foot_y, foot_r.right - foot_r.left - 12.0, foot_h),
        theme.accent,
    );
    hits.push(foot_r, HitId::CatPickerManage);

    // Footer action 2 (TodayApp only): quiet muted `忽略此应用` (zero per-row button clutter!)
    if show_ignore_app {
        let ign_y = foot_y + foot_h;
        let ign_r = rect_f(px + 5.0, ign_y, pop_w - 10.0, ignore_h);
        let ign_hov = ui.is_hovered(&ign_r);
        if ign_hov {
            fill_round_rect(rt, ign_r, 5.0, theme.danger_soft);
        }
        draw_text(
            rt,
            "忽略此应用",
            &fonts.ui_small,
            rect_f(ign_r.left + 8.0, ign_y, ign_r.right - ign_r.left - 12.0, ignore_h),
            if ign_hov { theme.danger } else { theme.muted },
        );
        hits.push(ign_r, HitId::CatPickerIgnoreApp);
    }
}

// ============================================================================
// Timeline & Chart Primitives
// ============================================================================

/// Rounded rectangle filled with color + clipped 45° diagonal hatch (Passive Media / Meeting cue).
pub fn draw_hatched_round_rect(
    rt: &ID2D1RenderTarget,
    r: D2D_RECT_F,
    rad: f32,
    fill: ColorF,
    stripe_col: ColorF,
    spacing: f32,
) {
    fill_round_rect(rt, r, rad, fill);
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    if w < 4.0 || h < 4.0 {
        return;
    }
    let step = spacing.max(4.0);
    push_clip(rt, r);
    let mut x = r.left - h;
    while x < r.right + h {
        draw_line(rt, x, r.bottom, x + h, r.top, stripe_col, 1.0);
        x += step;
    }
    pop_clip(rt);
}

/// Swiss drafting overhead bracket marking an uninterrupted Deep Focus block (`>= 25m`).
#[allow(clippy::too_many_arguments)]
pub fn draw_focus_bracket(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    x0: f32,
    x1: f32,
    y_top: f32,
    label: &str,
    theme: &Theme,
) {
    let span = x1 - x0;
    if span < 8.0 {
        return;
    }
    let line_y = snap_half(y_top + 10.0);
    let tick_b = line_y + 3.5;
    let col = theme.accent;

    draw_line(rt, snap_half(x0), line_y, snap_half(x0), tick_b, col, 1.4);
    draw_line(rt, snap_half(x1), line_y, snap_half(x1), tick_b, col, 1.4);

    if span >= 34.0 && !label.is_empty() {
        let lbl_w = (label.len() as f32 * 6.2 + 8.0).min(span - 8.0);
        let mid = (x0 + x1) * 0.5;
        let gap_l = mid - lbl_w * 0.5;
        let gap_r = mid + lbl_w * 0.5;
        if gap_l > x0 + 2.0 {
            draw_line(rt, x0, line_y, gap_l, line_y, col, 1.4);
        }
        if x1 > gap_r + 2.0 {
            draw_line(rt, gap_r, line_y, x1, line_y, col, 1.4);
        }
        draw_text(
            rt,
            label,
            &fonts.mono_small_center,
            rect_f(gap_l - 2.0, y_top + 1.5, lbl_w + 4.0, 14.0),
            col,
        );
    } else {
        draw_line(rt, x0, line_y, x1, line_y, col, 1.4);
    }
}

/// Clean horizontal progress bar.
pub fn draw_progress_bar(
    rt: &ID2D1RenderTarget,
    r: D2D_RECT_F,
    frac: f32,
    track_col: ColorF,
    fill_col: ColorF,
) {
    let h = (r.bottom - r.top).max(2.0);
    let w = (r.right - r.left).max(2.0);
    let rad = h * 0.5;
    fill_round_rect(rt, r, rad, track_col);
    let f = frac.clamp(0.0, 1.0);
    if f > 0.005 {
        let fw = (w * f).max(h.min(w));
        fill_round_rect(rt, rect_f(r.left, r.top, fw, h), rad, fill_col);
    }
}

/// Dual-layer horizontal breakdown bar (total in `base_col`, deep-focus share overlaid in `deep_col`).
#[allow(clippy::too_many_arguments)]
pub fn draw_dual_bar(
    rt: &ID2D1RenderTarget,
    r: D2D_RECT_F,
    total_frac: f32,
    deep_frac: f32,
    track_col: ColorF,
    base_col: ColorF,
    deep_col: ColorF,
) {
    let h = (r.bottom - r.top).max(2.0);
    let w = (r.right - r.left).max(2.0);
    let rad = h * 0.5;
    fill_round_rect(rt, r, rad, track_col);
    let tf = total_frac.clamp(0.0, 1.0);
    if tf > 0.005 {
        let tw = (w * tf).max(h.min(w));
        fill_round_rect(rt, rect_f(r.left, r.top, tw, h), rad, base_col);
        let df = deep_frac.clamp(0.0, tf);
        if df > 0.005 {
            let dw = (w * df).max(h.min(tw));
            fill_round_rect(rt, rect_f(r.left, r.top, dw, h), rad, deep_col);
        }
    }
}

/// Slim 5 DIP editorial vertical scrollbar.
pub fn draw_scrollbar(
    rt: &ID2D1RenderTarget,
    track_r: D2D_RECT_F,
    content_h: f32,
    view_h: f32,
    scroll_y: f32,
    theme: &Theme,
) {
    if content_h <= view_h + 1.0 || view_h <= 1.0 {
        return;
    }
    let th = track_r.bottom - track_r.top;
    let thumb_h = ((view_h / content_h) * th).clamp(24.0, th);
    let max_scroll = (content_h - view_h).max(1.0);
    let ratio = (scroll_y / max_scroll).clamp(0.0, 1.0);
    let thumb_y = track_r.top + ratio * (th - thumb_h);
    let tw = (track_r.right - track_r.left).min(5.0);
    let tx = track_r.right - tw;
    fill_round_rect(
        rt,
        rect_f(tx, thumb_y, tw, thumb_h),
        tw * 0.5,
        theme.muted.with_alpha(0.36),
    );
}

#[derive(Debug, Clone)]
pub struct TooltipLine {
    pub text: String,
    pub is_title: bool,
    pub is_mono: bool,
    pub is_muted: bool,
    pub color: Option<ColorF>,
}

impl TooltipLine {
    pub fn title(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_title: true,
            is_mono: false,
            is_muted: false,
            color: None,
        }
    }

    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_title: false,
            is_mono: false,
            is_muted: false,
            color: None,
        }
    }

    pub fn muted(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_title: false,
            is_mono: false,
            is_muted: true,
            color: None,
        }
    }

    pub fn mono(text: impl Into<String>, color: Option<ColorF>) -> Self {
        Self {
            text: text.into(),
            is_title: false,
            is_mono: true,
            is_muted: false,
            color,
        }
    }
}

/// Floating T4 editorial popover card with ambient drop shadow, clamped cleanly within `bounds`.
#[allow(clippy::too_many_arguments)]
pub fn draw_tooltip_card(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    anchor_x: f32,
    anchor_y: f32,
    bounds: D2D_RECT_F,
    lines: &[TooltipLine],
) {
    if lines.is_empty() {
        return;
    }
    let line_h = 16.5;
    let max_units: f32 = lines
        .iter()
        .map(|l| {
            l.text
                .chars()
                .map(|c| if c.is_ascii() { 1.0_f32 } else { 1.85_f32 })
                .sum::<f32>()
        })
        .fold(0.0, f32::max);
    let box_w = (max_units * 6.6 + 26.0)
        .clamp(210.0, (bounds.right - bounds.left - 16.0).min(320.0));
    let box_h = lines.len() as f32 * line_h + 16.0;

    let tx = if anchor_x + 12.0 + box_w <= bounds.right - 6.0 {
        anchor_x + 12.0
    } else {
        (anchor_x - box_w - 12.0).max(bounds.left + 6.0)
    };
    let ty = anchor_y.clamp(
        bounds.top + 4.0,
        (bounds.bottom - box_h - 6.0).max(bounds.top + 4.0),
    );
    let tr = rect_f(tx, ty, box_w, box_h);

    fill_round_rect(
        rt,
        rect_f(tx + 2.0, ty + 4.0, box_w, box_h),
        8.0,
        ColorF::rgba(0, 0, 0, 0.28 * theme.shadow_alpha),
    );
    fill_round_rect(rt, tr, 8.0, theme.surface);
    fill_round_rect(rt, tr, 8.0, theme.tooltip_bg);
    stroke_round_rect(rt, tr, 8.0, theme.border, 1.0);

    for (i, line) in lines.iter().enumerate() {
        let fmt = if line.is_title {
            &fonts.ui_section
        } else if line.is_mono {
            &fonts.mono_small
        } else {
            &fonts.ui_small
        };
        let col = line.color.unwrap_or(if line.is_title {
            theme.text
        } else if line.is_muted {
            theme.muted
        } else {
            theme.sub
        });
        draw_text(
            rt,
            &line.text,
            fmt,
            rect_f(tx + 12.0, ty + 8.0 + i as f32 * line_h, box_w - 24.0, line_h),
            col,
        );
    }
}

/// Centered bottom toast pill (`h = 30 DIP`, `radius = 15`).
#[allow(clippy::too_many_arguments)]
pub fn draw_toast_banner(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    w: f32,
    h: f32,
    text: &str,
    is_privacy: bool,
) {
    if text.is_empty() {
        return;
    }
    let tw = factories.measure_text_width_uncached(text, &fonts.ui_small);
    let pill_w = (tw + 40.0).clamp(180.0, (w - 40.0).max(180.0));
    let pill_h = 30.0;
    let x = (w - pill_w) * 0.5;
    let y = h - 46.0;
    let r = rect_f(x, y, pill_w, pill_h);

    fill_round_rect(
        rt,
        rect_f(x + 1.0, y + 3.0, pill_w, pill_h),
        15.0,
        ColorF::rgba(0, 0, 0, 0.26 * theme.shadow_alpha),
    );
    fill_round_rect(rt, r, 15.0, theme.tooltip_bg);
    let accent = if is_privacy { theme.amber } else { theme.accent };
    stroke_round_rect(rt, r, 15.0, accent.with_alpha(0.68), 1.1);
    fill_circle(rt, x + 15.0, y + pill_h * 0.5, 3.0, accent);
    draw_text(
        rt,
        text,
        &fonts.ui_small,
        rect_f(x + 25.0, y, pill_w - 36.0, pill_h),
        theme.text,
    );
}

// ============================================================================
// Unified 3:2 Shareable Focus Card Renderer (View 4 Live Preview & 3× WIC PNG)
// ============================================================================

fn card_resolved_color(
    theme: &Theme,
    card: &FocusCardData,
    cat: Category,
    cat_id: Option<&str>,
) -> ColorF {
    if let Some(id) = cat_id {
        if let Some(color_key) = card.category_colors.get(id) {
            return theme.palette_color(color_key);
        }
    }
    if let Some(color_key) = card.category_colors.get(cat.builtin_id()) {
        return theme.palette_color(color_key);
    }
    theme.category_color(cat)
}

/// Renders DayDial's signature Swiss-Chronometer 3:2 Shareable Focus Card cleanly inside `bounds`.
/// Used identically by View 4 live preview (`456 × 304 DIP`) AND standalone 3× PNG export (`480 × 320 DIP @ 288 DPI` -> `1440 × 960 px`).
pub fn draw_share_focus_card(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &Fonts,
    theme: &Theme,
    bounds: D2D_RECT_F,
    card: &FocusCardData,
) {
    let _ = fonts.with_dash(factories, |df| {
        draw_share_focus_card_dash(factories, rt, df, theme, bounds, card);
    });
}

pub fn draw_share_focus_card_dash(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    bounds: D2D_RECT_F,
    card: &FocusCardData,
) {
    let x = bounds.left;
    let y = bounds.top;
    let w = (bounds.right - bounds.left).max(240.0);
    let h = (bounds.bottom - bounds.top).max(160.0);
    let pad = 22.0;

    // 1. Card chassis & hairline bezel
    fill_round_rect(rt, bounds, 12.0, theme.surface);
    stroke_round_rect(
        rt,
        bounds,
        12.0,
        if card.privacy_mode {
            theme.amber.with_alpha(0.45)
        } else {
            theme.border
        },
        1.1,
    );

    // Subtle top privacy hairline cleanly inset inside the rounded 12 DIP bezel
    if card.privacy_mode {
        fill_round_rect(
            rt,
            rect_f(x + 14.0, y + 1.0, (w - 28.0).max(24.0), 2.2),
            1.1,
            theme.amber,
        );
    }

    // 2. Top Brand & Date Row
    let top_y = y + 18.0;
    draw_daydial_brand_mark(
        factories,
        rt,
        x + pad + 7.0,
        top_y + 9.0,
        theme.is_dark,
        card.privacy_mode,
        card.active_secs == 0,
    );
    draw_text(
        rt,
        "DAYDIAL",
        &fonts.ui_brand,
        rect_f(x + pad + 20.0, top_y, 84.0, 18.0),
        theme.text,
    );

    let right_end = x + w - pad;
    let date_r = if card.privacy_mode {
        let badge_w = 56.0;
        let badge_r = rect_f(right_end - badge_w, top_y + 1.0, badge_w, 17.0);
        draw_pill_badge(
            rt,
            fonts,
            badge_r,
            "已脱敏",
            theme.amber_soft,
            theme.amber_text,
            Some(theme.amber.with_alpha(0.6)),
        );
        rect_f(
            x + pad + 104.0,
            top_y,
            right_end - badge_w - 8.0 - (x + pad + 104.0),
            18.0,
        )
    } else {
        rect_f(x + pad + 104.0, top_y, right_end - (x + pad + 104.0), 18.0)
    };
    draw_text(rt, &card.date_label, &fonts.mono_small_right, date_r, theme.sub);

    draw_h_divider(rt, x + pad, x + w - pad, y + 46.0, theme.grid);

    // 3. Hero Focus KPI Row (Active Time | Longest Deep Block | Radial Deep-Focus Ratio Ring)
    let hero_y = y + 54.0;
    let cw = w - pad * 2.0;

    let deep_pct_f = if card.active_secs > 0 {
        ((card.deep_focus_secs as f32 / card.active_secs as f32) * 100.0).clamp(0.0, 100.0)
    } else {
        card.deep_pct.min(100) as f32
    };
    let deep_pct_u8 = if card.active_secs > 0 {
        ((card.deep_focus_secs as u64 * 100 + card.active_secs as u64 / 2)
            / card.active_secs as u64)
            .min(100) as u8
    } else {
        card.deep_pct.min(100)
    };

    // Col A: Active Time
    draw_text(
        rt,
        "活跃时长",
        &fonts.ui_micro,
        rect_f(x + pad, hero_y, 120.0, 12.0),
        theme.muted,
    );
    draw_text(
        rt,
        &fmt_duration(card.active_secs),
        &fonts.mono_hero,
        rect_f(x + pad, hero_y + 14.0, 145.0, 30.0),
        theme.text,
    );
    draw_text(
        rt,
        &format!("深度专注 {}", fmt_duration(card.deep_focus_secs)),
        &fonts.ui_micro,
        rect_f(x + pad, hero_y + 46.0, 155.0, 13.0),
        theme.accent,
    );

    // Col B: Longest Deep Block
    let col_b_x = x + pad + cw * 0.40;
    draw_text(
        rt,
        "最长连续专注",
        &fonts.ui_micro,
        rect_f(col_b_x, hero_y, 120.0, 12.0),
        theme.muted,
    );
    let longest_str = if card.longest_deep_secs > 0 {
        fmt_duration_badge(card.longest_deep_secs)
    } else {
        "—".to_string()
    };
    let longest_col = if card.longest_deep_secs > 0 {
        theme.accent
    } else {
        theme.text
    };
    draw_text(
        rt,
        &longest_str,
        &fonts.mono_kpi_lg,
        rect_f(col_b_x, hero_y + 16.0, 120.0, 26.0),
        longest_col,
    );
    let longest_win = if card.longest_deep_window.trim().is_empty() {
        "—"
    } else {
        card.longest_deep_window.as_str()
    };
    draw_text(
        rt,
        longest_win,
        &fonts.mono_small,
        rect_f(col_b_x, hero_y + 46.0, 140.0, 13.0),
        theme.sub,
    );

    // Col C: Factual Radial Deep-Focus Ratio Ring (`deep_focus_secs / active_secs`)
    let dial_cx = x + w - pad - 28.0;
    let dial_cy = hero_y + 26.0;
    draw_ring_gauge(
        factories,
        rt,
        dial_cx,
        dial_cy,
        22.5,
        3.5,
        deep_pct_f,
        theme.grid,
        theme.accent,
    );
    draw_text(
        rt,
        &format!("{deep_pct_u8}%"),
        &fonts.mono_kpi_center,
        rect_f(dial_cx - 22.0, dial_cy - 10.0, 44.0, 20.0),
        theme.text,
    );
    draw_text(
        rt,
        "深度占比",
        &fonts.ui_micro_center,
        rect_f(dial_cx - 32.0, hero_y + 51.0, 64.0, 12.0),
        theme.sub,
    );

    // 4. Mini Precision Timeline Ribbon (08:00–22:00 window)
    let rib_y = y + 132.0;
    let rib_h = 24.0;
    let rib_r = rect_f(x + pad, rib_y, cw, rib_h);
    fill_round_rect(rt, rib_r, 5.0, theme.surface_subtle);
    stroke_round_rect(rt, rib_r, 5.0, theme.border, 0.8);

    let win_start = 8.0 * 3600.0;
    let win_span = 14.0 * 3600.0; // 08:00..22:00
    draw_dashed_line(
        factories,
        rt,
        rib_r.left + 4.0,
        rib_y + rib_h * 0.5,
        rib_r.right - 4.0,
        rib_y + rib_h * 0.5,
        theme.muted.with_alpha(0.28),
        0.9,
    );

    for blk in &card.timeline_blocks {
        if blk.category.is_idle() || blk.state.is_away() {
            continue;
        }
        let s = (blk.start_sod as f32 - win_start) / win_span;
        let e = (blk.end_sod as f32 - win_start) / win_span;
        if e <= 0.0 || s >= 1.0 {
            continue;
        }
        let bx0 = rib_r.left + 3.0 + s.clamp(0.0, 1.0) * (cw - 6.0);
        let bx1 = rib_r.left + 3.0 + e.clamp(0.0, 1.0) * (cw - 6.0);
        let bw = (bx1 - bx0).max(1.8);
        let br = rect_f(bx0, rib_y + 3.0, bw, rib_h - 6.0);
        let col = card_resolved_color(theme, card, blk.category, blk.category_id.as_deref());
        if blk.state.is_passive_or_meeting() {
            draw_hatched_round_rect(rt, br, 2.0, col, theme.passive_hatch_color(), 5.0);
        } else {
            fill_round_rect(rt, br, 2.0, col);
        }
        if blk.is_deep_focus {
            fill_rect(rt, rect_f(bx0, rib_y + 3.0, bw, 2.0), theme.accent);
        }
    }

    // Mini overhead emerald halo lines for deep blocks
    for db in &card.deep_blocks {
        let s = (db.start_sod as f32 - win_start) / win_span;
        let e = (db.end_sod as f32 - win_start) / win_span;
        if e <= 0.0 || s >= 1.0 {
            continue;
        }
        let bx0 = rib_r.left + 3.0 + s.clamp(0.0, 1.0) * (cw - 6.0);
        let bx1 = rib_r.left + 3.0 + e.clamp(0.0, 1.0) * (cw - 6.0);
        if bx1 - bx0 >= 6.0 {
            draw_line(rt, bx0, rib_y - 3.5, bx1, rib_y - 3.5, theme.accent, 1.4);
        }
    }

    // Compact hour ticks below ribbon (flush left margin at 08:00, uniform 9.5 DIP size, clamped inside ribbon)
    let tick_y = rib_y + rib_h + 3.0;
    for hr in [8u32, 12, 16, 20] {
        let f = ((hr as f32 * 3600.0) - win_start) / win_span;
        let tx = rib_r.left + f * cw;
        let label = format!("{hr:02}:00");
        let tw = factories
            .measure_text_width(&label, &fonts.mono_small_center)
            .max(26.0)
            + 2.0;
        let lx = if hr == 8 {
            rib_r.left
        } else {
            (tx - tw * 0.5).clamp(rib_r.left, (rib_r.right - tw).max(rib_r.left))
        };
        draw_text(
            rt,
            &label,
            &fonts.mono_small_center,
            rect_f(lx, tick_y, tw, 12.0),
            theme.muted,
        );
    }

    // 5. Top 3 Projects Horizontal Bars (respecting live custom category colors!)
    let proj_y = y + 178.0;
    let max_secs = card
        .top_projects
        .iter()
        .map(|(_, _, s, _)| *s)
        .max()
        .unwrap_or(1)
        .max(1);
    for (idx, (name, cat, secs, pct)) in card.top_projects.iter().take(3).enumerate() {
        let ry = proj_y + idx as f32 * 26.0;
        let cat_id = card
            .top_project_category_ids
            .get(idx)
            .and_then(|o| o.as_deref());
        let col = card_resolved_color(theme, card, *cat, cat_id);
        fill_round_rect(rt, rect_f(x + pad, ry + 6.0, 6.0, 6.0), 1.5, col);
        draw_text(
            rt,
            name,
            &fonts.ui_small,
            rect_f(x + pad + 12.0, ry, 108.0, 18.0),
            theme.text,
        );
        let bar_x = x + pad + 124.0;
        let bar_w = (cw - 208.0).max(60.0);
        draw_progress_bar(
            rt,
            rect_f(bar_x, ry + 6.5, bar_w, 5.0),
            *secs as f32 / max_secs as f32,
            theme.grid,
            col,
        );
        draw_text(
            rt,
            &format!("{}  {}%", fmt_duration(*secs), pct),
            &fonts.mono_small_right,
            rect_f(bar_x + bar_w + 6.0, ry, 78.0, 18.0),
            theme.sub,
        );
    }

    // 6. Minimalist Factual Colophon Footer (zero marketing copy, twin to `card_svg.rs`)
    let foot_y = y + h - 30.0;
    draw_h_divider(rt, x + pad, x + w - pad, foot_y, theme.grid);
    let foot_dot = if card.privacy_mode {
        theme.amber
    } else {
        theme.accent
    };
    fill_circle(rt, x + pad + 3.0, foot_y + 14.0, 2.5, foot_dot);
    let colophon = format!(
        "DAYDIAL · 深度 {} · 切换 {} 次",
        fmt_duration(card.deep_focus_secs),
        card.context_switches
    );
    let repo_w = 176.0_f32.min(cw * 0.42);
    let left_w = (cw - 11.0 - repo_w - 8.0).max(40.0);
    draw_text(
        rt,
        &colophon,
        &fonts.mono_small,
        rect_f(x + pad + 11.0, foot_y + 6.0, left_w, 16.0),
        theme.muted,
    );
    draw_text(
        rt,
        "GitHub · Yanagi42/daydial",
        &fonts.mono_small_right,
        rect_f(x + w - pad - repo_w, foot_y + 6.0, repo_w, 16.0),
        theme.muted,
    );
}
