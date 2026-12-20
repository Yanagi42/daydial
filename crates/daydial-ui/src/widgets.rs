//! Reusable DayDial Direct2D instrument widgets, shared formatting helpers, hit-test registry,
//! `PanelUiState`, Floating Category Picker Popover, and the unified 3:2 Shareable Focus Card
//! renderer (shared by View 4 live preview and 3× `1440×960` WIC PNG export).

use std::f32::consts::PI;
use std::time::Instant;

use chrono::{Datelike, Local, NaiveDate};
use daydial_core::analytics::period_date_range;
pub use daydial_core::format::{
    fmt_countdown_mmss, fmt_duration, fmt_duration_badge, fmt_hhmm_sod as fmt_sod_hhmm,
    fmt_time_window_sod as fmt_sod_range, focus_grade, tr,
};
use daydial_core::model::{
    CapsuleDisplayMode, Category, CategoryDef, DashboardSnapshot, DashboardTab, DaySummary,
    FocusCardData, FocusRole, FocusTimerPhase, LanguageMode, PeriodScope, ProjectDossier,
    PurgePreview, ReportScope, ReportVerbosity, RuleSelector, RulesConfig, SearchHit, ThemeMode,
    OFFLINE_APP_EXE,
};
use daydial_core::privacy::Redactor;
use daydial_core::rules::{
    default_categories, fold_install_folder_for_rule, is_browser_exe_ci, is_system_os_directory,
    normalize_win_path_display, normalize_win_path_key, suggest_folder_hierarchy_for_path,
};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    draw_arc_rad, draw_dashed_line, draw_line, draw_ring_gauge, draw_round_line, draw_text,
    fill_circle, fill_rect, fill_round_rect, hit_rect, pop_clip, push_clip, rect_f, snap_half,
    stroke_circle, stroke_round_rect, with_solid_brush, D2DFactories, DashFonts, FontFamily,
    Fonts,
};
use crate::platform::FocusTimerIpcCmd;
use crate::theme::{ColorF, Theme};

// ============================================================================
// Shared Bilingual Tabular Formatters
// ============================================================================

/// 3-letter English month abbreviation (`1..=12` -> `"Jan".."Dec"`).
pub const fn month_short_en(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "",
    }
}

pub fn fmt_weekday(date_str: &str, is_en: bool) -> &'static str {
    let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
        return "";
    };
    if is_en {
        match d.weekday() {
            chrono::Weekday::Mon => "Mon",
            chrono::Weekday::Tue => "Tue",
            chrono::Weekday::Wed => "Wed",
            chrono::Weekday::Thu => "Thu",
            chrono::Weekday::Fri => "Fri",
            chrono::Weekday::Sat => "Sat",
            chrono::Weekday::Sun => "Sun",
        }
    } else {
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
}

/// Bilingual date navigator label (`"Today · Dec 1"` / `"今日 · 12月1日"`, `"Yesterday · Nov 30"`, or `"Nov 28 · Fri"`).
pub fn fmt_date_nav(date_str: &str, today_str: &str, is_en: bool) -> String {
    let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
        return date_str.to_string();
    };
    let md = if is_en {
        format!("{} {}", month_short_en(d.month()), d.day())
    } else {
        format!("{}月{}日", d.month(), d.day())
    };
    if let Ok(today) = NaiveDate::parse_from_str(today_str, "%Y-%m-%d") {
        let diff = today.signed_duration_since(d).num_days();
        if diff == 0 {
            return if is_en {
                format!("Today · {md}")
            } else {
                format!("今日 · {md}")
            };
        } else if diff == 1 {
            return if is_en {
                format!("Yesterday · {md}")
            } else {
                format!("昨日 · {md}")
            };
        }
    }
    format!("{md} · {}", fmt_weekday(date_str, is_en))
}

/// Computes live effective daemon focus-timer state `(phase, remaining_secs, total_secs, distractions)`.
/// Returns `None` when no daemon runtime is active or the timer is `Idle`.
pub fn active_daemon_timer(snapshot: &DashboardSnapshot) -> Option<(FocusTimerPhase, u32, u32, u32)> {
    let rt = snapshot.daemon_runtime.as_ref()?;
    if !rt.timer_phase.is_active() {
        return None;
    }
    let remaining = match rt.timer_phase {
        FocusTimerPhase::Focusing | FocusTimerPhase::Breaking => {
            if let Some(ends_at) = rt.timer_ends_at_unix {
                let now = Local::now().timestamp();
                ends_at.saturating_sub(now).clamp(0, u32::MAX as i64) as u32
            } else {
                rt.timer_remaining_secs
            }
        }
        FocusTimerPhase::Paused => rt.timer_remaining_secs,
        FocusTimerPhase::FocusDone | FocusTimerPhase::Idle => 0,
    };
    Some((rt.timer_phase, remaining, rt.timer_total_secs, rt.timer_distractions))
}

fn fmt_naive_date_range(s: NaiveDate, e: NaiveDate, compact: bool, is_en: bool) -> String {
    if compact {
        format!("{:02}/{:02}–{:02}/{:02}", s.month(), s.day(), e.month(), e.day())
    } else if is_en {
        if s.year() == e.year() && s.month() == e.month() {
            format!("{} {}–{}", month_short_en(s.month()), s.day(), e.day())
        } else {
            format!(
                "{} {} – {} {}",
                month_short_en(s.month()),
                s.day(),
                month_short_en(e.month()),
                e.day()
            )
        }
    } else if s.year() == e.year() && s.month() == e.month() {
        format!("{}月{}日–{}日", s.month(), s.day(), e.day())
    } else {
        format!("{}月{}日–{}月{}日", s.month(), s.day(), e.month(), e.day())
    }
}

/// Formats an inclusive custom range `[start, end]` concisely in Chinese or English.
pub fn fmt_custom_range(start_str: &str, end_str: &str, compact: bool, is_en: bool) -> String {
    let (Ok(s), Ok(e)) = (
        NaiveDate::parse_from_str(start_str, "%Y-%m-%d"),
        NaiveDate::parse_from_str(end_str, "%Y-%m-%d"),
    ) else {
        return format!("{start_str}–{end_str}");
    };
    fmt_naive_date_range(s, e, compact, is_en)
}

/// Bilingual period-aware Date Navigator label.
pub fn fmt_period_nav(
    scope: PeriodScope,
    date_str: &str,
    today_str: &str,
    compact: bool,
    is_en: bool,
) -> String {
    match scope {
        PeriodScope::Day => fmt_date_nav(date_str, today_str, is_en),
        PeriodScope::Week => {
            let Ok(anchor) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
                return date_str.to_string();
            };
            let today = NaiveDate::parse_from_str(today_str, "%Y-%m-%d").unwrap_or(anchor);
            let (s, e) = period_date_range(PeriodScope::Week, anchor, today);
            fmt_naive_date_range(s, e, compact, is_en)
        }
        PeriodScope::Month => {
            let Ok(anchor) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
                return date_str.to_string();
            };
            if is_en {
                format!("{} {}", month_short_en(anchor.month()), anchor.year())
            } else {
                format!("{}年{}月", anchor.year(), anchor.month())
            }
        }
        PeriodScope::Custom => date_str.to_string(),
    }
}

/// Rounded percentage `0..=100` (`part / total`).
#[inline]
pub(crate) fn pct_u8(part: u32, total: u32) -> u8 {
    if total == 0 {
        return 0;
    }
    ((part as u64 * 100 + total as u64 / 2) / total as u64).min(100) as u8
}

/// Reference "today" date string (demo anchor date when `snapshot.is_demo`, else local calendar date).
pub(crate) fn reference_today_str(snapshot: &DashboardSnapshot) -> String {
    if snapshot.is_demo && !snapshot.rhythm.anchor_date.is_empty() {
        snapshot.rhythm.anchor_date.clone()
    } else {
        Local::now().format("%Y-%m-%d").to_string()
    }
}

/// Auto-zoomed timeline `[start_sod, end_sod]` window for a day (or `[0, 86400]` when `full_24h`).
pub(crate) fn compute_timeline_window(day: &DaySummary, full_24h: bool) -> (u32, u32) {
    if full_24h {
        return (0, 86_400);
    }
    let mut min_sod = u32::MAX;
    let mut max_sod = 0u32;
    for blk in &day.timeline {
        if blk.category.is_idle() || blk.state.is_away() || blk.duration_secs == 0 {
            continue;
        }
        min_sod = min_sod.min(blk.start_sod);
        max_sod = max_sod.max(blk.end_sod);
    }
    if min_sod >= max_sod {
        return (8 * 3600, 20 * 3600);
    }
    let first_h = (min_sod / 3600).min(8);
    let start_h = (first_h / 2) * 2;
    let last_h = ((max_sod + 3599) / 3600).min(24);
    let mut end_h = (last_h + 1).max(20).min(24);
    if end_h % 2 != 0 && end_h < 24 {
        end_h += 1;
    }
    if end_h <= start_h + 4 {
        end_h = (start_h + 12).min(24);
    }
    (start_h * 3600, end_h * 3600)
}

/// True when `app_exe` is empty or one of DayDial's synthetic non-executable sentinels
/// (`__offline__`, `offline`, `__system__`).
#[inline]
pub(crate) fn is_sentinel_app_exe(exe: &str) -> bool {
    let t = exe.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case(OFFLINE_APP_EXE)
        || t.eq_ignore_ascii_case("offline")
        || t.eq_ignore_ascii_case("__system__")
}

/// Builds a `Redactor` deterministically seeded with today's projects and configured projects
/// so redacted `Project A / B / ...` labels match across Today, Popover, and Projects views.
pub(crate) fn make_seeded_redactor(snapshot: &DashboardSnapshot, privacy_mode: bool) -> Redactor {
    let mut redactor = Redactor::new(privacy_mode, snapshot.config.language);
    if privacy_mode {
        let day_names: Vec<&str> = snapshot.day.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(day_names);
        let cfg_names: Vec<&str> = snapshot
            .rules
            .projects
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        redactor.seed_projects(cfg_names);
    }
    redactor
}

/// Advances `(cat, cat_id)` to the next non-hidden category in `rules.categories`
/// (falling back to `Category::next_assignable()` if `categories` is empty).
pub(crate) fn cycle_visible_category(
    rules: &RulesConfig,
    cat: &mut Category,
    cat_id: &mut Option<String>,
) {
    let visible_cats: Vec<&CategoryDef> = rules.categories.iter().filter(|c| !c.hidden).collect();
    if visible_cats.is_empty() {
        *cat = cat.next_assignable();
        *cat_id = Some(cat.builtin_id().to_string());
    } else {
        let cur_id = cat_id.as_deref().unwrap_or_else(|| cat.builtin_id());
        let cur_idx = visible_cats
            .iter()
            .position(|c| c.id.eq_ignore_ascii_case(cur_id))
            .unwrap_or(0);
        let next = visible_cats[(cur_idx + 1) % visible_cats.len()];
        *cat_id = Some(next.id.clone());
        *cat = Category::from_builtin_id(&next.id).unwrap_or(Category::Uncategorized);
    }
}

/// Formats a canonical selector expression for an app or browser site (`app:@browser dom:...`,
/// `app:@browser`, or `app:<exe>`).
pub(crate) fn build_app_or_site_selector_text(app_exe: &str, domain: Option<&str>) -> String {
    if let Some(dom) = domain.map(str::trim).filter(|s| !s.is_empty()) {
        RuleSelector {
            match_app: vec!["@browser".to_string()],
            match_domain: vec![dom.to_string()],
            ..RuleSelector::default()
        }
        .format_editor_text()
    } else if is_browser_exe_ci(app_exe) || app_exe.trim().eq_ignore_ascii_case("@browser") {
        RuleSelector {
            match_app: vec!["@browser".to_string()],
            ..RuleSelector::default()
        }
        .format_editor_text()
    } else {
        RuleSelector {
            match_app: vec![app_exe.trim().to_string()],
            ..RuleSelector::default()
        }
        .format_editor_text()
    }
}

/// Builds a `FocusCardData` snapshot for View 4 preview & PNG/SVG export via `daydial-core`'s
/// unified `build_focus_card_data_with_rules_in_lang` / `build_period_card_in_lang` (populating
/// custom category swatches & applying `Redactor::for_export` for global `P` + sensitive locks).
pub fn build_focus_card_data(
    snapshot: &DashboardSnapshot,
    scope: ReportScope,
    privacy_mode: bool,
) -> FocusCardData {
    let lang = snapshot.config.language;
    match scope {
        ReportScope::Custom => {
            if let Some(period) = snapshot
                .period_custom
                .as_ref()
                .or(snapshot.period_week.as_ref())
            {
                return daydial_core::analytics::build_period_card_in_lang(
                    period,
                    &snapshot.rules,
                    privacy_mode,
                    lang,
                );
            }
        }
        ReportScope::Weekly => {
            if let Some(period) = &snapshot.period_week {
                return daydial_core::analytics::build_period_card_in_lang(
                    period,
                    &snapshot.rules,
                    privacy_mode,
                    lang,
                );
            }
        }
        ReportScope::Daily => {}
    }
    daydial_core::analytics::build_focus_card_data_with_rules_in_lang(
        &snapshot.day,
        &snapshot.rhythm,
        &snapshot.rules,
        scope,
        privacy_mode,
        lang,
    )
}

// ============================================================================
// Category Picker & View 3 Mode Types
// ============================================================================

/// Subpage inside View 3 (`项目与规则` / `Settings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSubpage {
    #[default]
    Main,
    FocusGroups,
    RulesStudio,
}

/// Target receiving a native `IFileOpenDialog` (`FOS_PICKFOLDERS`) selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderPickTarget {
    RuleEditor,
    FocusGroupSelector,
    /// Zero-code 2-click `+ 选文件夹…` flow in `目录归类`: creates `1000`-priority folder rule & pops open Category Picker.
    DirectFolderRule,
}

/// Right-hand sub-tab inside View 3 `RulesStudio` (`目录归类 | 规则列表 | 分类管理`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectsRightMode {
    #[default]
    Folders,
    Rules,
    Categories,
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
    /// Direct 1-click plain folder rule creation from `目录归类` Detected Libraries (`[设为分类 ▾]` / `[其他 ▾]`).
    FolderPattern {
        pattern: String,
        friendly_name: String,
    },
}

