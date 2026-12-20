//! Four-view Direct2D Dashboard Panel controller (`今日`, `节律`, `项目与规则`, `报告与分享`).
//!
//! Owns the Top Chrome bar (DayDial chronometer emblem, 4 segmented tabs, date navigator,
//! amber `[P]` Privacy pill + `2 DIP` privacy top hairline, Theme `D` toggle, Export menu),
//! top-layer Floating Category Picker Popover routing, keyboard shortcuts, hover/click routing,
//! toast overlay, and 3× PNG Share Card export.

pub mod focus_groups;
pub mod popover;
pub mod projects;
pub mod rhythm;
pub mod search;
pub mod share;
pub mod today;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{Datelike, Days, Local, NaiveDate};
use daydial_core::analytics::period_calendar_frame;
use daydial_core::model::{
    AppConfig, Category, DashboardSnapshot, DashboardTab, FocusRole, LanguageMode, PeriodScope,
    ProjectMeta, ReportScope, RuleSelector, RulesConfig, ThemeMode,
};
use daydial_core::privacy::Redactor;
use daydial_core::report::generate_snapshot_report;
use daydial_core::rules::{
    add_ignored_app, ensure_builtin_categories, fold_install_folder_for_rule,
    normalize_win_path_display, normalize_win_path_key, quick_assign_app_category,
    resolve_category, split_selector_tokens, suggest_picked_folder_options,
    upsert_plain_folder_rule,
};
use windows::core::Result;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::d2d::{
    clear, draw_text, fill_rect, fill_round_rect, hit_rect, is_recreate_target_err, rect_f,
    render_offscreen_png, stroke_round_rect, AppIconCache, D2DFactories, DashFonts, Fonts,
    WindowSurface,
};
use crate::platform::FocusTimerIpcCmd;
use crate::theme::{theme_for, Theme};
use crate::widgets::{
    build_app_or_site_selector_text, build_focus_card_data, draw_category_picker_popover,
    draw_chevron, draw_collapse_icon, draw_daydial_brand_mark, draw_export_icon, draw_h_divider,
    draw_lock_icon, draw_project_picker_popover, draw_font_picker_popover, draw_search_icon, draw_settings_icon,
    draw_share_focus_card, draw_theme_icon, draw_toast_banner, draw_tooltip_card_measured,
    fmt_custom_range, fmt_period_nav, month_short_en, reference_today_str,
    resolve_picker_app_context, resolve_picker_scope_choices, tr, CategoryPickerState,
    CategoryPickerTarget, FolderPickTarget, HitId, HitRegistry, PanelUiState, PickerScopeChoice,
    ProjectPickerTarget, ProjectsRightMode, SettingsSubpage, TooltipLine,
};

// ============================================================================
// Exact Layout Constants
// ============================================================================

pub const DEFAULT_W_DIP: f32 = 980.0;
pub const DEFAULT_H_DIP: f32 = 640.0;
pub const MIN_W_DIP: f32 = 840.0;
pub const MIN_H_DIP: f32 = 540.0;
pub const HEADER_H_DIP: f32 = 48.0;
pub const PAD_X_DIP: f32 = 24.0;
pub const BODY_Y_DIP: f32 = 60.0;
pub const BODY_PAD_BOTTOM_DIP: f32 = 18.0;
pub const GUTTER_DIP: f32 = 14.0;

/// Presentation surface mode of `--panel`: compact tray-anchored popover or full calm review window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelMode {
    Popover,
    #[default]
    Expanded,
}

// Win32 Virtual-Key Codes
const VK_ESCAPE: u16 = 0x1B;
const VK_LEFT: u16 = 0x25;
const VK_RIGHT: u16 = 0x27;
const VK_0: u16 = b'0' as u16;
const VK_1: u16 = b'1' as u16;
const VK_2: u16 = b'2' as u16;
const VK_3: u16 = b'3' as u16;
const VK_4: u16 = b'4' as u16;
const VK_NUMPAD0: u16 = 0x60;
const VK_ADD: u16 = 0x6B;
const VK_SUBTRACT: u16 = 0x6D;
const VK_OEM_PLUS: u16 = 0xBB;
const VK_OEM_MINUS: u16 = 0xBD;
const VK_D: u16 = b'D' as u16;
const VK_P: u16 = b'P' as u16;
const VK_R: u16 = b'R' as u16;
const VK_T: u16 = b'T' as u16;

/// High-level actions emitted by `PanelView` on click/hotkey for `panel_host` to execute.
#[derive(Debug, Clone, PartialEq)]
pub enum PanelAction {
    None,
    Redraw,
    NavigatePrevDay,
    NavigateNextDay,
    JumpToday,
    JumpToDate(String),
    ToggleTheme,
    TogglePrivacy,
    RefreshData,
    CopyMarkdown(String),
    SaveMarkdown(String),
    ExportCardPng { scope: ReportScope, theme: ThemeMode },
    ExportCardSvg { scope: ReportScope, theme: ThemeMode },
    ExportDayJson(ReportScope),
    ExportCsv(ReportScope),
    BackupLocalData,
    PreviewPurgeApp(String),
    ConfirmPurgeApp(String),
    PreviewPurgeRetention(u32),
    ConfirmPurgeRetention(u32),
    LoadCustomRange { start: String, end: String },
    OpenProjectDossier { project: String, window_days: u32 },
    SaveConfig(AppConfig),
    SaveRules(RulesConfig),
    UpsertProject {
        orig_name: Option<String>,
        name: String,
        category: Category,
        category_id: Option<String>,
        sensitive: bool,
        aliases: Vec<String>,
    },
    MergeProjects {
        source: String,
        target: String,
    },
    SearchQuery {
        query: String,
        days: u32,
    },
    UndoOffline { start: i64, end: i64 },
    AddOfflineActivity {
        date: String,
        start_unix: i64,
        end_unix: i64,
        title: String,
        category: Category,
        category_id: Option<String>,
        project: Option<String>,
    },
    EditOfflineActivity {
        date: String,
        orig_start: i64,
        orig_end: i64,
        start_unix: i64,
        end_unix: i64,
        title: String,
        category: Category,
        category_id: Option<String>,
        project: Option<String>,
    },
    SaveSegmentOverride {
        date: String,
        start_unix: i64,
        end_unix: i64,
        category: Option<Category>,
        category_id: Option<String>,
        project: Option<String>,
        note: Option<String>,
    },
    ShowToast(String),
    FocusTimerCmd(FocusTimerIpcCmd),
    OpenDataDir,
    OpenGithubRepo,
    OpenReleaseNotes,
    OpenGithubIssues,
    ToggleAutostart,
    SetAutostart(bool),
    OpenDemo,
    PickFolder(FolderPickTarget),
    OpenFocusGroupDraft {
        app_exe: String,
        domain: Option<String>,
        display_name: String,
    },
    ExpandToFull(DashboardTab),
    CollapseToPopover,
    ClosePanel,
}

#[derive(Debug, Default)]
pub struct PanelView {
    pub mode: PanelMode,
    pub active_tab: DashboardTab,
    last_primary_tab: DashboardTab,
    pub privacy_mode: bool,
    pub theme_mode: ThemeMode,
    pub is_en: bool,
    pub toast_text: Option<String>,
    pub hovered_timeline_idx: Option<usize>,
    pub hovered_heatmap_date: Option<String>,
    pub ui: PanelUiState,
    pub hits: HitRegistry,
    pub icon_cache: AppIconCache,
    last_size_dip: (f32, f32),
}

impl PanelView {
    pub fn new(initial_tab: DashboardTab, theme_mode: ThemeMode, privacy_mode: bool) -> Self {
        let last_primary = if matches!(initial_tab, DashboardTab::Today | DashboardTab::Rhythm) {
            initial_tab
        } else {
            DashboardTab::Today
        };
        Self {
            mode: PanelMode::Expanded,
            active_tab: initial_tab,
            last_primary_tab: last_primary,
            privacy_mode,
            theme_mode,
            is_en: false,
            toast_text: None,
            hovered_timeline_idx: None,
            hovered_heatmap_date: None,
            ui: PanelUiState::default(),
            hits: HitRegistry::default(),
            icon_cache: AppIconCache::new(),
            last_size_dip: (DEFAULT_W_DIP, DEFAULT_H_DIP),
        }
    }

    pub fn new_popover(theme_mode: ThemeMode, privacy_mode: bool) -> Self {
        let mut v = Self::new(DashboardTab::Today, theme_mode, privacy_mode);
        v.mode = PanelMode::Popover;
        v.last_size_dip = (popover::POPOVER_W_DIP, popover::POPOVER_H_DIP);
        v
    }

    pub fn set_mode(&mut self, mode: PanelMode) {
        if self.mode != mode {
            let preserve_search = mode == PanelMode::Expanded && self.ui.search_open;
            self.mode = mode;
            self.ui.close_cat_picker();
            self.ui.close_inline_editors();
            if preserve_search {
                self.ui.search_open = true;
            }
            self.ui.clear_timeline_drag();
            self.ui.pinned_timeline_idx = None;
            self.ui.hovered_timeline_idx = None;
            self.hovered_timeline_idx = None;
        }
    }

    pub fn reset_day_filters(&mut self) {
        self.hovered_timeline_idx = None;
        today::reset_day_filters(&mut self.ui);
    }

    pub fn set_tab(&mut self, tab: DashboardTab) {
        if tab == DashboardTab::Share && self.active_tab == DashboardTab::Today {
            let scope = match self.ui.period_scope {
                PeriodScope::Week => ReportScope::Weekly,
                PeriodScope::Custom => ReportScope::Custom,
                PeriodScope::Day | PeriodScope::Month => ReportScope::Daily,
            };
            self.ui.report_scope = scope;
            self.ui.card_scope = scope;
            self.ui.report_scroll = 0.0;
        }
        if self.active_tab != tab {
            self.ui.close_inline_editors();
            self.ui.clear_timeline_drag();
        }
        if matches!(tab, DashboardTab::Today | DashboardTab::Rhythm) {
            self.last_primary_tab = tab;
        }
        self.active_tab = tab;
        self.ui.close_cat_picker();
        self.ui.close_font_picker();
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.set_toast_styled(msg, false);
    }

    pub fn set_toast_styled(&mut self, msg: impl Into<String>, is_privacy: bool) {
        self.toast_text = Some(msg.into());
        self.ui.toast_is_privacy = is_privacy;
        self.ui.toast_until = Some(Instant::now() + Duration::from_millis(2200));
    }

    /// Forces a persistent toast (no auto-expire timer) for deterministic `--capture` shots.
    pub fn set_capture_toast(&mut self, msg: impl Into<String>, is_privacy: bool) {
        self.toast_text = Some(msg.into());
        self.ui.toast_is_privacy = is_privacy;
        self.ui.toast_until = None;
    }

    /// Switches to View 3 -> `FocusGroups` and adds `(app_exe, domain, display_name)` to the
    /// selected `FocusGroup` in 1 click when non-distracting. Distracting apps/sites are never
    /// silently exempted; the user is guided to change their category in Rules & Categories first.
    pub fn open_focus_group_draft(
        &mut self,
        app_exe: &str,
        domain: Option<&str>,
        display_name: &str,
        snapshot: &DashboardSnapshot,
    ) -> PanelAction {
        let is_en = snapshot.config.language.is_en();
        if self.privacy_mode {
            self.set_toast(tr(
                is_en,
                "隐私模式下不可编辑专注组合，请先按 P 解锁",
                "Unlock Privacy Mode (P) before editing Focus Groups",
            ));
            return PanelAction::Redraw;
        }
        self.set_tab(DashboardTab::Projects);
        self.ui.settings_subpage = SettingsSubpage::FocusGroups;
        self.ui.focus_group_name_open = false;
        self.ui.focus_group_name_edit_rect = None;
        self.ui.focus_group_detail_scroll = 0.0;
        self.ui.bump_editor_generation();

        if self.ui.selected_focus_group_id.is_none()
            || !snapshot
                .rules
                .focus_groups
                .iter()
                .any(|g| Some(&g.id) == self.ui.selected_focus_group_id.as_ref())
        {
            self.ui.selected_focus_group_id =
                snapshot.rules.focus_groups.first().map(|g| g.id.clone());
        }

        let clean_dom = domain.map(str::trim).filter(|s| !s.is_empty());
        let sel_text = build_app_or_site_selector_text(app_exe, clean_dom);

        let disp_label = if !display_name.trim().is_empty() {
            display_name.trim()
        } else {
            clean_dom.unwrap_or_else(|| app_exe.trim())
        };

        if self.ui.selected_focus_group_id.is_some() {
            match projects::stage_candidate_for_selected_focus_group(
                app_exe,
                clean_dom,
                display_name,
                &sel_text,
                snapshot,
                &mut self.ui,
            ) {
                focus_groups::CandidateStageOutcome::Committed {
                    next_rules,
                    group_name,
                } => {
                    self.ui.focus_group_selector_input.clear();
                    if is_en {
                        self.set_toast(format!(
                            "Added \"{disp_label}\" to Focus Group \"{group_name}\""
                        ));
                    } else {
                        self.set_toast(format!(
                            "已将「{disp_label}」加入专注组合「{group_name}」"
                        ));
                    }
                    return PanelAction::SaveRules(next_rules);
                }
                focus_groups::CandidateStageOutcome::AlreadyMember { group_name } => {
                    self.ui.focus_group_selector_input.clear();
                    if is_en {
                        self.set_toast(format!(
                            "\"{disp_label}\" is already in Focus Group \"{group_name}\""
                        ));
                    } else {
                        self.set_toast(format!(
                            "「{disp_label}」已在专注组合「{group_name}」中"
                        ));
                    }
                    return PanelAction::OpenFocusGroupDraft {
                        app_exe: app_exe.to_string(),
                        domain: domain.map(str::to_string),
                        display_name: display_name.to_string(),
                    };
                }
                focus_groups::CandidateStageOutcome::BlockedDistraction { label } => {
                    self.ui.focus_group_selector_input.clear();
                    self.set_toast(focus_groups::distraction_blocked_toast(&label, is_en));
                    return PanelAction::OpenFocusGroupDraft {
                        app_exe: app_exe.to_string(),
                        domain: domain.map(str::to_string),
                        display_name: display_name.to_string(),
                    };
                }
                focus_groups::CandidateStageOutcome::NoSelectedGroup => {}
            }
        }

        self.ui.focus_group_selector_open = true;
        self.ui.focus_group_selector_input = sel_text;
        self.set_toast(tr(
            is_en,
            "请点击「+ 新建组合」，即可创建组合并自动带入该工具",
            "Click '+ New Group' to create a group with this tool",
        ));
        PanelAction::OpenFocusGroupDraft {
            app_exe: app_exe.to_string(),
            domain: domain.map(str::to_string),
            display_name: display_name.to_string(),
        }
    }

    /// Appends a deduplicated `dir:...` token returned from `prompt_pick_folder` to the target
    /// inline editor buffer (`RuleEditor` or `FocusGroupSelector`). Returns `true` if modified.
    pub fn append_picked_folder(
        &mut self,
        target: FolderPickTarget,
        folder_path: &std::path::Path,
    ) -> bool {
        if self.privacy_mode {
            return false;
        }
        let raw = folder_path.to_string_lossy();
        let norm = fold_install_folder_for_rule(&raw)
            .unwrap_or_else(|| normalize_win_path_display(&raw));
        if norm.is_empty() {
            return false;
        }
        let token = RuleSelector {
            match_path: vec![norm.clone()],
            ..RuleSelector::default()
        }
        .format_editor_text();
        let norm_key = normalize_win_path_key(&norm);

        let buf = match target {
            FolderPickTarget::RuleEditor => {
                self.ui.cat_editor_open = false;
                self.ui.rule_search_open = false;
                self.ui.rule_editor_open = true;
                &mut self.ui.rule_editor_pattern
            }
            FolderPickTarget::FocusGroupSelector => {
                self.ui.focus_group_name_open = false;
                self.ui.focus_group_selector_open = true;
                &mut self.ui.focus_group_selector_input
            }
            FolderPickTarget::DirectFolderRule => return false,
        };

        // Case-insensitive path deduplication against existing tokens
        for existing_tok in split_selector_tokens(buf) {
            if let Ok(parsed) = RuleSelector::parse_editor_text(&existing_tok, false) {
                if parsed
                    .match_path
                    .iter()
                    .any(|p| normalize_win_path_key(p) == norm_key)
                {
                    return false;
                }
            }
        }

        let trimmed = buf.trim();
        if trimmed.is_empty() {
            *buf = token;
        } else {
            *buf = format!("{trimmed} {token}");
        }
        true
    }

