//! Four-view Direct2D Dashboard Panel controller (`今日`, `节律`, `项目与规则`, `报告与分享`).
//!
//! Owns the Top Chrome bar (DayDial chronometer emblem, 4 segmented tabs, date navigator,
//! amber `[P]` Privacy pill + `2 DIP` privacy top hairline, Theme `D` toggle, Export menu),
//! top-layer Floating Category Picker Popover routing, keyboard shortcuts, hover/click routing,
//! toast overlay, and 3× PNG Share Card export.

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
    AppConfig, Category, DashboardSnapshot, DashboardTab, LanguageMode, PeriodScope, ProjectMeta,
    ReportScope, RulesConfig, ThemeMode,
};
use daydial_core::privacy::Redactor;
use daydial_core::report::generate_snapshot_report;
use daydial_core::rules::{
    add_ignored_app, ensure_builtin_categories, quick_assign_app_category, resolve_category,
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
    build_focus_card_data, draw_category_picker_popover, draw_chevron, draw_collapse_icon,
    draw_daydial_brand_mark, draw_export_icon, draw_h_divider, draw_lock_icon,
    draw_project_picker_popover, draw_search_icon, draw_settings_icon, draw_share_focus_card,
    draw_theme_icon, draw_toast_banner, draw_tooltip_card_measured, fmt_custom_range,
    fmt_period_nav,
    month_short_en, tr, CategoryPickerTarget, HitId, HitRegistry, PanelUiState,
    ProjectPickerTarget, ProjectsRightMode, TooltipLine,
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
    OpenGithubIssues,
    ToggleAutostart,
    SetAutostart(bool),
    OpenDemo,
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

    /// True if the current cursor position hovers an interactive control (`IDC_HAND`).
    pub fn cursor_is_hand(&self) -> bool {
        self.ui
            .hover_hit
            .as_ref()
            .is_some_and(|h| !matches!(h, HitId::ScrubberShield))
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
        if self.mode == PanelMode::Expanded
            && self.active_tab == DashboardTab::Today
            && self.ui.period_scope == PeriodScope::Day
            && self.ui.cat_picker.is_none()
            && self.ui.proj_picker.is_none()
            && !self.ui.focus_popover_open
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
                Some(HitId::CatPickerSelect(_))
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
                app_exe,
                domain,
                display_name,
            } => {
                quick_assign_app_category(
                    &mut rules,
                    &app_exe,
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
                }
                self.set_toast(if is_en {
                    format!("Updated rule category to \"{cat_disp}\"")
                } else {
                    format!("已将规则分类更新为「{cat_disp}」")
                });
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

    pub fn on_click(&mut self, x_dip: f32, y_dip: f32, snapshot: &DashboardSnapshot) -> PanelAction {
        self.is_en = snapshot.config.language.is_en();
        let is_en = self.is_en;
        let hit_opt = self.hits.hit_test(x_dip, y_dip).cloned();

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
                Some(HitId::CatPickerSelect(cat_id)) => {
                    return self.apply_cat_picker_selection(picker.target, &cat_id, snapshot);
                }
                Some(HitId::CatPickerManage) => {
                    self.ui.close_cat_picker();
                    self.ui.rule_editor_open = false;
                    self.ui.rule_editor_edit_rect = None;
                    self.active_tab = DashboardTab::Projects;
                    self.ui.settings_advanced_open = true;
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
                    self.ui.close_cat_picker();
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
                        self.ui.search_open = false;
                        self.ui.search_edit_rect = None;
                        self.ui.search_card_bounds = None;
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
                    let act =
                        today::handle_click_with_privacy(h, snapshot, self.privacy_mode, &mut self.ui);
                    if let PanelAction::ShowToast(msg) = act {
                        self.set_toast(msg);
                        return PanelAction::Redraw;
                    }
                    return act;
                }
                _ => {
                    let inside = self
                        .ui
                        .offline_log_card_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.offline_log_open = false;
                        self.ui.offline_log_edit_orig = None;
                        self.ui.offline_log_edit_rect = None;
                        self.ui.offline_log_card_bounds = None;
                    }
                    return PanelAction::Redraw;
                }
            }
        }
        if self.ui.seg_note_open {
            match hit_opt {
                Some(ref h @ (HitId::SegmentNoteSave | HitId::SegmentNoteCancel)) => {
                    return today::handle_click_with_privacy(
                        h,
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
                        self.ui.seg_note_open = false;
                        self.ui.seg_note_edit_rect = None;
                        self.ui.seg_note_card_bounds = None;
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
                    let act = projects::handle_click_with_privacy(
                        h,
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
                _ => {
                    let inside = self
                        .ui
                        .proj_editor_card_bounds
                        .is_some_and(|r| hit_rect(&r, x_dip, y_dip));
                    if !inside {
                        self.ui.close_proj_editor();
                    }
                    return PanelAction::Redraw;
                }
            }
        }
        if self.ui.purge_modal_open {
            match hit_opt {
                Some(ref h @ (HitId::PurgeSelectApp(_) | HitId::PurgeConfirm | HitId::PurgeClose)) => {
                    let act = projects::handle_click_with_privacy(
                        h,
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
                self.ui.close_cat_picker();
                self.ui.close_proj_picker();
                self.ui.close_focus_popover();
                let mut cfg = snapshot.config.clone();
                let next = if cfg.language.is_en() {
                    LanguageMode::Zh
                } else {
                    LanguageMode::En
                };
                cfg.language = next;
                self.is_en = next.is_en();
                self.set_toast(if next.is_en() {
                    "Switched UI language to English"
                } else {
                    "界面语言已切换为中文"
                });
                return PanelAction::SaveConfig(cfg);
            }
            HitId::SetLanguage(mode) => {
                if snapshot.config.language == *mode {
                    return PanelAction::Redraw;
                }
                self.ui.close_cat_picker();
                self.ui.close_proj_picker();
                self.ui.close_focus_popover();
                let mut cfg = snapshot.config.clone();
                cfg.language = *mode;
                self.is_en = mode.is_en();
                self.set_toast(if mode.is_en() {
                    "Switched UI language to English"
                } else {
                    "界面语言已切换为中文"
                });
                return PanelAction::SaveConfig(cfg);
            }
            HitId::ToggleSearch => {
                self.ui.close_cat_picker();
                self.ui.close_proj_picker();
                self.ui.close_focus_popover();
                if self.ui.search_open {
                    self.ui.search_open = false;
                    self.ui.search_edit_rect = None;
                    self.ui.search_card_bounds = None;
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
            popover::handle_click(&hit, snapshot, &mut self.ui)
        } else {
            match self.active_tab {
                DashboardTab::Today => {
                    today::handle_click_with_privacy(&hit, snapshot, self.privacy_mode, &mut self.ui)
                }
                DashboardTab::Rhythm => rhythm::handle_click(&hit, snapshot, &mut self.ui),
                DashboardTab::Projects => projects::handle_click_with_privacy(
                    &hit,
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
                if !self.ui.settings_advanced_open {
                    self.ui.preferences_scroll = (self.ui.preferences_scroll + step).max(0.0);
                    return true;
                }
                if mx < self.ui.projects_split_x {
                    self.ui.project_list_scroll = (self.ui.project_list_scroll + step).max(0.0);
                } else if self.ui.projects_right_mode == ProjectsRightMode::Categories {
                    self.ui.categories_scroll = (self.ui.categories_scroll + step).max(0.0);
                } else {
                    self.ui.rules_scroll = (self.ui.rules_scroll + step).max(0.0);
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
                || today::has_custom_cat_filter()
                || self.ui.selected_project.is_some()
                || self.ui.selected_app.is_some()
                || self.ui.pinned_timeline_idx.is_some()
            {
                self.ui.timeline_cat_filter = None;
                today::clear_custom_cat_filter();
                self.ui.selected_project = None;
                self.ui.selected_app = None;
                self.ui.pinned_timeline_idx = None;
                return PanelAction::Redraw;
            }
            if self.active_tab == DashboardTab::Projects && self.ui.settings_advanced_open {
                self.ui.settings_advanced_open = false;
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
            VK_1 => {
                self.set_tab(DashboardTab::Today);
                if self.mode == PanelMode::Popover {
                    PanelAction::ExpandToFull(DashboardTab::Today)
                } else {
                    PanelAction::Redraw
                }
            }
            VK_2 => {
                self.set_tab(DashboardTab::Rhythm);
                if self.mode == PanelMode::Popover {
                    PanelAction::ExpandToFull(DashboardTab::Rhythm)
                } else {
                    PanelAction::Redraw
                }
            }
            VK_3 => {
                self.set_tab(DashboardTab::Projects);
                if self.mode == PanelMode::Popover {
                    PanelAction::ExpandToFull(DashboardTab::Projects)
                } else {
                    PanelAction::Redraw
                }
            }
            VK_4 => {
                self.set_tab(DashboardTab::Share);
                if self.mode == PanelMode::Popover {
                    PanelAction::ExpandToFull(DashboardTab::Share)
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
        if snapshot.is_demo && !snapshot.rhythm.anchor_date.is_empty() {
            snapshot.rhythm.anchor_date.clone()
        } else {
            Local::now().format("%Y-%m-%d").to_string()
        }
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
    use crate::widgets::{fmt_period_nav_zh, CategoryPickerState, CategoryPickerTarget};
    use daydial_core::demo::build_demo_snapshot;

    #[test]
    fn period_scope_navigation_and_date_labels_work_cleanly() {
        let anchor = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);

        assert_eq!(
            fmt_period_nav_zh(PeriodScope::Day, "2026-12-01", "2026-12-01", false),
            "今日 · 12月1日"
        );
        assert_eq!(
            fmt_period_nav_zh(PeriodScope::Week, "2026-12-01", "2026-12-01", false),
            "11月30日–12月1日"
        );
        assert_eq!(
            fmt_period_nav_zh(PeriodScope::Week, "2026-12-01", "2026-12-01", true),
            "11/30–12/01"
        );
        assert_eq!(
            fmt_period_nav_zh(PeriodScope::Month, "2026-12-01", "2026-12-01", false),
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
        view.ui.settings_advanced_open = true;
        view.ui.projects_split_x = 370.0; // as computed at 840x540

        // Hovering at x=400 (left edge of rules table in 840px width!) must scroll rules, NOT projects!
        view.ui.mouse_dip = Some((400.0, 260.0));
        assert!(view.on_wheel(-120));
        assert_eq!(view.ui.project_list_scroll, 0.0);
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
}