/// Selectable scope pill in the Today / Popover Category Picker Scope Bar (`作用范围`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerScopeChoice {
    /// Default single-app `1100`-priority rule (`[仅 <App名>]`).
    SingleApp { chip_label: String },
    /// In-place `1000`-priority plain folder rule (`[Steam 游戏库]`, `[上级 D:\Tools]`, etc.).
    Folder {
        pattern: String,
        chip_label: String,
        friendly_name: String,
    },
}

/// Which surface currently owns the panel's single native Win32 `EDIT` control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineEditKind {
    Rule,
    RuleSearch,
    Category,
    Search,
    /// Search box inside the floating UI Font picker popover.
    FontSearch,
    OfflineLog,
    SegmentNote,
    ProjectEditorName,
    ProjectEditorAliases,
    ProjectQuickNew,
    FocusGroupName,
    FocusGroupSelector,
}

/// Active Floating Category Picker Popover state anchored to a clicked category pill.
#[derive(Debug, Clone, PartialEq)]
pub struct CategoryPickerState {
    pub target: CategoryPickerTarget,
    pub anchor: D2D_RECT_F,
    pub current_cat_id: String,
}

/// Semantic target for the unified Floating Project Picker Popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectPickerTarget {
    /// Non-destructive per-segment project override targeting `[start_unix, end_unix)` on `date`.
    Segment {
        date: String,
        start_unix: i64,
        end_unix: i64,
    },
    /// Project binding inside the Offline Activity create/edit modal.
    OfflineLog,
    /// Project binding inside the Rule Editor drawer.
    RuleEditor,
    /// Choose target project to merge `source` (and its aliases) into.
    MergeSource(String),
}