    /// Completes Step 1 of the zero-code 2-click `+ 选文件夹…` flow in `目录归类`:
    /// resolves library-root / folder hierarchy for `folder_path`, creates/upserts the
    /// `1000`-priority plain folder rule immediately, stages parent/child level-adjust chips,
    /// and pops open the Floating Category Picker Popover so Step 2 finishes in one click.
    pub fn apply_picked_direct_folder(
        &mut self,
        folder_path: &std::path::Path,
        snapshot: &DashboardSnapshot,
    ) -> Option<RulesConfig> {
        let is_en = snapshot.config.language.is_en();
        if self.privacy_mode {
            self.set_toast(tr(
                is_en,
                "隐私模式下不可浏览本地目录，请先按 P 解锁",
                "Unlock Privacy Mode (P) before browsing local folders",
            ));
            return None;
        }
        let raw = folder_path.to_string_lossy();
        let (primary, hierarchy) = match suggest_picked_folder_options(&raw, is_en) {
            Ok(res) => res,
            Err(msg) => {
                self.set_toast(msg);
                return None;
            }
        };

        let mut next_rules = snapshot.rules.clone();
        ensure_builtin_categories(&mut next_rules);

        let init_cat_id = primary
            .recommended_category_id
            .as_deref()
            .unwrap_or("uncategorized");
        let fallback_cat = Category::from_builtin_id(init_cat_id).unwrap_or(Category::Uncategorized);
        let resolved_def = resolve_category(&next_rules, fallback_cat, Some(init_cat_id));
        let rule_id = upsert_plain_folder_rule(
            &mut next_rules,
            &primary.pattern,
            fallback_cat,
            Some(&resolved_def.id),
        )?;

        let primary_key = normalize_win_path_key(&primary.pattern);
        let mut level_chips: Vec<(String, String, String)> = Vec::new();
        for opt in &hierarchy {
            if normalize_win_path_key(&opt.pattern) != primary_key {
                level_chips.push((opt.chip_zh.clone(), opt.chip_en.clone(), opt.pattern.clone()));
            }
        }
        self.ui.folders_recent_picked = if level_chips.is_empty() {
            None
        } else {
            Some((rule_id.clone(), level_chips))
        };

        self.active_tab = DashboardTab::Projects;
        self.ui.settings_subpage = SettingsSubpage::RulesStudio;
        self.ui.projects_right_mode = ProjectsRightMode::Folders;
        self.ui.close_inline_editors();

        let win_w = self.last_size_dip.0.max(MIN_W_DIP);
        let anchor = rect_f((win_w - 236.0).max(480.0), 184.0, 90.0, 22.0);
        self.ui.cat_picker_scroll = 0.0;
        self.ui.cat_picker_scope_idx = 0;
        self.ui.cat_picker = Some(CategoryPickerState {
            target: CategoryPickerTarget::Rule(rule_id),
            anchor,
            current_cat_id: resolved_def.id,
        });

        self.set_toast(if is_en {
            format!(
                "Added \"{}\" — pick its category in the open menu",
                primary.label_en
            )
        } else {
            format!(
                "已添加「{}」，请在展开的分类菜单中点选归类",
                primary.label_zh
            )
        });
        Some(next_rules)
    }

    /// True if the current cursor position hovers an interactive control (`IDC_HAND`).
    pub fn cursor_is_hand(&self) -> bool {
        self.ui.hover_hit.as_ref().is_some_and(|h| {
            !matches!(
                h,
                HitId::ScrubberShield
                    | HitId::FolderCandidateRow(_)
                    | HitId::FolderRuleRow(_)
                    | HitId::FocusGroupMemberChip(_)
            )
        })
    }

    fn sync_hover_in(&mut self) {
        if self.hovered_timeline_idx.is_some() && self.ui.hovered_timeline_idx.is_none() {
            self.ui.hovered_timeline_idx = self.hovered_timeline_idx;
        }
        if self.hovered_heatmap_date.is_some() && self.ui.hovered_heatmap_date.is_none() {
            self.ui.hovered_heatmap_date = self.hovered_heatmap_date.clone();
        }
    }

    fn sync_hover_out(&mut self) {
        self.hovered_timeline_idx = self.ui.hovered_timeline_idx;
        self.hovered_heatmap_date = self.ui.hovered_heatmap_date.clone();
    }

    fn active_toast(&mut self) -> Option<(&str, bool)> {
        if let Some(until) = self.ui.toast_until {
            if Instant::now() >= until {
                self.toast_text = None;
                self.ui.toast_until = None;
                return None;
            }
        }
        self.toast_text
            .as_deref()
            .map(|t| (t, self.ui.toast_is_privacy))
    }