/// Active Floating Project Picker Popover state anchored to a clicked project button.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectPickerState {
    pub target: ProjectPickerTarget,
    pub anchor: D2D_RECT_F,
    pub current_project: String,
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
    ToggleLanguage,
    SetLanguage(LanguageMode),

    // View 1: Today
    TimelineRangeToggle,
    TimelineCategoryFilter(Category),
    TimelineBlock(usize),
    ScrubberShield,
    ScrubberClose,
    TodayPopoverQuickCat,
    TodayPopoverSegmentCat,
    TodayPopoverSegmentProject,
    TodayPopoverSegmentNote,
    EditOffline,
    UndoOffline,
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
    CustomRangePreset(u32),
    CustomRangeStartDelta(i32),
    CustomRangeEndDelta(i32),
    ToggleFocusPopover,
    FocusCustomMinsDelta(i32),
    FocusTimerCmd(FocusTimerIpcCmd),
    OpenProjectDossier(String),
    DossierWindowDays(u32),
    DossierClose,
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
    EmptyToggleAutostart,
    EmptyOpenDemo,

    // View 2: Rhythm
    HeatmapMetric(u8),
    HeatmapDay(String),
    SpotlightOpenDay(String),
    ChronoHour(u8),
    WeeklyBar(usize),

    // View 3: Projects & Rules + Custom Category Manager + Preferences & Data Hygiene
    AddProject,
    ProjectEdit(usize),
    ProjectMergeStart(usize),
    ProjectCycleCat(usize),
    ProjectToggleSensitive(usize),
    ProjectEditorFocus(u8),
    ProjectEditorCycleCat,
    ProjectEditorToggleSensitive,
    ProjectEditorSave,
    ProjectEditorCancel,
    ToggleBrowserUia,
    ToggleMediaAfkGuard,
    SetAfkTimeout(u32),
    SettingsDeepGoal(u32),
    SettingsDeepMinSecs(u32),
    SettingsDeepGraceSecs(u32),
    SettingsToggleRecordTitles,
    SettingsRemoveIgnoredApp(String),
    SettingsNextIgnored(usize),
    SettingsSubpage(SettingsSubpage),
    SettingsToggleCapsuleVisible,
    SettingsCapsuleDisplayMode(CapsuleDisplayMode),
    SettingsDistractionNudge(u32),
    SettingsStretchNudge(u32),
    SettingsToggleTempSurface,
    SettingsToggleAutostart,
    SettingsUiScale(u16),
    SettingsUiScaleStep(i8),
    /// Opens/closes the UI font family picker popover.
    SettingsFontPickerToggle,
    /// Selects a font family by index into `ui.font_families` (0 = follow language default).
    SettingsFontSelect(usize),
    /// Scrollbar track of the floating font picker (drag to scroll).
    SettingsFontScrollbar,
    SettingsRetentionDays(u32),
    SettingsToggleHotkeys,
    SettingsCycleHotkeyPrivacy,
    SettingsCycleHotkeyFocus,
    SettingsHotkeyFocusMins(u32),
    OpenRetentionPurgePreview,
    OpenAppPurgeModal,
    PurgeSelectApp(usize),
    PurgeConfirm,
    PurgeClose,
    BackupLocalData,
    OpenDataDir,
    OpenGithubRepo,
    OpenReleaseNotes,
    OpenGithubIssues,
    RuleFilterCatId(Option<String>),
    RuleFilterCustomOnly,
    RuleFilterDistraction,
    RuleToggleBuiltinGroup,
    RuleToggleAllBuiltinsEnabled(bool),
    RuleClearAllBuiltins,
    RuleRestoreDefaults,
    RuleSearchToggle,
    RuleSearchClear,
    ToggleRuleEditor,
    RuleEditorCycleCat,
    RuleEditorCycleProject,
    RuleEditorToggleDistraction,
    RuleEditorPickFolder,
    RuleEditorAppendSuggestion(String),
    RuleEditorSave,
    RuleEditorCancel,
    RuleCycleCat(usize),
    RuleToggleEnabled(usize),
    RuleToggleDistraction(usize),
    RuleDelete(usize),
    RuleDeleteOrReset(usize),
    ProjectsRightMode(ProjectsRightMode),
    FoldersPickNew,
    /// Non-clickable row hover target so `on_mouse_move` immediately invalidates & tracks tooltips.
    FolderCandidateRow(usize),
    /// Non-clickable row hover target for active folder rules in `ProjectsRightMode::Folders`.
    FolderRuleRow(usize),
    FolderCandidateQuickAssign {
        pattern: String,
        friendly_name: String,
        category_id: String,
    },
    FolderCandidatePickCat {
        index: usize,
        pattern: String,
        friendly_name: String,
    },
    FolderRuleCycleCat(usize),
    FolderRuleSetPattern {
        rule_id: String,
        new_pattern: String,
    },
    CategoryAddNew,
    CategoryEditRow(String),
    CategoryCycleRole(String),
    CategoryToggleHidden(String),
    CategoryDelete(String),
    CategoryReset(String),
    CategoryEditorColor(String),
    CategoryEditorRole(FocusRole),
    CategoryEditorSave,
    CategoryEditorCancel,

    // View 3 Subpage: Focus Groups Studio
    FocusGroupCreateNew,
    FocusGroupSelect(String),
    FocusGroupToggleEnabled(String),
    FocusGroupDelete(String),
    FocusGroupStartRename,
    FocusGroupRenameSave,
    FocusGroupRenameCancel,
    /// Non-clickable member chip hover target so `on_mouse_move` tracks tooltips smoothly.
    FocusGroupMemberChip(usize),
    FocusGroupRemoveMember(usize),
    FocusGroupQuickAddApp {
        app_exe: String,
        domain: Option<String>,
        display_name: String,
    },
    FocusGroupQuickAddSelector(String),
    FocusGroupSelectorFocus,
    FocusGroupPickFolder,
    FocusGroupSelectorAdd,

    // Unified Floating Category Picker Popover (top Z-layer)
    CatPickerSetScope(usize),
    CatPickerSelect(String),
    CatPickerManageFolders,
    CatPickerAddToFocusGroup,
    CatPickerManage,
    CatPickerIgnoreApp,

    // Unified Floating Project Picker Popover (top Z-layer)
    ProjPickerSelect(String),
    ProjPickerClear,
    ProjPickerToggleNew,
    ProjPickerConfirmNew,

    // View 4: Share & Reports
    ShareCardScope(ReportScope),
    ShareCardTheme(Option<ThemeMode>),
    ShareExportPng,
    ShareExportSvg,
    ShareExportJson,
    ShareExportCsv,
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

    /// Reverse-order hit test returning both the winning `HitId` and its exact rendered DIP rect.
    pub fn hit_test_with_rect(&self, x: f32, y: f32) -> Option<(&HitId, D2D_RECT_F)> {
        self.regions
            .iter()
            .rev()
            .find(|r| hit_rect(&r.rect, x, y))
            .map(|r| (&r.id, r.rect))
    }

    /// Reverse-order hit test so topmost popovers/overlays take priority over cards underneath.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<&HitId> {
        self.hit_test_with_rect(x, y).map(|(id, _)| id)
    }

    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }

    #[cfg(test)]
    pub fn has_hit(&self, pred: impl Fn(&HitId) -> bool) -> bool {
        self.regions.iter().any(|r| pred(&r.id))
    }

    pub fn find_rect(&self, pred: impl Fn(&HitId) -> bool) -> Option<D2D_RECT_F> {
        self.regions.iter().rev().find(|r| pred(&r.id)).map(|r| r.rect)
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

    // UI Font Family Picker Popover (Preferences → UI font)
    pub font_picker_open: bool,
    /// Anchor rect of the dropdown trigger (set by Preferences each frame).
    pub font_picker_anchor: Option<D2D_RECT_F>,
    /// Popover bounds (for outside-click dismissal).
    pub font_picker_bounds: Option<D2D_RECT_F>,
    pub font_picker_scroll: f32,
    /// Cached system font families (index 0 is reserved for "follow language default").
    pub font_families: Vec<FontFamily>,
    /// Search query filtering the font list (matches display name or original English name).
    pub font_picker_query: String,
    /// Native `EDIT` rect for the font picker search box (set each frame while open).
    pub font_picker_edit_rect: Option<D2D_RECT_F>,
    /// Scrollbar thumb drag state: `(start_mouse_y, start_scroll, scroll_per_px, max_scroll)`.
    pub font_picker_scroll_drag: Option<(f32, f32, f32, f32)>,
    /// Scrollbar drag metrics published by the renderer each frame:
    /// `(scroll_per_px, max_scroll)`.
    pub font_picker_scroll_meta: Option<(f32, f32)>,
    /// Keyboard-highlighted row slot (0 = follow language default, n = filtered[n-1]).
    pub font_picker_highlight: Option<usize>,

    // Unified Floating Category Picker Popover
    pub cat_picker: Option<CategoryPickerState>,
    pub cat_picker_bounds: Option<D2D_RECT_F>,
    pub cat_picker_scroll: f32,
    pub cat_picker_scope_idx: usize,

    // Unified Floating Project Picker Popover (Segment / Offline / Rule / Merge)
    pub proj_picker: Option<ProjectPickerState>,
    pub proj_picker_bounds: Option<D2D_RECT_F>,
    pub proj_picker_scroll: f32,
    pub proj_picker_new_mode: bool,
    pub proj_picker_new_text: String,
    pub proj_picker_new_edit_rect: Option<D2D_RECT_F>,

    // Focus Sprint Launcher Popover (Hero quick custom-duration launcher)
    pub focus_custom_mins: u32,
    pub focus_popover_open: bool,
    pub focus_popover_bounds: Option<D2D_RECT_F>,

    // Tray Popover state
    pub popover_show_projects: bool,
    pub popover_scroll: f32,

    // View 1: Today (Day / Week / Month / Custom rollup + ribbon drag-to-measure)
    pub period_scope: PeriodScope,
    pub custom_range_start: Option<String>,
    pub custom_range_end: Option<String>,
    pub timeline_24h: bool,
    pub timeline_cat_filter: Option<Category>,
    pub timeline_custom_cat_filter: Option<String>,
    pub selected_project: Option<String>,
    pub selected_app: Option<(String, Option<String>)>,
    pub browser_uia_tip_dismissed: bool,
    pub hovered_timeline_idx: Option<usize>,
    pub pinned_timeline_idx: Option<usize>,
    pub pending_offline_undo: Option<(i64, i64)>,
    pub pending_overlap: Option<(i64, i64)>,
    pub timeline_ribbon_rect: Option<D2D_RECT_F>,
    pub timeline_drag_anchor_x: Option<f32>,
    pub timeline_drag_cur_x: Option<f32>,
    pub timeline_dragging: bool,
    pub project_sort_deep: bool,
    pub app_sort_interrupts: bool,
    pub project_scroll: f32,
    pub app_scroll: f32,

    // Single-Project Cross-Day Dossier Modal
    pub dossier_open: bool,
    pub dossier_project: String,
    pub dossier_window_days: u32,
    pub dossier_data: Option<ProjectDossier>,
    pub dossier_scroll: f32,
    pub dossier_card_bounds: Option<D2D_RECT_F>,

    // View 2: Rhythm
    pub heatmap_metric: u8, // 0 = Deep Focus, 1 = Total Active
    pub hovered_heatmap_date: Option<String>,
    pub selected_heatmap_date: Option<String>,
    pub hovered_chrono_hour: Option<u8>,
    pub hovered_week_idx: Option<usize>,

    // View 3: Projects, Rules, Category Manager, Focus Groups & Preferences
    pub settings_subpage: SettingsSubpage,
    pub editor_generation: u64,
    pub preferences_scroll: f32,
    pub projects_split_x: f32,
    pub ignored_offset: usize,
    pub projects_right_mode: ProjectsRightMode,
    pub project_list_scroll: f32,
    pub folders_scroll: f32,
    /// Newly picked folder rule `(rule_id, Vec<(chip_zh, chip_en, pattern)>)` for 1-click level widening/narrowing.
    pub folders_recent_picked: Option<(String, Vec<(String, String, String)>)>,
    pub rules_scroll: f32,
    pub categories_scroll: f32,
    pub rule_cat_id_filter: Option<String>,
    pub rule_custom_only: bool,
    pub rule_distraction_only: bool,
    pub builtin_rules_collapsed: bool,
    pub restore_builtin_rules_armed: bool,
    pub clear_builtin_rules_armed: bool,
    pub rule_search_open: bool,
    pub rule_search_query: String,
    pub rule_search_edit_rect: Option<D2D_RECT_F>,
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

    // Focus Groups Studio (View 3 full-width subpage)
    pub selected_focus_group_id: Option<String>,
    pub focus_group_list_scroll: f32,
    pub focus_group_detail_scroll: f32,
    pub focus_group_name_open: bool,
    pub focus_group_name_input: String,
    pub focus_group_name_edit_rect: Option<D2D_RECT_F>,
    pub focus_group_selector_open: bool,
    pub focus_group_selector_input: String,
    pub focus_group_selector_edit_rect: Option<D2D_RECT_F>,
    pub focus_group_today_baseline: Option<(String, u32, u32)>,

    // Project Create / Edit Modal (View 3)
    pub proj_editor_open: bool,
    pub proj_editor_orig_name: Option<String>,
    pub proj_editor_name: String,
    pub proj_editor_aliases: String,
    pub proj_editor_cat: Category,
    pub proj_editor_cat_id: Option<String>,
    pub proj_editor_sensitive: bool,
    pub proj_editor_focus: u8, // 0 = name, 1 = aliases
    pub proj_editor_name_rect: Option<D2D_RECT_F>,
    pub proj_editor_aliases_rect: Option<D2D_RECT_F>,
    pub proj_editor_card_bounds: Option<D2D_RECT_F>,

    // Data Purge Preview & Confirm Modal (Preferences)
    pub recorded_apps: Vec<(String, String, u32)>,
    pub purge_modal_open: bool,
    pub purge_modal_card_bounds: Option<D2D_RECT_F>,
    pub purge_modal_scroll: f32,
    pub purge_selected_app: Option<(String, String)>,
    pub purge_retention_days: Option<u32>,
    pub purge_preview: Option<PurgePreview>,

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

    // Append-Only Offline Activity Log Sheet (Create & Edit) + Non-Intrusive AFK Return Banner
    pub offline_log_open: bool,
    pub offline_log_edit_orig: Option<(i64, i64)>,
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
            font_picker_open: false,
            font_picker_anchor: None,
            font_picker_bounds: None,
            font_picker_scroll: 0.0,
            font_families: Vec::new(),
            font_picker_query: String::new(),
            font_picker_edit_rect: None,
            font_picker_scroll_drag: None,
            font_picker_scroll_meta: None,
            font_picker_highlight: None,
            cat_picker: None,
            cat_picker_bounds: None,
            cat_picker_scroll: 0.0,
            cat_picker_scope_idx: 0,
            proj_picker: None,
            proj_picker_bounds: None,
            proj_picker_scroll: 0.0,
            proj_picker_new_mode: false,
            proj_picker_new_text: String::new(),
            proj_picker_new_edit_rect: None,
            focus_custom_mins: 25,
            focus_popover_open: false,
            focus_popover_bounds: None,
            popover_show_projects: false,
            popover_scroll: 0.0,
            period_scope: PeriodScope::Day,
            custom_range_start: None,
            custom_range_end: None,
            timeline_24h: false,
            timeline_cat_filter: None,
            timeline_custom_cat_filter: None,
            selected_project: None,
            selected_app: None,
            browser_uia_tip_dismissed: false,
            hovered_timeline_idx: None,
            pinned_timeline_idx: None,
            pending_offline_undo: None,
            pending_overlap: None,
            timeline_ribbon_rect: None,
            timeline_drag_anchor_x: None,
            timeline_drag_cur_x: None,
            timeline_dragging: false,
            project_sort_deep: false,
            app_sort_interrupts: false,
            project_scroll: 0.0,
            app_scroll: 0.0,
            dossier_open: false,
            dossier_project: String::new(),
            dossier_window_days: 30,
            dossier_data: None,
            dossier_scroll: 0.0,
            dossier_card_bounds: None,
            heatmap_metric: 0,
            hovered_heatmap_date: None,
            selected_heatmap_date: None,
            hovered_chrono_hour: None,
            hovered_week_idx: None,
            settings_subpage: SettingsSubpage::Main,
            editor_generation: 0,
            preferences_scroll: 0.0,
            projects_split_x: 400.0,
            ignored_offset: 0,
            projects_right_mode: ProjectsRightMode::Folders,
            project_list_scroll: 0.0,
            folders_scroll: 0.0,
            folders_recent_picked: None,
            rules_scroll: 0.0,
            categories_scroll: 0.0,
            rule_cat_id_filter: None,
            rule_custom_only: false,
            rule_distraction_only: false,
            builtin_rules_collapsed: false,
            restore_builtin_rules_armed: false,
            clear_builtin_rules_armed: false,
            rule_search_open: false,
            rule_search_query: String::new(),
            rule_search_edit_rect: None,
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
            selected_focus_group_id: None,
            focus_group_list_scroll: 0.0,
            focus_group_detail_scroll: 0.0,
            focus_group_name_open: false,
            focus_group_name_input: String::new(),
            focus_group_name_edit_rect: None,
            focus_group_selector_open: false,
            focus_group_selector_input: String::new(),
            focus_group_selector_edit_rect: None,
            focus_group_today_baseline: None,
            proj_editor_open: false,
            proj_editor_orig_name: None,
            proj_editor_name: String::new(),
            proj_editor_aliases: String::new(),
            proj_editor_cat: Category::Engineering,
            proj_editor_cat_id: Some("engineering".to_string()),
            proj_editor_sensitive: false,
            proj_editor_focus: 0,
            proj_editor_name_rect: None,
            proj_editor_aliases_rect: None,
            proj_editor_card_bounds: None,
            recorded_apps: Vec::new(),
            purge_modal_open: false,
            purge_modal_card_bounds: None,
            purge_modal_scroll: 0.0,
            purge_selected_app: None,
            purge_retention_days: None,
            purge_preview: None,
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
            offline_log_edit_orig: None,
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
    #[inline]
    pub fn bump_editor_generation(&mut self) {
        self.editor_generation = self.editor_generation.wrapping_add(1);
    }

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

    /// Single source of truth for which inline/modal text editor currently owns the native Win32
    /// `EDIT` control (if any), honoring blocking popovers (`cat_picker`, non-create `proj_picker`,
    /// `focus_popover`, `dossier`, `purge_modal`).
    fn active_inline_kind(&self) -> Option<InlineEditKind> {
        if self.proj_picker.is_some() && self.proj_picker_new_mode {
            return Some(InlineEditKind::ProjectQuickNew);
        }
        if self.cat_picker.is_some()
            || self.proj_picker.is_some()
            || self.focus_popover_open
            || self.dossier_open
            || self.purge_modal_open
        {
            return None;
        }
        if self.font_picker_open {
            return Some(InlineEditKind::FontSearch);
        }
        if self.search_open {
            return Some(InlineEditKind::Search);
        }
        if self.proj_editor_open {
            return Some(if self.proj_editor_focus == 1 {
                InlineEditKind::ProjectEditorAliases
            } else {
                InlineEditKind::ProjectEditorName
            });
        }
        if self.offline_log_open {
            return Some(InlineEditKind::OfflineLog);
        }
        if self.seg_note_open {
            return Some(InlineEditKind::SegmentNote);
        }
        if self.cat_editor_open {
            return Some(InlineEditKind::Category);
        }
        if self.rule_editor_open {
            return Some(InlineEditKind::Rule);
        }
        if self.rule_search_open {
            return Some(InlineEditKind::RuleSearch);
        }
        if self.settings_subpage == SettingsSubpage::FocusGroups {
            if self.focus_group_name_open {
                return Some(InlineEditKind::FocusGroupName);
            }
            if self.focus_group_selector_open {
                return Some(InlineEditKind::FocusGroupSelector);
            }
        }
        None
    }

    /// Returns the topmost inline text editor and its target DIP rect (if open & laid out).
    pub fn active_inline_edit(&self) -> Option<(InlineEditKind, D2D_RECT_F)> {
        let kind = self.active_inline_kind()?;
        let rect = match kind {
            InlineEditKind::ProjectQuickNew => self.proj_picker_new_edit_rect,
            InlineEditKind::Search => self.search_edit_rect,
            InlineEditKind::FontSearch => self.font_picker_edit_rect,
            InlineEditKind::ProjectEditorName => self.proj_editor_name_rect,
            InlineEditKind::ProjectEditorAliases => self.proj_editor_aliases_rect,
            InlineEditKind::OfflineLog => self.offline_log_edit_rect,
            InlineEditKind::SegmentNote => self.seg_note_edit_rect,
            InlineEditKind::Category | InlineEditKind::Rule => self.rule_editor_edit_rect,
            InlineEditKind::RuleSearch => self.rule_search_edit_rect,
            InlineEditKind::FocusGroupName => self.focus_group_name_edit_rect,
            InlineEditKind::FocusGroupSelector => self.focus_group_selector_edit_rect,
        }?;
        Some((kind, rect))
    }

    /// Reads the text buffer currently owned by the active native Win32 `EDIT` control.
    pub fn active_inline_text(&self) -> &str {
        match self.active_inline_kind() {
            Some(InlineEditKind::ProjectQuickNew) => &self.proj_picker_new_text,
            Some(InlineEditKind::Search) => &self.search_query,
            Some(InlineEditKind::FontSearch) => &self.font_picker_query,
            Some(InlineEditKind::ProjectEditorName) => &self.proj_editor_name,
            Some(InlineEditKind::ProjectEditorAliases) => &self.proj_editor_aliases,
            Some(InlineEditKind::OfflineLog) => &self.offline_log_title,
            Some(InlineEditKind::SegmentNote) => &self.seg_note_text,
            Some(InlineEditKind::Category | InlineEditKind::Rule) => &self.rule_editor_pattern,
            Some(InlineEditKind::RuleSearch) => &self.rule_search_query,
            Some(InlineEditKind::FocusGroupName) => &self.focus_group_name_input,
            Some(InlineEditKind::FocusGroupSelector) => &self.focus_group_selector_input,
            None => "",
        }
    }

    /// Updates the text buffer currently owned by the active native Win32 `EDIT` control.
    pub fn set_active_inline_text(&mut self, text: String) {
        match self.active_inline_kind() {
            Some(InlineEditKind::ProjectQuickNew) => self.proj_picker_new_text = text,
            Some(InlineEditKind::Search) => {
                self.search_query = text;
                self.search_scroll = 0.0;
            }
            Some(InlineEditKind::FontSearch) => {
                // Only reset the list state when the query actually changed: the Enter path
                // re-syncs the same text right before `on_inline_edit_enter`, and wiping the
                // highlight there would make Enter a no-op.
                if self.font_picker_query != text {
                    self.font_picker_query = text;
                    self.font_picker_scroll = 0.0;
                    self.font_picker_highlight = None;
                }
            }
            Some(InlineEditKind::ProjectEditorName) => self.proj_editor_name = text,
            Some(InlineEditKind::ProjectEditorAliases) => self.proj_editor_aliases = text,
            Some(InlineEditKind::OfflineLog) => self.offline_log_title = text,
            Some(InlineEditKind::SegmentNote) => self.seg_note_text = text,
            Some(InlineEditKind::Category | InlineEditKind::Rule) => {
                self.rule_editor_pattern = text;
            }
            Some(InlineEditKind::RuleSearch) => {
                self.rule_search_query = text;
                self.rules_scroll = 0.0;
            }
            Some(InlineEditKind::FocusGroupName) => self.focus_group_name_input = text,
            Some(InlineEditKind::FocusGroupSelector) => self.focus_group_selector_input = text,
            None => {}
        }
    }

    /// True whenever any modal floating sheet/overlay is active above the underlying view.
    pub fn has_blocking_modal(&self) -> bool {
        self.search_open
            || self.offline_log_open
            || self.seg_note_open
            || self.dossier_open
            || self.proj_editor_open
            || self.purge_modal_open
    }

    /// True whenever any inline/modal text editor actively owns the native Win32 `EDIT` control.
    pub fn active_text_editor_open(&self) -> bool {
        self.active_inline_kind().is_some()
    }

    pub fn close_search(&mut self) {
        self.bump_editor_generation();
        self.search_open = false;
        self.search_edit_rect = None;
        self.search_card_bounds = None;
    }

    pub fn close_offline_log(&mut self) {
        self.bump_editor_generation();
        self.offline_log_open = false;
        self.offline_log_edit_orig = None;
        self.offline_log_edit_rect = None;
        self.offline_log_card_bounds = None;
    }

    pub fn close_seg_note(&mut self) {
        self.bump_editor_generation();
        self.seg_note_open = false;
        self.seg_note_edit_rect = None;
        self.seg_note_card_bounds = None;
    }

    pub fn close_cat_picker(&mut self) {
        self.cat_picker = None;
        self.cat_picker_bounds = None;
        self.cat_picker_scroll = 0.0;
        self.cat_picker_scope_idx = 0;
    }

    pub fn close_proj_picker(&mut self) {
        self.proj_picker = None;
        self.proj_picker_bounds = None;
        self.proj_picker_scroll = 0.0;
        self.proj_picker_new_mode = false;
        self.proj_picker_new_text.clear();
        self.proj_picker_new_edit_rect = None;
    }

    pub fn close_focus_popover(&mut self) {
        self.focus_popover_open = false;
        self.focus_popover_bounds = None;
    }

    pub fn close_font_picker(&mut self) {
        self.bump_editor_generation();
        self.font_picker_open = false;
        self.font_picker_anchor = None;
        self.font_picker_bounds = None;
        self.font_picker_scroll = 0.0;
        self.font_picker_query.clear();
        self.font_picker_edit_rect = None;
        self.font_picker_scroll_drag = None;
        self.font_picker_highlight = None;
    }

    pub fn close_dossier(&mut self) {
        self.dossier_open = false;
        self.dossier_project.clear();
        self.dossier_data = None;
        self.dossier_scroll = 0.0;
        self.dossier_card_bounds = None;
    }

    pub fn close_proj_editor(&mut self) {
        self.proj_editor_open = false;
        self.proj_editor_orig_name = None;
        self.proj_editor_name.clear();
        self.proj_editor_aliases.clear();
        self.proj_editor_focus = 0;
        self.proj_editor_name_rect = None;
        self.proj_editor_aliases_rect = None;
        self.proj_editor_card_bounds = None;
    }

    pub fn close_purge_modal(&mut self) {
        self.purge_modal_open = false;
        self.purge_modal_card_bounds = None;
        self.purge_modal_scroll = 0.0;
        self.purge_selected_app = None;
        self.purge_retention_days = None;
        self.purge_preview = None;
    }

    /// Closes and clears editors that may hold sensitive plaintext (segment notes, custom rule
    /// patterns, category names, project editors/pickers, dossier, offline titles) while leaving
    /// the `Ctrl+F` search overlay intact so it can be re-rendered in redacted Privacy Mode.
    pub fn close_sensitive_editors(&mut self) {
        self.bump_editor_generation();
        self.search_query.clear();
        self.search_hits.clear();
        self.offline_log_project.clear();
        self.offline_log_edit_orig = None;
        self.rule_editor_open = false;
        self.rule_editor_edit_id = None;
        self.rule_editor_pattern.clear();
        self.rule_editor_project.clear();
        self.folders_recent_picked = None;
        self.rule_search_open = false;
        self.rule_search_query.clear();
        self.rule_search_edit_rect = None;
        self.cat_editor_open = false;
        self.cat_editor_id = None;
        self.rule_editor_edit_rect = None;
        self.focus_group_name_open = false;
        self.focus_group_name_input.clear();
        self.focus_group_name_edit_rect = None;
        self.focus_group_selector_open = false;
        self.focus_group_selector_input.clear();
        self.focus_group_selector_edit_rect = None;
        self.offline_log_open = false;
        self.offline_log_title.clear();
        self.offline_log_edit_rect = None;
        self.offline_log_card_bounds = None;
        self.seg_note_open = false;
        self.seg_note_label.clear();
        self.seg_note_text.clear();
        self.seg_note_edit_rect = None;
        self.seg_note_card_bounds = None;
        self.close_proj_picker();
        self.close_proj_editor();
        self.close_dossier();
        self.close_purge_modal();
        self.close_focus_popover();
        self.close_font_picker();
    }

    pub fn close_inline_editors(&mut self) {
        self.bump_editor_generation();
        self.rule_editor_open = false;
        self.rule_editor_edit_id = None;
        self.rule_search_open = false;
        self.rule_search_edit_rect = None;
        self.cat_editor_open = false;
        self.cat_editor_id = None;
        self.rule_editor_edit_rect = None;
        self.focus_group_name_open = false;
        self.focus_group_name_edit_rect = None;
        self.focus_group_selector_open = false;
        self.focus_group_selector_edit_rect = None;
        self.search_open = false;
        self.search_edit_rect = None;
        self.search_card_bounds = None;
        self.offline_log_open = false;
        self.offline_log_edit_orig = None;
        self.offline_log_edit_rect = None;
        self.offline_log_card_bounds = None;
        self.seg_note_open = false;
        self.seg_note_edit_rect = None;
        self.seg_note_card_bounds = None;
        self.close_proj_picker();
        self.close_proj_editor();
        self.close_dossier();
        self.close_purge_modal();
        self.close_focus_popover();
    }

    /// Closes exactly ONE topmost overlay layer (`Esc` semantics), preserving any unsaved form
    /// underneath (e.g. pressing `Esc` inside the quick-new-project input only dismisses the
    /// project picker and keeps the Offline Activity sheet's title/time edits intact).
    pub fn peel_topmost_overlay(&mut self) -> bool {
        if self.proj_picker.is_some() {
            self.close_proj_picker();
        } else if self.cat_picker.is_some() {
            self.close_cat_picker();
        } else if self.font_picker_open {
            self.close_font_picker();
        } else if self.focus_popover_open {
            self.close_focus_popover();
        } else if self.search_open {
            self.close_search();
        } else if self.purge_modal_open {
            self.close_purge_modal();
        } else if self.proj_editor_open {
            self.bump_editor_generation();
            self.close_proj_editor();
        } else if self.dossier_open {
            self.close_dossier();
        } else if self.seg_note_open {
            self.close_seg_note();
        } else if self.offline_log_open {
            self.close_offline_log();
        } else if self.cat_editor_open {
            self.bump_editor_generation();
            self.cat_editor_open = false;
            self.cat_editor_id = None;
            self.rule_editor_edit_rect = None;
        } else if self.rule_editor_open {
            self.bump_editor_generation();
            self.rule_editor_open = false;
            self.rule_editor_edit_id = None;
            self.rule_editor_edit_rect = None;
        } else if self.rule_search_open {
            self.bump_editor_generation();
            self.rule_search_open = false;
            self.rule_search_edit_rect = None;
        } else if !self.rule_search_query.is_empty() {
            self.rule_search_query.clear();
            self.rules_scroll = 0.0;
        } else if self.settings_subpage == SettingsSubpage::FocusGroups
            && self.focus_group_name_open
        {
            self.bump_editor_generation();
            self.focus_group_name_open = false;
            self.focus_group_name_edit_rect = None;
        } else if self.settings_subpage == SettingsSubpage::FocusGroups
            && self.focus_group_selector_open
        {
            self.bump_editor_generation();
            self.focus_group_selector_open = false;
            self.focus_group_selector_edit_rect = None;
        } else {
            return false;
        }
        true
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

/// Crisp Swiss geometric landscape folder icon centered at `(cx, cy)` (`half` = ~4.5 DIP).
pub fn draw_folder_icon(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    half: f32,
    color: ColorF,
) {
    let w = (half * 2.3).max(8.4);
    let h = (half * 1.42).max(5.4);
    let left = cx - w * 0.5;
    let top = cy - h * 0.36;
    let tab_w = (w * 0.40).max(3.4);
    let tab_top = top - 1.5;
    fill_round_rect(
        rt,
        rect_f(left, top + 0.3, w, h),
        1.4,
        color.with_alpha(0.12),
    );
    draw_round_line(factories, rt, left + 0.7, top + 0.4, left + 0.7, tab_top, color, 1.15);
    draw_round_line(
        factories,
        rt,
        left + 0.7,
        tab_top,
        left + tab_w,
        tab_top,
        color,
        1.15,
    );
    draw_round_line(
        factories,
        rt,
        left + tab_w,
        tab_top,
        left + tab_w + 1.4,
        top + 0.4,
        color,
        1.15,
    );
    stroke_round_rect(rt, rect_f(left, top + 0.3, w, h), 1.4, color, 1.15);
}

/// Crisp 5-point star / diamond primary anchor icon centered at `(cx, cy)`.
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
// Shared Modal / Popover / Chrome Primitives
// ============================================================================

/// Computes an auto-flipped floating popover rect anchored to `anchor` and clamped to viewport.
pub(crate) fn compute_popover_rect(
    anchor: D2D_RECT_F,
    pop_w: f32,
    pop_h: f32,
    window_w: f32,
    window_h: f32,
) -> D2D_RECT_F {
    let raw_x = if anchor.left + pop_w <= window_w - 12.0 {
        anchor.left
    } else {
        anchor.right - pop_w
    };
    let px = raw_x.clamp(12.0, (window_w - pop_w - 12.0).max(12.0));

    let raw_y = if anchor.bottom + 4.0 + pop_h <= window_h - 12.0 {
        anchor.bottom + 4.0
    } else {
        anchor.top - 4.0 - pop_h
    };
    let py = raw_y.clamp(52.0, (window_h - pop_h - 12.0).max(52.0));
    rect_f(px, py, pop_w, pop_h)
}

/// Paints a floating picker card shell (elevation shadow + opaque surface + tooltip overlay + border).
pub(crate) fn draw_floating_popover_shell(
    rt: &ID2D1RenderTarget,
    r: D2D_RECT_F,
    theme: &Theme,
    double_shadow: bool,
) {
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    fill_round_rect(
        rt,
        rect_f(r.left + 2.0, r.top + 5.0, w, h),
        8.0,
        ColorF::rgba(0, 0, 0, 0.28 * theme.shadow_alpha),
    );
    if double_shadow {
        fill_round_rect(
            rt,
            rect_f(r.left + 1.0, r.top + 2.0, w, h),
            8.0,
            ColorF::rgba(0, 0, 0, 0.14 * theme.shadow_alpha),
        );
    }
    fill_round_rect(rt, r, 8.0, theme.surface);
    fill_round_rect(rt, r, 8.0, theme.tooltip_bg);
    stroke_round_rect(rt, r, 8.0, theme.border, 1.0);
}

/// Paints a calm modal backdrop scrim + centered elevated surface card and returns the card rect.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_modal_frame(
    rt: &ID2D1RenderTarget,
    width_dip: f32,
    height_dip: f32,
    card_w: f32,
    card_h: f32,
    y_factor: f32,
    min_y: f32,
    theme: &Theme,
) -> D2D_RECT_F {
    let scrim = ColorF::rgba(0, 0, 0, if theme.is_dark { 0.52 } else { 0.24 });
    fill_rect(rt, rect_f(0.0, 0.0, width_dip, height_dip), scrim);

    let cx = ((width_dip - card_w) * 0.5).floor();
    let cy = ((height_dip - card_h) * y_factor).max(min_y).floor();
    let card = rect_f(cx, cy, card_w, card_h);

    fill_round_rect(
        rt,
        rect_f(cx + 3.0, cy + 8.0, card_w, card_h),
        12.0,
        ColorF::rgba(0, 0, 0, 0.34 * theme.shadow_alpha),
    );
    fill_round_rect(rt, card, 12.0, theme.surface);
    stroke_round_rect(rt, card, 12.0, theme.border, 1.0);
    card
}

/// Paints the top-right `×` close button of a modal sheet and registers `hit_id`.
pub(crate) fn draw_modal_close_button(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
    hit_id: HitId,
) {
    let hov = ui.is_hovered(&r);
    if hov {
        fill_round_rect(rt, r, 6.0, theme.hover);
    }
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    draw_text(
        rt,
        "×",
        &fonts.ui_section,
        rect_f(r.left + (w - 14.0) * 0.5, r.top + (h - 22.0) * 0.5, 16.0, 22.0),
        if hov { theme.text } else { theme.sub },
    );
    hits.push(r, hit_id);
}

/// Contextual zero-nag banner inviting the user to enable hostname-only browser site splitting.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_browser_uia_tip_banner(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    tip_r: D2D_RECT_F,
    rad: f32,
    label: &str,
    is_en: bool,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    let tip_h = tip_r.bottom - tip_r.top;
    let btn_y = tip_r.top + ((tip_h - 20.0) * 0.5).floor();
    let en_w = if is_en { 46.0 } else { 40.0 };
    let en_r = rect_f(tip_r.right - 26.0 - en_w, btn_y, en_w, 20.0);
    let dis_r = rect_f(tip_r.right - 22.0, btn_y, 18.0, 20.0);

    fill_round_rect(rt, tip_r, rad, theme.accent_soft);
    draw_text(
        rt,
        label,
        &fonts.ui_micro,
        rect_f(tip_r.left + 10.0, tip_r.top, (en_r.left - tip_r.left - 14.0).max(40.0), tip_h),
        theme.sub,
    );
    let en_hov = ui.is_hovered(&en_r);
    fill_round_rect(
        rt,
        en_r,
        5.0,
        if en_hov {
            theme.accent
        } else {
            theme.accent.with_alpha(0.18)
        },
    );
    draw_text(
        rt,
        tr(is_en, "开启", "Enable"),
        &fonts.ui_micro_center,
        en_r,
        if en_hov { theme.surface } else { theme.accent },
    );
    hits.push(en_r, HitId::EnableBrowserUiaPrompt);

    draw_text(
        rt,
        "×",
        &fonts.ui_small_center,
        dis_r,
        if ui.is_hovered(&dis_r) {
            theme.text
        } else {
            theme.muted
        },
    );
    hits.push(dis_r, HitId::DismissBrowserUiaPrompt);
}

/// Renders the compact `[📁 目录…]` / icon-only native folder picker button used in Rules & Focus Groups.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_folder_picker_button(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    compact: bool,
    privacy_mode: bool,
    hovered: bool,
    is_en: bool,
    base_fill: ColorF,
) {
    let h = r.bottom - r.top;
    let cy = r.top + h * 0.5;
    fill_round_rect(
        rt,
        r,
        5.0,
        if privacy_mode {
            theme.surface_subtle
        } else if hovered {
            theme.hover
        } else {
            base_fill
        },
    );
    stroke_round_rect(rt, r, 5.0, theme.border, 1.0);
    let icon_col = if privacy_mode {
        theme.muted
    } else if hovered {
        theme.accent
    } else {
        theme.sub
    };
    if compact {
        draw_folder_icon(factories, rt, (r.left + r.right) * 0.5, cy, 4.7, icon_col);
    } else {
        draw_folder_icon(factories, rt, r.left + 11.0, cy, 4.3, icon_col);
        draw_text(
            rt,
            tr(is_en, "目录…", "Folder…"),
            &fonts.ui_micro,
            rect_f(r.left + 19.0, r.top, (r.right - r.left - 21.0).max(16.0), h),
            if privacy_mode {
                theme.muted
            } else if hovered {
                theme.text
            } else {
                theme.sub
            },
        );
    }
}

/// Renders the `‹ 返回偏好设置` / `‹ Back to Settings` subpage navigation button.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_back_to_settings_button(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    left: f32,
    top: f32,
    height: f32,
    is_en: bool,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    let back_w = if is_en { 132.0 } else { 118.0 };
    let back_r = rect_f(left, top, back_w, height);
    let back_hov = ui.is_hovered(&back_r);
    if back_hov {
        fill_round_rect(rt, back_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "‹ 返回偏好设置", "‹ Back to Settings"),
        &fonts.ui_small_center,
        back_r,
        if back_hov { theme.text } else { theme.sub },
    );
    hits.push(back_r, HitId::SettingsSubpage(SettingsSubpage::Main));
}

// ============================================================================
// Unified Floating Category Picker Popover (Top Z-Layer)
// ============================================================================