    /// Core Direct2D render method shared by live `WindowSurface` AND headless WIC `--capture`.
    pub fn render_to_target(
        &mut self,
        factories: &D2DFactories,
        rt: &ID2D1RenderTarget,
        fonts: &Fonts,
        width_dip: f32,
        height_dip: f32,
        snapshot: &DashboardSnapshot,
    ) {
        self.last_size_dip = (width_dip, height_dip);
        self.is_en = snapshot.config.language.is_en();
        self.sync_hover_in();
        self.hits.clear();

        let theme = theme_for(self.theme_mode);
        let privacy_mode = self.privacy_mode;
        let is_en = self.is_en;
        let active_tab = self.active_tab;
        let mode = self.mode;

        let _ = fonts.with_dash(factories, |df| {
            if mode == PanelMode::Popover {
                popover::render(
                    factories,
                    rt,
                    df,
                    theme,
                    width_dip,
                    height_dip,
                    snapshot,
                    privacy_mode,
                    &mut self.icon_cache,
                    &mut self.ui,
                    &mut self.hits,
                );
            } else {
                clear(rt, theme.bg);

                // 1. Calm Top Chrome Bar (`y = 0..48`)
                let header_tip = self.draw_header(factories, rt, df, theme, width_dip, snapshot);

                // 2. Active View Body (`x = 24..w-24`, `y = 60..h-18`)
                let body = rect_f(
                    PAD_X_DIP,
                    BODY_Y_DIP,
                    (width_dip - PAD_X_DIP * 2.0).max(320.0),
                    (height_dip - BODY_Y_DIP - BODY_PAD_BOTTOM_DIP).max(200.0),
                );

                match active_tab {
                    DashboardTab::Today => today::render(
                        factories,
                        rt,
                        df,
                        theme,
                        body,
                        snapshot,
                        privacy_mode,
                        &mut self.icon_cache,
                        &mut self.ui,
                        &mut self.hits,
                    ),
                    DashboardTab::Rhythm => rhythm::render(
                        factories,
                        rt,
                        df,
                        theme,
                        body,
                        snapshot,
                        privacy_mode,
                        &mut self.ui,
                        &mut self.hits,
                    ),
                    DashboardTab::Projects => projects::render(
                        factories,
                        rt,
                        df,
                        theme,
                        body,
                        snapshot,
                        privacy_mode,
                        &mut self.ui,
                        &mut self.hits,
                    ),
                    DashboardTab::Share => share::render(
                        factories,
                        rt,
                        df,
                        theme,
                        body,
                        snapshot,
                        privacy_mode,
                        self.theme_mode,
                        &mut self.ui,
                        &mut self.hits,
                    ),
                }

                // 3b. Header icon hover tooltip (rendered above body, below modal pickers)
                if self.ui.cat_picker.is_none()
                    && self.ui.proj_picker.is_none()
                    && !self.ui.focus_popover_open
                    && !self.ui.font_picker_open
                    && !self.ui.has_blocking_modal()
                {
                    if let Some((ax, ay, lbl)) = header_tip {
                        let bounds = rect_f(8.0, 4.0, width_dip - 16.0, height_dip - 8.0);
                        draw_tooltip_card_measured(
                            factories,
                            rt,
                            df,
                            theme,
                            ax,
                            ay,
                            bounds,
                            &[TooltipLine::title(lbl)],
                        );
                    }
                }

                // 3c. Compact Focus Launcher Popover (anchored under Today hero CTA)
                if self.ui.focus_popover_open && !self.ui.has_blocking_modal() {
                    today::render_focus_launcher_popover(
                        factories,
                        rt,
                        df,
                        theme,
                        width_dip,
                        height_dip,
                        snapshot,
                        &mut self.ui,
                        &mut self.hits,
                    );
                } else {
                    self.ui.focus_popover_bounds = None;
                }

                // 3d. Floating modal sheets (Search / Offline / Segment Note / Dossier / Project Editor / Data Purge)
                if self.ui.search_open {
                    search::render(
                        factories,
                        rt,
                        df,
                        theme,
                        width_dip,
                        height_dip,
                        privacy_mode,
                        is_en,
                        &mut self.ui,
                        &mut self.hits,
                    );
                } else {
                    self.ui.search_edit_rect = None;
                    self.ui.search_card_bounds = None;
                }
                if self.ui.offline_log_open {
                    today::render_offline_log_modal(
                        factories,
                        rt,
                        df,
                        theme,
                        width_dip,
                        height_dip,
                        snapshot,
                        privacy_mode,
                        &mut self.ui,
                        &mut self.hits,
                    );
                } else {
                    self.ui.offline_log_edit_rect = None;
                    self.ui.offline_log_card_bounds = None;
                }
                if self.ui.seg_note_open {
                    today::render_segment_note_modal(
                        rt,
                        df,
                        theme,
                        width_dip,
                        height_dip,
                        privacy_mode,
                        is_en,
                        &mut self.ui,
                        &mut self.hits,
                    );
                } else {
                    self.ui.seg_note_edit_rect = None;
                    self.ui.seg_note_card_bounds = None;
                }
                if self.ui.dossier_open {
                    today::render_project_dossier_modal(
                        factories,
                        rt,
                        df,
                        theme,
                        width_dip,
                        height_dip,
                        snapshot,
                        privacy_mode,
                        &mut self.ui,
                        &mut self.hits,
                    );
                } else {
                    self.ui.dossier_card_bounds = None;
                }
                if self.ui.proj_editor_open {
                    projects::render_project_editor_modal(
                        rt,
                        df,
                        theme,
                        width_dip,
                        height_dip,
                        snapshot,
                        privacy_mode,
                        &mut self.ui,
                        &mut self.hits,
                    );
                } else {
                    self.ui.proj_editor_name_rect = None;
                    self.ui.proj_editor_aliases_rect = None;
                    self.ui.proj_editor_card_bounds = None;
                }
                if self.ui.purge_modal_open {
                    projects::render_purge_modal(
                        rt,
                        df,
                        theme,
                        width_dip,
                        height_dip,
                        snapshot,
                        privacy_mode,
                        &mut self.ui,
                        &mut self.hits,
                    );
                } else {
                    self.ui.purge_modal_card_bounds = None;
                }
            }

            // 4. Unified Floating Category & Project Picker Popovers (top Z-layer above all modals & clips)
            if self.ui.cat_picker.is_some() {
                draw_category_picker_popover(
                    factories,
                    rt,
                    df,
                    theme,
                    width_dip,
                    height_dip,
                    snapshot,
                    privacy_mode,
                    &mut self.ui,
                    &mut self.hits,
                );
            } else {
                self.ui.cat_picker_bounds = None;
            }
            if self.ui.proj_picker.is_some() {
                draw_project_picker_popover(
                    factories,
                    rt,
                    df,
                    theme,
                    width_dip,
                    height_dip,
                    snapshot,
                    privacy_mode,
                    &mut self.ui,
                    &mut self.hits,
                );
            } else {
                self.ui.proj_picker_bounds = None;
                self.ui.proj_picker_new_edit_rect = None;
            }

            // 4b. Floating UI Font Family Picker Popover (anchored to Preferences font dropdown)
            if self.ui.font_picker_open {
                draw_font_picker_popover(
                    factories,
                    rt,
                    df,
                    theme,
                    width_dip,
                    height_dip,
                    snapshot,
                    &mut self.ui,
                    &mut self.hits,
                );
            } else {
                self.ui.font_picker_bounds = None;
            }

            // 5. Floating bottom toast banner (always topmost)
            let toast = self
                .active_toast()
                .map(|(txt, is_priv)| (txt.to_string(), is_priv));
            if let Some((txt, is_priv)) = toast {
                draw_toast_banner(factories, rt, df, theme, width_dip, height_dip, &txt, is_priv);
            }
        });

        self.sync_hover_out();
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_header(
        &mut self,
        factories: &D2DFactories,
        rt: &ID2D1RenderTarget,
        fonts: &DashFonts,
        theme: &Theme,
        w: f32,
        snapshot: &DashboardSnapshot,
    ) -> Option<(f32, f32, &'static str)> {
        let is_en = snapshot.config.language.is_en();
        let h = HEADER_H_DIP;
        let mut tip: Option<(f32, f32, &'static str)> = None;

        // Unmistakable 2.0 DIP Chronograph Amber hairline across window top when Privacy (P) ON
        if self.privacy_mode {
            fill_rect(rt, rect_f(0.0, 0.0, w, 2.0), theme.amber);
        }

        draw_h_divider(rt, PAD_X_DIP, w - PAD_X_DIP, h - 1.0, theme.border);

        // --- Brand Zone (`x = 24..122`) ---
        let is_idle = snapshot
            .live
            .as_ref()
            .map(|l| {
                matches!(
                    l.afk_state,
                    daydial_core::model::AfkState::Idle | daydial_core::model::AfkState::Locked
                )
            })
            .unwrap_or(false);
        draw_daydial_brand_mark(
            factories,
            rt,
            PAD_X_DIP + 7.0,
            h * 0.5,
            theme.is_dark,
            self.privacy_mode,
            is_idle,
        );
        draw_text(
            rt,
            "DAYDIAL",
            &fonts.ui_brand,
            rect_f(PAD_X_DIP + 20.0, 0.0, 74.0, h),
            theme.text,
        );

        // --- 2 Primary Borderless Text Tabs (`记录/Activity` · `节律/Rhythm`) ---
        // Secondary surfaces (`报告与分享/Share`, `规则与设置/Settings`) live quietly as icons on the right!
        let mut tx = PAD_X_DIP + 108.0;
        for (tab, lbl, tw) in [
            (
                DashboardTab::Today,
                tr(is_en, "记录", "Activity"),
                if is_en { 62.0_f32 } else { 44.0_f32 },
            ),
            (
                DashboardTab::Rhythm,
                tr(is_en, "节律", "Rhythm"),
                if is_en { 56.0 } else { 44.0 },
            ),
        ] {
            let tr = rect_f(tx, 10.0, tw, 28.0);
            let act = self.active_tab == tab;
            let hov = self.ui.is_hovered(&tr);
            if hov && !act {
                fill_round_rect(rt, tr, 6.0, theme.text.with_alpha(0.04));
            }
            draw_text(
                rt,
                lbl,
                if act {
                    &fonts.ui_tab_active
                } else {
                    &fonts.ui_tab
                },
                tr,
                if act {
                    theme.text
                } else if hov {
                    theme.sub
                } else {
                    theme.muted
                },
            );
            if act {
                fill_round_rect(
                    rt,
                    rect_f(tx + (tw - 20.0) * 0.5, h - 3.0, 20.0, 2.0),
                    1.0,
                    theme.accent,
                );
            }
            self.hits.push(tr, HitId::Tab(tab));
            tx += tw + 8.0;
        }

        // --- Right Whisper-Quiet Utility Controls (`y = 10..38`, `h = 28`) ---
        let btn_y = 10.0;
        let btn_h = 28.0;
        let icon_sz = 28.0;
        let mut rx = w - PAD_X_DIP;

        // 1. Collapse to Tray Popover (`28×28`)
        let col_r = rect_f(rx - icon_sz, btn_y, icon_sz, btn_h);
        let col_hov = self.ui.is_hovered(&col_r);
        if col_hov {
            fill_round_rect(rt, col_r, 6.0, theme.hover);
            tip = Some((
                col_r.left + icon_sz * 0.5,
                h + 4.0,
                tr(is_en, "收起为托盘轻浮窗", "Collapse to Tray Popover"),
            ));
        }
        draw_collapse_icon(
            factories,
            rt,
            col_r.left + icon_sz * 0.5,
            btn_y + btn_h * 0.5,
            if col_hov { theme.text } else { theme.sub },
        );
        self.hits.push(col_r, HitId::CollapseToPopover);
        rx -= icon_sz + 4.0;

        // 2. Settings / Rules & Projects (`28×28`, click again to return to previous tab)
        let set_r = rect_f(rx - icon_sz, btn_y, icon_sz, btn_h);
        let set_act = self.active_tab == DashboardTab::Projects;
        let set_hov = self.ui.is_hovered(&set_r);
        if set_act {
            fill_round_rect(rt, set_r, 6.0, theme.accent_soft);
        } else if set_hov {
            fill_round_rect(rt, set_r, 6.0, theme.hover);
        }
        if set_hov {
            tip = Some((
                set_r.left + icon_sz * 0.5,
                h + 4.0,
                if set_act {
                    tr(is_en, "返回上一页", "Back to Previous Tab")
                } else {
                    tr(is_en, "偏好设置与规则 (3)", "Settings & Rules (3)")
                },
            ));
        }
        let set_cutout = if set_act {
            theme.accent_soft.over(theme.bg)
        } else if set_hov {
            theme.hover
        } else {
            theme.bg
        };
        draw_settings_icon(
            factories,
            rt,
            set_r.left + icon_sz * 0.5,
            btn_y + btn_h * 0.5,
            if set_act {
                theme.accent
            } else if set_hov {
                theme.text
            } else {
                theme.sub
            },
            set_cutout,
        );
        self.hits.push(set_r, HitId::Tab(DashboardTab::Projects));
        rx -= icon_sz + 4.0;

        // 3. Share & Reports (`28×28`, click again to return to previous tab)
        let exp_r = rect_f(rx - icon_sz, btn_y, icon_sz, btn_h);
        let exp_act = self.active_tab == DashboardTab::Share;
        let exp_hov = self.ui.is_hovered(&exp_r);
        if exp_act {
            fill_round_rect(rt, exp_r, 6.0, theme.accent_soft);
        } else if exp_hov {
            fill_round_rect(rt, exp_r, 6.0, theme.hover);
        }
        if exp_hov {
            tip = Some((
                exp_r.left + icon_sz * 0.5,
                h + 4.0,
                if exp_act {
                    tr(is_en, "返回上一页", "Back to Previous Tab")
                } else {
                    tr(is_en, "报告与分享 (4)", "Share & Reports (4)")
                },
            ));
        }
        draw_export_icon(
            factories,
            rt,
            exp_r.left + icon_sz * 0.5,
            btn_y + btn_h * 0.5,
            if exp_act {
                theme.accent
            } else if exp_hov {
                theme.text
            } else {
                theme.sub
            },
        );
        self.hits.push(exp_r, HitId::Tab(DashboardTab::Share));
        rx -= icon_sz + 4.0;

        // 4. Theme Toggle (`28×28` icon only, hotkey D)
        let th_r = rect_f(rx - icon_sz, btn_y, icon_sz, btn_h);
        let th_hov = self.ui.is_hovered(&th_r);
        if th_hov {
            fill_round_rect(rt, th_r, 6.0, theme.hover);
            tip = Some((
                th_r.left + icon_sz * 0.5,
                h + 4.0,
                if theme.is_dark {
                    tr(is_en, "切换浅色 (D)", "Light Theme (D)")
                } else {
                    tr(is_en, "切换深色 (D)", "Dark Theme (D)")
                },
            ));
        }
        draw_theme_icon(
            rt,
            th_r.left + icon_sz * 0.5,
            btn_y + btn_h * 0.5,
            theme.is_dark,
            if th_hov { theme.text } else { theme.sub },
            if th_hov { theme.hover } else { theme.bg },
        );
        self.hits.push(th_r, HitId::ToggleTheme);
        rx -= icon_sz + 4.0;

        // 4b. Quick 1-click Language Toggle (`EN` / `中`, `28×28`)
        let lang_r = rect_f(rx - icon_sz, btn_y, icon_sz, btn_h);
        let lang_hov = self.ui.is_hovered(&lang_r);
        if lang_hov {
            fill_round_rect(rt, lang_r, 6.0, theme.hover);
            tip = Some((
                lang_r.left + icon_sz * 0.5,
                h + 4.0,
                tr(is_en, "Switch to English", "切换为中文"),
            ));
        }
        draw_text(
            rt,
            tr(is_en, "EN", "中"),
            if is_en {
                &fonts.ui_small_center
            } else {
                &fonts.mono_small_center
            },
            lang_r,
            if lang_hov { theme.text } else { theme.sub },
        );
        self.hits.push(lang_r, HitId::ToggleLanguage);
        rx -= icon_sz + 6.0;

        // 5. Privacy toggle (P).
        let priv_w = if self.privacy_mode {
            if is_en { 92.0 } else { 84.0 }
        } else if is_en {
            50.0
        } else {
            38.0
        };
        let priv_r = rect_f(rx - priv_w, btn_y, priv_w, btn_h);
        let priv_hov = self.ui.is_hovered(&priv_r);
        if priv_hov {
            tip = Some((
                priv_r.left + priv_w * 0.5,
                h + 4.0,
                if self.privacy_mode {
                    tr(is_en, "关闭脱敏 (P)", "Disable Redaction (P)")
                } else {
                    tr(
                        is_en,
                        "开启脱敏 (P) · 不改变采集内容",
                        "Redact Screen & Exports (P)",
                    )
                },
            ));
        }
        if self.privacy_mode {
            fill_round_rect(rt, priv_r, 6.0, theme.amber_soft);
            stroke_round_rect(rt, priv_r, 6.0, theme.amber, 1.1);
            draw_lock_icon(
                factories,
                rt,
                priv_r.left + 14.0,
                btn_y + btn_h * 0.5 + 0.5,
                0.85,
                theme.amber_text,
            );
            draw_text(
                rt,
                tr(is_en, "已脱敏", "Redacted"),
                &fonts.ui_small_center,
                rect_f(priv_r.left + 22.0, btn_y, priv_w - 26.0, btn_h),
                theme.amber_text,
            );
        } else {
            if priv_hov {
                fill_round_rect(rt, priv_r, 6.0, theme.hover);
            }
            draw_text(
                rt,
                tr(is_en, "脱敏", "Redact"),
                &fonts.ui_micro_center,
                priv_r,
                if priv_hov { theme.text } else { theme.sub },
            );
        }
        self.hits.push(priv_r, HitId::TogglePrivacy);
        rx = priv_r.left - 4.0;

        // 6. Cross-Day History Search (`28×28` magnifying glass, hotkey Ctrl+F)
        let srch_r = rect_f(rx - icon_sz, btn_y, icon_sz, btn_h);
        let srch_act = self.ui.search_open;
        let srch_hov = self.ui.is_hovered(&srch_r);
        if srch_act {
            fill_round_rect(rt, srch_r, 6.0, theme.accent_soft);
        } else if srch_hov {
            fill_round_rect(rt, srch_r, 6.0, theme.hover);
        }
        if srch_hov {
            tip = Some((
                srch_r.left + icon_sz * 0.5,
                h + 4.0,
                tr(is_en, "搜索历史活动 (Ctrl+F)", "Search History (Ctrl+F)"),
            ));
        }
        draw_search_icon(
            factories,
            rt,
            srch_r.left + icon_sz * 0.5,
            btn_y + btn_h * 0.5,
            if srch_act {
                theme.accent
            } else if srch_hov {
                theme.text
            } else {
                theme.sub
            },
        );
        self.hits.push(srch_r, HitId::ToggleSearch);
        let right_zone_left = srch_r.left;

        // --- Centered Borderless Date Navigator (zero grey box clutter!) ---
        let avail_left = tx + 12.0;
        let avail_right = right_zone_left - 12.0;
        if avail_right >= avail_left + 192.0 {
            let center_x = (w * 0.5).clamp(avail_left + 96.0, avail_right - 96.0);
            if self.active_tab == DashboardTab::Rhythm {
                let anchor = if snapshot.rhythm.anchor_date.is_empty() {
                    snapshot.date.as_str()
                } else {
                    snapshot.rhythm.anchor_date.as_str()
                };
                let lbl = if let Ok(d) = NaiveDate::parse_from_str(anchor, "%Y-%m-%d") {
                    if is_en {
                        format!("Last 20 Weeks · Thru {} {}", month_short_en(d.month()), d.day())
                    } else {
                        format!("近 20 周 · 截至 {}月{}日", d.month(), d.day())
                    }
                } else {
                    tr(is_en, "近 20 周节律", "20-Week Rhythm").to_string()
                };
                draw_text(
                    rt,
                    &lbl,
                    &fonts.ui_small_center,
                    rect_f(center_x - 104.0, btn_y, 208.0, btn_h),
                    theme.muted,
                );
            } else {
                let eff_scope = if self.active_tab == DashboardTab::Today {
                    self.ui.period_scope
                } else {
                    PeriodScope::Day
                };
                let today_str = Self::reference_today_str(snapshot);
                let is_latest = Self::is_at_latest_period(eff_scope, &snapshot.date, &today_str);
                let nav_w = 176.0_f32.min(avail_right - avail_left);
                let nav_r = rect_f(center_x - nav_w * 0.5, btn_y, nav_w, btn_h);

                let prev_r = rect_f(nav_r.left, btn_y, 26.0, btn_h);
                let next_r = rect_f(nav_r.right - 26.0, btn_y, 26.0, btn_h);
                let mid_r = rect_f(
                    prev_r.right,
                    btn_y,
                    (next_r.left - prev_r.right).max(40.0),
                    btn_h,
                );

                let prev_hov = self.ui.is_hovered(&prev_r);
                if prev_hov {
                    fill_round_rect(rt, prev_r, 6.0, theme.hover);
                }
                draw_chevron(
                    factories,
                    rt,
                    prev_r.left + 13.0,
                    btn_y + btn_h * 0.5,
                    true,
                    if prev_hov { theme.text } else { theme.sub },
                );
                self.hits.push(prev_r, HitId::DatePrev);

                let mid_hov = !is_latest && self.ui.is_hovered(&mid_r);
                if mid_hov {
                    fill_round_rect(rt, mid_r, 6.0, theme.hover);
                }
                let date_lbl = if eff_scope == PeriodScope::Custom {
                    let s = self
                        .ui
                        .custom_range_start
                        .as_deref()
                        .or_else(|| snapshot.period_custom.as_ref().map(|p| p.start_date.as_str()))
                        .unwrap_or(snapshot.date.as_str());
                    let e = self
                        .ui
                        .custom_range_end
                        .as_deref()
                        .or_else(|| snapshot.period_custom.as_ref().map(|p| p.end_date.as_str()))
                        .unwrap_or(snapshot.date.as_str());
                    fmt_custom_range(s, e, nav_w < 156.0, is_en)
                } else {
                    fmt_period_nav(eff_scope, &snapshot.date, &today_str, nav_w < 156.0, is_en)
                };
                draw_text(
                    rt,
                    &date_lbl,
                    &fonts.ui_reg_center,
                    mid_r,
                    if is_latest { theme.text } else { theme.accent },
                );
                if !is_latest {
                    self.hits.push(mid_r, HitId::DateJumpToday);
                }

                let next_hov = !is_latest && self.ui.is_hovered(&next_r);
                if next_hov {
                    fill_round_rect(rt, next_r, 6.0, theme.hover);
                }
                draw_chevron(
                    factories,
                    rt,
                    next_r.left + 13.0,
                    btn_y + btn_h * 0.5,
                    false,
                    if is_latest {
                        theme.muted.with_alpha(0.32)
                    } else if next_hov {
                        theme.text
                    } else {
                        theme.sub
                    },
                );
                if !is_latest {
                    self.hits.push(next_r, HitId::DateNext);
                }
            }
        }
        tip
    }

    pub fn render_to_hwnd(
        &mut self,
        factories: &D2DFactories,
        fonts: &Fonts,
        surface: &mut WindowSurface,
        hwnd: HWND,
        dpi: f32,
        snapshot: &DashboardSnapshot,
    ) -> Result<()> {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let px_w = (rc.right - rc.left).max(1);
        let px_h = (rc.bottom - rc.top).max(1);
        if !surface.matches(px_w, px_h, dpi) {
            if let Err(e) = surface.resize(px_w, px_h, dpi) {
                if is_recreate_target_err(&e) {
                    self.icon_cache.clear_bitmaps();
                    *surface = WindowSurface::new(factories, hwnd, px_w, px_h, dpi)?;
                } else {
                    return Err(e);
                }
            }
        }
        let (w_dip, h_dip) = surface.size_dip();
        let res = surface.render(|rt| {
            self.render_to_target(factories, rt, fonts, w_dip, h_dip, snapshot);
        });
        if let Err(e) = res {
            if is_recreate_target_err(&e) {
                self.icon_cache.clear_bitmaps();
                *surface = WindowSurface::new(factories, hwnd, px_w, px_h, dpi)?;
                let (w2, h2) = surface.size_dip();
                surface.render(|rt| {
                    self.render_to_target(factories, rt, fonts, w2, h2, snapshot);
                })?;
            } else {
                return Err(e);
            }
        }
        Ok(())
    }

    /// Starts optional drag-to-measure tracking when pressing inside View 1's Timeline Ribbon.
    /// Returns `true` if captured for ribbon drag tracking (caller should invoke `on_mouse_up` on release).
    pub fn on_mouse_down(&mut self, x_dip: f32, y_dip: f32) -> bool {
        if self.ui.font_picker_open {
            if let Some(HitId::SettingsFontScrollbar) = self.hits.hit_test(x_dip, y_dip) {
                let (per_px, max_scroll) = self.ui.font_picker_scroll_meta.unwrap_or((0.0, 0.0));
                if per_px > 0.0 {
                    self.ui.font_picker_scroll_drag =
                        Some((y_dip, self.ui.font_picker_scroll, per_px, max_scroll));
                    return true;
                }
            }
            return false;
        }
        if self.mode == PanelMode::Expanded
            && self.active_tab == DashboardTab::Today
            && self.ui.period_scope == PeriodScope::Day
            && self.ui.cat_picker.is_none()
            && self.ui.proj_picker.is_none()
            && !self.ui.focus_popover_open
            && !self.ui.font_picker_open
            && !self.ui.has_blocking_modal()
        {
            if let Some(rib) = self.ui.timeline_ribbon_rect {
                if hit_rect(&rib, x_dip, y_dip) {
                    let clamped_x = x_dip.clamp(rib.left, rib.right);
                    self.ui.timeline_drag_anchor_x = Some(clamped_x);
                    self.ui.timeline_drag_cur_x = Some(clamped_x);
                    self.ui.timeline_dragging = true;
                    return true;
                }
            }
        }
        false
    }

    /// Finishes ribbon drag-to-measure (latching selection when `>= 6 DIP`) or delegates short
    /// clicks (`< 6 DIP`) to normal `on_click`.
    pub fn on_mouse_up(
        &mut self,
        x_dip: f32,
        y_dip: f32,
        snapshot: &DashboardSnapshot,
    ) -> PanelAction {
        if self.ui.font_picker_scroll_drag.take().is_some() {
            return PanelAction::Redraw;
        }
        if self.ui.timeline_dragging {
            if let Some(rib) = self.ui.timeline_ribbon_rect {
                self.ui.timeline_drag_cur_x = Some(x_dip.clamp(rib.left, rib.right));
            }
            self.ui.timeline_dragging = false;
            if self.ui.timeline_drag_span_x().is_some() {
                self.ui.pinned_timeline_idx = None;
                return PanelAction::Redraw;
            }
            self.ui.clear_timeline_drag();
        }
        self.on_click(x_dip, y_dip, snapshot)
    }

    pub fn on_mouse_move(&mut self, x_dip: f32, y_dip: f32, _snapshot: &DashboardSnapshot) -> bool {
        self.ui.mouse_dip = Some((x_dip, y_dip));

        // Font picker scrollbar thumb drag
        if let Some((start_y, start_scroll, per_px, max_scroll)) = self.ui.font_picker_scroll_drag
        {
            let next = (start_scroll + (y_dip - start_y) * per_px).clamp(0.0, max_scroll);
            let changed = (next - self.ui.font_picker_scroll).abs() > 0.01;
            self.ui.font_picker_scroll = next;
            return changed;
        }

        // Live ribbon drag-to-measure update
        if self.ui.timeline_dragging {
            if let Some(rib) = self.ui.timeline_ribbon_rect {
                let next_x = x_dip.clamp(rib.left, rib.right);
                let changed = self.ui.timeline_drag_cur_x != Some(next_x);
                self.ui.timeline_drag_cur_x = Some(next_x);
                if self.ui.timeline_drag_span_x().is_some() {
                    self.ui.pinned_timeline_idx = None;
                }
                return changed;
            }
        }

        let next_hit = self.hits.hit_test(x_dip, y_dip).cloned();
        let hit_changed = next_hit != self.ui.hover_hit;

        // While the modal category or project picker is open, suppress underlying hover jitter
        if self.ui.font_picker_open {
            let picker_hit = match &next_hit {
                Some(HitId::SettingsFontSelect(_)) | Some(HitId::SettingsFontPickerToggle) => {
                    next_hit
                }
                _ => None,
            };
            let changed = picker_hit != self.ui.hover_hit;
            self.ui.hover_hit = picker_hit;
            return changed;
        }
        if self.ui.proj_picker.is_some() {
            let picker_hit = match &next_hit {
                Some(HitId::ProjPickerSelect(_))
                | Some(HitId::ProjPickerClear)
                | Some(HitId::ProjPickerToggleNew)
                | Some(HitId::ProjPickerConfirmNew) => next_hit,
                _ => None,
            };
            let changed = picker_hit != self.ui.hover_hit;
            self.ui.hover_hit = picker_hit;
            return changed;
        }
        if self.ui.cat_picker.is_some() {
            let picker_hit = match &next_hit {
                Some(HitId::CatPickerSetScope(_))
                | Some(HitId::CatPickerSelect(_))
                | Some(HitId::CatPickerManageFolders)
                | Some(HitId::CatPickerAddToFocusGroup)
                | Some(HitId::CatPickerManage)
                | Some(HitId::CatPickerIgnoreApp) => next_hit,
                _ => None,
            };
            let changed = picker_hit != self.ui.hover_hit;
            self.ui.hover_hit = picker_hit;
            return changed;
        }
        if self.ui.focus_popover_open {
            let pop_hit = match &next_hit {
                Some(HitId::FocusCustomMinsDelta(_))
                | Some(HitId::FocusTimerCmd(_))
                | Some(HitId::ToggleFocusPopover) => next_hit,
                _ => None,
            };
            let changed = pop_hit != self.ui.hover_hit;
            self.ui.hover_hit = pop_hit;
            return changed;
        }

        // While any modal overlay is open, suppress underlying chart/timeline hover jitter
        if self.ui.has_blocking_modal() {
            let modal_hit = match &next_hit {
                Some(HitId::SearchDays(_))
                | Some(HitId::SearchClose)
                | Some(HitId::SearchResultClick(_))
                | Some(HitId::OfflineLogPreset(_))
                | Some(HitId::OfflineLogStartDelta(_))
                | Some(HitId::OfflineLogEndDelta(_))
                | Some(HitId::OfflineLogDur(_))
                | Some(HitId::OfflineLogCycleCat)
                | Some(HitId::OfflineLogCycleProject)
                | Some(HitId::OfflineLogSave)
                | Some(HitId::OfflineLogCancel)
                | Some(HitId::SegmentNoteSave)
                | Some(HitId::SegmentNoteCancel)
                | Some(HitId::DossierWindowDays(_))
                | Some(HitId::DossierClose)
                | Some(HitId::ProjectEditorFocus(_))
                | Some(HitId::ProjectEditorCycleCat)
                | Some(HitId::ProjectEditorToggleSensitive)
                | Some(HitId::ProjectEditorSave)
                | Some(HitId::ProjectEditorCancel)
                | Some(HitId::PurgeSelectApp(_))
                | Some(HitId::PurgeConfirm)
                | Some(HitId::PurgeClose) => next_hit,
                _ => None,
            };
            let changed = modal_hit != self.ui.hover_hit;
            self.ui.hover_hit = modal_hit;
            return changed;
        }

        let prev_tl = self.ui.hovered_timeline_idx;
        let prev_hm = self.ui.hovered_heatmap_date.clone();
        let prev_chrono = self.ui.hovered_chrono_hour;
        let prev_wk = self.ui.hovered_week_idx;

        self.ui.hovered_timeline_idx = match &next_hit {
            Some(HitId::TimelineBlock(idx)) => Some(*idx),
            _ => None,
        };
        if let Some(HitId::HeatmapDay(date)) = &next_hit {
            self.ui.hovered_heatmap_date = Some(date.clone());
        } else if self.active_tab == DashboardTab::Rhythm {
            self.ui.hovered_heatmap_date = None;
        }
        self.ui.hovered_chrono_hour = match &next_hit {
            Some(HitId::ChronoHour(h)) => Some(*h),
            _ => None,
        };
        self.ui.hovered_week_idx = match &next_hit {
            Some(HitId::WeeklyBar(i)) => Some(*i),
            _ => None,
        };

        self.ui.hover_hit = next_hit;
        self.sync_hover_out();

        hit_changed
            || prev_tl != self.ui.hovered_timeline_idx
            || prev_hm != self.ui.hovered_heatmap_date
            || prev_chrono != self.ui.hovered_chrono_hour
            || prev_wk != self.ui.hovered_week_idx
    }

    pub fn on_mouse_leave(&mut self) -> bool {
        let had = self.ui.mouse_dip.is_some() || self.ui.hover_hit.is_some();
        self.ui.mouse_dip = None;
        self.ui.hover_hit = None;
        self.ui.hovered_timeline_idx = None;
        self.ui.hovered_chrono_hour = None;
        self.ui.hovered_week_idx = None;
        self.sync_hover_out();
        had
    }

    /// Applies a selected `category_id` from the Floating Category Picker Popover to its target.
    fn apply_cat_picker_selection(
        &mut self,
        target: CategoryPickerTarget,
        cat_id: &str,
        snapshot: &DashboardSnapshot,
    ) -> PanelAction {
        let is_en = snapshot.config.language.is_en();
        let mut rules = snapshot.rules.clone();
        ensure_builtin_categories(&mut rules);
        let fallback_cat = Category::from_builtin_id(cat_id).unwrap_or(Category::Uncategorized);
        let resolved = resolve_category(&rules, fallback_cat, Some(cat_id));
        let assign_cat = Category::from_builtin_id(&resolved.id).unwrap_or(Category::Uncategorized);
        let mut toast_redactor = Redactor::new(self.privacy_mode, snapshot.config.language);
        let cat_disp = toast_redactor.category_name(&resolved);

        match target {
            CategoryPickerTarget::TodayApp {
                ref app_exe,
                ref domain,
                ref display_name,
            } => {
                // Check if user selected an in-place Folder Scope Pill (`[📁 Steam 游戏库]` / `[📁 上级目录]`)
                if !self.privacy_mode && self.ui.cat_picker_scope_idx > 0 {
                    let scope_choices =
                        resolve_picker_scope_choices(&target, snapshot, self.privacy_mode);
                    if let Some(PickerScopeChoice::Folder {
                        pattern,
                        friendly_name,
                        ..
                    }) = scope_choices.get(self.ui.cat_picker_scope_idx)
                    {
                        upsert_plain_folder_rule(
                            &mut rules,
                            pattern,
                            assign_cat,
                            Some(&resolved.id),
                        );
                        let msg = if is_en {
                            format!(
                                "Assigned \"{friendly_name}\" to \"{cat_disp}\" (single-app rules override anytime)"
                            )
                        } else {
                            format!(
                                "已将「{friendly_name}」归为「{cat_disp}」（单应用可随时单独改类覆盖）"
                            )
                        };
                        self.set_toast(msg);
                        self.ui.close_cat_picker();
                        return PanelAction::SaveRules(rules);
                    }
                }

                quick_assign_app_category(
                    &mut rules,
                    app_exe,
                    domain.as_deref(),
                    assign_cat,
                    Some(&resolved.id),
                );
                let msg = if self.privacy_mode {
                    if is_en {
                        format!("Updated category to \"{cat_disp}\"")
                    } else {
                        format!("已更新该项分类为「{cat_disp}」")
                    }
                } else if is_en {
                    format!("Assigned \"{display_name}\" to \"{cat_disp}\"")
                } else {
                    format!("已将「{display_name}」归类为「{cat_disp}」")
                };
                self.set_toast(msg);
            }
            CategoryPickerTarget::Project(proj_name) => {
                if let Some(meta) = rules
                    .projects
                    .iter_mut()
                    .find(|p| p.name.eq_ignore_ascii_case(&proj_name))
                {
                    meta.category = assign_cat;
                    meta.category_id = Some(resolved.id.clone());
                } else {
                    rules.projects.push(ProjectMeta {
                        name: proj_name.clone(),
                        category: assign_cat,
                        category_id: Some(resolved.id.clone()),
                        sensitive: false,
                        aliases: Vec::new(),
                    });
                }
                let msg = if self.privacy_mode {
                    if is_en {
                        format!("Updated project category to \"{cat_disp}\"")
                    } else {
                        format!("已更新项目分类为「{cat_disp}」")
                    }
                } else if is_en {
                    format!("Assigned project \"{proj_name}\" to \"{cat_disp}\"")
                } else {
                    format!("已将项目「{proj_name}」归类为「{cat_disp}」")
                };
                self.set_toast(msg);
            }
            CategoryPickerTarget::Rule(rule_id) => {
                if let Some(r) = rules.rules.iter_mut().find(|r| r.id == rule_id) {
                    r.assign_category = assign_cat;
                    r.category_id = Some(resolved.id.clone());
                    if !r.builtin {
                        r.mark_distraction = Some(resolved.focus_role == FocusRole::Distraction);
                    }
                }
                self.set_toast(if is_en {
                    format!("Updated rule category to \"{cat_disp}\"")
                } else {
                    format!("已将规则分类更新为「{cat_disp}」")
                });
            }
            CategoryPickerTarget::FolderPattern {
                pattern,
                friendly_name,
            } => {
                upsert_plain_folder_rule(&mut rules, &pattern, assign_cat, Some(&resolved.id));
                let msg = if self.privacy_mode {
                    if is_en {
                        format!("Assigned folder to \"{cat_disp}\"")
                    } else {
                        format!("已将目录归为「{cat_disp}」")
                    }
                } else if is_en {
                    format!(
                        "Assigned \"{friendly_name}\" to \"{cat_disp}\" (single-app rules override anytime)"
                    )
                } else {
                    format!(
                        "已将「{friendly_name}」归为「{cat_disp}」（单应用可随时单独改类覆盖）"
                    )
                };
                self.set_toast(msg);
            }
            CategoryPickerTarget::Segment {
                date,
                start_unix,
                end_unix,
                label: _,
            } => {
                self.ui.close_cat_picker();
                self.ui.pinned_timeline_idx = None;
                self.set_toast(if is_en {
                    format!("Reclassified this segment to \"{cat_disp}\"")
                } else {
                    format!("已仅将此段改类为「{cat_disp}」")
                });
                return PanelAction::SaveSegmentOverride {
                    date,
                    start_unix,
                    end_unix,
                    category: Some(assign_cat),
                    category_id: Some(resolved.id),
                    project: None,
                    note: None,
                };
            }
        }

        self.ui.close_cat_picker();
        PanelAction::SaveRules(rules)
    }

    /// Applies a selected or cleared project from the Floating Project Picker Popover.
    fn apply_proj_picker_selection(
        &mut self,
        target: ProjectPickerTarget,
        project_opt: Option<String>,
    ) -> PanelAction {
        let is_en = self.is_en;
        self.ui.close_proj_picker();
        match target {
            ProjectPickerTarget::Segment {
                date,
                start_unix,
                end_unix,
            } => {
                self.ui.pinned_timeline_idx = None;
                let sentinel = match project_opt {
                    Some(p) if !p.trim().is_empty() => {
                        let clean = p.trim().to_string();
                        if self.privacy_mode {
                            self.set_toast(tr(is_en, "已更新此段归属项目", "Updated segment project"));
                        } else if is_en {
                            self.set_toast(format!("Assigned this segment to \"{clean}\""));
                        } else {
                            self.set_toast(format!("已仅将此段归属到「{clean}」"));
                        }
                        clean
                    }
                    _ => {
                        self.set_toast(tr(is_en, "已清除此段项目归属", "Cleared segment project"));
                        String::new()
                    }
                };
                PanelAction::SaveSegmentOverride {
                    date,
                    start_unix,
                    end_unix,
                    category: None,
                    category_id: None,
                    project: Some(sentinel),
                    note: None,
                }
            }
            ProjectPickerTarget::OfflineLog => {
                self.ui.offline_log_project = project_opt.unwrap_or_default();
                PanelAction::Redraw
            }
            ProjectPickerTarget::RuleEditor => {
                self.ui.rule_editor_project = project_opt.unwrap_or_default();
                PanelAction::Redraw
            }
            ProjectPickerTarget::MergeSource(source) => {
                let Some(target_proj) = project_opt.filter(|s| !s.trim().is_empty()) else {
                    return PanelAction::Redraw;
                };
                PanelAction::MergeProjects {
                    source,
                    target: target_proj,
                }
            }
        }
    }

    fn apply_language_mode(&mut self, mode: LanguageMode, snapshot: &DashboardSnapshot) -> PanelAction {
        self.ui.close_cat_picker();
        self.ui.close_proj_picker();
        self.ui.close_focus_popover();
        let mut cfg = snapshot.config.clone();
        cfg.language = mode;
        self.is_en = mode.is_en();
        self.set_toast(if mode.is_en() {
            "Switched UI language to English"
        } else {
            "界面语言已切换为中文"
        });
        PanelAction::SaveConfig(cfg)
    }

    fn unwrap_toast_action(&mut self, act: PanelAction) -> PanelAction {
        if let PanelAction::ShowToast(msg) = act {
            self.set_toast(msg);
            PanelAction::Redraw
        } else {
            act
        }
    }

    pub fn on_click(&mut self, x_dip: f32, y_dip: f32, snapshot: &DashboardSnapshot) -> PanelAction {
        self.is_en = snapshot.config.language.is_en();
        let is_en = self.is_en;
        let (hit_opt, hit_rect_opt) = match self.hits.hit_test_with_rect(x_dip, y_dip) {
            Some((h, r)) => (Some(h.clone()), Some(r)),
            None => (None, None),
        };

        // Topmost modal intercept: Floating UI Font Family Picker Popover
        if self.ui.font_picker_open {
            match hit_opt {
                Some(HitId::SettingsFontSelect(idx)) => {
                    let mut cfg = snapshot.config.clone();
                    cfg.ui_font = if idx == 0 {
                        String::new()
                    } else {
                        self.ui
                            .font_families
                            .get(idx - 1)
                            .map(|f| f.english.clone())
                            .unwrap_or_default()
                    };
                    self.ui.close_font_picker();
                    return PanelAction::SaveConfig(cfg);
                }
                Some(HitId::SettingsFontPickerToggle) => {
                    self.ui.close_font_picker();
                    return PanelAction::Redraw;
                }
                _ => {
                    let inside = self
                        .ui
                        .font_picker_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_font_picker();
                    }
                    return PanelAction::Redraw;
                }
            }
        }

        // Topmost modal intercept: Floating Project Picker Popover
        if let Some(picker) = self.ui.proj_picker.clone() {
            match hit_opt {
                Some(HitId::ProjPickerSelect(proj)) => {
                    return self.apply_proj_picker_selection(picker.target, Some(proj));
                }
                Some(HitId::ProjPickerClear) => {
                    return self.apply_proj_picker_selection(picker.target, None);
                }
                Some(HitId::ProjPickerToggleNew) => {
                    if self.privacy_mode {
                        self.set_toast(tr(
                            is_en,
                            "隐私模式下不可新建项目名，请先按 P 关闭脱敏",
                            "Disable Redaction (P) before creating a new project",
                        ));
                        return PanelAction::Redraw;
                    }
                    self.ui.proj_picker_new_mode = true;
                    self.ui.proj_picker_new_text.clear();
                    return PanelAction::Redraw;
                }
                Some(HitId::ProjPickerConfirmNew) => {
                    let name = self.ui.proj_picker_new_text.trim().to_string();
                    if name.is_empty() {
                        self.set_toast(tr(is_en, "请输入项目名称", "Please enter a project name"));
                        return PanelAction::Redraw;
                    }
                    return self.apply_proj_picker_selection(picker.target, Some(name));
                }
                _ => {
                    let inside = self
                        .ui
                        .proj_picker_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_proj_picker();
                    }
                    return PanelAction::Redraw;
                }
            }
        }

        // Modal intercept when the Floating Category Picker Popover is open:
        if let Some(picker) = self.ui.cat_picker.clone() {
            match hit_opt {
                Some(HitId::CatPickerSetScope(scope_idx)) => {
                    self.ui.cat_picker_scope_idx = scope_idx;
                    return PanelAction::Redraw;
                }
                Some(HitId::CatPickerSelect(cat_id)) => {
                    return self.apply_cat_picker_selection(picker.target, &cat_id, snapshot);
                }
                Some(HitId::CatPickerManageFolders) => {
                    self.ui.close_cat_picker();
                    self.ui.close_inline_editors();
                    self.active_tab = DashboardTab::Projects;
                    self.ui.settings_subpage = SettingsSubpage::RulesStudio;
                    self.ui.projects_right_mode = ProjectsRightMode::Folders;
                    if self.mode == PanelMode::Popover {
                        return PanelAction::ExpandToFull(DashboardTab::Projects);
                    }
                    return PanelAction::Redraw;
                }
                Some(HitId::CatPickerAddToFocusGroup) => {
                    self.ui.close_cat_picker();
                    if let Some((app_exe, domain, display_name)) =
                        resolve_picker_app_context(&picker.target, snapshot)
                    {
                        return self.open_focus_group_draft(
                            &app_exe,
                            domain.as_deref(),
                            &display_name,
                            snapshot,
                        );
                    }
                    return PanelAction::Redraw;
                }
                Some(HitId::CatPickerManage) => {
                    self.ui.close_cat_picker();
                    self.ui.rule_editor_open = false;
                    self.ui.rule_editor_edit_rect = None;
                    self.active_tab = DashboardTab::Projects;
                    self.ui.settings_subpage = SettingsSubpage::RulesStudio;
                    self.ui.projects_right_mode = ProjectsRightMode::Categories;
                    if self.mode == PanelMode::Popover {
                        return PanelAction::ExpandToFull(DashboardTab::Projects);
                    }
                    return PanelAction::Redraw;
                }
                Some(HitId::CatPickerIgnoreApp) => {
                    self.ui.close_cat_picker();
                    if let CategoryPickerTarget::TodayApp {
                        app_exe,
                        domain: None,
                        display_name,
                        ..
                    } = picker.target
                    {
                        let mut rules = snapshot.rules.clone();
                        add_ignored_app(&mut rules, &app_exe);
                        let msg = if self.privacy_mode {
                            tr(
                                is_en,
                                "已忽略该应用，不再计入统计",
                                "App ignored — excluded from future tracking",
                            )
                            .to_string()
                        } else if is_en {
                            format!("Ignored \"{display_name}\" — excluded from tracking")
                        } else {
                            format!("已忽略「{}」，不再计入统计", display_name)
                        };
                        self.set_toast(msg);
                        return PanelAction::SaveRules(rules);
                    }
                    return PanelAction::Redraw;
                }
                _ => {
                    let inside = self
                        .ui
                        .cat_picker_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_cat_picker();
                    }
                    return PanelAction::Redraw;
                }
            }
        }