/// Iterates all raw executable paths recorded for `app_exe` across `app_path_dict` and legacy `app_paths`.
fn for_each_raw_path_for_exe(
    snapshot: &DashboardSnapshot,
    app_exe: &str,
    mut f: impl FnMut(&str),
) {
    let target = app_exe.trim();
    if is_sentinel_app_exe(target) {
        return;
    }
    for entry in snapshot.app_path_dict.values() {
        if entry.exe.eq_ignore_ascii_case(target) {
            f(&entry.path);
        }
    }
    if let Some(p) = snapshot.app_paths.get(&target.to_ascii_lowercase()) {
        f(p);
    } else {
        for (k, p) in &snapshot.app_paths {
            if k.eq_ignore_ascii_case(target) {
                f(p);
            }
        }
    }
}

/// Collects deduplicated, smart-folded non-system directories observed for `app_exe`
/// across `snapshot.app_path_dict` and `snapshot.app_paths`.
pub fn known_non_system_folders_for_exe(snapshot: &DashboardSnapshot, app_exe: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen_keys: Vec<String> = Vec::new();
    for_each_raw_path_for_exe(snapshot, app_exe, |raw_path| {
        if raw_path.trim().is_empty() || is_system_os_directory(raw_path) {
            return;
        }
        if let Some(folded) = fold_install_folder_for_rule(raw_path) {
            if is_system_os_directory(&folded) {
                return;
            }
            let key = normalize_win_path_key(&folded);
            if !key.is_empty() && !seen_keys.contains(&key) {
                seen_keys.push(key);
                out.push(folded);
            }
        }
    });
    out
}

/// Resolves `(app_exe, domain, display_name)` from a `CategoryPickerTarget` when targeting an app or timeline segment.
pub fn resolve_picker_app_context(
    target: &CategoryPickerTarget,
    snapshot: &DashboardSnapshot,
) -> Option<(String, Option<String>, String)> {
    match target {
        CategoryPickerTarget::TodayApp {
            app_exe,
            domain,
            display_name,
        } => {
            let clean = app_exe.trim();
            if is_sentinel_app_exe(clean) {
                None
            } else {
                Some((clean.to_string(), domain.clone(), display_name.clone()))
            }
        }
        CategoryPickerTarget::Segment {
            start_unix,
            end_unix,
            label,
            ..
        } => {
            let blk = snapshot
                .day
                .timeline
                .iter()
                .find(|b| b.start_unix == *start_unix && b.end_unix == *end_unix)?;
            if blk.is_manual || is_sentinel_app_exe(&blk.app_exe) {
                return None;
            }
            let disp = if label.trim().is_empty() {
                blk.app_name.clone()
            } else {
                label.clone()
            };
            Some((blk.app_exe.clone(), blk.domain.clone(), disp))
        }
        CategoryPickerTarget::Project(_)
        | CategoryPickerTarget::Rule(_)
        | CategoryPickerTarget::FolderPattern { .. } => None,
    }
}

/// Collects deduplicated raw non-system executable paths observed for `app_exe`.
pub fn raw_non_system_paths_for_exe(snapshot: &DashboardSnapshot, app_exe: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen_keys: Vec<String> = Vec::new();
    for_each_raw_path_for_exe(snapshot, app_exe, |raw_path| {
        let norm = normalize_win_path_display(raw_path);
        if norm.is_empty() || is_system_os_directory(&norm) {
            return;
        }
        let key = norm.to_lowercase();
        if !seen_keys.contains(&key) {
            seen_keys.push(key);
            out.push(norm);
        }
    });
    out
}

/// Builds the in-place Scope Bar options (`[仅 <App名>]` + `[📁 Steam 游戏库]` / `[📁 上级 <父目录>]` / `[📁 <当前目录>]`)
/// for a desktop app in Today / Tray Popover. Strictly returns empty in Privacy Mode (`P`) or for browser domains.
pub fn resolve_picker_scope_choices(
    target: &CategoryPickerTarget,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
) -> Vec<PickerScopeChoice> {
    if privacy_mode {
        return Vec::new();
    }
    let CategoryPickerTarget::TodayApp {
        app_exe,
        domain: None,
        display_name,
    } = target
    else {
        return Vec::new();
    };
    let clean_exe = app_exe.trim();
    if is_sentinel_app_exe(clean_exe) || is_browser_exe_ci(clean_exe) {
        return Vec::new();
    }
    let raw_paths = raw_non_system_paths_for_exe(snapshot, clean_exe);
    let Some(first_raw) = raw_paths.first() else {
        return Vec::new();
    };
    let opts = suggest_folder_hierarchy_for_path(first_raw);
    if opts.is_empty() {
        return Vec::new();
    }

    let is_en = snapshot.config.language.is_en();
    let short_disp = {
        let base = if display_name.trim().is_empty() {
            clean_exe
        } else {
            display_name.trim()
        };
        let char_cnt = base.chars().count();
        if char_cnt > 12 {
            let mut s: String = base.chars().take(11).collect();
            s.push('…');
            s
        } else {
            base.to_string()
        }
    };

    let mut choices = vec![PickerScopeChoice::SingleApp {
        chip_label: if is_en {
            format!("Only {short_disp}")
        } else {
            format!("仅 {short_disp}")
        },
    }];

    if opts[0].is_library_root {
        choices.push(PickerScopeChoice::Folder {
            pattern: opts[0].pattern.clone(),
            chip_label: opts[0].chip(is_en).to_string(),
            friendly_name: opts[0].label(is_en).to_string(),
        });
        if !opts[0].is_game_library && opts.len() >= 2 {
            choices.push(PickerScopeChoice::Folder {
                pattern: opts[1].pattern.clone(),
                chip_label: opts[1].chip(is_en).to_string(),
                friendly_name: opts[1].label(is_en).to_string(),
            });
        }
    } else if opts.len() == 1 {
        choices.push(PickerScopeChoice::Folder {
            pattern: opts[0].pattern.clone(),
            chip_label: opts[0].chip(is_en).to_string(),
            friendly_name: opts[0].label(is_en).to_string(),
        });
    } else {
        // Multi-level generic path (`[D:\Tools, D:\Tools\Media, D:\Tools\Media\mpv]`):
        // Offer outermost / shared parent (`[上级 D:\Tools]`) + leaf folder (`[mpv 目录]`).
        let parent_opt = &opts[0];
        let leaf_opt = opts.last().unwrap();
        choices.push(PickerScopeChoice::Folder {
            pattern: parent_opt.pattern.clone(),
            chip_label: parent_opt.chip(is_en).to_string(),
            friendly_name: parent_opt.label(is_en).to_string(),
        });
        if normalize_win_path_key(&parent_opt.pattern) != normalize_win_path_key(&leaf_opt.pattern)
        {
            choices.push(PickerScopeChoice::Folder {
                pattern: leaf_opt.pattern.clone(),
                chip_label: leaf_opt.chip(is_en).to_string(),
                friendly_name: leaf_opt.label(is_en).to_string(),
            });
        }
    }

    choices
}

#[allow(clippy::too_many_arguments)]
pub fn draw_category_picker_popover(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    window_w: f32,
    window_h: f32,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let Some(picker) = ui.cat_picker.clone() else {
        ui.cat_picker_bounds = None;
        return;
    };

    let fallback_cats;
    let all_cats = if snapshot.rules.categories.is_empty() {
        fallback_cats = default_categories();
        &fallback_cats[..]
    } else {
        &snapshot.rules.categories[..]
    };
    let cats: Vec<&CategoryDef> = all_cats
        .iter()
        .filter(|c| !c.hidden || c.id.eq_ignore_ascii_case(&picker.current_cat_id))
        .collect();

    let is_en = snapshot.config.language.is_en();
    let app_ctx = resolve_picker_app_context(&picker.target, snapshot);
    let scope_choices = resolve_picker_scope_choices(&picker.target, snapshot, privacy_mode);
    let has_scope_bar = scope_choices.len() >= 2;
    let active_scope = if has_scope_bar {
        ui.cat_picker_scope_idx.min(scope_choices.len() - 1)
    } else {
        0
    };
    ui.cat_picker_scope_idx = active_scope;

    // Resolve which category row gets the active checkmark (`✓`) under the selected scope pill
    let active_cat_id: String = if has_scope_bar && active_scope > 0 {
        if let PickerScopeChoice::Folder { ref pattern, .. } = scope_choices[active_scope] {
            let pat_key = normalize_win_path_key(pattern);
            snapshot
                .rules
                .rules
                .iter()
                .find(|r| {
                    r.enabled
                        && r.is_plain_folder_rule()
                        && r.match_path.len() == 1
                        && normalize_win_path_key(&r.match_path[0]) == pat_key
                })
                .map(|r| {
                    r.category_id
                        .clone()
                        .unwrap_or_else(|| r.assign_category.builtin_id().to_string())
                })
                .unwrap_or_else(|| picker.current_cat_id.clone())
        } else {
            picker.current_cat_id.clone()
        }
    } else {
        picker.current_cat_id.clone()
    };

    let show_manage_folders = !privacy_mode
        && (has_scope_bar
            || matches!(picker.target, CategoryPickerTarget::FolderPattern { .. })
            || app_ctx.as_ref().is_some_and(|(exe, dom, _)| {
                dom.is_none() && !known_non_system_folders_for_exe(snapshot, exe).is_empty()
            }));
    let show_add_focus_group = !privacy_mode && app_ctx.is_some();
    // Only offer "Ignore This App" for native app rows (`domain.is_none()`), never for
    // browser-site rows (which would silently ignore the entire browser executable).
    let show_ignore_app = matches!(
        picker.target,
        CategoryPickerTarget::TodayApp { domain: None, .. }
    );
    let base_pop_w = if has_scope_bar {
        if is_en {
            286.0_f32
        } else {
            274.0_f32
        }
    } else if is_en {
        232.0_f32
    } else {
        220.0_f32
    };
    let pop_w = base_pop_w.min((window_w - 24.0).max(168.0));

    // Pre-measure Scope Bar pill widths to decide 1-row vs 2-row wrapping cleanly
    let inner_scope_w = (pop_w - 16.0).max(140.0);
    let mut scope_pill_widths: Vec<f32> = Vec::with_capacity(scope_choices.len());
    let mut scope_rows = 0usize;
    if has_scope_bar {
        let mut cur_row_w = 0.0_f32;
        scope_rows = 1;
        for choice in &scope_choices {
            let (lbl, icon_pad) = match choice {
                PickerScopeChoice::SingleApp { chip_label } => (chip_label.as_str(), 14.0),
                PickerScopeChoice::Folder { chip_label, .. } => (chip_label.as_str(), 25.0),
            };
            let w = (factories.measure_text_width(lbl, &fonts.ui_micro) + icon_pad)
                .clamp(56.0, inner_scope_w);
            if cur_row_w > 0.0 && cur_row_w + 4.0 + w > inner_scope_w {
                scope_rows += 1;
                cur_row_w = w;
            } else if cur_row_w > 0.0 {
                cur_row_w += 4.0 + w;
            } else {
                cur_row_w = w;
            }
            scope_pill_widths.push(w);
        }
    }
    let scope_bar_h = if has_scope_bar {
        18.0 + (scope_rows as f32) * 24.0 + 7.0
    } else {
        0.0
    };

    let row_h = 28.0_f32;
    let pad_t = 6.0_f32;
    let div_h = 9.0_f32;
    let foot_h = 28.0_f32;
    let folder_h = if show_manage_folders { 26.0_f32 } else { 0.0 };
    let fg_h = if show_add_focus_group { 26.0_f32 } else { 0.0 };
    let ignore_h = if show_ignore_app { 26.0_f32 } else { 0.0 };
    let extra_foot_h = folder_h + fg_h + foot_h + ignore_h;
    let pad_b = 6.0_f32;

    let max_pop_h = (window_h - 68.0).max(140.0);
    let max_rows =
        (((max_pop_h - pad_t - scope_bar_h - div_h - extra_foot_h - pad_b) / row_h).floor()
            as usize)
            .max(1)
            .min(cats.len());
    let list_h = max_rows as f32 * row_h;
    let content_h = cats.len() as f32 * row_h;
    let max_scroll = (content_h - list_h).max(0.0);
    ui.cat_picker_scroll = ui.cat_picker_scroll.clamp(0.0, max_scroll);
    let has_scroll = content_h > list_h + 1.0;
    let pop_h = pad_t + scope_bar_h + list_h + div_h + extra_foot_h + pad_b;

    let pop_r = compute_popover_rect(picker.anchor, pop_w, pop_h, window_w, window_h);
    let (px, py) = (pop_r.left, pop_r.top);
    ui.cat_picker_bounds = Some(pop_r);
    draw_floating_popover_shell(rt, pop_r, theme, true);

    // Top In-Place Scope Bar (`作用范围`: `[仅 <App名>]` vs `[📁 Steam 游戏库]` / `[📁 上级目录]`)
    if has_scope_bar {
        let cap_y = py + pad_t;
        draw_text(
            rt,
            tr(is_en, "作用范围", "Apply scope"),
            &fonts.ui_micro,
            rect_f(px + 9.0, cap_y, 76.0, 15.0),
            theme.muted,
        );
        if active_scope > 0 {
            draw_text(
                rt,
                tr(is_en, "点选下方分类即批量生效", "Click category to batch-apply"),
                &fonts.ui_micro_right,
                rect_f(px + 84.0, cap_y, pop_w - 93.0, 15.0),
                theme.accent,
            );
        }
        let mut sx = px + 8.0;
        let mut sy = cap_y + 17.0;
        let max_sx = px + pop_w - 8.0;
        for (s_idx, (choice, &pw)) in scope_choices.iter().zip(scope_pill_widths.iter()).enumerate()
        {
            if sx > px + 8.5 && sx + pw > max_sx {
                sx = px + 8.0;
                sy += 24.0;
            }
            let pr = rect_f(sx, sy, pw.min(max_sx - sx), 21.0);
            let is_sel = s_idx == active_scope;
            let is_hov = ui.is_hovered(&pr);
            fill_round_rect(
                rt,
                pr,
                5.0,
                if is_sel {
                    theme.accent_soft
                } else if is_hov {
                    theme.hover
                } else {
                    theme.surface_subtle
                },
            );
            stroke_round_rect(
                rt,
                pr,
                5.0,
                if is_sel {
                    theme.accent.with_alpha(0.60)
                } else if is_hov {
                    theme.border
                } else {
                    theme.grid
                },
                if is_sel { 1.0 } else { 0.8 },
            );
            let fg_col = if is_sel {
                theme.accent
            } else if is_hov {
                theme.text
            } else {
                theme.sub
            };
            match choice {
                PickerScopeChoice::SingleApp { chip_label } => {
                    draw_text(rt, chip_label, &fonts.ui_micro_center, pr, fg_col);
                }
                PickerScopeChoice::Folder { chip_label, .. } => {
                    draw_folder_icon(
                        factories,
                        rt,
                        pr.left + 10.0,
                        (pr.top + pr.bottom) * 0.5,
                        3.9,
                        fg_col,
                    );
                    draw_text(
                        rt,
                        chip_label,
                        &fonts.ui_micro,
                        rect_f(pr.left + 18.0, pr.top, (pr.right - pr.left - 21.0).max(24.0), 21.0),
                        fg_col,
                    );
                }
            }
            hits.push(pr, HitId::CatPickerSetScope(s_idx));
            sx += pw + 4.0;
        }
        draw_h_divider(
            rt,
            px + 8.0,
            px + pop_w - 8.0,
            py + pad_t + scope_bar_h - 3.0,
            theme.grid,
        );
    }

    // Scrollable category rows viewport (zero silent truncation!)
    let list_vp = rect_f(px + 3.0, py + pad_t + scope_bar_h, pop_w - 6.0, list_h);
    let sb_pad = if has_scroll { 7.0 } else { 0.0 };
    let row_w = (pop_w - 10.0 - sb_pad).max(120.0);
    let mouse_in_vp = ui
        .mouse_dip
        .map(|(mx, my)| hit_rect(&list_vp, mx, my))
        .unwrap_or(false);

    let mut redactor = Redactor::new(privacy_mode, snapshot.config.language);
    push_clip(rt, list_vp);
    for (idx, cat) in cats.iter().enumerate() {
        let ry = list_vp.top + idx as f32 * row_h - ui.cat_picker_scroll;
        if ry + row_h <= list_vp.top + 0.5 || ry >= list_vp.bottom - 0.5 {
            continue;
        }
        let rr = rect_f(px + 5.0, ry, row_w, row_h);
        let is_active = cat.id.eq_ignore_ascii_case(&active_cat_id);
        let is_hov = mouse_in_vp && ui.is_hovered(&rr);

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

        // Subtle role tag (`深度/Deep` emerald / `分心/Distract` coral; neutral omitted for visual calm)
        match cat.focus_role {
            FocusRole::Deep => {
                let tag_w = if is_en { 38.0 } else { 28.0 };
                let tag_r = rect_f(right_edge - tag_w, ry + 6.0, tag_w, 16.0);
                draw_pill_badge(
                    rt,
                    fonts,
                    tag_r,
                    tr(is_en, "深度", "Deep"),
                    theme.accent_soft,
                    theme.accent,
                    None,
                );
                right_edge -= tag_w + 5.0;
            }
            FocusRole::Distraction => {
                let tag_w = if is_en { 50.0 } else { 28.0 };
                let tag_r = rect_f(right_edge - tag_w, ry + 6.0, tag_w, 16.0);
                draw_pill_badge(
                    rt,
                    fonts,
                    tag_r,
                    tr(is_en, "分心", "Distract"),
                    theme.danger_soft,
                    theme.danger,
                    None,
                );
                right_edge -= tag_w + 5.0;
            }
            FocusRole::Neutral => {}
        }

        // Category display name (masked in Privacy Mode for custom/renamed categories)
        let name_l = rr.left + 21.0;
        let name_w = (right_edge - name_l - 4.0).max(40.0);
        let disp_name = redactor.category_name(cat);
        draw_text(
            rt,
            &disp_name,
            &fonts.ui_small,
            rect_f(name_l, ry, name_w, row_h),
            if is_active || is_hov {
                theme.text
            } else {
                theme.sub
            },
        );

        let hit_r = D2D_RECT_F {
            left: rr.left,
            top: rr.top.max(list_vp.top),
            right: rr.right,
            bottom: rr.bottom.min(list_vp.bottom),
        };
        if hit_r.bottom > hit_r.top + 4.0 {
            hits.push(hit_r, HitId::CatPickerSelect(cat.id.clone()));
        }
    }
    pop_clip(rt);

    if has_scroll {
        draw_scrollbar(
            rt,
            rect_f(px + pop_w - 8.0, list_vp.top + 2.0, 4.0, (list_h - 4.0).max(20.0)),
            content_h,
            list_h,
            ui.cat_picker_scroll,
            theme,
        );
    }

    let ry = list_vp.bottom;

    // Hairline divider
    let div_y = ry + 4.0;
    draw_h_divider(rt, px + 8.0, px + pop_w - 8.0, div_y, theme.grid);

    let mut cur_foot_y = ry + div_h;

    // Contextual Shortcut 1: quiet `管理全部目录归类 ›` / `Manage Folder Rules ›`
    if show_manage_folders {
        let fr_r = rect_f(px + 5.0, cur_foot_y, pop_w - 10.0, folder_h);
        let fr_hov = ui.is_hovered(&fr_r);
        if fr_hov {
            fill_round_rect(rt, fr_r, 5.0, theme.hover);
        }
        let fr_col = if fr_hov { theme.accent } else { theme.sub };
        draw_folder_icon(
            factories,
            rt,
            fr_r.left + 13.0,
            cur_foot_y + folder_h * 0.5,
            4.5,
            if fr_hov { theme.accent } else { theme.sub },
        );
        draw_text(
            rt,
            tr(is_en, "管理全部目录归类 ›", "Manage Folder Rules ›"),
            &fonts.ui_small,
            rect_f(fr_r.left + 23.0, cur_foot_y, fr_r.right - fr_r.left - 27.0, folder_h),
            fr_col,
        );
        hits.push(fr_r, HitId::CatPickerManageFolders);
        cur_foot_y += folder_h;
    }

    // Contextual Shortcut 2: `加入专注组合 ›` / `Add to focus group ›`
    if show_add_focus_group {
        let fg_r = rect_f(px + 5.0, cur_foot_y, pop_w - 10.0, fg_h);
        let fg_hov = ui.is_hovered(&fg_r);
        if fg_hov {
            fill_round_rect(rt, fg_r, 5.0, theme.hover);
        }
        draw_text(
            rt,
            tr(is_en, "加入专注组合 ›", "Add to focus group ›"),
            &fonts.ui_small,
            rect_f(fg_r.left + 8.0, cur_foot_y, fg_r.right - fg_r.left - 12.0, fg_h),
            if fg_hov { theme.accent } else { theme.text },
        );
        hits.push(fg_r, HitId::CatPickerAddToFocusGroup);
        cur_foot_y += fg_h;
    }

    // Footer action: `+ 管理自定义分类…` / `+ Manage Categories…`
    let foot_y = cur_foot_y;
    let foot_r = rect_f(px + 5.0, foot_y, pop_w - 10.0, foot_h);
    let foot_hov = ui.is_hovered(&foot_r);
    if foot_hov {
        fill_round_rect(rt, foot_r, 5.0, theme.accent_soft);
    }
    draw_text(
        rt,
        tr(is_en, "+ 管理自定义分类…", "+ Manage Categories…"),
        &fonts.ui_small,
        rect_f(foot_r.left + 8.0, foot_y, foot_r.right - foot_r.left - 12.0, foot_h),
        theme.accent,
    );
    hits.push(foot_r, HitId::CatPickerManage);

    // Footer action (TodayApp only): quiet muted `忽略此应用` / `Ignore This App` (zero per-row button clutter!)
    if show_ignore_app {
        let ign_y = foot_y + foot_h;
        let ign_r = rect_f(px + 5.0, ign_y, pop_w - 10.0, ignore_h);
        let ign_hov = ui.is_hovered(&ign_r);
        if ign_hov {
            fill_round_rect(rt, ign_r, 5.0, theme.danger_soft);
        }
        draw_text(
            rt,
            tr(is_en, "忽略此应用", "Ignore This App"),
            &fonts.ui_small,
            rect_f(ign_r.left + 8.0, ign_y, ign_r.right - ign_r.left - 12.0, ignore_h),
            if ign_hov { theme.danger } else { theme.muted },
        );
        hits.push(ign_r, HitId::CatPickerIgnoreApp);
    }
}

// ============================================================================
// Unified Floating Project Picker Popover (Segment / Offline / Rule / Merge)
// ============================================================================

/// Collects a deterministic, deduplicated list of known projects from today's activity,
/// weekly rollup, `rules.projects`, and `rules.project_aliases`.
pub fn collect_known_project_names(snapshot: &DashboardSnapshot) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        let t = raw.trim();
        if !t.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            out.push(t.to_string());
        }
    };
    for p in &snapshot.day.projects {
        push(&p.name);
    }
    if let Some(wk) = &snapshot.period_week {
        for p in &wk.projects {
            push(&p.name);
        }
    }
    for p in &snapshot.rules.projects {
        push(&p.name);
    }
    for k in snapshot.rules.project_aliases.keys() {
        push(k);
    }
    out
}

/// Renders the Swiss T3/T4 Floating Project Picker Popover anchored cleanly to `ui.proj_picker`,
/// supporting scrolling, inline "+ 新建项目" creation, explicit clear, and project merge target selection.
#[allow(clippy::too_many_arguments)]
pub fn draw_project_picker_popover(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    window_w: f32,
    window_h: f32,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let Some(picker) = ui.proj_picker.clone() else {
        ui.proj_picker_bounds = None;
        ui.proj_picker_new_edit_rect = None;
        return;
    };

    let is_en = snapshot.config.language.is_en();
    let is_merge = matches!(picker.target, ProjectPickerTarget::MergeSource(_));
    let merge_src = match &picker.target {
        ProjectPickerTarget::MergeSource(s) => Some(s.as_str()),
        _ => None,
    };

    let mut projects = collect_known_project_names(snapshot);
    if let Some(src) = merge_src {
        projects.retain(|p| !p.eq_ignore_ascii_case(src));
    }

    let mut redactor = Redactor::new(privacy_mode, snapshot.config.language);
    if privacy_mode {
        let names: Vec<&str> = projects.iter().map(String::as_str).collect();
        redactor.seed_projects(names);
    }

    let pop_w = 236.0_f32.min((window_w - 24.0).max(180.0));
    let row_h = 27.0_f32;
    let pad_t = 6.0_f32;
    let hdr_h = if is_merge { 24.0_f32 } else { 0.0 };
    let div_h = if is_merge { 0.0 } else { 9.0_f32 };
    let new_h = if is_merge {
        0.0
    } else if ui.proj_picker_new_mode {
        36.0_f32
    } else {
        26.0_f32
    };
    let clear_h = if is_merge { 0.0 } else { 26.0_f32 };
    let pad_b = 6.0_f32;

    let max_pop_h = (window_h - 68.0).max(160.0);
    let max_list_h = (max_pop_h - pad_t - hdr_h - div_h - new_h - clear_h - pad_b).max(row_h);
    let row_count = projects.len().max(1);
    let max_rows = ((max_list_h / row_h).floor() as usize).clamp(1, 7).min(row_count);
    let list_h = max_rows as f32 * row_h;
    let content_h = projects.len() as f32 * row_h;
    let max_scroll = (content_h - list_h).max(0.0);
    ui.proj_picker_scroll = ui.proj_picker_scroll.clamp(0.0, max_scroll);
    let has_scroll = content_h > list_h + 1.0;

    let pop_h = pad_t + hdr_h + list_h + div_h + new_h + clear_h + pad_b;

    let pop_r = compute_popover_rect(picker.anchor, pop_w, pop_h, window_w, window_h);
    let (px, py) = (pop_r.left, pop_r.top);
    ui.proj_picker_bounds = Some(pop_r);
    draw_floating_popover_shell(rt, pop_r, theme, false);

    let mut cur_y = py + pad_t;
    if let Some(src) = merge_src {
        let hdr_txt = if is_en {
            format!("Merge \"{}\" into:", redactor.project(src))
        } else {
            format!("合并「{}」到：", redactor.project(src))
        };
        draw_text(
            rt,
            &hdr_txt,
            &fonts.ui_micro,
            rect_f(px + 10.0, cur_y, pop_w - 20.0, 20.0),
            theme.muted,
        );
        draw_h_divider(rt, px + 8.0, px + pop_w - 8.0, cur_y + hdr_h - 2.0, theme.grid);
        cur_y += hdr_h;
    }

    let list_vp = rect_f(px + 3.0, cur_y, pop_w - 6.0, list_h);
    let sb_pad = if has_scroll { 7.0 } else { 0.0 };
    let row_w = (pop_w - 10.0 - sb_pad).max(120.0);
    let mouse_in_vp = ui
        .mouse_dip
        .map(|(mx, my)| hit_rect(&list_vp, mx, my))
        .unwrap_or(false);

    if projects.is_empty() {
        draw_text(
            rt,
            if is_merge {
                tr(is_en, "暂无其他可合并的目标项目", "No other target projects")
            } else {
                tr(is_en, "暂无已有项目，可下方新建", "No projects yet — create one below")
            },
            &fonts.ui_micro_center,
            list_vp,
            theme.muted,
        );
    } else {
        push_clip(rt, list_vp);
        for (idx, proj) in projects.iter().enumerate() {
            let ry = list_vp.top + idx as f32 * row_h - ui.proj_picker_scroll;
            if ry + row_h <= list_vp.top + 0.5 || ry >= list_vp.bottom - 0.5 {
                continue;
            }
            let rr = rect_f(px + 5.0, ry, row_w, row_h);
            let is_active = !is_merge
                && !picker.current_project.trim().is_empty()
                && proj.eq_ignore_ascii_case(picker.current_project.trim());
            let is_hov = mouse_in_vp && ui.is_hovered(&rr);
            if is_hov {
                fill_round_rect(rt, rr, 5.0, theme.hover);
            } else if is_active {
                fill_round_rect(rt, rr, 5.0, theme.accent_soft);
            }

            let disp = redactor.project(proj);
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
            draw_text(
                rt,
                &disp,
                &fonts.ui_small,
                rect_f(rr.left + 8.0, ry, (right_edge - rr.left - 12.0).max(60.0), row_h),
                if is_active || is_hov {
                    theme.text
                } else {
                    theme.sub
                },
            );

            let hit_r = D2D_RECT_F {
                left: rr.left,
                top: rr.top.max(list_vp.top),
                right: rr.right,
                bottom: rr.bottom.min(list_vp.bottom),
            };
            if hit_r.bottom > hit_r.top + 4.0 {
                hits.push(hit_r, HitId::ProjPickerSelect(proj.clone()));
            }
        }
        pop_clip(rt);

        if has_scroll {
            draw_scrollbar(
                rt,
                rect_f(px + pop_w - 8.0, list_vp.top + 2.0, 4.0, (list_h - 4.0).max(20.0)),
                content_h,
                list_h,
                ui.proj_picker_scroll,
                theme,
            );
        }
    }

    if !is_merge {
        let mut fy = list_vp.bottom;
        draw_h_divider(rt, px + 8.0, px + pop_w - 8.0, fy + 4.0, theme.grid);
        fy += div_h;

        if ui.proj_picker_new_mode {
            let ok_w = 44.0;
            let ok_r = rect_f(px + pop_w - 6.0 - ok_w, fy + 4.0, ok_w, 28.0);
            let in_r = rect_f(px + 6.0, fy + 4.0, (ok_r.left - 5.0 - (px + 6.0)).max(90.0), 28.0);
            draw_inset_well(rt, in_r, 5.0, theme);
            stroke_round_rect(rt, in_r, 5.0, theme.accent.with_alpha(0.6), 1.0);
            let edit_r = rect_f(in_r.left + 6.0, in_r.top + 2.0, (in_r.right - in_r.left - 12.0).max(50.0), 24.0);
            ui.proj_picker_new_edit_rect = if privacy_mode { None } else { Some(edit_r) };
            let txt = if ui.proj_picker_new_text.is_empty() {
                tr(is_en, "输入新项目名…", "New project name…")
            } else {
                ui.proj_picker_new_text.as_str()
            };
            draw_text(
                rt,
                txt,
                &fonts.ui_small,
                edit_r,
                if ui.proj_picker_new_text.is_empty() {
                    theme.muted
                } else {
                    theme.text
                },
            );
            draw_primary_button(rt, fonts, theme, ok_r, tr(is_en, "确定", "OK"), ui.is_hovered(&ok_r));
            hits.push(ok_r, HitId::ProjPickerConfirmNew);
        } else {
            ui.proj_picker_new_edit_rect = None;
            let new_r = rect_f(px + 5.0, fy, pop_w - 10.0, new_h);
            let new_hov = ui.is_hovered(&new_r);
            if new_hov {
                fill_round_rect(rt, new_r, 5.0, theme.accent_soft);
            }
            draw_text(
                rt,
                tr(is_en, "+ 新建并归属项目…", "+ New Project…"),
                &fonts.ui_small,
                rect_f(new_r.left + 8.0, fy, new_r.right - new_r.left - 12.0, new_h),
                theme.accent,
            );
            hits.push(new_r, HitId::ProjPickerToggleNew);
        }
        fy += new_h;

        let clr_r = rect_f(px + 5.0, fy, pop_w - 10.0, clear_h);
        let clr_hov = ui.is_hovered(&clr_r);
        if clr_hov {
            fill_round_rect(rt, clr_r, 5.0, theme.danger_soft);
        }
        let clr_lbl = match picker.target {
            ProjectPickerTarget::Segment { .. } => {
                tr(is_en, "清除此段项目归属", "Clear Segment Project")
            }
            ProjectPickerTarget::RuleEditor => {
                tr(is_en, "自动提取（不指定）", "Auto-detect (None)")
            }
            _ => tr(is_en, "不关联项目", "No Project"),
        };
        draw_text(
            rt,
            clr_lbl,
            &fonts.ui_small,
            rect_f(clr_r.left + 8.0, fy, clr_r.right - clr_r.left - 12.0, clear_h),
            if clr_hov { theme.danger } else { theme.muted },
        );
        hits.push(clr_r, HitId::ProjPickerClear);
    } else {
        ui.proj_picker_new_edit_rect = None;
    }
}