        // Compact Focus Launcher Popover intercept
        if self.ui.focus_popover_open {
            match hit_opt {
                Some(HitId::FocusCustomMinsDelta(delta)) => {
                    let next = (self.ui.focus_custom_mins as i32 + delta).clamp(1, 180) as u32;
                    self.ui.focus_custom_mins = next;
                    return PanelAction::Redraw;
                }
                Some(HitId::FocusTimerCmd(cmd)) => {
                    self.ui.close_focus_popover();
                    return PanelAction::FocusTimerCmd(cmd);
                }
                Some(HitId::ToggleFocusPopover) => {
                    self.ui.close_focus_popover();
                    return PanelAction::Redraw;
                }
                _ => {
                    let inside = self
                        .ui
                        .focus_popover_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_focus_popover();
                    }
                    return PanelAction::Redraw;
                }
            }
        }

        // Modal intercepts for Search, Offline Activity, Segment Note, Dossier, Project Editor, Data Purge
        if self.ui.search_open {
            match hit_opt {
                Some(ref h @ (HitId::SearchClose | HitId::SearchDays(_) | HitId::SearchResultClick(_))) => {
                    let act = search::handle_click(h, snapshot, &mut self.ui);
                    if let PanelAction::JumpToDate(date) = act {
                        self.set_tab(DashboardTab::Today);
                        return PanelAction::JumpToDate(date);
                    }
                    return act;
                }
                _ => {
                    let inside = self
                        .ui
                        .search_card_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_search();
                    }
                    return PanelAction::Redraw;
                }
            }
        }
        if self.ui.offline_log_open {
            match hit_opt {
                Some(
                    ref h @ (HitId::OfflineLogPreset(_)
                    | HitId::OfflineLogStartDelta(_)
                    | HitId::OfflineLogEndDelta(_)
                    | HitId::OfflineLogDur(_)
                    | HitId::OfflineLogCycleCat
                    | HitId::OfflineLogCycleProject
                    | HitId::OfflineLogSave
                    | HitId::OfflineLogCancel),
                ) => {
                    let act = today::handle_click_with_anchor(
                        h,
                        hit_rect_opt,
                        snapshot,
                        self.privacy_mode,
                        &mut self.ui,
                    );
                    return self.unwrap_toast_action(act);
                }
                _ => {
                    let inside = self
                        .ui
                        .offline_log_card_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_offline_log();
                    }
                    return PanelAction::Redraw;
                }
            }
        }
        if self.ui.seg_note_open {
            match hit_opt {
                Some(ref h @ (HitId::SegmentNoteSave | HitId::SegmentNoteCancel)) => {
                    return today::handle_click_with_anchor(
                        h,
                        hit_rect_opt,
                        snapshot,
                        self.privacy_mode,
                        &mut self.ui,
                    );
                }
                _ => {
                    let inside = self
                        .ui
                        .seg_note_card_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_seg_note();
                    }
                    return PanelAction::Redraw;
                }
            }
        }
        if self.ui.dossier_open {
            match hit_opt {
                Some(HitId::DossierClose) => {
                    self.ui.close_dossier();
                    return PanelAction::Redraw;
                }
                Some(HitId::DossierWindowDays(days)) => {
                    self.ui.dossier_window_days = days;
                    self.ui.dossier_scroll = 0.0;
                    return PanelAction::OpenProjectDossier {
                        project: self.ui.dossier_project.clone(),
                        window_days: days,
                    };
                }
                _ => {
                    let inside = self
                        .ui
                        .dossier_card_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_dossier();
                    }
                    return PanelAction::Redraw;
                }
            }
        }
        if self.ui.proj_editor_open {
            match hit_opt {
                Some(
                    ref h @ (HitId::ProjectEditorFocus(_)
                    | HitId::ProjectEditorCycleCat
                    | HitId::ProjectEditorToggleSensitive
                    | HitId::ProjectEditorSave
                    | HitId::ProjectEditorCancel),
                ) => {
                    let act = projects::handle_click_with_anchor(
                        h,
                        hit_rect_opt,
                        snapshot,
                        self.privacy_mode,
                        &mut self.ui,
                    );
                    return self.unwrap_toast_action(act);
                }
                _ => {
                    let inside = self
                        .ui
                        .proj_editor_card_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.bump_editor_generation();
                        self.ui.close_proj_editor();
                    }
                    return PanelAction::Redraw;
                }
            }
        }
        if self.ui.purge_modal_open {
            match hit_opt {
                Some(ref h @ (HitId::PurgeSelectApp(_) | HitId::PurgeConfirm | HitId::PurgeClose)) => {
                    let act = projects::handle_click_with_anchor(
                        h,
                        hit_rect_opt,
                        snapshot,
                        self.privacy_mode,
                        &mut self.ui,
                    );
                    return self.unwrap_toast_action(act);
                }
                _ => {
                    let inside = self
                        .ui
                        .purge_modal_card_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_purge_modal();
                    }
                    return PanelAction::Redraw;
                }
            }
        }

        // Clicking anywhere while a ribbon drag selection is latched dismisses the selection cleanly
        let had_drag_span = self.ui.timeline_drag_span_x().is_some();
        if had_drag_span {
            self.ui.clear_timeline_drag();
        }

        let Some(hit) = hit_opt else {
            return if had_drag_span {
                PanelAction::Redraw
            } else {
                PanelAction::None
            };
        };

        // Top Chrome & Window Mode Transitions
        match &hit {
            HitId::Tab(tab) => {
                if self.active_tab == *tab
                    && matches!(tab, DashboardTab::Share | DashboardTab::Projects)
                {
                    let back = self.last_primary_tab;
                    self.set_tab(back);
                } else {
                    self.set_tab(*tab);
                }
                return PanelAction::Redraw;
            }
            HitId::ExpandToFull(tab) => {
                self.set_tab(*tab);
                return PanelAction::ExpandToFull(*tab);
            }
            HitId::CollapseToPopover => {
                return PanelAction::CollapseToPopover;
            }
            HitId::EnableBrowserUiaPrompt => {
                let mut cfg = snapshot.config.clone();
                cfg.collector.enable_browser_uia = true;
                self.ui.browser_uia_tip_dismissed = true;
                self.set_toast(tr(
                    is_en,
                    "已开启浏览器站点域名识别（仅记录主机名）",
                    "Browser site detection enabled (hostname only)",
                ));
                return PanelAction::SaveConfig(cfg);
            }
            HitId::DismissBrowserUiaPrompt => {
                self.ui.browser_uia_tip_dismissed = true;
                return PanelAction::Redraw;
            }
            HitId::PeriodScope(scope) => {
                self.ui.close_cat_picker();
                self.ui.close_proj_picker();
                self.ui.close_focus_popover();
                self.ui.clear_timeline_drag();
                if self.ui.period_scope != *scope {
                    self.ui.period_scope = *scope;
                    self.reset_day_filters();
                }
                if *scope == PeriodScope::Custom {
                    let end = self
                        .ui
                        .custom_range_end
                        .clone()
                        .unwrap_or_else(|| snapshot.date.clone());
                    let start = self.ui.custom_range_start.clone().unwrap_or_else(|| {
                        NaiveDate::parse_from_str(&end, "%Y-%m-%d")
                            .ok()
                            .and_then(|d| d.checked_sub_days(Days::new(13)))
                            .map(|d| d.format("%Y-%m-%d").to_string())
                            .unwrap_or_else(|| end.clone())
                    });
                    self.ui.custom_range_start = Some(start.clone());
                    self.ui.custom_range_end = Some(end.clone());
                    return PanelAction::LoadCustomRange { start, end };
                }
                return PanelAction::Redraw;
            }
            HitId::DatePrev => {
                self.ui.close_cat_picker();
                self.ui.close_proj_picker();
                self.ui.close_focus_popover();
                self.ui.clear_timeline_drag();
                return self.step_period_action(snapshot, false);
            }
            HitId::DateNext => {
                self.ui.close_cat_picker();
                self.ui.close_proj_picker();
                self.ui.close_focus_popover();
                self.ui.clear_timeline_drag();
                return self.step_period_action(snapshot, true);
            }
            HitId::DateJumpToday => {
                self.ui.close_cat_picker();
                self.ui.close_proj_picker();
                self.ui.close_focus_popover();
                self.ui.clear_timeline_drag();
                return PanelAction::JumpToday;
            }
            HitId::EmptyToggleAutostart => {
                return PanelAction::ToggleAutostart;
            }
            HitId::EmptyOpenDemo => {
                return PanelAction::OpenDemo;
            }
            HitId::TogglePrivacy => {
                self.ui.close_cat_picker();
                self.ui.close_proj_picker();
                self.ui.close_focus_popover();
                return self.toggle_privacy_action();
            }
            HitId::ToggleTheme => {
                self.theme_mode = self.theme_mode.toggle();
                return PanelAction::ToggleTheme;
            }
            HitId::ToggleLanguage => {
                let next = if snapshot.config.language.is_en() {
                    LanguageMode::Zh
                } else {
                    LanguageMode::En
                };
                return self.apply_language_mode(next, snapshot);
            }
            HitId::SetLanguage(mode) => {
                if snapshot.config.language == *mode {
                    return PanelAction::Redraw;
                }
                return self.apply_language_mode(*mode, snapshot);
            }
            HitId::ToggleSearch => {
                self.ui.close_cat_picker();
                self.ui.close_proj_picker();
                self.ui.close_focus_popover();
                if self.ui.search_open {
                    self.ui.close_search();
                    return PanelAction::Redraw;
                }
                self.ui.close_inline_editors();
                self.ui.search_open = true;
                self.ui.search_scroll = 0.0;
                if !self.ui.search_query.trim().is_empty() {
                    return PanelAction::SearchQuery {
                        query: self.ui.search_query.clone(),
                        days: self.ui.search_days,
                    };
                }
                return PanelAction::Redraw;
            }
            _ => {}
        }

        // Route to active view handler
        let action = if self.mode == PanelMode::Popover {
            popover::handle_click_with_anchor(&hit, hit_rect_opt, snapshot, &mut self.ui)
        } else {
            match self.active_tab {
                DashboardTab::Today => today::handle_click_with_anchor(
                    &hit,
                    hit_rect_opt,
                    snapshot,
                    self.privacy_mode,
                    &mut self.ui,
                ),
                DashboardTab::Rhythm => rhythm::handle_click(&hit, snapshot, &mut self.ui),
                DashboardTab::Projects => projects::handle_click_with_anchor(
                    &hit,
                    hit_rect_opt,
                    snapshot,
                    self.privacy_mode,
                    &mut self.ui,
                ),
                DashboardTab::Share => share::handle_click(
                    &hit,
                    snapshot,
                    self.privacy_mode,
                    self.theme_mode,
                    &mut self.ui,
                ),
            }
        };

        if matches!(&action, PanelAction::SaveRules(_)) && !self.privacy_mode {
            if let HitId::FolderCandidateQuickAssign {
                ref friendly_name,
                ref category_id,
                ..
            } = hit
            {
                let fallback_cat =
                    Category::from_builtin_id(category_id).unwrap_or(Category::Uncategorized);
                let resolved = resolve_category(&snapshot.rules, fallback_cat, Some(category_id));
                let mut toast_red = Redactor::new(false, snapshot.config.language);
                let cat_disp = toast_red.category_name(&resolved);
                self.set_toast(if is_en {
                    format!(
                        "Assigned \"{friendly_name}\" to \"{cat_disp}\" (single-app rules override anytime)"
                    )
                } else {
                    format!(
                        "已将「{friendly_name}」归为「{cat_disp}」（单应用可随时单独改类覆盖）"
                    )
                });
            }
        }

        match action {
            PanelAction::TogglePrivacy => self.toggle_privacy_action(),
            PanelAction::CopyMarkdown(md) => {
                self.ui.copied_flash_until = Some(Instant::now() + Duration::from_millis(2200));
                let msg = if self.privacy_mode {
                    tr(
                        is_en,
                        "已复制 Markdown 报告（已脱敏）",
                        "Copied Markdown report (redacted)",
                    )
                } else {
                    tr(is_en, "已复制 Markdown 报告", "Copied Markdown report")
                };
                self.set_toast_styled(msg, self.privacy_mode);
                PanelAction::CopyMarkdown(md)
            }
            PanelAction::JumpToDate(date) => {
                self.ui.period_scope = PeriodScope::Day;
                self.set_tab(DashboardTab::Today);
                PanelAction::JumpToDate(date)
            }
            PanelAction::ShowToast(msg) => {
                self.set_toast(msg);
                PanelAction::Redraw
            }
            other => other,
        }
    }

    pub fn on_wheel(&mut self, delta: i16) -> bool {
        let step = -(delta as f32 / 120.0) * 38.0;
        if self.ui.font_picker_open {
            self.ui.font_picker_scroll = (self.ui.font_picker_scroll + step).max(0.0);
            return true;
        }
        if self.ui.proj_picker.is_some() {
            self.ui.proj_picker_scroll = (self.ui.proj_picker_scroll + step).max(0.0);
            return true;
        }
        if self.ui.cat_picker.is_some() {
            self.ui.cat_picker_scroll = (self.ui.cat_picker_scroll + step).max(0.0);
            return true;
        }
        if self.ui.search_open {
            self.ui.search_scroll = (self.ui.search_scroll + step).max(0.0);
            return true;
        }
        if self.ui.dossier_open {
            self.ui.dossier_scroll = (self.ui.dossier_scroll + step).max(0.0);
            return true;
        }
        if self.ui.purge_modal_open {
            self.ui.purge_modal_scroll = (self.ui.purge_modal_scroll + step).max(0.0);
            return true;
        }
        if self.ui.offline_log_open || self.ui.seg_note_open || self.ui.proj_editor_open {
            return false;
        }
        if self.mode == PanelMode::Popover {
            self.ui.popover_scroll = (self.ui.popover_scroll + step).max(0.0);
            return true;
        }
        let mx = self.ui.mouse_dip.map(|(x, _)| x).unwrap_or(0.0);
        let mid_x = self.last_size_dip.0 * 0.5;
        match self.active_tab {
            DashboardTab::Today => {
                if mx < mid_x {
                    self.ui.project_scroll = (self.ui.project_scroll + step).max(0.0);
                } else {
                    self.ui.app_scroll = (self.ui.app_scroll + step).max(0.0);
                }
                true
            }
            DashboardTab::Projects => {
                match self.ui.settings_subpage {
                    SettingsSubpage::Main => {
                        self.ui.preferences_scroll = (self.ui.preferences_scroll + step).max(0.0);
                    }
                    SettingsSubpage::FocusGroups => {
                        if mx < self.ui.projects_split_x {
                            self.ui.focus_group_list_scroll =
                                (self.ui.focus_group_list_scroll + step).max(0.0);
                        } else {
                            self.ui.focus_group_detail_scroll =
                                (self.ui.focus_group_detail_scroll + step).max(0.0);
                        }
                    }
                    SettingsSubpage::RulesStudio => {
                        if mx < self.ui.projects_split_x {
                            self.ui.project_list_scroll =
                                (self.ui.project_list_scroll + step).max(0.0);
                        } else {
                            match self.ui.projects_right_mode {
                                ProjectsRightMode::Folders => {
                                    self.ui.folders_scroll =
                                        (self.ui.folders_scroll + step).max(0.0);
                                }
                                ProjectsRightMode::Categories => {
                                    self.ui.categories_scroll =
                                        (self.ui.categories_scroll + step).max(0.0);
                                }
                                ProjectsRightMode::Rules => {
                                    self.ui.rules_scroll = (self.ui.rules_scroll + step).max(0.0);
                                }
                            }
                        }
                    }
                }
                true
            }
            DashboardTab::Share => {
                self.ui.report_scroll = (self.ui.report_scroll + step).max(0.0);
                true
            }
            DashboardTab::Rhythm => false,
        }
    }

    /// Moves the font picker's keyboard highlight by `delta` rows (wraps at both ends).
    /// When no highlight is active, seeds from the currently applied font (or row 0).
    /// Returns `true` when the highlight changed.
    pub fn move_font_picker_highlight(&mut self, delta: i32, snapshot: &DashboardSnapshot) -> bool {
        if !self.ui.font_picker_open {
            return false;
        }
        let filtered = crate::widgets::filtered_font_indices(&self.ui);
        let total = 1 + filtered.len();
        if total == 0 {
            return false;
        }
        let seed = match self.ui.font_picker_highlight {
            Some(h) => h,
            None => {
                let current = snapshot.config.ui_font.trim();
                if current.is_empty() {
                    0
                } else {
                    filtered
                        .iter()
                        .position(|&i| {
                            self.ui.font_families.get(i).is_some_and(|f| {
                                f.display.eq_ignore_ascii_case(current)
                                    || f.english.eq_ignore_ascii_case(current)
                            })
                        })
                        .map(|p| p + 1)
                        .unwrap_or(0)
                }
            }
        };
        let next = (seed as i32 + delta).rem_euclid(total as i32) as usize;
        if self.ui.font_picker_highlight == Some(next) {
            return false;
        }
        self.ui.font_picker_highlight = Some(next);
        true
    }

    pub fn on_key_down(&mut self, vk: u16, ctrl: bool, snapshot: &DashboardSnapshot) -> PanelAction {
        self.is_en = snapshot.config.language.is_en();
        // Esc always peels off ONLY the single topmost popover/modal/editor layer so underlying
        // unsaved forms (e.g. OfflineLog beneath ProjectPicker) are never destroyed.
        if !ctrl && vk == VK_ESCAPE {
            if self.ui.peel_topmost_overlay() {
                return PanelAction::Redraw;
            }
            if self.ui.timeline_dragging || self.ui.timeline_drag_span_x().is_some() {
                self.ui.clear_timeline_drag();
                return PanelAction::Redraw;
            }
            if self.ui.timeline_cat_filter.is_some()
                || self.ui.timeline_custom_cat_filter.is_some()
                || self.ui.selected_project.is_some()
                || self.ui.selected_app.is_some()
                || self.ui.pinned_timeline_idx.is_some()
            {
                self.ui.timeline_cat_filter = None;
                self.ui.timeline_custom_cat_filter = None;
                self.ui.selected_project = None;
                self.ui.selected_app = None;
                self.ui.pinned_timeline_idx = None;
                return PanelAction::Redraw;
            }
            if self.active_tab == DashboardTab::Projects
                && self.ui.settings_subpage != SettingsSubpage::Main
            {
                self.ui.close_inline_editors();
                self.ui.settings_subpage = SettingsSubpage::Main;
                return PanelAction::Redraw;
            }
            if self.mode == PanelMode::Expanded
                && matches!(self.active_tab, DashboardTab::Share | DashboardTab::Projects)
            {
                let back = self.last_primary_tab;
                self.set_tab(back);
                return PanelAction::Redraw;
            }
            return PanelAction::ClosePanel;
        }

        // Modal / inline-editor hotkey guard (#5.#8): prevent 1-4 / P / D / T / R / Left / Right / Ctrl+C
        // from leaking through to the underlying dashboard while a modal or picker is open.
        if self.ui.has_blocking_modal()
            || self.ui.active_text_editor_open()
            || self.ui.cat_picker.is_some()
            || self.ui.proj_picker.is_some()
            || self.ui.focus_popover_open
            || self.ui.font_picker_open
        {
            return PanelAction::None;
        }

        if ctrl && vk == b'F' as u16 {
            self.ui.close_cat_picker();
            self.ui.close_proj_picker();
            self.ui.close_focus_popover();
            self.ui.close_inline_editors();
            self.ui.search_open = true;
            self.ui.search_scroll = 0.0;
            if self.mode == PanelMode::Popover {
                self.active_tab = DashboardTab::Today;
                return PanelAction::ExpandToFull(DashboardTab::Today);
            }
            if !self.ui.search_query.trim().is_empty() {
                return PanelAction::SearchQuery {
                    query: self.ui.search_query.clone(),
                    days: self.ui.search_days,
                };
            }
            return PanelAction::Redraw;
        }
        if ctrl && vk == b'C' as u16 {
            return self.copy_markdown_action(snapshot);
        }
        if ctrl && matches!(vk, VK_OEM_PLUS | VK_ADD) {
            let mut cfg = snapshot.config.clone();
            let next = cfg.stepped_ui_scale_pct(
                daydial_core::model::UI_SCALE_STEP_PCT as i16,
                crate::platform::windows_text_scale_pct(),
            );
            if next != cfg.ui_scale_pct {
                cfg.ui_scale_pct = next;
                return PanelAction::SaveConfig(cfg);
            }
            return PanelAction::None;
        }
        if ctrl && matches!(vk, VK_OEM_MINUS | VK_SUBTRACT) {
            let mut cfg = snapshot.config.clone();
            let next = cfg.stepped_ui_scale_pct(
                -(daydial_core::model::UI_SCALE_STEP_PCT as i16),
                crate::platform::windows_text_scale_pct(),
            );
            if next != cfg.ui_scale_pct {
                cfg.ui_scale_pct = next;
                return PanelAction::SaveConfig(cfg);
            }
            return PanelAction::None;
        }
        if ctrl && matches!(vk, VK_0 | VK_NUMPAD0) {
            if snapshot.config.ui_scale_pct != 0 {
                let mut cfg = snapshot.config.clone();
                cfg.ui_scale_pct = 0;
                return PanelAction::SaveConfig(cfg);
            }
            return PanelAction::None;
        }
        if ctrl {
            return PanelAction::None;
        }

        match vk {
            VK_1 | VK_2 | VK_3 | VK_4 => {
                let tab = match vk {
                    VK_1 => DashboardTab::Today,
                    VK_2 => DashboardTab::Rhythm,
                    VK_3 => DashboardTab::Projects,
                    _ => DashboardTab::Share,
                };
                self.set_tab(tab);
                if self.mode == PanelMode::Popover {
                    PanelAction::ExpandToFull(tab)
                } else {
                    PanelAction::Redraw
                }
            }
            VK_P => self.toggle_privacy_action(),
            VK_D => {
                self.theme_mode = self.theme_mode.toggle();
                PanelAction::ToggleTheme
            }
            VK_T => {
                self.ui.close_cat_picker();
                PanelAction::JumpToday
            }
            VK_R | 0x74 => PanelAction::RefreshData,
            VK_LEFT
                if self.mode == PanelMode::Popover
                    || matches!(self.active_tab, DashboardTab::Today | DashboardTab::Share) =>
            {
                self.ui.close_cat_picker();
                self.ui.clear_timeline_drag();
                self.step_period_action(snapshot, false)
            }
            VK_RIGHT
                if self.mode == PanelMode::Popover
                    || matches!(self.active_tab, DashboardTab::Today | DashboardTab::Share) =>
            {
                self.ui.close_cat_picker();
                self.ui.clear_timeline_drag();
                self.step_period_action(snapshot, true)
            }
            _ => PanelAction::None,
        }
    }

    fn reference_today_str(snapshot: &DashboardSnapshot) -> String {
        reference_today_str(snapshot)
    }

    fn is_at_latest_period(scope: PeriodScope, date_str: &str, today_str: &str) -> bool {
        let (Ok(cur), Ok(today)) = (
            NaiveDate::parse_from_str(date_str, "%Y-%m-%d"),
            NaiveDate::parse_from_str(today_str, "%Y-%m-%d"),
        ) else {
            return date_str == today_str;
        };
        match scope {
            PeriodScope::Day | PeriodScope::Custom => cur >= today,
            PeriodScope::Week => period_calendar_frame(PeriodScope::Week, cur).1 >= today,
            PeriodScope::Month => (cur.year(), cur.month()) >= (today.year(), today.month()),
        }
    }

    fn shift_month_clamped(d: NaiveDate, delta_months: i32) -> NaiveDate {
        let total = d.year() * 12 + (d.month() as i32 - 1) + delta_months;
        let y = total.div_euclid(12);
        let m = (total.rem_euclid(12) + 1) as u32;
        let max_day = match m {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0) {
                    29
                } else {
                    28
                }
            }
            _ => 28,
        };
        NaiveDate::from_ymd_opt(y, m, d.day().min(max_day)).unwrap_or(d)
    }

    fn step_period_action(&mut self, snapshot: &DashboardSnapshot, forward: bool) -> PanelAction {
        let eff_scope = if self.active_tab == DashboardTab::Today {
            self.ui.period_scope
        } else {
            PeriodScope::Day
        };
        if eff_scope == PeriodScope::Day {
            return if forward {
                PanelAction::NavigateNextDay
            } else {
                PanelAction::NavigatePrevDay
            };
        }
        if eff_scope == PeriodScope::Custom {
            let today_str = Self::reference_today_str(snapshot);
            let today = NaiveDate::parse_from_str(&today_str, "%Y-%m-%d")
                .unwrap_or_else(|_| Local::now().date_naive());
            let end_s = self
                .ui
                .custom_range_end
                .as_deref()
                .or_else(|| snapshot.period_custom.as_ref().map(|p| p.end_date.as_str()))
                .unwrap_or(&snapshot.date);
            let start_s = self
                .ui
                .custom_range_start
                .as_deref()
                .or_else(|| snapshot.period_custom.as_ref().map(|p| p.start_date.as_str()))
                .unwrap_or(end_s);
            let (Ok(s), Ok(e)) = (
                NaiveDate::parse_from_str(start_s, "%Y-%m-%d"),
                NaiveDate::parse_from_str(end_s, "%Y-%m-%d"),
            ) else {
                return PanelAction::Redraw;
            };
            let span_days = (e.signed_duration_since(s).num_days().max(0) + 1) as u64;
            let (ns, ne) = if forward {
                let ne = e.checked_add_days(Days::new(span_days)).unwrap_or(today).min(today);
                let ns = ne.checked_sub_days(Days::new(span_days.saturating_sub(1))).unwrap_or(ne);
                (ns, ne)
            } else {
                let ne = s.checked_sub_days(Days::new(1)).unwrap_or(s);
                let ns = ne.checked_sub_days(Days::new(span_days.saturating_sub(1))).unwrap_or(ne);
                (ns, ne)
            };
            let start = ns.format("%Y-%m-%d").to_string();
            let end = ne.format("%Y-%m-%d").to_string();
            self.ui.custom_range_start = Some(start.clone());
            self.ui.custom_range_end = Some(end.clone());
            return PanelAction::LoadCustomRange { start, end };
        }
        let Ok(cur) = NaiveDate::parse_from_str(&snapshot.date, "%Y-%m-%d") else {
            return if forward {
                PanelAction::NavigateNextDay
            } else {
                PanelAction::NavigatePrevDay
            };
        };
        let today_str = Self::reference_today_str(snapshot);
        let today = NaiveDate::parse_from_str(&today_str, "%Y-%m-%d").unwrap_or(cur);
        let target = match eff_scope {
            PeriodScope::Day | PeriodScope::Custom => cur,
            PeriodScope::Week => {
                if forward {
                    cur.checked_add_days(Days::new(7)).unwrap_or(today).min(today)
                } else {
                    cur.checked_sub_days(Days::new(7)).unwrap_or(cur)
                }
            }
            PeriodScope::Month => {
                let shifted = Self::shift_month_clamped(cur, if forward { 1 } else { -1 });
                if forward {
                    shifted.min(today)
                } else {
                    shifted
                }
            }
        };
        PanelAction::JumpToDate(target.format("%Y-%m-%d").to_string())
    }

    fn toggle_privacy_action(&mut self) -> PanelAction {
        let is_en = self.is_en;
        self.privacy_mode = !self.privacy_mode;
        self.ui.close_cat_picker();
        if self.privacy_mode {
            self.ui.close_sensitive_editors();
            self.set_toast_styled(
                tr(
                    is_en,
                    "已开启脱敏 · 面板与导出已匿名",
                    "Redaction ON · screen & exports anonymized",
                ),
                true,
            );
        } else {
            self.set_toast_styled(tr(is_en, "已关闭脱敏", "Redaction OFF"), false);
        }
        PanelAction::TogglePrivacy
    }

    fn copy_markdown_action(&mut self, snapshot: &DashboardSnapshot) -> PanelAction {
        let is_en = snapshot.config.language.is_en();
        let mut redactor =
            Redactor::for_export(self.privacy_mode, snapshot.config.language, &snapshot.rules);
        let scope = if self.active_tab == DashboardTab::Today {
            match self.ui.period_scope {
                PeriodScope::Week => ReportScope::Weekly,
                PeriodScope::Custom => ReportScope::Custom,
                PeriodScope::Day | PeriodScope::Month => ReportScope::Daily,
            }
        } else {
            self.ui.report_scope
        };
        let month = snapshot.period_month.as_ref().filter(|_| {
            self.active_tab == DashboardTab::Today && self.ui.period_scope == PeriodScope::Month
        });
        let md = if let Some(month) = month {
            daydial_core::report::generate_range_markdown_report(
                month,
                self.ui.report_verbosity.into(),
                &mut redactor,
                snapshot.config.language,
            )
        } else {
            generate_snapshot_report(
                snapshot, scope, self.ui.report_verbosity, &mut redactor, snapshot.config.language,
            )
        };
        self.ui.copied_flash_until = Some(Instant::now() + Duration::from_millis(2200));
        let msg = if self.privacy_mode {
            tr(
                is_en,
                "已复制 Markdown 报告（已脱敏）",
                "Copied Markdown report (redacted)",
            )
        } else if redactor.sensitive_count() > 0 {
            tr(
                is_en,
                "已复制 Markdown 报告（敏感项目已自动匿名）",
                "Copied Markdown report (sensitive projects masked)",
            )
        } else {
            tr(is_en, "已复制 Markdown 报告", "Copied Markdown report")
        };
        self.set_toast_styled(msg, self.privacy_mode);
        PanelAction::CopyMarkdown(md)
    }

    /// Commits the currently open inline/modal text editor when the user presses Enter
    /// inside `panel_host`'s native Win32 `EDIT` control.
    pub fn on_inline_edit_enter(&mut self, snapshot: &DashboardSnapshot) -> PanelAction {
        self.is_en = snapshot.config.language.is_en();
        let is_en = self.is_en;
        if let Some(picker) = self.ui.proj_picker.clone() {
            if self.ui.proj_picker_new_mode {
                let name = self.ui.proj_picker_new_text.trim().to_string();
                if name.is_empty() {
                    self.set_toast(tr(is_en, "请输入项目名称", "Please enter a project name"));
                    return PanelAction::Redraw;
                }
                return self.apply_proj_picker_selection(picker.target, Some(name));
            }
        }
        if self.ui.font_picker_open {
            // Enter with no keyboard highlight yet seeds from the currently applied font
            // (or row 0), so pressing Enter always applies something instead of doing nothing.
            if self.ui.font_picker_highlight.is_none() {
                self.move_font_picker_highlight(0, snapshot);
            }
            let filtered = crate::widgets::filtered_font_indices(&self.ui);
            if let Some(slot) = self.ui.font_picker_highlight {
                let mut cfg = snapshot.config.clone();
                cfg.ui_font = if slot == 0 {
                    String::new()
                } else {
                    filtered
                        .get(slot - 1)
                        .and_then(|&i| self.ui.font_families.get(i))
                        .map(|f| f.english.clone())
                        .unwrap_or_default()
                };
                self.ui.close_font_picker();
                return PanelAction::SaveConfig(cfg);
            }
            return PanelAction::Redraw;
        }
        if self.ui.search_open {
            if let Some(first) = self.ui.search_hits.first().cloned() {
                self.ui.search_open = false;
                self.ui.search_edit_rect = None;
                self.ui.search_card_bounds = None;
                self.ui.period_scope = PeriodScope::Day;
                self.ui.pinned_timeline_idx = None;
                self.set_tab(DashboardTab::Today);
                return PanelAction::JumpToDate(first.date);
            }
            return PanelAction::SearchQuery {
                query: self.ui.search_query.clone(),
                days: self.ui.search_days,
            };
        }
        if self.ui.proj_editor_open {
            let act = projects::handle_click_with_privacy(
                &HitId::ProjectEditorSave,
                snapshot,
                self.privacy_mode,
                &mut self.ui,
            );
            if let PanelAction::ShowToast(msg) = act {
                self.set_toast(msg);
                return PanelAction::Redraw;
            }
            return act;
        }
        if self.ui.offline_log_open {
            let act = today::handle_click_with_privacy(
                &HitId::OfflineLogSave,
                snapshot,
                self.privacy_mode,
                &mut self.ui,
            );
            if let PanelAction::ShowToast(msg) = act {
                self.set_toast(msg);
                return PanelAction::Redraw;
            }
            return act;
        }
        if self.ui.seg_note_open {
            return today::handle_click_with_privacy(
                &HitId::SegmentNoteSave,
                snapshot,
                self.privacy_mode,
                &mut self.ui,
            );
        }
        if self.ui.cat_editor_open {
            let act = projects::handle_click_with_privacy(
                &HitId::CategoryEditorSave,
                snapshot,
                self.privacy_mode,
                &mut self.ui,
            );
            if let PanelAction::ShowToast(msg) = act {
                self.set_toast(msg);
                return PanelAction::Redraw;
            }
            return act;
        }
        if self.ui.rule_editor_open {
            let act = projects::handle_click_with_privacy(
                &HitId::RuleEditorSave,
                snapshot,
                self.privacy_mode,
                &mut self.ui,
            );
            if let PanelAction::ShowToast(msg) = act {
                self.set_toast(msg);
                return PanelAction::Redraw;
            }
            return act;
        }
        if self.ui.rule_search_open {
            self.ui.rule_search_open = false;
            self.ui.rule_search_edit_rect = None;
            return PanelAction::Redraw;
        }
        if self.ui.settings_subpage == SettingsSubpage::FocusGroups && self.ui.focus_group_name_open
        {
            let act = projects::handle_click_with_privacy(
                &HitId::FocusGroupRenameSave,
                snapshot,
                self.privacy_mode,
                &mut self.ui,
            );
            if let PanelAction::ShowToast(msg) = act {
                self.set_toast(msg);
                return PanelAction::Redraw;
            }
            return act;
        }
        if self.ui.settings_subpage == SettingsSubpage::FocusGroups
            && self.ui.focus_group_selector_open
        {
            let act = projects::handle_click_with_privacy(
                &HitId::FocusGroupSelectorAdd,
                snapshot,
                self.privacy_mode,
                &mut self.ui,
            );
            if let PanelAction::ShowToast(msg) = act {
                self.set_toast(msg);
                return PanelAction::Redraw;
            }
            return act;
        }
        PanelAction::None
    }

    /// Exports the standalone 3× (`1440×960 px` @ `288 DPI`) PNG Shareable Focus Card via
    /// offscreen WIC + Direct2D using the exact same `draw_share_focus_card` codepath as View 4.
    pub fn export_focus_card_png(
        factories: &D2DFactories,
        fonts: &Fonts,
        snapshot: &DashboardSnapshot,
        scope: ReportScope,
        theme_mode: ThemeMode,
        privacy_mode: bool,
        out_path: PathBuf,
    ) -> Result<()> {
        let card = build_focus_card_data(snapshot, scope, privacy_mode);
        let theme = theme_for(theme_mode);
        render_offscreen_png(factories, 1440, 960, 288.0, &out_path, |rt| {
            clear(rt, theme.bg);
            draw_share_focus_card(
                factories,
                rt,
                fonts,
                theme,
                rect_f(0.0, 0.0, 480.0, 320.0),
                &card,
            );
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::{fmt_period_nav, CategoryPickerState, CategoryPickerTarget};
    use daydial_core::demo::build_demo_snapshot;

    #[test]
    fn period_scope_navigation_and_date_labels_work_cleanly() {
        let anchor = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);

        assert_eq!(
            fmt_period_nav(PeriodScope::Day, "2026-12-01", "2026-12-01", false, false),
            "今日 · 12月1日"
        );
        assert_eq!(
            fmt_period_nav(PeriodScope::Week, "2026-12-01", "2026-12-01", false, false),
            "11月30日–12月1日"
        );
        assert_eq!(
            fmt_period_nav(PeriodScope::Week, "2026-12-01", "2026-12-01", true, false),
            "11/30–12/01"
        );
        assert_eq!(
            fmt_period_nav(PeriodScope::Month, "2026-12-01", "2026-12-01", false, false),
            "2026年12月"
        );

        let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        assert_eq!(view.step_period_action(&snap, false), PanelAction::NavigatePrevDay);

        view.ui.period_scope = PeriodScope::Week;
        assert_eq!(
            view.step_period_action(&snap, false),
            PanelAction::JumpToDate("2026-11-24".to_string())
        );

        view.ui.period_scope = PeriodScope::Month;
        let PanelAction::CopyMarkdown(md) = view.copy_markdown_action(&snap) else {
            panic!("month clipboard action must return Markdown");
        };
        let month = snap.period_month.as_ref().unwrap();
        assert!(md.contains(&month.start_date) && md.contains(&month.end_date));
        assert_eq!(
            view.step_period_action(&snap, false),
            PanelAction::JumpToDate("2026-11-01".to_string())
        );
    }

    #[test]
    fn ribbon_drag_to_measure_latches_and_short_click_falls_through() {
        let anchor = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        view.ui.timeline_ribbon_rect = Some(rect_f(40.0, 200.0, 900.0, 44.0));

        // 1. Long drag (>= 6 DIP) latches span and clears on Esc
        assert!(view.on_mouse_down(120.0, 220.0));
        assert!(view.ui.timeline_dragging);
        assert!(view.on_mouse_move(280.0, 222.0, &snap));
        assert_eq!(view.ui.timeline_drag_span_x(), Some((120.0, 280.0)));
        assert_eq!(view.on_mouse_up(280.0, 222.0, &snap), PanelAction::Redraw);
        assert!(!view.ui.timeline_dragging);
        assert_eq!(view.ui.timeline_drag_span_x(), Some((120.0, 280.0)));
        assert_eq!(view.on_key_down(VK_ESCAPE, false, &snap), PanelAction::Redraw);
        assert_eq!(view.ui.timeline_drag_span_x(), None);

        // 2. Short click (< 6 DIP) clears drag and delegates to on_click
        view.hits.push(rect_f(110.0, 200.0, 40.0, 44.0), HitId::TimelineBlock(0));
        assert!(view.on_mouse_down(125.0, 220.0));
        let _ = view.on_mouse_move(127.0, 220.0, &snap);
        assert_eq!(view.on_mouse_up(127.0, 220.0, &snap), PanelAction::Redraw);
        assert_eq!(view.ui.timeline_drag_span_x(), None);
        assert_eq!(view.ui.pinned_timeline_idx, Some(0));
    }

    #[test]
    fn cat_picker_ignore_app_saves_rules_and_respects_privacy_toast() {
        let anchor = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, true);
        view.ui.cat_picker = Some(CategoryPickerState {
            target: CategoryPickerTarget::TodayApp {
                app_exe: "SecretApp.exe".into(),
                domain: None,
                display_name: "SecretApp".into(),
            },
            anchor: rect_f(700.0, 400.0, 64.0, 20.0),
            current_cat_id: "engineering".into(),
        });
        view.hits.push(rect_f(700.0, 500.0, 200.0, 26.0), HitId::CatPickerIgnoreApp);

        let act = view.on_click(750.0, 512.0, &snap);
        match act {
            PanelAction::SaveRules(rules) => {
                assert!(rules
                    .ignore_apps
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("secretapp.exe")));
            }
            other => panic!("expected SaveRules, got {other:?}"),
        }
        assert!(view.ui.cat_picker.is_none());
        let toast = view.toast_text.as_deref().unwrap_or("");
        assert!(!toast.contains("SecretApp"), "privacy toast leaked app name: {toast}");
        assert!(toast.contains("已忽略"));

        // Also confirm empty-state actions route cleanly
        view.hits.clear();
        view.hits.push(rect_f(10.0, 10.0, 80.0, 24.0), HitId::EmptyToggleAutostart);
        view.hits.push(rect_f(100.0, 10.0, 80.0, 24.0), HitId::EmptyOpenDemo);
        assert_eq!(view.on_click(20.0, 20.0, &snap), PanelAction::ToggleAutostart);
        assert_eq!(view.on_click(120.0, 20.0, &snap), PanelAction::OpenDemo);
    }

    #[test]
    fn search_overlay_offline_log_segment_override_and_regex_rule_editor_flows() {
        let anchor = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");

        // 1. Ctrl+F opens Search Overlay, renders cleanly, clicking a hit jumps to that date
        let mut view = PanelView::new(DashboardTab::Rhythm, ThemeMode::Paper, false);
        assert_eq!(view.on_key_down(b'F' as u16, true, &snap), PanelAction::Redraw);
        assert!(view.ui.search_open);
        view.ui.search_query = "daydial".into();
        view.ui.search_hits = daydial_core::demo::search_demo_history(
            "daydial",
            anchor,
            30,
            &snap.rules,
            false,
        );
        assert!(!view.ui.search_hits.is_empty());
        let expected_date = view.ui.search_hits[0].date.clone();
        let tmp = std::env::temp_dir().join(format!("daydial_search_test_{}.png", std::process::id()));
        render_offscreen_png(&factories, 980, 640, 96.0, &tmp, |rt| {
            view.render_to_target(&factories, rt, &fonts, 980.0, 640.0, &snap);
        })
        .expect("render search overlay");
        let _ = std::fs::remove_file(&tmp);
        assert!(view.ui.search_edit_rect.is_some());
        assert_eq!(
            view.on_inline_edit_enter(&snap),
            PanelAction::JumpToDate(expected_date)
        );
        assert!(!view.ui.search_open);
        assert_eq!(view.active_tab, DashboardTab::Today);

        // 2. Offline Activity Sheet renders & emits AddOfflineActivity cleanly
        today::open_offline_log_sheet(&snap, &mut view.ui, None);
        assert!(view.ui.offline_log_open);
        let _ = today::handle_click(&HitId::OfflineLogPreset(0), &snap, &mut view.ui);
        assert_eq!(view.ui.offline_log_title, "线下会议");
        let covered = snap.day.timeline.iter().find(|b| !b.state.is_away()).unwrap();
        view.ui.offline_log_start_sod = covered.start_sod;
        view.ui.offline_log_end_sod = covered.end_sod;
        assert_eq!(view.on_inline_edit_enter(&snap), PanelAction::Redraw);
        assert!(view.ui.offline_log_open && view.ui.pending_overlap.is_some());
        match view.on_inline_edit_enter(&snap) {
            PanelAction::AddOfflineActivity { title, category, .. } => {
                assert_eq!(title, "线下会议");
                assert_eq!(category, Category::MediaMeeting);
            }
            other => panic!("expected AddOfflineActivity, got {other:?}"),
        }
        assert!(!view.ui.offline_log_open);

        // 3. Per-segment category override & note emit SaveSegmentOverride
        view.ui.pinned_timeline_idx = Some(0);
        let _ = today::handle_click(&HitId::TodayPopoverSegmentCat, &snap, &mut view.ui);
        assert!(matches!(
            view.ui.cat_picker.as_ref().map(|p| &p.target),
            Some(CategoryPickerTarget::Segment { .. })
        ));
        view.hits.clear();
        view.hits.push(rect_f(10.0, 10.0, 100.0, 24.0), HitId::CatPickerSelect("design_writing".into()));
        match view.on_click(30.0, 20.0, &snap) {
            PanelAction::SaveSegmentOverride { category, category_id, note, .. } => {
                assert_eq!(category, Some(Category::DesignWriting));
                assert_eq!(category_id.as_deref(), Some("design_writing"));
                assert_eq!(note, None);
            }
            other => panic!("expected SaveSegmentOverride, got {other:?}"),
        }

        view.ui.pinned_timeline_idx = Some(0);
        let _ = today::handle_click(&HitId::TodayPopoverSegmentNote, &snap, &mut view.ui);
        assert!(view.ui.seg_note_open);
        view.ui.seg_note_text = "完成架构文档初稿".into();
        match view.on_inline_edit_enter(&snap) {
            PanelAction::SaveSegmentOverride { note, category, .. } => {
                assert_eq!(note.as_deref(), Some("完成架构文档初稿"));
                assert_eq!(category, None);
            }
            other => panic!("expected SaveSegmentOverride note, got {other:?}"),
        }

        // 4. Regex & Exclusion Rule Editor parses `re:` + `!` and rejects invalid regex gracefully
        view.set_tab(DashboardTab::Projects);
        view.ui.rule_editor_open = true;
        view.ui.rule_editor_pattern = "youtube.com !re:vlog|音乐".into();
        match view.on_inline_edit_enter(&snap) {
            PanelAction::SaveRules(rules) => {
                let added = rules
                    .rules
                    .iter()
                    .find(|r| r.match_domain.iter().any(|d| d == "youtube.com") && !r.builtin)
                    .expect("added regex exclusion rule");
                assert_eq!(added.exclude_title_contains, vec!["re:vlog|音乐".to_string()]);
            }
            other => panic!("expected SaveRules, got {other:?}"),
        }
        view.ui.rule_editor_open = true;
        view.ui.rule_editor_pattern = "re:[unclosed".into();
        assert_eq!(view.on_inline_edit_enter(&snap), PanelAction::Redraw);
        assert!(view.toast_text.as_deref().unwrap_or("").contains("正则语法无效"));
    }

    #[test]
    fn popover_ctrl_f_preserves_search_open_on_expand_and_closes_on_collapse() {
        let anchor = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        let mut view = PanelView::new_popover(ThemeMode::Paper, false);
        assert_eq!(view.mode, PanelMode::Popover);

        // First Ctrl+F in Popover expands to Expanded and keeps search_open = true across set_tab + set_mode
        assert_eq!(
            view.on_key_down(b'F' as u16, true, &snap),
            PanelAction::ExpandToFull(DashboardTab::Today)
        );
        assert!(view.ui.search_open);
        view.set_tab(DashboardTab::Today);
        view.set_mode(PanelMode::Expanded);
        assert_eq!(view.mode, PanelMode::Expanded);
        assert!(
            view.ui.search_open,
            "Ctrl+F from Popover must remain open after expanding to full window"
        );

        // Collapsing back to Popover closes search_open cleanly
        view.set_mode(PanelMode::Popover);
        assert!(!view.ui.search_open);
    }

    #[test]
    fn privacy_mode_blocks_segment_note_modal_and_closes_sensitive_editors_on_toggle() {
        let anchor = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let mut snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        if let Some(first_blk) = snap.day.timeline.first_mut() {
            first_blk.note = Some("绝密合同评审结论".into());
        }
        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");

        // 1. Clicking SegmentNote while Privacy Mode is ON refuses to open and leaks nothing
        let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, true);
        view.ui.pinned_timeline_idx = Some(0);
        let act = today::handle_click_with_privacy(
            &HitId::TodayPopoverSegmentNote,
            &snap,
            view.privacy_mode,
            &mut view.ui,
        );
        assert!(matches!(act, PanelAction::ShowToast(ref m) if m.contains("隐私模式")));
        assert!(!view.ui.seg_note_open);
        assert!(view.ui.seg_note_text.is_empty());
        assert!(view.ui.seg_note_label.is_empty());

        // 2. Even if seg_note_open were forced true under Privacy Mode, render_segment_note_modal
        //    clears seg_note_edit_rect (no native EDIT) and skips Save button
        view.ui.seg_note_open = true;
        view.ui.seg_note_text = "绝密合同评审结论".into();
        view.ui.seg_note_label = "09:00–10:00 · SecretApp".into();
        let tmp = std::env::temp_dir().join(format!("daydial_priv_note_test_{}.png", std::process::id()));
        render_offscreen_png(&factories, 980, 640, 96.0, &tmp, |rt| {
            view.render_to_target(&factories, rt, &fonts, 980.0, 640.0, &snap);
        })
        .expect("render privacy-guarded segment note modal");
        let _ = std::fs::remove_file(&tmp);
        assert!(
            view.ui.seg_note_edit_rect.is_none(),
            "native EDIT rect must be suppressed under Privacy Mode"
        );

        // 3. Modal hotkey guard blocks 1-4/P/D/T/R/Left/Right/Ctrl+C while modal is open (#5.#8),
        //    and explicit TogglePrivacy closes & clears sensitive editors while preserving search_open.
        let mut live_view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        live_view.ui.seg_note_open = true;
        live_view.ui.seg_note_text = "绝密合同评审结论".into();
        live_view.ui.seg_note_label = "09:00–10:00 · Code".into();
        live_view.ui.rule_editor_open = true;
        live_view.ui.rule_editor_pattern = "internal.secret.corp".into();
        live_view.ui.search_open = true;

        // While blocking modal is open, single-key hotkeys & Ctrl+C must NOT bleed through!
        for vk in [VK_1, VK_2, VK_3, VK_4, VK_P, VK_D, VK_T, VK_R, VK_LEFT, VK_RIGHT] {
            assert_eq!(live_view.on_key_down(vk, false, &snap), PanelAction::None);
        }
        assert_eq!(live_view.on_key_down(b'C' as u16, true, &snap), PanelAction::None);
        assert_eq!(live_view.active_tab, DashboardTab::Today);

        // Privacy toggle via button/IPC closes & clears all sensitive editors while preserving search_open
        assert_eq!(live_view.toggle_privacy_action(), PanelAction::TogglePrivacy);
        assert!(live_view.privacy_mode);
        assert!(!live_view.ui.seg_note_open);
        assert!(live_view.ui.seg_note_text.is_empty());
        assert!(live_view.ui.seg_note_label.is_empty());
        assert!(!live_view.ui.rule_editor_open);
        assert!(live_view.ui.rule_editor_pattern.is_empty());
        assert!(
            live_view.ui.search_open,
            "search overlay stays open so panel_host can refresh redacted results"
        );
    }

    #[test]
    fn wheel_routing_uses_dynamic_projects_split_and_scrolls_cat_picker() {
        let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        view.ui.settings_subpage = SettingsSubpage::RulesStudio;
        view.ui.projects_split_x = 370.0; // as computed at 840x540

        // Hovering at x=400 (left edge of right studio card in 840px width!) scrolls active right mode, NOT projects!
        view.ui.mouse_dip = Some((400.0, 260.0));
        assert!(view.on_wheel(-120));
        assert_eq!(view.ui.project_list_scroll, 0.0);
        assert!(view.ui.folders_scroll > 0.0);

        view.ui.projects_right_mode = ProjectsRightMode::Rules;
        assert!(view.on_wheel(-120));
        assert!(view.ui.rules_scroll > 0.0);

        // Hovering at x=200 scrolls projects list
        view.ui.mouse_dip = Some((200.0, 200.0));
        assert!(view.on_wheel(-120));
        assert!(view.ui.project_list_scroll > 0.0);

        // When CategoryPickerPopover is open, wheel scrolls cat_picker_scroll cleanly
        view.ui.cat_picker = Some(CategoryPickerState {
            target: CategoryPickerTarget::Project("demo".into()),
            anchor: rect_f(100.0, 100.0, 60.0, 20.0),
            current_cat_id: "engineering".into(),
        });
        assert!(view.on_wheel(-120));
        assert!(view.ui.cat_picker_scroll > 0.0);
    }

    #[test]
    fn cat_picker_folder_rule_and_focus_group_rows_track_hover_and_hand_cursor() {
        let snap = build_demo_snapshot(
            daydial_core::demo::default_demo_date(),
            ThemeMode::Paper,
            false,
        );
        let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        view.ui.cat_picker = Some(CategoryPickerState {
            target: CategoryPickerTarget::TodayApp {
                app_exe: "Code.exe".into(),
                domain: None,
                display_name: "VS Code".into(),
            },
            anchor: rect_f(100.0, 100.0, 80.0, 24.0),
            current_cat_id: "engineering".into(),
        });
        view.hits.clear();
        view.hits
            .push(rect_f(0.0, 0.0, 400.0, 300.0), HitId::Tab(DashboardTab::Rhythm));
        view.hits.push(
            rect_f(110.0, 180.0, 180.0, 26.0),
            HitId::CatPickerManageFolders,
        );
        view.hits.push(
            rect_f(110.0, 210.0, 180.0, 26.0),
            HitId::CatPickerAddToFocusGroup,
        );

        // Underlying non-picker hits remain suppressed while cat_picker is open
        view.on_mouse_move(40.0, 40.0, &snap);
        assert_eq!(view.ui.hover_hit, None);
        assert!(!view.cursor_is_hand());

        // Hovering CatPickerManageFolders highlights row and activates hand cursor
        assert!(view.on_mouse_move(150.0, 190.0, &snap));
        assert_eq!(view.ui.hover_hit, Some(HitId::CatPickerManageFolders));
        assert!(view.cursor_is_hand());

        // Hovering CatPickerAddToFocusGroup highlights row and activates hand cursor
        assert!(view.on_mouse_move(150.0, 220.0, &snap));
        assert_eq!(view.ui.hover_hit, Some(HitId::CatPickerAddToFocusGroup));
        assert!(view.cursor_is_hand());
    }

    #[test]
    fn batch_folder_ux_in_place_scope_bar_2click_pick_and_privacy_zero_leak() {
        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");
        let mut snap = build_demo_snapshot(
            daydial_core::demo::default_demo_date(),
            ThemeMode::Paper,
            false,
        );
        let tmp_png = std::env::temp_dir().join(format!(
            "daydial_folder_ux_test_{}.png",
            std::process::id()
        ));

        // 1. Today Category Picker Scope Bar: batch-assign `Steam 游戏库` in place with ZERO page jump!
        let mut today_view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        today_view.ui.cat_picker = Some(CategoryPickerState {
            target: CategoryPickerTarget::TodayApp {
                app_exe: "Blender.exe".into(),
                domain: None,
                display_name: "Blender".into(),
            },
            anchor: rect_f(620.0, 240.0, 72.0, 22.0),
            current_cat_id: "uncategorized".into(),
        });
        render_offscreen_png(&factories, 980, 640, 96.0, &tmp_png, |rt| {
            today_view.render_to_target(&factories, rt, &fonts, 980.0, 640.0, &snap);
        })
        .expect("render Today with Category Picker Scope Bar");

        let scope1_rect = today_view
            .hits
            .find_rect(|h| matches!(h, HitId::CatPickerSetScope(1)))
            .expect("Scope Bar must offer [Steam 游戏库] as Pill 1");
        let act_scope = today_view.on_click(
            (scope1_rect.left + scope1_rect.right) * 0.5,
            (scope1_rect.top + scope1_rect.bottom) * 0.5,
            &snap,
        );
        assert_eq!(act_scope, PanelAction::Redraw);
        assert_eq!(today_view.ui.cat_picker_scope_idx, 1);
        assert!(today_view.ui.cat_picker.is_some(), "popover stays open after selecting folder scope");

        let games_rect = today_view
            .hits
            .find_rect(|h| matches!(h, HitId::CatPickerSelect(cid) if cid == "games_play"))
            .expect("Category Picker must list built-in games_play (`游戏与娱乐`)");
        let act_save = today_view.on_click(
            (games_rect.left + games_rect.right) * 0.5,
            (games_rect.top + games_rect.bottom) * 0.5,
            &snap,
        );
        // Verify ZERO page jump (still on Today!) + 1000-priority `steamapps\common` rule saved
        assert_eq!(today_view.active_tab, DashboardTab::Today);
        assert!(today_view.ui.cat_picker.is_none());
        let saved_rules = match act_save {
            PanelAction::SaveRules(r) => r,
            other => panic!("expected SaveRules from in-place folder scope save, got {other:?}"),
        };
        assert!(saved_rules.rules.iter().any(|r| {
            r.is_plain_folder_rule()
                && r.priority == 1000
                && r.match_path == vec!["steamapps\\common".to_string()]
                && r.category_id.as_deref() == Some("games_play")
                && r.mark_distraction == Some(true)
        }));
        assert!(
            today_view
                .toast_text
                .as_deref()
                .is_some_and(|t| t.contains("Steam 游戏库") && t.contains("游戏与娱乐")),
            "toast={:?}",
            today_view.toast_text
        );

        // 2. `+ 选文件夹…` 2-click direct folder rule creation + auto-opened Category Picker + 1-click level widen chip
        let mut studio_view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        studio_view.ui.settings_subpage = SettingsSubpage::RulesStudio;
        let rules_after_pick = studio_view
            .apply_picked_direct_folder(std::path::Path::new(r"D:\Tools\Media"), &snap)
            .expect("direct folder pick creates rule");
        snap.rules = rules_after_pick;
        assert!(
            studio_view.ui.cat_picker.is_some(),
            "+ 选文件夹… must immediately pop open Category Picker for 2nd click"
        );
        assert!(snap.rules.rules.iter().any(|r| {
            r.is_plain_folder_rule()
                && r.priority == 1000
                && r.match_path == vec![r"D:\Tools\Media".to_string()]
        }));

        // Close picker and click the staged `[上级 D:\Tools]` level-adjust chip on the newly added row
        studio_view.ui.close_cat_picker();
        render_offscreen_png(&factories, 980, 640, 96.0, &tmp_png, |rt| {
            studio_view.render_to_target(&factories, rt, &fonts, 980.0, 640.0, &snap);
        })
        .expect("render Folders Studio with level chip");
        let widen_rect = studio_view
            .hits
            .find_rect(|h| {
                matches!(
                    h,
                    HitId::FolderRuleSetPattern { new_pattern, .. } if new_pattern == r"D:\Tools"
                )
            })
            .expect("newly picked subfolder row must expose 1-click parent widen chip");
        match studio_view.on_click(
            (widen_rect.left + widen_rect.right) * 0.5,
            (widen_rect.top + widen_rect.bottom) * 0.5,
            &snap,
        ) {
            PanelAction::SaveRules(r2) => {
                assert!(r2.rules.iter().any(|r| r.match_path == vec![r"D:\Tools".to_string()]));
                snap.rules = r2;
            }
            other => panic!("expected SaveRules on FolderRuleSetPattern, got {other:?}"),
        }

        // 3. Privacy Mode (`P`) hides Scope Bar pills, hides unconfigured discoveries, and blocks `+ 选文件夹…`
        let mut priv_view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, true);
        priv_view.ui.cat_picker = Some(CategoryPickerState {
            target: CategoryPickerTarget::TodayApp {
                app_exe: "Blender.exe".into(),
                domain: None,
                display_name: "Blender".into(),
            },
            anchor: rect_f(620.0, 240.0, 72.0, 22.0),
            current_cat_id: "uncategorized".into(),
        });
        render_offscreen_png(&factories, 980, 640, 96.0, &tmp_png, |rt| {
            priv_view.render_to_target(&factories, rt, &fonts, 980.0, 640.0, &snap);
        })
        .expect("render Today picker in P mode");
        assert!(
            !priv_view.hits.has_hit(|h| matches!(h, HitId::CatPickerSetScope(_))),
            "P mode must hide folder scope pills in Category Picker"
        );
        assert!(
            !priv_view.hits.has_hit(|h| matches!(h, HitId::CatPickerManageFolders)),
            "P mode must hide manage-folders shortcut in Category Picker"
        );

        priv_view.ui.close_cat_picker();
        priv_view.set_tab(DashboardTab::Projects);
        priv_view.ui.settings_subpage = SettingsSubpage::RulesStudio;
        priv_view.ui.projects_right_mode = ProjectsRightMode::Folders;
        render_offscreen_png(&factories, 840, 540, 96.0, &tmp_png, |rt| {
            priv_view.render_to_target(&factories, rt, &fonts, 840.0, 540.0, &snap);
        })
        .expect("render Folders Studio in P mode at 840x540");
        assert!(
            !priv_view.hits.has_hit(|h| matches!(h, HitId::FolderCandidateQuickAssign { .. })),
            "P mode must hide unconfigured local library discoveries"
        );
        assert!(
            !priv_view.hits.has_hit(|h| matches!(h, HitId::FolderRuleSetPattern { .. })),
            "P mode must hide folder level-adjust chips"
        );
        assert!(priv_view
            .apply_picked_direct_folder(std::path::Path::new(r"D:\Games"), &snap)
            .is_none());

        let _ = std::fs::remove_file(&tmp_png);
    }

    #[test]
    fn cat_picker_bounds_keeps_inside_clicks_open_and_dismisses_outside_clicks() {
        let snap = build_demo_snapshot(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(), ThemeMode::Paper, false);
        let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        let pop_bounds = rect_f(100.0, 120.0, 220.0, 240.0);
        view.ui.cat_picker = Some(CategoryPickerState {
            target: CategoryPickerTarget::TodayApp {
                app_exe: "Code.exe".into(),
                domain: None,
                display_name: "VS Code".into(),
            },
            anchor: rect_f(100.0, 96.0, 80.0, 20.0),
            current_cat_id: "engineering".into(),
        });
        view.ui.cat_picker_bounds = Some(pop_bounds);
        view.hits.clear();

        // Clicking empty padding INSIDE the popover must NOT dismiss it
        assert_eq!(view.on_click(110.0, 126.0, &snap), PanelAction::Redraw);
        assert!(
            view.ui.cat_picker.is_some(),
            "clicking non-row padding inside cat_picker_bounds must keep picker open"
        );

        // Clicking OUTSIDE cat_picker_bounds dismisses it cleanly
        assert_eq!(view.on_click(20.0, 20.0, &snap), PanelAction::Redraw);
        assert!(view.ui.cat_picker.is_none());
        assert!(view.ui.cat_picker_bounds.is_none());
    }

    #[test]
    fn folders_mode_hover_tracks_rows_and_keeps_arrow_cursor_while_buttons_use_hand() {
        let factories = D2DFactories::new().expect("d2d factories");
        let fonts = Fonts::new(&factories).expect("fonts");
        let mut snap = build_demo_snapshot(
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            ThemeMode::Paper,
            false,
        );
        snap.app_path_dict.insert(
            daydial_core::model::PathId::new(101).unwrap(),
            daydial_core::model::AppPathDictEntry {
                exe: "Hades.exe".into(),
                path: r"D:\SteamLibrary\steamapps\common\Hades\Hades.exe".into(),
                real: None,
            },
        );
        snap.app_path_dict.insert(
            daydial_core::model::PathId::new(102).unwrap(),
            daydial_core::model::AppPathDictEntry {
                exe: "ToolA.exe".into(),
                path: r"D:\SharedTools\ToolA\ToolA.exe".into(),
                real: None,
            },
        );
        snap.app_path_dict.insert(
            daydial_core::model::PathId::new(103).unwrap(),
            daydial_core::model::AppPathDictEntry {
                exe: "ToolB.exe".into(),
                path: r"D:\SharedTools\ToolB\ToolB.exe".into(),
                real: None,
            },
        );
        snap.app_path_dict.insert(
            daydial_core::model::PathId::new(104).unwrap(),
            daydial_core::model::AppPathDictEntry {
                exe: "Blender.exe".into(),
                path: r"D:\Creative\Blender\Blender.exe".into(),
                real: None,
            },
        );
        daydial_core::rules::upsert_plain_folder_rule(
            &mut snap.rules,
            r"D:\Creative",
            daydial_core::model::Category::Engineering,
            Some("engineering"),
        );

        let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        view.ui.settings_subpage = SettingsSubpage::RulesStudio;
        view.ui.projects_right_mode = ProjectsRightMode::Folders;
        test_support::render_panel_shot(
            &factories,
            &fonts,
            &mut view,
            &snap,
            1040.0,
            680.0,
            96.0,
            "folders-hover-regression.png",
        );

        let cand0 = view
            .hits
            .find_rect(|h| matches!(h, HitId::FolderCandidateRow(0)))
            .expect("candidate row 0 must register hover hit rect");
        let cand1 = view
            .hits
            .find_rect(|h| matches!(h, HitId::FolderCandidateRow(1)))
            .expect("candidate row 1 must register hover hit rect");
        let quick_btn = view
            .hits
            .find_rect(|h| matches!(h, HitId::FolderCandidateQuickAssign { .. }))
            .expect("game library candidate must register quick assign button");
        let active_row = view
            .hits
            .find_rect(|h| matches!(h, HitId::FolderRuleRow(_)))
            .expect("active folder rule row must register hover hit rect");

        // Enter candidate row 0 text area -> immediate redraw, arrow cursor (not hand)
        assert!(view.on_mouse_move(cand0.left + 20.0, (cand0.top + cand0.bottom) * 0.5, &snap));
        assert!(matches!(view.ui.hover_hit, Some(HitId::FolderCandidateRow(0))));
        assert!(!view.cursor_is_hand());

        // Small horizontal move within the same text area -> no redundant redraw
        assert!(!view.on_mouse_move(cand0.left + 32.0, (cand0.top + cand0.bottom) * 0.5, &snap));

        // Move straight to candidate row 1 text area -> immediate redraw to switch tooltip
        assert!(view.on_mouse_move(cand1.left + 20.0, (cand1.top + cand1.bottom) * 0.5, &snap));
        assert!(matches!(view.ui.hover_hit, Some(HitId::FolderCandidateRow(1))));
        assert!(!view.cursor_is_hand());

        // Move onto candidate row 0 quick-assign button -> immediate redraw, hand cursor
        assert!(view.on_mouse_move(
            (quick_btn.left + quick_btn.right) * 0.5,
            (quick_btn.top + quick_btn.bottom) * 0.5,
            &snap,
        ));
        assert!(matches!(
            view.ui.hover_hit,
            Some(HitId::FolderCandidateQuickAssign { .. })
        ));
        assert!(view.cursor_is_hand());

        // Move onto active folder rule row text area -> immediate redraw, arrow cursor, non-clickable
        let act_x = active_row.left + 20.0;
        let act_y = (active_row.top + active_row.bottom) * 0.5;
        assert!(view.on_mouse_move(act_x, act_y, &snap));
        assert!(matches!(view.ui.hover_hit, Some(HitId::FolderRuleRow(_))));
        assert!(!view.cursor_is_hand());
        assert_eq!(view.on_click(act_x, act_y, &snap), PanelAction::None);

        // Move to empty corner -> immediate redraw so tooltip clears cleanly
        assert!(view.on_mouse_move(4.0, 4.0, &snap));
        assert!(view.ui.hover_hit.is_none());

        // Re-render with hover active to exercise draw_tooltip_card_near_rect end-to-end
        assert!(view.on_mouse_move(cand0.left + 20.0, (cand0.top + cand0.bottom) * 0.5, &snap));
        test_support::render_panel_shot(
            &factories,
            &fonts,
            &mut view,
            &snap,
            1040.0,
            680.0,
            96.0,
            "folders-hover-tooltip.png",
        );

        // Focus Groups member chip body also registers non-hand hover hit while `×` keeps hand
        snap.rules.focus_groups.push(daydial_core::model::FocusGroup {
            id: "fg_hover_test".into(),
            name: "Coding Flow".into(),
            enabled: true,
            members: vec![daydial_core::model::RuleSelector {
                match_app: vec!["Code.exe".into()],
                ..Default::default()
            }],
        });
        view.ui.settings_subpage = SettingsSubpage::FocusGroups;
        view.ui.selected_focus_group_id = Some("fg_hover_test".into());
        test_support::render_panel_shot(
            &factories,
            &fonts,
            &mut view,
            &snap,
            1040.0,
            680.0,
            96.0,
            "focus-group-chip-hover.png",
        );
        let chip_r = view
            .hits
            .find_rect(|h| matches!(h, HitId::FocusGroupMemberChip(0)))
            .expect("focus group member chip body must register hover hit");
        let chip_del = view
            .hits
            .find_rect(|h| matches!(h, HitId::FocusGroupRemoveMember(0)))
            .expect("focus group member chip remove button must register hit");
        assert!(view.on_mouse_move(chip_r.left + 12.0, (chip_r.top + chip_r.bottom) * 0.5, &snap));
        assert!(matches!(view.ui.hover_hit, Some(HitId::FocusGroupMemberChip(0))));
        assert!(!view.cursor_is_hand());
        assert!(view.on_mouse_move(
            (chip_del.left + chip_del.right) * 0.5,
            (chip_del.top + chip_del.bottom) * 0.5,
            &snap,
        ));
        assert!(matches!(view.ui.hover_hit, Some(HitId::FocusGroupRemoveMember(0))));
        assert!(view.cursor_is_hand());
    }
    #[test]
    fn font_picker_enter_applies_highlighted_row_even_after_text_resync() {
        let snap = build_demo_snapshot(
            daydial_core::demo::default_demo_date(),
            ThemeMode::Paper,
            false,
        );
        let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        view.ui.settings_subpage = SettingsSubpage::Main;
        view.ui.font_picker_open = true;
        view.ui.font_picker_anchor = Some(rect_f(200.0, 200.0, 144.0, 24.0));
        view.ui.font_families = vec![
            crate::d2d::FontFamily {
                display: "微软雅黑".into(),
                english: "Microsoft YaHei".into(),
            },
            crate::d2d::FontFamily {
                display: "等线".into(),
                english: "DengXian".into(),
            },
        ];
        // Open the picker, type a query, highlight row 2 (DengXian), then press Enter.
        view.ui.font_picker_query = "deng".into();
        assert!(view.move_font_picker_highlight(1, &snap));
        assert_eq!(view.ui.font_picker_highlight, Some(1));
        // The host re-syncs the EDIT text right before Enter; identical text must NOT wipe it.
        view.ui.set_active_inline_text("deng".into());
        assert_eq!(
            view.ui.font_picker_highlight,
            Some(1),
            "identical text resync must keep the keyboard highlight"
        );
        match view.on_inline_edit_enter(&snap) {
            PanelAction::SaveConfig(cfg) => assert_eq!(cfg.ui_font, "DengXian"),
            other => panic!("expected SaveConfig on Enter, got {other:?}"),
        }
        assert!(!view.ui.font_picker_open);
    }

    #[test]
    fn font_picker_enter_without_highlight_seeds_from_current_font() {
        let mut snap = build_demo_snapshot(
            daydial_core::demo::default_demo_date(),
            ThemeMode::Paper,
            false,
        );
        snap.config.ui_font = "DengXian".into();
        let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        view.ui.settings_subpage = SettingsSubpage::Main;
        view.ui.font_picker_open = true;
        view.ui.font_picker_anchor = Some(rect_f(200.0, 200.0, 144.0, 24.0));
        view.ui.font_families = vec![
            crate::d2d::FontFamily {
                display: "微软雅黑".into(),
                english: "Microsoft YaHei".into(),
            },
            crate::d2d::FontFamily {
                display: "等线".into(),
                english: "DengXian".into(),
            },
        ];
        match view.on_inline_edit_enter(&snap) {
            PanelAction::SaveConfig(cfg) => assert_eq!(cfg.ui_font, "DengXian"),
            other => panic!("expected SaveConfig on Enter, got {other:?}"),
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use daydial_core::model::DashboardSnapshot;

    use crate::d2d::{render_offscreen_png, D2DFactories, Fonts};
    use crate::panel::PanelView;

    static SHOT_SEQ: AtomicU64 = AtomicU64::new(0);

    /// Renders `view` offscreen to PNG (saving into `DAYDIAL_AUDIT_DIR` when set, otherwise a
    /// unique temp path removed after verifying non-empty PNG output) and updates `view.hits`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_panel_shot(
        factories: &D2DFactories,
        fonts: &Fonts,
        view: &mut PanelView,
        snap: &DashboardSnapshot,
        w_dip: f32,
        h_dip: f32,
        dpi: f32,
        file_name: &str,
    ) {
        let scale = dpi / 96.0;
        let px_w = (w_dip * scale).round() as u32;
        let px_h = (h_dip * scale).round() as u32;
        let seq = SHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let (out_path, keep) = match std::env::var("DAYDIAL_AUDIT_DIR") {
            Ok(dir) if !dir.trim().is_empty() => (PathBuf::from(dir).join(file_name), true),
            _ => (
                std::env::temp_dir().join(format!(
                    "daydial_ui_test_{}_{}_{}",
                    std::process::id(),
                    seq,
                    file_name
                )),
                false,
            ),
        };
        render_offscreen_png(factories, px_w, px_h, dpi, &out_path, |rt| {
            view.render_to_target(factories, rt, fonts, w_dip, h_dip, snap);
        })
        .unwrap_or_else(|e| panic!("offscreen panel render failed for {file_name}: {e:?}"));
        let bytes = std::fs::read(&out_path).expect("read rendered png");
        assert!(bytes.len() > 2048, "shot {file_name} too small: {}", bytes.len());
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        if !keep {
            let _ = std::fs::remove_file(&out_path);
        }
    }
}