// ============================================================================
// Floating UI Font Family Picker Popover
// ============================================================================

/// Filters `ui.font_families` by `query` (case-insensitive substring match against either the
/// localized display name or the original English name). Empty query returns all rows.
pub fn filtered_font_indices(ui: &PanelUiState) -> Vec<usize> {
    let q = ui.font_picker_query.trim().to_lowercase();
    ui.font_families
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            q.is_empty()
                || f.display.to_lowercase().contains(&q)
                || f.english.to_lowercase().contains(&q)
        })
        .map(|(i, _)| i)
        .collect()
}

/// Renders the floating UI font family picker anchored to `ui.font_picker_anchor` (the dropdown
/// trigger rect stored by Preferences). Row 0 is always "follow language default"; remaining rows
/// are the filtered `ui.font_families`. Includes a native-EDIT search box and a draggable
/// scrollbar. Up to 12 rows visible.
#[allow(clippy::too_many_arguments)]
pub fn draw_font_picker_popover(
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
    if !ui.font_picker_open {
        ui.font_picker_bounds = None;
        ui.font_picker_edit_rect = None;
        ui.font_picker_scroll_drag = None;
        return;
    }
    let Some(anchor) = ui.font_picker_anchor else {
        ui.font_picker_edit_rect = None;
        return;
    };
    let is_en = snapshot.config.language.is_en();
    let pop_w = (anchor.right - anchor.left).max(200.0);
    let row_h = 27.0_f32;
    let pad = 6.0_f32;
    let search_h = 34.0_f32;

    let filtered = filtered_font_indices(ui);
    let total_rows = 1 + filtered.len();
    let max_pop_h = (window_h - 68.0).max(200.0);
    let max_list_h = (max_pop_h - pad * 2.0 - search_h).max(row_h);
    let max_rows = ((max_list_h / row_h).floor() as usize).clamp(1, 12).min(total_rows.max(1));
    let list_h = max_rows as f32 * row_h;
    let content_h = total_rows as f32 * row_h;
    let max_scroll = (content_h - list_h).max(0.0);
    if let Some(slot) = ui.font_picker_highlight {
        let slot = slot.min(total_rows.saturating_sub(1));
        ui.font_picker_highlight = Some(slot);
        let top = slot as f32 * row_h;
        let bottom = top + row_h;
        if top < ui.font_picker_scroll {
            ui.font_picker_scroll = top;
        }
        if bottom > ui.font_picker_scroll + list_h {
            ui.font_picker_scroll = bottom - list_h;
        }
    }
    ui.font_picker_scroll = ui.font_picker_scroll.clamp(0.0, max_scroll);
    let has_scroll = content_h > list_h + 1.0;

    let pop_h = pad + search_h + list_h + pad;
    let pop_r = compute_popover_rect(anchor, pop_w, pop_h, window_w, window_h);
    let (px, py) = (pop_r.left, pop_r.top);
    ui.font_picker_bounds = Some(pop_r);
    draw_floating_popover_shell(rt, pop_r, theme, false);

    // --- Search box (native Win32 EDIT slot) ---
    let search_box = rect_f(px + 8.0, py + pad, pop_w - 16.0, search_h - 6.0);
    draw_inset_well(rt, search_box, 6.0, theme);
    stroke_round_rect(
        rt,
        search_box,
        6.0,
        if ui.active_inline_kind() == Some(InlineEditKind::FontSearch) {
            theme.accent.with_alpha(0.6)
        } else {
            theme.border
        },
        1.0,
    );
    draw_search_icon(
        factories,
        rt,
        search_box.left + 13.0,
        search_box.top + (search_box.bottom - search_box.top) * 0.5,
        theme.muted,
    );
    let edit_r = rect_f(
        search_box.left + 26.0,
        search_box.top + 4.0,
        (search_box.right - search_box.left - 32.0).max(80.0),
        (search_box.bottom - search_box.top - 8.0).max(16.0),
    );
    ui.font_picker_edit_rect = Some(edit_r);
    if ui.font_picker_query.is_empty() {
        draw_text(
            rt,
            tr(is_en, "搜索字体…", "Search fonts…"),
            &fonts.ui_small,
            edit_r,
            theme.muted,
        );
    } else {
        draw_text(rt, &ui.font_picker_query, &fonts.ui_small, edit_r, theme.text);
    }

    // --- Scrollable list ---
    let list_vp = rect_f(px + 3.0, py + pad + search_h, pop_w - 6.0, list_h);
    let sb_pad = if has_scroll { 7.0 } else { 0.0 };
    let row_w = (pop_w - 10.0 - sb_pad).max(120.0);
    let mouse_in_vp = ui
        .mouse_dip
        .map(|(mx, my)| hit_rect(&list_vp, mx, my))
        .unwrap_or(false);

    let current = snapshot.config.ui_font.trim();
    let default_lbl = tr(is_en, "跟随语言默认", "Follow language default");

    push_clip(rt, list_vp);
    for row_slot in 0..total_rows {
        let ry = list_vp.top + row_slot as f32 * row_h - ui.font_picker_scroll;
        if ry + row_h <= list_vp.top + 0.5 || ry >= list_vp.bottom - 0.5 {
            continue;
        }
        let rr = rect_f(px + 5.0, ry, row_w, row_h);
        let (label, is_active): (&str, bool) = if row_slot == 0 {
            (default_lbl, current.is_empty())
        } else {
            let fam = &ui.font_families[filtered[row_slot - 1]];
            (
                fam.display.as_str(),
                !current.is_empty()
                    && (fam.display.eq_ignore_ascii_case(current)
                        || fam.english.eq_ignore_ascii_case(current)),
            )
        };
        let is_hov = mouse_in_vp && ui.is_hovered(&rr);
        let is_hl = ui.font_picker_highlight == Some(row_slot);
        if is_hl {
            fill_round_rect(rt, rr, 5.0, theme.accent_soft);
            stroke_round_rect(rt, rr, 5.0, theme.accent.with_alpha(0.55), 1.0);
        } else if is_hov {
            fill_round_rect(rt, rr, 5.0, theme.hover);
        } else if is_active {
            fill_round_rect(rt, rr, 5.0, theme.accent_soft);
        }
        let mut right_edge = rr.right - 6.0;
        if is_active {
            draw_checkmark(factories, rt, right_edge - 6.0, ry + row_h * 0.5, theme.accent);
            right_edge -= 17.0;
        }
        draw_text(
            rt,
            label,
            &fonts.ui_small,
            rect_f(rr.left + 8.0, ry, (right_edge - rr.left - 12.0).max(60.0), row_h),
            if is_active || is_hov || is_hl {
                theme.text
            } else {
                theme.sub
            },
        );
        let hit_r = D2D_RECT_F {
            left: rr.left,
            top: rr.top.max(list_vp.top),
            right: rr.right,
            bottom: rr.bottom.min(list_vp.bottom),
        };
        if hit_r.bottom > hit_r.top + 4.0 {
            let sel_idx = if row_slot == 0 {
                0
            } else {
                filtered[row_slot - 1] + 1
            };
            hits.push(hit_r, HitId::SettingsFontSelect(sel_idx));
        }
    }
    pop_clip(rt);

    // --- Draggable scrollbar ---
    ui.font_picker_scroll_meta = None;
    if has_scroll {
        let track_r = rect_f(pop_r.right - 9.0, list_vp.top + 2.0, 5.0, list_h - 4.0);
        draw_scrollbar(
            rt,
            track_r,
            content_h,
            list_h,
            ui.font_picker_scroll,
            theme,
        );
        let th = track_r.bottom - track_r.top;
        let thumb_h = ((list_h / content_h) * th).clamp(24.0, th);
        let scroll_per_px = if th > thumb_h {
            max_scroll / (th - thumb_h)
        } else {
            0.0
        };
        ui.font_picker_scroll_meta = Some((scroll_per_px, max_scroll));
        let sb_hit = rect_f(track_r.left - 4.0, track_r.top, 13.0, th);
        hits.push(sb_hit, HitId::SettingsFontScrollbar);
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

fn measure_tooltip_layout(
    factories: &D2DFactories,
    fonts: &DashFonts,
    bounds: D2D_RECT_F,
    lines: &[TooltipLine],
) -> (f32, f32, f32, Vec<(f32, bool)>) {
    let avail_max_w = (bounds.right - bounds.left - 16.0).clamp(210.0, 384.0);
    let max_text_w: f32 = lines
        .iter()
        .map(|l| {
            let fmt = if l.is_title {
                &fonts.ui_section
            } else if l.is_mono {
                &fonts.mono_small
            } else {
                &fonts.ui_small
            };
            factories.measure_text_width(&l.text, fmt)
        })
        .fold(0.0, f32::max);
    let box_w = (max_text_w + 26.0).clamp(210.0, avail_max_w);
    let inner_w = (box_w - 24.0).max(60.0);

    let mut line_heights: Vec<(f32, bool)> = Vec::with_capacity(lines.len());
    let mut total_text_h = 0.0_f32;
    for line in lines {
        if line.is_title {
            let h = 19.0_f32;
            line_heights.push((h, false));
            total_text_h += h;
        } else if line.is_mono {
            let h = 17.5_f32;
            line_heights.push((h, false));
            total_text_h += h;
        } else {
            let measured =
                factories.measure_text_height_wrapped(&line.text, &fonts.ui_small_wrap, inner_w);
            let wraps = measured > 20.0;
            let h = if wraps { measured + 3.0 } else { 17.5 };
            line_heights.push((h, wraps));
            total_text_h += h;
        }
    }
    let box_h = total_text_h + 16.0;
    (box_w, box_h, inner_w, line_heights)
}

#[allow(clippy::too_many_arguments)]
fn draw_tooltip_box_at(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    tx: f32,
    ty: f32,
    box_w: f32,
    box_h: f32,
    inner_w: f32,
    lines: &[TooltipLine],
    line_heights: &[(f32, bool)],
) {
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

    let mut y = ty + 8.0;
    for (line, &(lh, wraps)) in lines.iter().zip(line_heights.iter()) {
        let fmt = if line.is_title {
            &fonts.ui_section
        } else if line.is_mono {
            &fonts.mono_small
        } else if wraps {
            &fonts.ui_small_wrap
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
        draw_text(rt, &line.text, fmt, rect_f(tx + 12.0, y, inner_w, lh), col);
        y += lh;
    }
}

/// Floating T4 editorial popover card with exact DirectWrite width measurement and automatic
/// line wrapping so long explanatory tooltips (e.g. Deep Focus Rule breakdown) never truncate.
#[allow(clippy::too_many_arguments)]
pub fn draw_tooltip_card_measured(
    factories: &D2DFactories,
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
    let (box_w, box_h, inner_w, line_heights) =
        measure_tooltip_layout(factories, fonts, bounds, lines);
    let tx = if anchor_x + 12.0 + box_w <= bounds.right - 6.0 {
        anchor_x + 12.0
    } else {
        (anchor_x - box_w - 12.0).max(bounds.left + 6.0)
    };
    let ty = anchor_y.clamp(
        bounds.top + 4.0,
        (bounds.bottom - box_h - 6.0).max(bounds.top + 4.0),
    );
    draw_tooltip_box_at(
        rt,
        fonts,
        theme,
        tx,
        ty,
        box_w,
        box_h,
        inner_w,
        lines,
        &line_heights,
    );
}

/// Floating T4 tooltip placed cleanly below `anchor_rect` (or above it when near the bottom edge)
/// so row/chip details never obscure the hovered row or its right-hand action buttons.
#[allow(clippy::too_many_arguments)]
pub fn draw_tooltip_card_near_rect(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    anchor_rect: D2D_RECT_F,
    bounds: D2D_RECT_F,
    lines: &[TooltipLine],
) {
    if lines.is_empty() {
        return;
    }
    let (box_w, box_h, inner_w, line_heights) =
        measure_tooltip_layout(factories, fonts, bounds, lines);
    let min_x = bounds.left + 6.0;
    let max_x = (bounds.right - box_w - 6.0).max(min_x);
    let tx = (anchor_rect.left + 12.0).clamp(min_x, max_x);
    let below_y = anchor_rect.bottom + 4.0;
    let ty = if below_y + box_h <= bounds.bottom - 6.0 {
        below_y
    } else {
        let above_y = anchor_rect.top - box_h - 4.0;
        above_y.clamp(
            bounds.top + 4.0,
            (bounds.bottom - box_h - 6.0).max(bounds.top + 4.0),
        )
    };
    draw_tooltip_box_at(
        rt,
        fonts,
        theme,
        tx,
        ty,
        box_w,
        box_h,
        inner_w,
        lines,
        &line_heights,
    );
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
    let line_h = 17.5;
    let max_units: f32 = lines
        .iter()
        .map(|l| {
            l.text
                .chars()
                .map(|c| if c.is_ascii() { 1.0_f32 } else { 1.85_f32 })
                .sum::<f32>()
        })
        .fold(0.0, f32::max);
    let box_w = (max_units * 7.0 + 26.0)
        .clamp(210.0, (bounds.right - bounds.left - 16.0).min(368.0));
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

    let is_en = card.language.is_en();
    let show_sensitive_badge = !card.privacy_mode && card.sensitive_redacted_count > 0;
    let right_end = x + w - pad;
    let date_r = if card.privacy_mode {
        let badge_w = if is_en { 66.0 } else { 56.0 };
        let badge_r = rect_f(right_end - badge_w, top_y + 1.0, badge_w, 17.0);
        draw_pill_badge(
            rt,
            fonts,
            badge_r,
            tr(is_en, "已脱敏", "Redacted"),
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
    } else if show_sensitive_badge {
        let badge_txt = if is_en {
            format!("{} masked", card.sensitive_redacted_count)
        } else {
            format!("已匿名 {} 项", card.sensitive_redacted_count)
        };
        let badge_w = 76.0;
        let badge_r = rect_f(right_end - badge_w, top_y + 1.0, badge_w, 17.0);
        draw_pill_badge(
            rt,
            fonts,
            badge_r,
            &badge_txt,
            theme.amber_soft,
            theme.amber_text,
            Some(theme.amber.with_alpha(0.55)),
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
        tr(is_en, "活跃时长", "ACTIVE TIME"),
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
    let deep_sub = if is_en {
        format!("Deep focus {}", fmt_duration(card.deep_focus_secs))
    } else {
        format!("深度专注 {}", fmt_duration(card.deep_focus_secs))
    };
    draw_text(
        rt,
        &deep_sub,
        &fonts.ui_micro,
        rect_f(x + pad, hero_y + 46.0, 155.0, 13.0),
        theme.accent,
    );

    // Col B: Longest Deep Block
    let col_b_x = x + pad + cw * 0.40;
    draw_text(
        rt,
        tr(is_en, "最长连续专注", "LONGEST DEEP"),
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
        tr(is_en, "深度占比", "Deep Share"),
        &fonts.ui_micro_center,
        rect_f(dial_cx - 36.0, hero_y + 51.0, 72.0, 12.0),
        theme.sub,
    );

    // 4. Activity ribbon for the actual day or calendar period.
    let rib_y = y + 132.0;
    let rib_h = 24.0;
    let rib_r = rect_f(x + pad, rib_y, cw, rib_h);
    fill_round_rect(rt, rib_r, 5.0, theme.surface_subtle);
    stroke_round_rect(rt, rib_r, 5.0, theme.border, 0.8);

    let (start_h, end_h) = card.hour_window();
    let win_start = start_h as f32 * 3600.0;
    let win_span = (end_h - start_h) as f32 * 3600.0;
    let bars = card.activity_columns();

    // Draw AFK dashed baseline ONLY for Daily timeline (never behind semi-transparent period bars).
    if bars.is_empty() {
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
    }

    let tick_y = rib_y + rib_h + 3.0;
    if !bars.is_empty() {
        // Subtle mid-height reference rule behind opaque-blended columns (never cuts through fill!)
        draw_dashed_line(
            factories,
            rt,
            rib_r.left + 4.0,
            rib_y + rib_h * 0.5,
            rib_r.right - 4.0,
            rib_y + rib_h * 0.5,
            theme.grid.with_alpha(0.65),
            0.8,
        );
        let peak = bars.iter().map(|b| b.1).max().unwrap_or(0).max(1) as f32;
        let step = (cw - 6.0) / bars.len().max(1) as f32;
        // Cap short-period column width cleanly so 2-day weeks never turn into wide blocks
        let col_w = (step * 0.62).clamp(4.0, 28.0);
        let active_bar_col = theme.muted.with_alpha(0.55).over(theme.surface_subtle);
        for (i, (date, active, deep)) in bars.iter().enumerate() {
            let mid = rib_r.left + 3.0 + (i as f32 + 0.5) * step;
            let bx = (mid - col_w * 0.5).floor();
            if *active > 0 {
                let h = ((rib_h - 5.0) * *active as f32 / peak).max(2.0);
                fill_round_rect(rt, rect_f(bx, rib_r.bottom - 2.0 - h, col_w, h), 2.0, active_bar_col);
            }
            if *deep > 0 {
                let h = ((rib_h - 5.0) * *deep as f32 / peak).max(2.0);
                fill_round_rect(rt, rect_f(bx, rib_r.bottom - 2.0 - h, col_w, h), 2.0, theme.accent);
            }
            if i % bars.len().div_ceil(7) == 0 {
                draw_text(rt, date, &fonts.mono_small_center, rect_f(mid - 18.0, tick_y, 36.0, 12.0), theme.muted);
            }
        }
    }

    let spacing = (end_h - start_h).div_ceil(5) as usize;
    for hr in (start_h..=end_h).step_by(spacing).filter(|_| bars.is_empty()) {
        let f = ((hr as f32 * 3600.0) - win_start) / win_span;
        let tx = rib_r.left + f * cw;
        let label = format!("{hr:02}:00");
        let tw = factories
            .measure_text_width(&label, &fonts.mono_small_center)
            .max(26.0)
            + 2.0;
        let lx = if hr == start_h {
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

    // 5. Top 3 Projects Horizontal Bars (respecting live custom category colors + defensive redaction!)
    let proj_y = y + 178.0;
    let safe_projects: Vec<(String, Category, u32, u8)> = if card.privacy_mode && !card.redacted {
        let mut redactor = daydial_core::privacy::Redactor::new(true, card.language);
        card.top_projects
            .iter()
            .take(3)
            .map(|(name, cat, secs, pct)| (redactor.project(name), *cat, *secs, *pct))
            .collect()
    } else {
        card.top_projects.iter().take(3).cloned().collect()
    };
    let max_secs = safe_projects
        .iter()
        .map(|(_, _, s, _)| *s)
        .max()
        .unwrap_or(1)
        .max(1);
    for (idx, (name, cat, secs, pct)) in safe_projects.iter().enumerate() {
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
    let foot_dot = if card.privacy_mode || show_sensitive_badge {
        theme.amber
    } else {
        theme.accent
    };
    fill_circle(rt, x + pad + 3.0, foot_y + 14.0, 2.5, foot_dot);
    let colophon = if is_en {
        format!(
            "DAYDIAL · Deep {} · {} switches",
            fmt_duration(card.deep_focus_secs),
            card.context_switches
        )
    } else {
        format!(
            "DAYDIAL · 深度 {} · 切换 {} 次",
            fmt_duration(card.deep_focus_secs),
            card.context_switches
        )
    };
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

#[cfg(test)]
mod tests {
    use super::*;
    use daydial_core::demo::{build_demo_range_summary, build_demo_snapshot, default_demo_date};
    use daydial_core::model::DaemonRuntimeState;

    #[test]
    fn countdown_formatter_and_custom_range_label_behave_cleanly() {
        assert_eq!(fmt_countdown_mmss(0), "00:00");
        assert_eq!(fmt_countdown_mmss(125), "02:05");
        assert_eq!(fmt_countdown_mmss(3665), "1:01:05");
        assert_eq!(
            fmt_custom_range("2026-11-18", "2026-12-01", false, false),
            "11月18日–12月1日"
        );
        assert_eq!(
            fmt_custom_range("2026-11-18", "2026-12-01", true, false),
            "11/18–12/01"
        );
        assert_eq!(
            fmt_custom_range("2026-12-01", "2026-12-07", false, false),
            "12月1日–7日"
        );
    }

    #[test]
    fn build_focus_card_data_supports_custom_scope_and_sensitive_redaction_count() {
        let anchor = default_demo_date();
        let mut snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        let start = anchor - chrono::Duration::days(13);
        snap.period_custom = Some(build_demo_range_summary(start, anchor, &snap.rules));

        // Even with global privacy OFF, demo has a sensitive project ("Q4-架构设计") which must be masked!
        let card = build_focus_card_data(&snap, ReportScope::Daily, false);
        assert!(!card.privacy_mode);
        assert!(card.sensitive_redacted_count >= 1);
        assert!(
            !card.top_projects.iter().any(|(n, _, _, _)| n.contains("Q4-架构设计")),
            "sensitive project must be masked in FocusCardData even when global P is OFF"
        );

        let custom_card = build_focus_card_data(&snap, ReportScope::Custom, false);
        assert_eq!(custom_card.scope, ReportScope::Custom);
        assert!(!custom_card.period_bars.is_empty());
    }

    #[test]
    fn active_daemon_timer_handles_paused_and_idle_states() {
        let mut snap = DashboardSnapshot::default();
        assert!(active_daemon_timer(&snap).is_none());

        snap.daemon_runtime = Some(DaemonRuntimeState {
            timer_phase: FocusTimerPhase::Paused,
            timer_remaining_secs: 780,
            timer_total_secs: 1500,
            timer_distractions: 2,
            ..DaemonRuntimeState::default()
        });
        assert_eq!(
            active_daemon_timer(&snap),
            Some((FocusTimerPhase::Paused, 780, 1500, 2))
        );
    }

    #[test]
    fn active_inline_edit_hides_under_pickers_and_peels_one_layer_at_a_time() {
        let r = rect_f(20.0, 20.0, 200.0, 24.0);
        let mut ui = PanelUiState::default();
        ui.offline_log_open = true;
        ui.offline_log_title = "架构评审讨论".into();
        ui.offline_log_edit_rect = Some(r);

        assert_eq!(ui.active_inline_edit(), Some((InlineEditKind::OfflineLog, r)));
        assert!(ui.active_text_editor_open());

        // Opening ProjectPicker (non-create mode) or CategoryPicker hides underlying native EDIT
        // and prevents stale EN_CHANGE text writes from mutating hidden buffers!
        ui.proj_picker = Some(ProjectPickerState {
            target: ProjectPickerTarget::OfflineLog,
            anchor: r,
            current_project: String::new(),
        });
        assert!(ui.active_inline_edit().is_none());
        assert!(!ui.active_text_editor_open());
        assert_eq!(ui.active_inline_text(), "");
        ui.set_active_inline_text("should-not-overwrite".into());
        assert_eq!(ui.offline_log_title, "架构评审讨论");
        assert!(ui.rule_editor_pattern.is_empty());

        // Entering quick-new mode inside ProjectPicker mounts ProjectQuickNew EDIT
        ui.proj_picker_new_mode = true;
        ui.proj_picker_new_edit_rect = Some(r);
        assert_eq!(ui.active_inline_edit(), Some((InlineEditKind::ProjectQuickNew, r)));
        assert!(ui.active_text_editor_open());

        // Peeling topmost overlay on Esc closes ONLY ProjectPicker and restores OfflineLog form intact!
        assert!(ui.peel_topmost_overlay());
        assert!(ui.proj_picker.is_none());
        assert!(ui.offline_log_open);
        assert_eq!(ui.offline_log_title, "架构评审讨论");
        assert_eq!(ui.active_inline_edit(), Some((InlineEditKind::OfflineLog, r)));
        assert!(ui.active_text_editor_open());

        // Next Esc closes OfflineLog
        assert!(ui.peel_topmost_overlay());
        assert!(!ui.offline_log_open);
        assert!(!ui.active_text_editor_open());
    }
}
