//! View 1: Today — Hero Focus KPI Strip, interactive Full-Day Precision Timeline Ribbon
//! with deep-focus halos & seismograph switch ticks, and dual-column Project & App breakdowns.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use chrono::{Local, NaiveDate, Timelike};
use daydial_core::analytics::build_today_insight;
use daydial_core::merger::local_day_start_unix;
use daydial_core::model::{
    AppBreakdown, Category, DashboardSnapshot, DaySummary, FocusTimerPhase, PeriodScope,
    PeriodSummary, ProjectBreakdown, RulesConfig, TimelineBlock,
};
use daydial_core::privacy::Redactor;
use daydial_core::rules::resolve_category;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    draw_app_icon_or_monogram, draw_dashed_line, draw_line, draw_text, fill_circle, fill_rect,
    fill_round_rect, hit_rect, pop_clip, push_clip, rect_f, snap_half, stroke_round_rect,
    AppIconCache, D2DFactories, DashFonts,
};
use crate::panel::popover::{
    block_matches_selected_app, should_show_browser_uia_tip, summarize_app_spans,
};
use crate::panel::PanelAction;
use crate::platform::FocusTimerIpcCmd;
use crate::theme::{ColorF, Theme};
use crate::widgets::{
    active_daemon_timer, draw_card, draw_dual_bar, draw_h_divider, draw_hatched_round_rect,
    draw_inset_well, draw_pill_badge, draw_play_icon, draw_primary_button,
    draw_scrollbar, draw_secondary_button, draw_toggle_switch,
    draw_tooltip_card_measured, fmt_countdown_mmss, fmt_duration, fmt_duration_badge,
    fmt_sod_hhmm,
    fmt_sod_range, fmt_weekday, tr, CategoryPickerState, CategoryPickerTarget, HitId, HitRegistry,
    PanelUiState, ProjectPickerState, ProjectPickerTarget, TooltipLine,
};

const GUTTER: f32 = 14.0;
const HIT_TIMELINE_CUSTOM_CAT: u32 = 101;
const HIT_PERIOD_BAR: u32 = 102;

thread_local! {
    /// Last rendered screen rects of each `TodayAppQuickCat(orig_idx)` pill for exact popover anchoring.
    static TODAY_APP_PILL_RECTS: RefCell<HashMap<usize, D2D_RECT_F>> = RefCell::new(HashMap::new());
    /// Optional custom-category legend filter ID (mutually exclusive with built-in `ui.timeline_cat_filter`).
    static TIMELINE_CUSTOM_CAT_FILTER: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Anchor rect of the clickable category pill inside a pinned timeline scrubber popover.
    static POPOVER_CAT_ANCHOR: RefCell<Option<D2D_RECT_F>> = const { RefCell::new(None) };
    /// Anchor rect of the per-segment override button inside a pinned timeline scrubber popover.
    static POPOVER_SEG_CAT_ANCHOR: RefCell<Option<D2D_RECT_F>> = const { RefCell::new(None) };
    /// Anchor rect of the per-segment project button inside a pinned timeline scrubber popover.
    static POPOVER_SEG_PROJ_ANCHOR: RefCell<Option<D2D_RECT_F>> = const { RefCell::new(None) };
    /// Anchor rect of the project selector pill inside the Offline Activity Sheet.
    static OFFLINE_PROJ_ANCHOR: RefCell<Option<D2D_RECT_F>> = const { RefCell::new(None) };
    /// Anchor rect of the hero Focus Sprint button for positioning the custom Focus Launcher Popover.
    static FOCUS_BTN_ANCHOR: RefCell<Option<D2D_RECT_F>> = const { RefCell::new(None) };
    /// Last ribbon drag selection `[start_sod, end_sod]` so `+ 补录` auto-prefills the dragged span.
    static LAST_DRAG_SPAN_SOD: RefCell<Option<(u32, u32)>> = const { RefCell::new(None) };
    /// Dates corresponding to `HIT_PERIOD_BAR` indices for 1-click drilldown from Week/Month bars to Day.
    static PERIOD_BAR_DATES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn reset_day_filters(ui: &mut PanelUiState) {
    ui.selected_project = None;
    ui.selected_app = None;
    ui.timeline_cat_filter = None;
    ui.pinned_timeline_idx = None;
    ui.hovered_timeline_idx = None;
    ui.pending_offline_undo = None;
    ui.pending_overlap = None;
    ui.project_scroll = 0.0;
    ui.app_scroll = 0.0;
    ui.popover_scroll = 0.0;
    ui.clear_timeline_drag();
    set_custom_cat_filter(None);
    LAST_DRAG_SPAN_SOD.with(|span| *span.borrow_mut() = None);
}

fn overlaps_recording(snapshot: &DashboardSnapshot, ui: &PanelUiState) -> bool {
    snapshot.day.timeline.iter().any(|b| {
        if let Some((os, oe)) = ui.offline_log_edit_orig {
            if b.is_manual && b.start_unix == os && b.end_unix == oe {
                return false;
            }
        }
        !b.state.is_away()
            && b.start_sod < ui.offline_log_end_sod
            && b.end_sod > ui.offline_log_start_sod
    })
}

pub(super) fn has_custom_cat_filter() -> bool {
    TIMELINE_CUSTOM_CAT_FILTER.with(|c| c.borrow().is_some())
}

pub(super) fn clear_custom_cat_filter() {
    set_custom_cat_filter(None);
}

fn current_custom_cat_filter() -> Option<String> {
    TIMELINE_CUSTOM_CAT_FILTER.with(|c| c.borrow().clone())
}

fn set_custom_cat_filter(id: Option<String>) {
    TIMELINE_CUSTOM_CAT_FILTER.with(|c| *c.borrow_mut() = id);
}

#[derive(Clone, Copy)]
struct ScrubberOverlay {
    block_idx: usize,
    anchor_x: f32,
    crosshair_top: f32,
    crosshair_bottom: f32,
    track_top: f32,
    track_bottom: f32,
}

struct RowTooltip {
    anchor_x: f32,
    anchor_y: f32,
    lines: Vec<TooltipLine>,
}

fn active_period(snapshot: &DashboardSnapshot, scope: PeriodScope) -> Option<&PeriodSummary> {
    match scope {
        PeriodScope::Day => None,
        PeriodScope::Week => snapshot.period_week.as_ref(),
        PeriodScope::Month => snapshot.period_month.as_ref(),
        PeriodScope::Custom => snapshot
            .period_custom
            .as_ref()
            .or(snapshot.period_week.as_ref()),
    }
}

/// Returns `(start_unix, end_unix, start_sod, end_sod)` when an un-dismissed, un-backfilled
/// AFK return span is available for Today's non-intrusive single-line prompt.
fn active_afk_return_span(
    snapshot: &DashboardSnapshot,
    ui: &PanelUiState,
) -> Option<(i64, i64, u32, u32)> {
    if snapshot.is_demo || ui.period_scope != PeriodScope::Day {
        return None;
    }
    let live = snapshot.live.as_ref()?;
    if live.date != snapshot.date {
        return None;
    }
    let (s, e) = live.recent_away_span?;
    if e <= s || ui.afk_banner_dismissed_span == Some((s, e)) {
        return None;
    }
    // Once a manual offline activity covers any part of this span, auto-hide the prompt!
    let already_logged = snapshot
        .day
        .timeline
        .iter()
        .any(|b| b.is_manual && b.end_unix > s && b.start_unix < e);
    if already_logged {
        return None;
    }
    let d = NaiveDate::parse_from_str(&snapshot.date, "%Y-%m-%d").ok()?;
    let d0 = local_day_start_unix(d);
    let s_sod = s.saturating_sub(d0).clamp(0, 86_340) as u32;
    let e_sod = e.saturating_sub(d0).clamp(i64::from(s_sod.saturating_add(60)), 86_400) as u32;
    Some((s, e, s_sod, e_sod))
}

/// Opens the floating Offline Activity Sheet, prefilling time span from:
/// 1) explicit `prefill_unix_span` (e.g. from AFK return prompt or tray context menu),
/// 2) active timeline ribbon drag selection (`LAST_DRAG_SPAN_SOD`), or
/// 3) the previous 30m (when viewing today) / `14:00–14:30` (past day).
pub fn open_offline_log_sheet(
    snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
    prefill_unix_span: Option<(i64, i64)>,
) {
    ui.close_cat_picker();
    ui.close_inline_editors();
    ui.pinned_timeline_idx = None;

    let (start_sod, end_sod) = if let Some((s, e)) = prefill_unix_span {
        if let Ok(d) = NaiveDate::parse_from_str(&snapshot.date, "%Y-%m-%d") {
            let d0 = local_day_start_unix(d);
            let ss = (s.saturating_sub(d0).clamp(0, 86_100) as u32 / 300) * 300;
            let ee = ((e.saturating_sub(d0).clamp((ss + 300) as i64, 86_400) as u32 + 299) / 300)
                * 300;
            (ss, ee.min(86_400).max(ss + 300))
        } else {
            (14 * 3600, 14 * 3600 + 1800)
        }
    } else if let Some((ds, de)) = LAST_DRAG_SPAN_SOD.with(|c| *c.borrow()) {
        if de > ds {
            (ds, de.min(86_400))
        } else {
            (14 * 3600, 14 * 3600 + 1800)
        }
    } else {
        let today_str = Local::now().format("%Y-%m-%d").to_string();
        if snapshot.date == today_str && !snapshot.is_demo {
            let now = Local::now();
            let now_sod = (now.hour() * 3600 + now.minute() * 60).min(86_400);
            let snapped_e = ((now_sod / 300) * 300).max(1800);
            let snapped_s = snapped_e.saturating_sub(1800);
            (snapped_s, snapped_e)
        } else {
            (14 * 3600, 14 * 3600 + 1800)
        }
    };

    let default_cat = snapshot
        .rules
        .categories
        .iter()
        .find(|c| c.id.eq_ignore_ascii_case("media_meeting") && !c.hidden)
        .or_else(|| snapshot.rules.categories.iter().find(|c| !c.hidden));
    let (offline_cat, offline_cat_id) = match default_cat {
        Some(c) => (Category::from_id(&c.id), Some(c.id.clone())),
        None => (Category::MediaMeeting, Some("media_meeting".to_string())),
    };
    ui.offline_log_edit_orig = None;
    ui.offline_log_start_sod = start_sod;
    ui.offline_log_end_sod = end_sod;
    ui.offline_log_title.clear();
    ui.offline_log_cat = offline_cat;
    ui.offline_log_cat_id = offline_cat_id;
    ui.offline_log_project = ui.selected_project.clone().unwrap_or_default();
    ui.pending_overlap = None;
    ui.offline_log_open = true;
}

/// Opens the Offline Activity Sheet prefilled in edit mode for an existing manual offline segment.
pub fn open_offline_log_edit_sheet(blk: &TimelineBlock, ui: &mut PanelUiState) {
    ui.close_cat_picker();
    ui.close_inline_editors();
    ui.pinned_timeline_idx = None;
    ui.offline_log_edit_orig = Some((blk.start_unix, blk.end_unix));
    ui.offline_log_start_sod = blk.start_sod.min(86_100);
    ui.offline_log_end_sod = blk.end_sod.clamp(ui.offline_log_start_sod + 300, 86_400);
    ui.offline_log_title = if !blk.title_sample.trim().is_empty() {
        blk.title_sample.clone()
    } else {
        blk.app_name.clone()
    };
    ui.offline_log_cat = blk.category;
    ui.offline_log_cat_id = blk
        .category_id
        .clone()
        .or_else(|| Some(blk.category.builtin_id().to_string()));
    ui.offline_log_project = blk.project.clone().unwrap_or_default();
    ui.pending_overlap = None;
    ui.offline_log_open = true;
}

fn make_seeded_redactor(
    snapshot: &DashboardSnapshot,
    scope: PeriodScope,
    privacy_mode: bool,
) -> Redactor {
    let mut redactor = Redactor::new(privacy_mode, snapshot.config.language);
    if privacy_mode {
        if let Some(p) = active_period(snapshot, scope) {
            let p_names: Vec<&str> = p.projects.iter().map(|x| x.name.as_str()).collect();
            redactor.seed_projects(p_names);
        }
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

fn compute_timeline_window(day: &DaySummary, full_24h: bool) -> (u32, u32) {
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

fn pct_u8(part: u32, total: u32) -> u8 {
    if total == 0 {
        return 0;
    }
    ((part as u64 * 100 + total as u64 / 2) / total as u64).min(100) as u8
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    body: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    icon_cache: &mut AppIconCache,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let bw = (body.right - body.left).max(320.0);
    let bh = (body.bottom - body.top).max(260.0);

    let kpi_h = if bh < 500.0 { 70.0 } else { 74.0 };
    let ribbon_h = if bh < 500.0 { 108.0 } else { 118.0 };
    let kpi_rect = rect_f(body.left, body.top, bw, kpi_h);

    let is_en = snapshot.config.language.is_en();
    let mut redactor = make_seeded_redactor(snapshot, ui.period_scope, privacy_mode);

    // --- Week / Month / Custom Aggregated Rollup Mode (`日 · 周 · 月 · 区间` toggle) ---
    if ui.period_scope != PeriodScope::Day {
        ui.timeline_ribbon_rect = None;
        POPOVER_CAT_ANCHOR.with(|a| *a.borrow_mut() = None);
        POPOVER_SEG_CAT_ANCHOR.with(|a| *a.borrow_mut() = None);
        POPOVER_SEG_PROJ_ANCHOR.with(|a| *a.borrow_mut() = None);

        let empty_period = PeriodSummary {
            scope: ui.period_scope,
            ..PeriodSummary::default()
        };
        let period = active_period(snapshot, ui.period_scope).unwrap_or(&empty_period);

        // Band A: Open-Canvas Editorial Period Metrics
        let kpi_tip = draw_period_kpi_strip(
            factories,
            rt,
            fonts,
            theme,
            kpi_rect,
            snapshot,
            period,
            snapshot.config.collector.deep_focus_min_secs,
            &mut redactor,
            ui,
            hits,
        );

        let mut next_y = kpi_rect.bottom + 8.0;
        if ui.period_scope == PeriodScope::Custom {
            let ctrl_r = rect_f(body.left, next_y, bw, 28.0);
            draw_custom_range_controls(factories, rt, fonts, theme, ctrl_r, snapshot, ui, hits);
            next_y = ctrl_r.bottom + 8.0;
        }

        let ribbon_rect = rect_f(body.left, next_y, bw, ribbon_h);
        let bottom_y = ribbon_rect.bottom + GUTTER;
        let bottom_h = (body.bottom - bottom_y).max(150.0);

        // Band B: Daily Stacked Bars (click any bar -> JumpToDate!)
        let bar_tip = draw_period_bars_card(
            rt,
            fonts,
            theme,
            ribbon_rect,
            period,
            is_en,
            ui,
            hits,
        );

        // Band C: Dual-Column Project & App Breakdown Cards
        let left_w = ((bw - GUTTER) * 0.5).floor();
        let right_w = bw - GUTTER - left_w;
        let proj_rect = rect_f(body.left, bottom_y, left_w, bottom_h);
        let app_rect = rect_f(proj_rect.right + GUTTER, bottom_y, right_w, bottom_h);

        let proj_tip = draw_projects_card(
            factories,
            rt,
            fonts,
            theme,
            proj_rect,
            &period.projects,
            &snapshot.rules,
            &mut redactor,
            is_en,
            ui,
            hits,
        );
        let app_tip = draw_apps_card(
            factories,
            rt,
            fonts,
            theme,
            app_rect,
            &period.apps,
            None,
            &snapshot.app_paths,
            &snapshot.rules,
            snapshot,
            privacy_mode,
            icon_cache,
            &mut redactor,
            ui,
            hits,
        );

        if ui.cat_picker.is_none()
            && ui.proj_picker.is_none()
            && !ui.focus_popover_open
            && !ui.has_blocking_modal()
        {
            if let Some(tip) = kpi_tip.or(bar_tip).or(proj_tip).or(app_tip) {
                draw_tooltip_card_measured(
                    factories,
                    rt,
                    fonts,
                    theme,
                    tip.anchor_x,
                    tip.anchor_y,
                    body,
                    &tip.lines,
                );
            }
        }
        return;
    }

    // --- Single-Day Precision View ---
    POPOVER_CAT_ANCHOR.with(|a| *a.borrow_mut() = None);
    POPOVER_SEG_CAT_ANCHOR.with(|a| *a.borrow_mut() = None);
    POPOVER_SEG_PROJ_ANCHOR.with(|a| *a.borrow_mut() = None);

    // Band A: Open-Canvas Editorial Hero Strip
    let kpi_tip = draw_kpi_strip(
        factories,
        rt,
        fonts,
        theme,
        kpi_rect,
        snapshot,
        &snapshot.day,
        snapshot.config.collector.deep_focus_min_secs,
        &mut redactor,
        ui,
        hits,
    );

    let mut cur_y = kpi_rect.bottom + 6.0;

    // Band A2: Compact Single-Line Review Insight & Focus Sessions Strip
    if snapshot.day.active_secs > 0 || snapshot.day.focus_sessions.completed_rounds > 0 {
        let insight_r = rect_f(body.left, cur_y, bw, 24.0);
        draw_today_insight_strip(factories, rt, fonts, theme, insight_r, snapshot, &mut redactor);
        cur_y = insight_r.bottom + 6.0;
    }

    // Optional whisper-quiet single-line AFK return backfill prompt (0 px when absent)
    let afk_span = active_afk_return_span(snapshot, ui);
    if let Some((s_unix, e_unix, s_sod, e_sod)) = afk_span {
        let bar_r = rect_f(body.left, cur_y, bw, 28.0);
        draw_afk_return_banner(
            factories,
            rt,
            fonts,
            theme,
            bar_r,
            e_unix.saturating_sub(s_unix).clamp(0, u32::MAX as i64) as u32,
            s_sod,
            e_sod,
            is_en,
            ui,
            hits,
        );
        cur_y = bar_r.bottom + 6.0;
    }

    let ribbon_rect = rect_f(body.left, cur_y, bw, ribbon_h);
    let bottom_y = ribbon_rect.bottom + GUTTER;
    let bottom_h = (body.bottom - bottom_y).max(140.0);

    // Band B: Full-Day Precision Timeline Ribbon (+ drag-to-measure drafting calipers!)
    let (scrubber, drag_tip) = draw_timeline_ribbon(
        factories,
        rt,
        fonts,
        theme,
        ribbon_rect,
        snapshot,
        &mut redactor,
        ui,
        hits,
    );

    // Band C: Live Empty Ready Card | Historical Empty Guidance Card | Dual Project/App Cards
    let is_empty_day = snapshot.day.active_secs == 0 && snapshot.day.timeline.is_empty();
    let is_live_empty = is_empty_day
        && !snapshot.is_demo
        && snapshot.date == Local::now().date_naive().to_string();
    let mut proj_tip = None;
    let mut app_tip = None;
    if is_live_empty {
        draw_ready_empty_card(
            factories,
            rt,
            fonts,
            theme,
            rect_f(body.left, bottom_y, bw, bottom_h),
            snapshot,
            privacy_mode,
            &mut redactor,
            ui,
            hits,
        );
    } else if is_empty_day {
        draw_historical_empty_card(
            rt,
            fonts,
            theme,
            rect_f(body.left, bottom_y, bw, bottom_h),
            snapshot,
            ui,
            hits,
        );
    } else {
        let left_w = ((bw - GUTTER) * 0.5).floor();
        let right_w = bw - GUTTER - left_w;
        let proj_rect = rect_f(body.left, bottom_y, left_w, bottom_h);
        let app_rect = rect_f(proj_rect.right + GUTTER, bottom_y, right_w, bottom_h);

        proj_tip = draw_projects_card(
            factories,
            rt,
            fonts,
            theme,
            proj_rect,
            &snapshot.day.projects,
            &snapshot.rules,
            &mut redactor,
            is_en,
            ui,
            hits,
        );
        app_tip = draw_apps_card(
            factories,
            rt,
            fonts,
            theme,
            app_rect,
            &snapshot.day.apps,
            Some(&snapshot.day),
            &snapshot.app_paths,
            &snapshot.rules,
            snapshot,
            privacy_mode,
            icon_cache,
            &mut redactor,
            ui,
            hits,
        );
    }

    // Topmost Floating Popovers (suppressed while modal Category/Project Picker, Focus Popover, or sheet is open)
    if ui.cat_picker.is_none()
        && ui.proj_picker.is_none()
        && !ui.focus_popover_open
        && !ui.has_blocking_modal()
    {
        if let Some(tip) = drag_tip {
            draw_tooltip_card_measured(
                factories,
                rt,
                fonts,
                theme,
                tip.anchor_x,
                tip.anchor_y,
                body,
                &tip.lines,
            );
        } else if let Some(ov) = scrubber {
            if let Some(blk) = snapshot.day.timeline.get(ov.block_idx) {
                let is_pinned = ui.pinned_timeline_idx == Some(ov.block_idx);
                draw_scrubber_overlay(
                    factories,
                    rt,
                    fonts,
                    theme,
                    body,
                    &snapshot.rules,
                    blk,
                    ov,
                    is_pinned,
                    is_en,
                    &mut redactor,
                    ui,
                    hits,
                );
            }
        } else if let Some(tip) = kpi_tip.or(proj_tip).or(app_tip) {
            draw_tooltip_card_measured(
                factories,
                rt,
                fonts,
                theme,
                tip.anchor_x,
                tip.anchor_y,
                body,
                &tip.lines,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_today_insight_strip(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    redactor: &mut Redactor,
) {
    let insight = build_today_insight(
        &snapshot.day,
        &snapshot.rhythm,
        snapshot.period_week.as_ref(),
        snapshot.config.language,
        redactor,
    );
    fill_round_rect(rt, r, 6.0, theme.surface_subtle);
    stroke_round_rect(rt, r, 6.0, theme.border.with_alpha(0.75), 0.8);

    let cy = r.top + (r.bottom - r.top) * 0.5;
    let dot_col = if insight.is_positive {
        theme.accent
    } else {
        theme.amber
    };
    fill_circle(rt, r.left + 11.0, cy, 3.0, dot_col);

    let is_en = snapshot.config.language.is_en();
    let mut right_limit = r.right - 10.0;
    let fs = &snapshot.day.focus_sessions;
    if fs.completed_rounds > 0 {
        let badge_txt = if fs.total_distractions > 0 {
            if is_en {
                format!("{} sprints · {} distract", fs.completed_rounds, fs.total_distractions)
            } else {
                format!(
                    "专注 {} 轮 · 分心 {} 次",
                    fs.completed_rounds, fs.total_distractions
                )
            }
        } else if is_en {
            format!("{} sprints · 0 distract", fs.completed_rounds)
        } else {
            format!("专注 {} 轮 · 零分心", fs.completed_rounds)
        };
        let bw = (factories.measure_text_width(&badge_txt, &fonts.ui_micro) + 14.0).clamp(88.0, 168.0);
        let br = rect_f(right_limit - bw, r.top + 3.0, bw, 18.0);
        draw_pill_badge(
            rt,
            fonts,
            br,
            &badge_txt,
            theme.accent_soft,
            theme.accent,
            Some(theme.accent.with_alpha(0.4)),
        );
        right_limit = br.left - 8.0;
    }

    let text_x = r.left + 20.0;
    let text_w = (right_limit - text_x).max(120.0);
    draw_text(
        rt,
        &insight.headline,
        &fonts.ui_small,
        rect_f(text_x, r.top, text_w, r.bottom - r.top),
        theme.sub,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_custom_range_controls(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    fill_round_rect(rt, r, 7.0, theme.surface_subtle);
    stroke_round_rect(rt, r, 7.0, theme.border, 0.8);

    let start_s = ui
        .custom_range_start
        .as_deref()
        .or_else(|| snapshot.period_custom.as_ref().map(|p| p.start_date.as_str()))
        .unwrap_or(&snapshot.date);
    let end_s = ui
        .custom_range_end
        .as_deref()
        .or_else(|| snapshot.period_custom.as_ref().map(|p| p.end_date.as_str()))
        .unwrap_or(&snapshot.date);
    let span_days = match (
        NaiveDate::parse_from_str(start_s, "%Y-%m-%d"),
        NaiveDate::parse_from_str(end_s, "%Y-%m-%d"),
    ) {
        (Ok(s), Ok(e)) => (e.signed_duration_since(s).num_days().max(0) + 1) as u32,
        _ => 14,
    };

    let is_en = snapshot.config.language.is_en();
    // Left quick presets: `近 7 天 | 近 14 天 | 近 30 天` / `Last 7d | Last 14d | Last 30d`
    let mut px = r.left + 8.0;
    let py = r.top + 3.0;
    for (days, lbl) in [
        (7u32, tr(is_en, "近 7 天", "Last 7d")),
        (14, tr(is_en, "近 14 天", "Last 14d")),
        (30, tr(is_en, "近 30 天", "Last 30d")),
    ] {
        let pw = (factories.measure_text_width(lbl, &fonts.ui_micro) + 14.0).max(52.0);
        let pr = rect_f(px, py, pw, 22.0);
        let act = span_days == days;
        let hov = ui.is_hovered(&pr);
        draw_pill_badge(
            rt,
            fonts,
            pr,
            lbl,
            if act {
                theme.accent_soft
            } else if hov {
                theme.hover
            } else {
                theme.surface
            },
            if act { theme.accent } else { theme.sub },
            Some(if act {
                theme.accent.with_alpha(0.5)
            } else {
                theme.border
            }),
        );
        hits.push(pr, HitId::CustomRangePreset(days));
        px += pw + 6.0;
    }

    // Right start/end date steppers: `< YYYY-MM-DD >  –  < YYYY-MM-DD >`
    let step_btn = |rt: &ID2D1RenderTarget, br: D2D_RECT_F, txt: &str, hov: bool| {
        fill_round_rect(rt, br, 4.0, if hov { theme.hover } else { theme.surface });
        stroke_round_rect(rt, br, 4.0, theme.border, 0.8);
        draw_text(rt, txt, &fonts.mono_small_center, br, if hov { theme.text } else { theme.sub });
    };
    let mut rx = r.right - 8.0;
    let e_next = rect_f(rx - 20.0, py, 20.0, 22.0);
    rx = e_next.left - 2.0;
    let e_lbl = rect_f(rx - 76.0, py, 76.0, 22.0);
    rx = e_lbl.left - 2.0;
    let e_prev = rect_f(rx - 20.0, py, 20.0, 22.0);
    rx = e_prev.left - 14.0;
    let dash_r = rect_f(rx, py, 12.0, 22.0);
    rx = dash_r.left - 2.0;
    let s_next = rect_f(rx - 20.0, py, 20.0, 22.0);
    rx = s_next.left - 2.0;
    let s_lbl = rect_f(rx - 76.0, py, 76.0, 22.0);
    rx = s_lbl.left - 2.0;
    let s_prev = rect_f(rx - 20.0, py, 20.0, 22.0);

    step_btn(rt, s_prev, "‹", ui.is_hovered(&s_prev));
    draw_text(rt, start_s, &fonts.mono_small_center, s_lbl, theme.text);
    step_btn(rt, s_next, "›", ui.is_hovered(&s_next));
    draw_text(rt, "–", &fonts.mono_small_center, dash_r, theme.muted);
    step_btn(rt, e_prev, "‹", ui.is_hovered(&e_prev));
    draw_text(rt, end_s, &fonts.mono_small_center, e_lbl, theme.text);
    step_btn(rt, e_next, "›", ui.is_hovered(&e_next));

    hits.push(s_prev, HitId::CustomRangeStartDelta(-1));
    hits.push(s_next, HitId::CustomRangeStartDelta(1));
    hits.push(e_prev, HitId::CustomRangeEndDelta(-1));
    hits.push(e_next, HitId::CustomRangeEndDelta(1));
}

/// Calm single-card empty state for historical dates with zero tracked activity (#5.#11).
fn draw_historical_empty_card(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    draw_card(rt, r, 10.0, theme);
    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let ch = r.bottom - r.top;
    let mid_y = r.top + (ch - 96.0).max(20.0) * 0.44;

    let wd = fmt_weekday(&snapshot.date, is_en);
    let title = if is_en {
        if wd.is_empty() {
            format!("No tracked activity on {}", snapshot.date)
        } else {
            format!("{} · {wd} — No tracked activity", snapshot.date)
        }
    } else if wd.is_empty() {
        format!("{} 暂无活动记录", snapshot.date)
    } else {
        format!("{} · {wd} 暂无活动记录", snapshot.date)
    };
    draw_text(
        rt,
        &title,
        &fonts.ui_section,
        rect_f(r.left + 24.0, mid_y, cw - 48.0, 24.0),
        theme.text,
    );
    draw_text(
        rt,
        tr(
            is_en,
            "该日未运行后台记录，或主要为线下会议、纸质阅读等脱离屏幕的工作。",
            "Background tracking wasn't active on this date, or your work was offline (meetings, reading, whiteboard).",
        ),
        &fonts.ui_small,
        rect_f(r.left + 24.0, mid_y + 28.0, cw - 48.0, 20.0),
        theme.muted,
    );

    let btn_y = mid_y + 62.0;
    let log_w = if is_en { 134.0 } else { 126.0 };
    let today_w = if is_en { 128.0 } else { 112.0 };
    let log_r = rect_f(r.left + 24.0, btn_y, log_w, 30.0);
    let today_r = rect_f(log_r.right + 10.0, btn_y, today_w, 30.0);
    draw_primary_button(
        rt,
        fonts,
        theme,
        log_r,
        tr(is_en, "+ 补录离线活动", "+ Log Offline"),
        ui.is_hovered(&log_r),
    );
    draw_secondary_button(
        rt,
        fonts,
        theme,
        today_r,
        tr(is_en, "回到今日 (T)", "Back to Today (T)"),
        ui.is_hovered(&today_r),
    );
    hits.push(log_r, HitId::ToggleOfflineLog);
    hits.push(today_r, HitId::EmptyJumpToday);

    if !snapshot.is_demo {
        let demo_w = if is_en { 128.0 } else { 116.0 };
        let demo_r = rect_f(today_r.right + 10.0, btn_y, demo_w, 30.0);
        draw_secondary_button(
            rt,
            fonts,
            theme,
            demo_r,
            tr(is_en, "查看演示数据 ›", "Try Demo Data ›"),
            ui.is_hovered(&demo_r),
        );
        hits.push(demo_r, HitId::EmptyOpenDemo);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_afk_return_banner(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    dur_secs: u32,
    start_sod: u32,
    end_sod: u32,
    is_en: bool,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    fill_round_rect(rt, r, 7.0, theme.amber_soft.with_alpha(if theme.is_dark { 0.48 } else { 0.55 }));
    stroke_round_rect(rt, r, 7.0, theme.amber.with_alpha(0.45), 0.9);
    fill_circle(rt, r.left + 14.0, r.top + (r.bottom - r.top) * 0.5, 3.0, theme.amber);

    let msg = if is_en {
        format!(
            "Away for {} ({}) · Log as an offline session?",
            fmt_duration(dur_secs),
            fmt_sod_range(start_sod, end_sod)
        )
    } else {
        format!(
            "刚才离开 {}（{}）· 要补录为离线活动吗？",
            fmt_duration(dur_secs),
            fmt_sod_range(start_sod, end_sod)
        )
    };
    let close_r = rect_f(r.right - 28.0, r.top + 4.0, 22.0, 22.0);
    let log_lbl = tr(is_en, "+ 补录", "+ Log Offline");
    let log_w = (factories.measure_text_width(log_lbl, &fonts.ui_micro) + 16.0).max(52.0);
    let log_r = rect_f(close_r.left - 6.0 - log_w, r.top + 4.0, log_w, 22.0);

    draw_text(
        rt,
        &msg,
        &fonts.ui_small,
        rect_f(r.left + 24.0, r.top, (log_r.left - 10.0 - (r.left + 24.0)).max(120.0), r.bottom - r.top),
        theme.text,
    );

    let log_hov = ui.is_hovered(&log_r);
    draw_pill_badge(
        rt,
        fonts,
        log_r,
        log_lbl,
        if log_hov { theme.accent } else { theme.accent_soft },
        if log_hov {
            if theme.is_dark { ColorF::rgb(12, 18, 16) } else { ColorF::rgb(255, 255, 255) }
        } else {
            theme.accent
        },
        Some(theme.accent.with_alpha(0.55)),
    );
    hits.push(log_r, HitId::AfkReturnLog);

    let close_hov = ui.is_hovered(&close_r);
    if close_hov {
        fill_round_rect(rt, close_r, 5.0, theme.hover);
    }
    draw_text(
        rt,
        "×",
        &fonts.ui_small_center,
        close_r,
        if close_hov { theme.text } else { theme.muted },
    );
    hits.push(close_r, HitId::AfkReturnDismiss);
}

/// Shared right-aligned quiet controls on the open hero strip: borderless `日 · 周 · 月 · 区间`
/// scope selector + live daemon countdown controls or `▶ 专注 {m}m ▾` quick-start split pill.
fn draw_hero_right_controls(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    // Top row: borderless `日  周  月  区间` / `Day  Week  Month  Range` text selector right-aligned
    let scopes = if is_en {
        [
            (PeriodScope::Day, "Day", 32.0_f32),
            (PeriodScope::Week, "Week", 40.0_f32),
            (PeriodScope::Month, "Month", 44.0_f32),
            (PeriodScope::Custom, "Range", 44.0_f32),
        ]
    } else {
        [
            (PeriodScope::Day, "日", 24.0_f32),
            (PeriodScope::Week, "周", 24.0_f32),
            (PeriodScope::Month, "月", 24.0_f32),
            (PeriodScope::Custom, "区间", 34.0_f32),
        ]
    };
    let gap = 3.0;
    let total_w: f32 = scopes.iter().map(|s| s.2).sum::<f32>() + gap * (scopes.len() - 1) as f32;
    let mut sx = r.right - total_w;
    let sy = r.top + 3.0;
    for (scope, lbl, item_w) in scopes {
        let sr = rect_f(sx, sy, item_w, 23.0);
        let act = ui.period_scope == scope;
        let hov = ui.is_hovered(&sr);
        if hov && !act {
            fill_round_rect(rt, sr, 5.0, theme.text.with_alpha(0.04));
        }
        draw_text(
            rt,
            lbl,
            if act { &fonts.ui_tab_active } else { &fonts.ui_small_center },
            sr,
            if act {
                theme.text
            } else if hov {
                theme.sub
            } else {
                theme.muted
            },
        );
        if act {
            let line_w = (item_w - 8.0).max(12.0);
            fill_round_rect(
                rt,
                rect_f(sx + (item_w - line_w) * 0.5, sr.bottom - 2.0, line_w, 2.0),
                1.0,
                theme.accent,
            );
        }
        hits.push(sr, HitId::PeriodScope(scope));
        sx += item_w + gap;
    }

    // Bottom row: live daemon countdown controller OR split `▶ 专注 {mins}m | ▾` launcher
    let btn_y = r.top + 36.0;
    let btn_h = 28.0;
    if let Some((phase, rem_secs, _tot_secs, _dist)) = active_daemon_timer(snapshot) {
        let stop_r = rect_f(r.right - 22.0, btn_y, 22.0, btn_h);
        let stop_hov = ui.is_hovered(&stop_r);
        fill_round_rect(
            rt,
            stop_r,
            6.0,
            if stop_hov { theme.danger_soft } else { theme.surface_subtle },
        );
        stroke_round_rect(rt, stop_r, 6.0, theme.border, 0.8);
        draw_text(
            rt,
            "×",
            &fonts.ui_small_center,
            stop_r,
            if stop_hov { theme.danger } else { theme.sub },
        );
        hits.push(stop_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::Stop));

        let (mid_lbl, mid_cmd) = match phase {
            FocusTimerPhase::Focusing => (
                Some(tr(is_en, "暂停", "Pause")),
                Some(FocusTimerIpcCmd::TogglePause),
            ),
            FocusTimerPhase::Paused => (
                Some(tr(is_en, "继续", "Resume")),
                Some(FocusTimerIpcCmd::TogglePause),
            ),
            FocusTimerPhase::FocusDone => (Some("+5m"), Some(FocusTimerIpcCmd::ExtendFocus(5))),
            FocusTimerPhase::Breaking | FocusTimerPhase::Idle => (None, None),
        };
        let mut right_edge = stop_r.left - 4.0;
        if let (Some(lbl), Some(cmd)) = (mid_lbl, mid_cmd) {
            let mw = if is_en && cmd == FocusTimerIpcCmd::TogglePause {
                48.0
            } else {
                38.0
            };
            let mid_r = rect_f(right_edge - mw, btn_y, mw, btn_h);
            let hov = ui.is_hovered(&mid_r);
            fill_round_rect(rt, mid_r, 6.0, if hov { theme.hover } else { theme.surface_subtle });
            stroke_round_rect(rt, mid_r, 6.0, theme.border, 0.8);
            draw_text(rt, lbl, &fonts.ui_micro_center, mid_r, theme.text);
            hits.push(mid_r, HitId::FocusTimerCmd(cmd));
            right_edge = mid_r.left - 4.0;
        }

        let (pill_txt, pill_bg, pill_fg) = match phase {
            FocusTimerPhase::Focusing => (
                fmt_countdown_mmss(rem_secs),
                theme.accent_soft,
                theme.accent,
            ),
            FocusTimerPhase::Paused => (
                if is_en {
                    format!("Paused {}", fmt_countdown_mmss(rem_secs))
                } else {
                    format!("暂停 {}", fmt_countdown_mmss(rem_secs))
                },
                theme.amber_soft,
                theme.amber_text,
            ),
            FocusTimerPhase::Breaking => (
                if is_en {
                    format!("Break {}", fmt_countdown_mmss(rem_secs))
                } else {
                    format!("休息 {}", fmt_countdown_mmss(rem_secs))
                },
                theme.accent_soft,
                theme.accent,
            ),
            FocusTimerPhase::FocusDone => (
                tr(is_en, "专注完成", "Sprint Done").to_string(),
                theme.accent_soft,
                theme.accent,
            ),
            FocusTimerPhase::Idle => (String::new(), theme.accent_soft, theme.accent),
        };
        let pw = (factories.measure_text_width(&pill_txt, &fonts.mono_small) + 18.0).clamp(58.0, 108.0);
        let pill_r = rect_f(right_edge - pw, btn_y, pw, btn_h);
        fill_round_rect(rt, pill_r, 6.0, pill_bg);
        stroke_round_rect(rt, pill_r, 6.0, pill_fg.with_alpha(0.45), 0.9);
        draw_text(rt, &pill_txt, &fonts.mono_small_center, pill_r, pill_fg);
        FOCUS_BTN_ANCHOR.with(|a| *a.borrow_mut() = Some(rect_f(pill_r.left, btn_y, r.right - pill_r.left, btn_h)));
        hits.push(pill_r, HitId::ToggleFocusPopover);
    } else {
        let quick_mins = snapshot.config.hotkeys.quick_focus_mins.clamp(1, 180);
        let caret_w = 22.0;
        let main_w = if is_en { 96.0 } else { 90.0 };
        let total_btn_w = main_w + caret_w;
        let full_r = rect_f(r.right - total_btn_w, btn_y, total_btn_w, btn_h);
        let main_r = rect_f(full_r.left, btn_y, main_w, btn_h);
        let caret_r = rect_f(main_r.right, btn_y, caret_w, btn_h);
        let main_hov = ui.is_hovered(&main_r);
        let caret_hov = ui.is_hovered(&caret_r) || ui.focus_popover_open;

        fill_round_rect(
            rt,
            full_r,
            7.0,
            if main_hov || caret_hov {
                theme.accent.with_alpha(if theme.is_dark { 0.26 } else { 0.18 })
            } else {
                theme.accent_soft
            },
        );
        stroke_round_rect(rt, full_r, 7.0, theme.accent.with_alpha(0.32), 0.8);
        draw_line(
            rt,
            snap_half(main_r.right),
            btn_y + 5.0,
            snap_half(main_r.right),
            btn_y + btn_h - 5.0,
            theme.accent.with_alpha(0.30),
            1.0,
        );
        draw_play_icon(factories, rt, main_r.left + 13.0, btn_y + btn_h * 0.5, theme.accent);
        let focus_lbl = if is_en {
            format!("Focus {quick_mins}m")
        } else {
            format!("专注 {quick_mins}m")
        };
        draw_text(
            rt,
            &focus_lbl,
            &fonts.ui_small_center,
            rect_f(main_r.left + 20.0, btn_y, main_w - 22.0, btn_h),
            theme.accent,
        );
        draw_text(rt, "▾", &fonts.ui_micro_center, caret_r, theme.accent);

        FOCUS_BTN_ANCHOR.with(|a| *a.borrow_mut() = Some(full_r));
        hits.push(main_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(quick_mins)));
        hits.push(caret_r, HitId::ToggleFocusPopover);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_period_kpi_strip(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    period: &PeriodSummary,
    deep_focus_min_secs: u32,
    redactor: &mut Redactor,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) -> Option<RowTooltip> {
    let is_en = snapshot.config.language.is_en();
    let deep_min_mins = deep_focus_min_secs.max(60).div_ceil(60);
    let grace_secs = snapshot.config.collector.deep_focus_grace_secs;
    // Open-canvas borderless editorial typography (NO boxed card walls or vertical dividers)
    let right_reserve = if is_en { 176.0 } else { 160.0 };
    let x0 = r.left + 2.0;
    let col_step = (((r.right - r.left) - right_reserve) / 3.0).clamp(155.0, 244.0);
    let x1 = x0 + col_step;
    let x2 = x1 + col_step;

    let lbl_y = r.top + 2.0;
    let val_y = r.top + 19.0;
    let sub_y = r.top + 53.0;

    // Metric 1: Period Active Total
    let lbl1 = match period.scope {
        PeriodScope::Week => tr(is_en, "该周活跃", "This Week"),
        PeriodScope::Month => tr(is_en, "该月活跃", "This Month"),
        PeriodScope::Custom => tr(is_en, "区间活跃", "Range Active"),
        PeriodScope::Day => tr(is_en, "周期活跃", "Active"),
    };
    draw_text(rt, lbl1, &fonts.ui_small, rect_f(x0, lbl_y, col_step - 14.0, 16.0), theme.muted);
    draw_text(
        rt,
        &fmt_duration(period.active_secs),
        &fonts.mono_hero,
        rect_f(x0, val_y, col_step - 14.0, 32.0),
        if period.active_secs > 0 { theme.text } else { theme.muted },
    );
    let sub1 = if period.days_count > 0 {
        if is_en {
            format!("Active {} / {}d", period.active_days, period.days_count)
        } else {
            format!("活跃 {} / {} 天", period.active_days, period.days_count)
        }
    } else {
        tr(is_en, "暂无记录", "No records yet").to_string()
    };
    draw_text(rt, &sub1, &fonts.ui_small, rect_f(x0, sub_y, col_step - 14.0, 16.0), theme.sub);

    // Metric 2: Period Deep Focus (emerald + delta vs previous equivalent period)
    let m2_hit = rect_f(x1 - 4.0, lbl_y - 2.0, col_step - 8.0, (sub_y + 18.0) - (lbl_y - 2.0));
    let m2_hov = !ui.has_blocking_modal() && ui.is_hovered(&m2_hit);
    if m2_hov {
        fill_round_rect(rt, m2_hit, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "深度专注  ⓘ", "Deep Focus  ⓘ"),
        &fonts.ui_small,
        rect_f(x1, lbl_y, col_step - 14.0, 16.0),
        if m2_hov { theme.accent } else { theme.muted },
    );
    draw_text(
        rt,
        &fmt_duration(period.deep_focus_secs),
        &fonts.mono_hero,
        rect_f(x1, val_y, col_step - 14.0, 32.0),
        if period.deep_focus_secs > 0 { theme.accent } else { theme.muted },
    );
    let deep_pct = pct_u8(period.deep_focus_secs, period.active_secs);
    let avg_deep = period.deep_focus_secs / period.active_days.max(1);
    let sub2 = if period.active_secs > 0 {
        if let Some(prev_deep) = period.prev_period_deep_secs {
            let diff = period.deep_focus_secs as i64 - prev_deep as i64;
            if diff == 0 {
                if is_en {
                    format!("{deep_pct}% share · flat vs prev")
                } else {
                    format!("占活跃 {deep_pct}% · 持平上期")
                }
            } else {
                let sign = if diff > 0 { "+" } else { "-" };
                if is_en {
                    format!(
                        "{deep_pct}% share · {sign}{} vs prev",
                        fmt_duration(diff.unsigned_abs() as u32)
                    )
                } else {
                    format!(
                        "占活跃 {deep_pct}% · 较上期 {sign}{}",
                        fmt_duration(diff.unsigned_abs() as u32)
                    )
                }
            }
        } else if is_en {
            format!("{deep_pct}% share · Avg {}", fmt_duration(avg_deep))
        } else {
            format!("占活跃 {}% · 日均 {}", deep_pct, fmt_duration(avg_deep))
        }
    } else if is_en {
        format!("Blocks ≥{deep_min_mins}m count as deep")
    } else {
        format!("单段 ≥{deep_min_mins}m 计入深度")
    };
    draw_text(rt, &sub2, &fonts.ui_small, rect_f(x1, sub_y, col_step - 14.0, 16.0), theme.sub);

    // Metric 3: Longest Continuous Deep Block
    let c3_w = (r.right - right_reserve - x2).max(120.0);
    let m3_hit = rect_f(x2 - 4.0, lbl_y - 2.0, c3_w + 4.0, (sub_y + 18.0) - (lbl_y - 2.0));
    let m3_hov = !ui.has_blocking_modal() && ui.is_hovered(&m3_hit);
    if m3_hov {
        fill_round_rect(rt, m3_hit, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "最长连续", "Longest Block"),
        &fonts.ui_small,
        rect_f(x2, lbl_y, c3_w, 16.0),
        if m3_hov { theme.accent } else { theme.muted },
    );
    let (longest_secs, longest_sub) = match &period.longest_deep_block {
        Some(b) => {
            let date_part = period
                .longest_deep_date
                .as_deref()
                .map(|d| d.get(5..).unwrap_or(d))
                .unwrap_or("");
            let proj_part = b
                .primary_project
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|p| format!(" · {}", redactor.project(p)))
                .unwrap_or_else(|| format!(" · {}", fmt_sod_range(b.start_sod, b.end_sod)));
            (b.focus_secs, format!("{date_part}{proj_part}"))
        }
        None => (
            0,
            if is_en {
                format!("No ≥{deep_min_mins}m block · hover for rules")
            } else {
                format!("暂无 ≥{deep_min_mins}m 段 · 悬停看规则")
            },
        ),
    };
    let longest_val = if longest_secs > 0 {
        fmt_duration_badge(longest_secs)
    } else {
        "—".to_string()
    };
    draw_text(
        rt,
        &longest_val,
        &fonts.mono_hero,
        rect_f(x2, val_y, c3_w, 32.0),
        if longest_secs > 0 { theme.text } else { theme.muted },
    );
    draw_text(rt, &longest_sub, &fonts.mono_small, rect_f(x2, sub_y, c3_w, 16.0), theme.sub);

    draw_hero_right_controls(factories, rt, fonts, theme, r, snapshot, ui, hits);

    if m2_hov || m3_hov {
        let anchor_x = if m3_hov { x2 + c3_w * 0.45 } else { x1 + (col_step - 14.0) * 0.45 };
        Some(RowTooltip {
            anchor_x,
            anchor_y: sub_y + 18.0,
            lines: build_deep_focus_rule_tooltip_lines(
                deep_min_mins,
                grace_secs,
                period.deep_focus_secs,
                None,
                None,
                is_en,
            ),
        })
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_period_bars_card(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    period: &PeriodSummary,
    is_en: bool,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) -> Option<RowTooltip> {
    draw_card(rt, r, 10.0, theme);
    PERIOD_BAR_DATES.with(|v| {
        let mut b = v.borrow_mut();
        b.clear();
        for bar in &period.daily_bars {
            b.push(bar.date.clone());
        }
    });

    let cw = r.right - r.left;
    let hy = r.top + 9.0;
    let title = match period.scope {
        PeriodScope::Week => tr(is_en, "该周每日专注分布", "Weekly Daily Focus"),
        PeriodScope::Month => tr(is_en, "该月每日专注分布", "Monthly Daily Focus"),
        PeriodScope::Day | PeriodScope::Custom => tr(is_en, "每日专注分布", "Daily Focus Breakdown"),
    };
    let title_w = if is_en { 164.0 } else { 130.0 };
    draw_text(rt, title, &fonts.ui_section, rect_f(r.left + 16.0, hy, title_w, 22.0), theme.text);

    if !period.start_date.is_empty() && !period.end_date.is_empty() && cw >= 620.0 {
        draw_text(
            rt,
            &format!("{} – {}", period.start_date, period.end_date),
            &fonts.mono_small,
            rect_f(r.left + 18.0 + title_w, hy + 2.0, 170.0, 18.0),
            theme.muted,
        );
    }

    // Symmetrical 3-dot legend right-aligned in card header
    let leg_y = hy + 4.0;
    let items: [(ColorF, &str, f32); 3] = if is_en {
        [
            (theme.accent, "Deep", 44.0),
            (theme.cat_engineering.with_alpha(0.65), "Normal", 54.0),
            (theme.danger, "Distract", 54.0),
        ]
    } else {
        [
            (theme.accent, "深度", 40.0),
            (theme.cat_engineering.with_alpha(0.65), "常规", 40.0),
            (theme.danger, "分心", 36.0),
        ]
    };
    let tot_leg_w: f32 = items.iter().map(|i| i.2).sum::<f32>() + 8.0;
    let mut lx = r.right - 16.0 - tot_leg_w;
    for (col, lbl, w_it) in items {
        fill_circle(rt, lx + 3.0, leg_y + 6.0, 3.0, col);
        draw_text(
            rt,
            lbl,
            &fonts.ui_micro,
            rect_f(lx + 9.0, leg_y, w_it - 9.0, 14.0),
            theme.sub,
        );
        lx += w_it + 4.0;
    }

    let plot = rect_f(
        r.left + 44.0,
        r.top + 39.0,
        (cw - 62.0).max(160.0),
        (r.bottom - (r.top + 39.0) - 24.0).max(52.0),
    );
    let pw = plot.right - plot.left;
    let ph = plot.bottom - plot.top;

    if period.daily_bars.is_empty() || period.active_secs == 0 {
        draw_inset_well(rt, plot, 6.0, theme);
        let empty_msg = match period.scope {
            PeriodScope::Week => tr(is_en, "该周暂无活动记录", "No activity tracked this week"),
            PeriodScope::Month => tr(is_en, "该月暂无活动记录", "No activity tracked this month"),
            PeriodScope::Day | PeriodScope::Custom => {
                tr(is_en, "暂无活动记录", "No activity tracked in this range")
            }
        };
        draw_text(rt, empty_msg, &fonts.ui_small_center, plot, theme.muted);
        return None;
    }

    let max_hrs = period
        .daily_bars
        .iter()
        .map(|b| b.active_secs as f32 / 3600.0)
        .fold(0.0_f32, f32::max);
    let y_max = if max_hrs <= 2.0 {
        2.0
    } else if max_hrs <= 4.0 {
        4.0
    } else if max_hrs <= 8.0 {
        8.0
    } else {
        (max_hrs / 2.0).ceil() * 2.0
    };

    for &(frac, hrs) in &[(0.0, 0.0), (0.5, y_max * 0.5), (1.0, y_max)] {
        let gy = snap_half(plot.bottom - frac * ph);
        draw_line(rt, plot.left, gy, plot.right, gy, theme.grid, 1.0);
        draw_text(
            rt,
            &format!("{:.0}h", hrs),
            &fonts.mono_small_right,
            rect_f(r.left + 8.0, gy - 7.0, 28.0, 14.0),
            theme.muted,
        );
    }

    let n = period.daily_bars.len();
    let slot_w = pw / n as f32;
    let is_month = n > 10;
    let bar_w = if is_month {
        (slot_w * 0.62).clamp(6.0, 18.0)
    } else {
        (slot_w * 0.38).clamp(20.0, 42.0)
    };

    let mut tip: Option<RowTooltip> = None;

    for (idx, bar) in period.daily_bars.iter().enumerate() {
        let slot_x = plot.left + idx as f32 * slot_w;
        let cx = slot_x + slot_w * 0.5;
        let slot_r = rect_f(slot_x + 1.0, plot.top, (slot_w - 2.0).max(4.0), ph + 18.0);
        let is_hov = ui.cat_picker.is_none() && ui.is_hovered(&slot_r);

        if is_hov {
            fill_round_rect(rt, slot_r, 4.0, theme.accent.with_alpha(0.08));
        }

        let bx = (cx - bar_w * 0.5).floor();
        let deep_s = bar.deep_secs.min(bar.active_secs);
        let dist_s = bar.distraction_secs.min(bar.active_secs.saturating_sub(deep_s));
        let norm_s = bar.active_secs.saturating_sub(deep_s).saturating_sub(dist_s);

        let deep_h = ((deep_s as f32 / 3600.0) / y_max * ph).min(ph);
        let norm_h = ((norm_s as f32 / 3600.0) / y_max * ph).min((ph - deep_h).max(0.0));
        let dist_h = ((dist_s as f32 / 3600.0) / y_max * ph)
            .min((ph - deep_h - norm_h).max(0.0));

        let mut cur_b = plot.bottom;
        let rad = if is_month { 2.0 } else { 3.0 };
        if deep_h >= 1.0 {
            let h_seg = deep_h.max(2.0);
            fill_round_rect(
                rt,
                rect_f(bx, cur_b - h_seg, bar_w, h_seg),
                if norm_h < 1.0 && dist_h < 1.0 { rad } else { 1.2 },
                theme.accent,
            );
            cur_b -= h_seg + 0.8;
        }
        if norm_h >= 1.0 {
            let h_seg = norm_h.max(2.0).min((cur_b - plot.top).max(0.0));
            if h_seg >= 1.0 {
                fill_round_rect(
                    rt,
                    rect_f(bx, cur_b - h_seg, bar_w, h_seg),
                    if dist_h < 1.0 { rad } else { 1.0 },
                    theme.cat_engineering.with_alpha(0.65),
                );
                cur_b -= h_seg + 0.8;
            }
        }
        if dist_h >= 1.0 {
            let h_seg = dist_h.max(2.0).min((cur_b - plot.top).max(0.0));
            if h_seg >= 1.0 {
                fill_round_rect(
                    rt,
                    rect_f(bx, cur_b - h_seg, bar_w, h_seg),
                    rad,
                    theme.danger,
                );
                cur_b -= h_seg;
            }
        }
        if bar.active_secs == 0 {
            fill_round_rect(
                rt,
                rect_f(bx, plot.bottom - 2.0, bar_w, 2.0),
                1.0,
                theme.grid,
            );
        }

        // Clean X-axis labels (every day in Week; 1 / 5 / 10 / 15 / 20 / 25 / last in Month without crowding 30 & 31)
        let show_lbl = if !is_month {
            true
        } else {
            idx == 0 || idx + 1 == n || ((idx + 1) % 5 == 0 && idx + 2 < n)
        };
        if show_lbl {
            let lbl_col = if bar.is_today {
                theme.accent
            } else if is_hov {
                theme.text
            } else {
                theme.muted
            };
            let x_lbl: &str = if is_en {
                match bar.label.as_str() {
                    "周一" => "Mon",
                    "周二" => "Tue",
                    "周三" => "Wed",
                    "周四" => "Thu",
                    "周五" => "Fri",
                    "周六" => "Sat",
                    "周日" => "Sun",
                    other => other,
                }
            } else {
                &bar.label
            };
            draw_text(
                rt,
                x_lbl,
                &fonts.mono_small_center,
                rect_f(cx - 16.0, plot.bottom + 5.0, 32.0, 14.0),
                lbl_col,
            );
        }

        if is_hov {
            let wd = fmt_weekday(&bar.date, is_en);
            let title_line = if wd.is_empty() {
                bar.date.clone()
            } else {
                format!("{} · {wd}", bar.date)
            };
            let dp = pct_u8(bar.deep_secs, bar.active_secs);
            let lines = if bar.active_secs > 0 {
                vec![
                    TooltipLine::title(title_line),
                    TooltipLine::mono(
                        if is_en {
                            format!(
                                "Active {} · Deep {} ({}%)",
                                fmt_duration(bar.active_secs),
                                fmt_duration(bar.deep_secs),
                                dp
                            )
                        } else {
                            format!(
                                "活跃 {} · 深度 {} ({}%)",
                                fmt_duration(bar.active_secs),
                                fmt_duration(bar.deep_secs),
                                dp
                            )
                        },
                        Some(theme.accent),
                    ),
                    TooltipLine::muted(tr(is_en, "点击查看当日详情", "Click to view day")),
                ]
            } else {
                vec![
                    TooltipLine::title(title_line),
                    TooltipLine::muted(tr(is_en, "当日无活动记录", "No activity on this day")),
                ]
            };
            tip = Some(RowTooltip {
                anchor_x: cx,
                anchor_y: (cur_b - 22.0).max(plot.top),
                lines,
            });
        }

        hits.push(slot_r, HitId::Custom(HIT_PERIOD_BAR, idx));
    }

    tip
}

#[allow(clippy::too_many_arguments)]
fn draw_ready_empty_card(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    redactor: &mut Redactor,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    draw_card(rt, r, 10.0, theme);

    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let ch = r.bottom - r.top;
    let pad = 22.0;
    let header_h = 44.0;

    let is_paused = snapshot
        .live
        .as_ref()
        .map(|l| l.tracking_paused)
        .unwrap_or(false);
    let connected = snapshot.live.as_ref().is_some_and(|l| l.date == snapshot.date);
    let dot_col = if is_paused || !connected { theme.amber } else { theme.accent };
    fill_circle(rt, r.left + pad + 4.0, r.top + 22.0, 4.0, dot_col);
    draw_text(
        rt,
        if !connected {
            tr(is_en, "暂无后台采集状态", "Background collector offline")
        } else if is_paused {
            tr(is_en, "已暂停记录", "Tracking paused")
        } else {
            tr(is_en, "仪器就绪 · 无感记录中", "Ready · Quietly Tracking")
        },
        &fonts.ui_section,
        rect_f(r.left + pad + 16.0, r.top + 11.0, 240.0, 22.0),
        theme.text,
    );

    let demo_w = if is_en { 126.0 } else { 112.0 };
    let demo_r = rect_f(r.right - pad - demo_w, r.top + 10.0, demo_w, 24.0);
    draw_secondary_button(
        rt,
        fonts,
        theme,
        demo_r,
        tr(is_en, "查看演示数据 ›", "Try Demo Data ›"),
        ui.is_hovered(&demo_r),
    );
    hits.push(demo_r, HitId::EmptyOpenDemo);

    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    // Centered serene 2-row status ledger
    let inner_w = (cw - pad * 2.0).min(560.0);
    let lx = r.left + ((cw - inner_w) * 0.5).floor();
    let mid_y = r.top + header_h + ((ch - header_h - 46.0 - 94.0) * 0.45).max(16.0);

    // Live Heartbeat Row
    let live_txt = match snapshot
        .live
        .as_ref()
        .and_then(|l| l.current_segment.as_ref())
    {
        _ if !connected => tr(
            is_en,
            "请检查 DayDial 托盘图标，确认后台正在运行",
            "Check the DayDial tray icon to ensure the background daemon is running",
        )
        .to_owned(),
        _ if is_paused => tr(
            is_en,
            "从托盘菜单恢复记录后，时间轴会继续更新",
            "Resume tracking from the system tray menu to continue updating the timeline",
        )
        .to_owned(),
        Some(seg) if !seg.name.is_empty() => {
            let shown = if privacy_mode {
                redactor.app_display_name(&seg.name, seg.dom.as_deref())
            } else {
                seg.name.clone()
            };
            if is_en {
                format!("Observing: {shown}")
            } else {
                format!("正在观察：{shown}")
            }
        }
        _ => tr(
            is_en,
            "等待首个窗口切换，几秒后自动呈现时间轴",
            "Waiting for your first window switch — timeline appears automatically in seconds",
        )
        .to_string(),
    };
    let hb_r = rect_f(lx, mid_y, inner_w, 38.0);
    draw_inset_well(rt, hb_r, 7.0, theme);
    fill_circle(rt, hb_r.left + 16.0, hb_r.top + 19.0, 3.2, dot_col);
    draw_text(
        rt,
        &live_txt,
        &fonts.ui_reg,
        rect_f(hb_r.left + 28.0, hb_r.top + 9.0, inner_w - 40.0, 20.0),
        theme.text,
    );

    // Autostart Row
    let auto_y = hb_r.bottom + 14.0;
    let is_msix = !snapshot.is_demo && crate::platform::is_packaged_msix();
    draw_text(
        rt,
        tr(is_en, "开机自动启动", "Launch at Sign-in"),
        &fonts.ui_reg_semi,
        rect_f(lx + 4.0, auto_y + 8.0, 140.0, 20.0),
        theme.text,
    );
    let sub_x = if is_en { lx + 136.0 } else { lx + 108.0 };
    if is_msix {
        let btn_w = if is_en { 118.0 } else { 104.0 };
        let btn_r = rect_f(lx + inner_w - btn_w - 4.0, auto_y + 6.0, btn_w, 24.0);
        let btn_hov = ui.is_hovered(&btn_r);
        draw_text(
            rt,
            tr(
                is_en,
                "商店版在 Windows「启动应用」中管理",
                "Managed in Windows Startup Apps (Store edition)",
            ),
            &fonts.ui_micro,
            rect_f(sub_x, auto_y + 9.0, (btn_r.left - 10.0 - sub_x).max(80.0), 18.0),
            theme.muted,
        );
        if btn_hov {
            fill_round_rect(rt, btn_r, 6.0, theme.hover);
        }
        draw_text(
            rt,
            tr(is_en, "前往启动设置 ›", "Startup Apps ›"),
            &fonts.ui_small_right,
            rect_f(btn_r.left, btn_r.top, btn_w - 4.0, 24.0),
            if btn_hov { theme.accent } else { theme.sub },
        );
        hits.push(btn_r, HitId::EmptyToggleAutostart);
    } else {
        let sw_w = 36.0;
        let sw_h = 18.0;
        let sw_r = rect_f(lx + inner_w - sw_w - 4.0, auto_y + 9.0, sw_w, sw_h);
        draw_text(
            rt,
            tr(
                is_en,
                "静默驻留系统托盘，随时点开复盘",
                "Runs silently in the system tray — review anytime",
            ),
            &fonts.ui_micro,
            rect_f(sub_x, auto_y + 9.0, (sw_r.left - 12.0 - sub_x).max(80.0), 18.0),
            theme.muted,
        );
        draw_toggle_switch(
            rt,
            sw_r,
            snapshot.config.autostart,
            ui.is_hovered(&sw_r),
            theme,
        );
        hits.push(sw_r, HitId::EmptyToggleAutostart);
    }

    // Quiet 3-keycap hint footer
    let foot_y = r.bottom - 38.0;
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, foot_y, theme.border);
    let hints: [(&str, &str); 3] = if is_en {
        [
            ("P", "1-key Privacy"),
            ("Tray", "Quick Popover"),
            ("1–4", "Switch Tabs"),
        ]
    } else {
        [
            ("P", "一键脱敏"),
            ("点托盘", "快速开关面板"),
            ("1–4", "切换视图"),
        ]
    };
    let mut hx = r.left + pad;
    let hy = foot_y + 9.0;
    for (cap, desc) in hints {
        let cap_w = (factories.measure_text_width(cap, &fonts.mono_small) + 12.0).max(24.0);
        let desc_w = factories.measure_text_width(desc, &fonts.ui_micro) + 6.0;
        if hx + cap_w + desc_w + 16.0 > r.right - pad {
            break;
        }
        let cr = rect_f(hx, hy + 1.0, cap_w, 18.0);
        fill_round_rect(rt, cr, 4.0, theme.surface_subtle);
        stroke_round_rect(rt, cr, 4.0, theme.border, 0.8);
        draw_text(rt, cap, &fonts.mono_small_center, cr, theme.sub);
        draw_text(
            rt,
            desc,
            &fonts.ui_micro,
            rect_f(cr.right + 6.0, hy + 1.0, desc_w, 18.0),
            theme.muted,
        );
        hx = cr.right + 6.0 + desc_w + 18.0;
    }
}

fn fmt_grace_plain(grace_secs: u32, is_en: bool) -> String {
    if grace_secs >= 60 && grace_secs.is_multiple_of(60) {
        if is_en {
            format!("{} min", grace_secs / 60)
        } else {
            format!("{} 分钟", grace_secs / 60)
        }
    } else if is_en {
        format!("{grace_secs}s")
    } else {
        format!("{grace_secs} 秒")
    }
}

fn fmt_hhmm_sod(sod: u32) -> String {
    let h = (sod / 3600).min(24);
    let m = (sod % 3600) / 60;
    format!("{h:02}:{m:02}")
}

/// Inspects `day.timeline` when `day.deep_focus_secs == 0` to find the user's closest near-miss
/// focus stretch and explain in plain language why it stopped short of `deep_focus_min_secs`.
fn diagnose_best_near_deep_stretch(
    day: &DaySummary,
    rules: &RulesConfig,
    min_secs: u32,
    grace_secs: u32,
    is_today: bool,
    is_en: bool,
    redactor: &mut Redactor,
) -> Option<(u32, String)> {
    use daydial_core::model::FocusRole;

    let tl = &day.timeline;
    if tl.is_empty() {
        return None;
    }
    let away_grace = 60u32.min(grace_secs);
    let is_deep_blk = |b: &daydial_core::model::TimelineBlock| -> bool {
        !b.state.is_away()
            && !b.state.is_passive_or_meeting()
            && !b.is_distraction
            && resolve_category(rules, b.category, b.category_id.as_deref()).focus_role
                == FocusRole::Deep
    };
    let is_companion_blk =
        |b: &daydial_core::model::TimelineBlock, anchor_proj: Option<&str>| -> bool {
            if b.state.is_away() || b.state.is_passive_or_meeting() || b.is_distraction {
                return false;
            }
            let role = resolve_category(rules, b.category, b.category_id.as_deref()).focus_role;
            if role == FocusRole::Deep {
                return true;
            }
            if role != FocusRole::Neutral {
                return false;
            }
            if let (Some(a), Some(p)) = (anchor_proj, b.project.as_deref()) {
                return a.eq_ignore_ascii_case(p);
            }
            let exe = b.app_exe.to_ascii_lowercase();
            exe.contains("gemini")
                || exe.contains("chatgpt")
                || exe.contains("claude")
                || b.domain.as_deref().is_some_and(|d| {
                    let dl = d.to_ascii_lowercase();
                    dl.contains("chatgpt")
                        || dl.contains("claude")
                        || dl.contains("gemini")
                        || dl.contains("docs.rs")
                        || dl.contains("github.com")
                })
        };

    let last_active_idx = tl.iter().rposition(|b| !b.state.is_away());
    let mut best: Option<(u32, u32, u32, usize)> = None;

    let mut i = 0usize;
    while i < tl.len() {
        if !is_deep_blk(&tl[i]) {
            i += 1;
            continue;
        }
        let mut last_f = i;
        let mut anchor = tl[i].project.as_deref();
        let mut j = i + 1;
        while j < tl.len() {
            let mut k = j;
            let mut away_acc = 0u32;
            let mut non_focus_acc = 0u32;
            let mut bridged = false;
            while k < tl.len() {
                let gap = tl[k].start_sod.saturating_sub(tl[k - 1].end_sod);
                away_acc = away_acc.saturating_add(gap);
                if away_acc > away_grace || away_acc.saturating_add(non_focus_acc) > grace_secs {
                    break;
                }
                if is_deep_blk(&tl[k]) || is_companion_blk(&tl[k], anchor) {
                    bridged = true;
                    break;
                }
                if tl[k].state.is_away() {
                    away_acc = away_acc.saturating_add(tl[k].duration_secs);
                } else {
                    non_focus_acc = non_focus_acc.saturating_add(tl[k].duration_secs);
                }
                k += 1;
            }
            if bridged {
                last_f = k;
                if is_deep_blk(&tl[k]) && tl[k].project.is_some() {
                    anchor = tl[k].project.as_deref();
                } else if anchor.is_none() && tl[k].project.is_some() {
                    anchor = tl[k].project.as_deref();
                }
                j = k + 1;
            } else {
                break;
            }
        }

        let mut focus_secs = 0u32;
        let mut run_anchor = tl[i].project.as_deref();
        for blk in &tl[i..=last_f] {
            if is_deep_blk(blk) {
                focus_secs = focus_secs.saturating_add(blk.duration_secs);
                if blk.project.is_some() {
                    run_anchor = blk.project.as_deref();
                }
            } else if is_companion_blk(blk, run_anchor) {
                focus_secs = focus_secs.saturating_add(blk.duration_secs);
                if run_anchor.is_none() && blk.project.is_some() {
                    run_anchor = blk.project.as_deref();
                }
            }
        }

        if focus_secs >= 60 && best.is_none_or(|(bs, _, _, _)| focus_secs > bs) {
            best = Some((focus_secs, tl[i].start_sod, tl[last_f].end_sod, last_f));
        }
        i = last_f + 1;
    }

    let (focus_secs, s_sod, e_sod, last_f) = best?;
    let win = fmt_sod_range(s_sod, e_sod);
    let rem_mins = min_secs.saturating_sub(focus_secs).div_ceil(60).max(1);

    let detail = if is_today && Some(last_f) == last_active_idx {
        if is_en {
            format!(
                "Closest today: {} in {win} (in progress, {rem_mins}m more to qualify)",
                fmt_duration(focus_secs)
            )
        } else {
            format!("今日最接近：{win} 已攒 {}（正在进行，再坚持 {rem_mins}m 达标）", fmt_duration(focus_secs))
        }
    } else if last_f + 1 < tl.len() {
        let next = &tl[last_f + 1];
        let gap = next.start_sod.saturating_sub(e_sod);
        if gap > away_grace || next.state.is_away() {
            let away_dur = if next.state.is_away() {
                gap.saturating_add(next.duration_secs)
            } else {
                gap
            };
            if is_en {
                format!(
                    "Closest today: {} ({win}), {rem_mins}m short · away {} at {}",
                    fmt_duration(focus_secs),
                    fmt_duration(away_dur.max(60)),
                    fmt_hhmm_sod(e_sod)
                )
            } else {
                format!(
                    "今日最接近：{}（{win}），差 {rem_mins}m · {} 锁屏/离开 {} 中断",
                    fmt_duration(focus_secs),
                    fmt_hhmm_sod(e_sod),
                    fmt_duration(away_dur.max(60))
                )
            }
        } else {
            let mut detour = next.duration_secs;
            let mut m = last_f + 2;
            while m < tl.len() && !is_deep_blk(&tl[m]) && !tl[m].state.is_away() {
                detour = detour.saturating_add(tl[m].duration_secs);
                m += 1;
            }
            let app_lbl = redactor.app_display_name(&next.app_name, next.domain.as_deref());
            if is_en {
                format!(
                    "Closest today: {} ({win}), switched to {} for {} at {} (over grace)",
                    fmt_duration(focus_secs),
                    app_lbl,
                    fmt_duration(detour),
                    fmt_hhmm_sod(next.start_sod)
                )
            } else {
                format!(
                    "今日最接近：{}（{win}），{} 切去 {} {} 超出宽限",
                    fmt_duration(focus_secs),
                    fmt_hhmm_sod(next.start_sod),
                    app_lbl,
                    fmt_duration(detour)
                )
            }
        }
    } else if is_en {
        format!(
            "Closest today: {} ({win}), {rem_mins}m short of {}m threshold",
            fmt_duration(focus_secs),
            min_secs.div_ceil(60)
        )
    } else {
        format!(
            "今日最接近：{}（{win}），差 {rem_mins}m 满 {}m 门槛",
            fmt_duration(focus_secs),
            min_secs.div_ceil(60)
        )
    };

    Some((focus_secs, detail))
}

fn build_deep_focus_rule_tooltip_lines(
    deep_min_mins: u32,
    grace_secs: u32,
    deep_focus_secs: u32,
    blocks_count: Option<usize>,
    near_miss_line: Option<String>,
    is_en: bool,
) -> Vec<TooltipLine> {
    let grace_txt = fmt_grace_plain(grace_secs, is_en);
    let away_txt = fmt_grace_plain(60u32.min(grace_secs), is_en);
    if is_en {
        let title = if deep_focus_secs > 0 {
            match blocks_count {
                Some(cnt) => format!(
                    "Deep Focus Qualified · {} total ({cnt} blocks)",
                    fmt_duration(deep_focus_secs)
                ),
                None => format!("Period Deep Focus · {} total", fmt_duration(deep_focus_secs)),
            }
        } else {
            "How Deep Focus triggers (automatic, no timer needed)".to_string()
        };
        let mut lines = vec![
            TooltipLine::title(title),
            TooltipLine::text(
                "1. Deep work apps: Coding / Writing (same-project docs & AI lookups stay bridged, core ≥50%)",
            ),
            TooltipLine::text(format!(
                "2. Sustained stretch: ≥{deep_min_mins} min continuous effective focus (≥85% focus density)"
            )),
            TooltipLine::text(format!(
                "3. Brief detours allowed: window switches ≤{grace_txt} & lock/away ≤{away_txt} keep block intact"
            )),
        ];
        if let Some(near) = near_miss_line {
            lines.push(TooltipLine::mono(near, None));
        } else if deep_focus_secs > 0 {
            lines.push(TooltipLine::muted(
                "Qualifying stretches show an emerald crown stripe along the timeline",
            ));
        }
        lines.push(TooltipLine::muted(
            "Tip: Press 3 (Settings) to tune min block length (15/20/25m) & switch grace (90s/3m/5m)",
        ));
        return lines;
    }

    let title = if deep_focus_secs > 0 {
        match blocks_count {
            Some(cnt) => format!("深度专注已触发 · 共 {}（{cnt} 段）", fmt_duration(deep_focus_secs)),
            None => format!("本周期深度专注 · 共 {}", fmt_duration(deep_focus_secs)),
        }
    } else {
        "深度专注怎么触发？（后台自动算，无需开倒计时）".to_string()
    };

    let mut lines = vec![
        TooltipLine::title(title),
        TooltipLine::text("1. 干深度类的活：代码/写作应用（同项目查网页或问 AI 不断连，核心 ≥50%）"),
        TooltipLine::text(format!(
            "2. 攒够连续时长：单段有效专注满 {deep_min_mins} 分钟（区间专注占比 ≥85%）"
        )),
        TooltipLine::text(format!(
            "3. 允许短暂走神：中途切去其他窗口 ≤{grace_txt}、锁屏/离开 ≤{away_txt} 不断连"
        )),
    ];
    if let Some(near) = near_miss_line {
        lines.push(TooltipLine::mono(near, None));
    } else if deep_focus_secs > 0 {
        lines.push(TooltipLine::muted("已达标时段在时间轴顶部会亮起翠绿色细冠条"));
    }
    lines.push(TooltipLine::muted(
        "提示：按 3 进入「偏好设置」可随时调整达标分钟数（15/20/25m）与切屏宽限（90s/3m/5m）",
    ));
    lines
}

#[allow(clippy::too_many_arguments)]
fn draw_kpi_strip(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    day: &DaySummary,
    deep_focus_min_secs: u32,
    redactor: &mut Redactor,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) -> Option<RowTooltip> {
    let is_en = snapshot.config.language.is_en();
    let deep_min_mins = deep_focus_min_secs.max(60).div_ceil(60);
    let grace_secs = snapshot.config.collector.deep_focus_grace_secs;
    // Open-canvas editorial hero metrics (zero box walls, generous horizontal rhythm)
    let right_reserve = if is_en { 176.0 } else { 160.0 };
    let x0 = r.left + 2.0;
    let col_step = (((r.right - r.left) - right_reserve) / 3.0).clamp(155.0, 244.0);
    let x1 = x0 + col_step;
    let x2 = x1 + col_step;

    let lbl_y = r.top + 2.0;
    let val_y = r.top + 19.0;
    let sub_y = r.top + 53.0;

    let is_today = !snapshot.is_demo && snapshot.date == Local::now().format("%Y-%m-%d").to_string();
    let near_miss = if day.deep_focus_secs == 0 && day.active_secs > 0 {
        diagnose_best_near_deep_stretch(
            day,
            &snapshot.rules,
            deep_focus_min_secs.max(60),
            grace_secs,
            is_today,
            is_en,
            redactor,
        )
    } else {
        None
    };

    // Metric 1: Active Time
    draw_text(
        rt,
        tr(is_en, "活跃时长", "Active"),
        &fonts.ui_small,
        rect_f(x0, lbl_y, col_step - 14.0, 16.0),
        theme.muted,
    );
    draw_text(
        rt,
        &fmt_duration(day.active_secs),
        &fonts.mono_hero,
        rect_f(x0, val_y, col_step - 14.0, 32.0),
        if day.active_secs > 0 { theme.text } else { theme.muted },
    );
    let sub1 = if let Some(delta) = day.prev_day_delta_secs {
        let abs_s = delta.unsigned_abs();
        let sign = if delta >= 0 { "+" } else { "-" };
        if is_en {
            format!("{sign}{} vs prev day", fmt_duration(abs_s))
        } else {
            format!("较前日 {sign}{}", fmt_duration(abs_s))
        }
    } else if day.away_secs > 0 {
        if is_en {
            format!("Away {}", fmt_duration(day.away_secs))
        } else {
            format!("离开 {}", fmt_duration(day.away_secs))
        }
    } else if day.active_secs > 0 {
        if is_en {
            format!("{} switches", day.context_switches)
        } else {
            format!("{} 次切屏", day.context_switches)
        }
    } else {
        tr(is_en, "暂无记录", "No activity yet").to_string()
    };
    draw_text(rt, &sub1, &fonts.ui_small, rect_f(x0, sub_y, col_step - 14.0, 16.0), theme.sub);

    // Metric 2: Deep Focus (Chronometer Emerald + vs yesterday delta + hover rule card)
    let m2_hit = rect_f(x1 - 4.0, lbl_y - 2.0, col_step - 8.0, (sub_y + 18.0) - (lbl_y - 2.0));
    let m2_hov = !ui.has_blocking_modal() && ui.is_hovered(&m2_hit);
    if m2_hov {
        fill_round_rect(rt, m2_hit, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "深度专注  ⓘ", "Deep Focus  ⓘ"),
        &fonts.ui_small,
        rect_f(x1, lbl_y, col_step - 14.0, 16.0),
        if m2_hov { theme.accent } else { theme.muted },
    );
    let deep_val = if day.deep_focus_secs > 0 {
        fmt_duration(day.deep_focus_secs)
    } else {
        "0m".to_string()
    };
    draw_text(
        rt,
        &deep_val,
        &fonts.mono_hero,
        rect_f(x1, val_y, col_step - 14.0, 32.0),
        if day.deep_focus_secs > 0 { theme.accent } else { theme.muted },
    );
    let deep_pct = pct_u8(day.deep_focus_secs, day.active_secs);
    let sub2 = if day.active_secs > 0 {
        if let Some(prev_deep) = day.prev_day_deep_secs {
            let diff = day.deep_focus_secs as i64 - prev_deep as i64;
            if diff == 0 {
                if is_en {
                    format!("{deep_pct}% of active · = prev day")
                } else {
                    format!("占活跃 {deep_pct}% · 持平前日")
                }
            } else {
                let sign = if diff > 0 { "+" } else { "-" };
                if is_en {
                    format!(
                        "{deep_pct}% · {sign}{} vs prev",
                        fmt_duration(diff.unsigned_abs() as u32)
                    )
                } else {
                    format!(
                        "占活跃 {deep_pct}% · 较前日 {sign}{}",
                        fmt_duration(diff.unsigned_abs() as u32)
                    )
                }
            }
        } else if is_en {
            format!("{}% of active · {} blocks", deep_pct, day.deep_blocks.len())
        } else {
            format!("占活跃 {}% · {} 段", deep_pct, day.deep_blocks.len())
        }
    } else if is_en {
        format!("Blocks ≥{deep_min_mins}m count as deep")
    } else {
        format!("单段 ≥{deep_min_mins}m 计入深度")
    };
    draw_text(rt, &sub2, &fonts.ui_small, rect_f(x1, sub_y, col_step - 14.0, 16.0), theme.sub);

    // Metric 3: Longest Continuous Deep Block
    let c3_w = (r.right - right_reserve - x2).max(120.0);
    let m3_hit = rect_f(x2 - 4.0, lbl_y - 2.0, c3_w + 4.0, (sub_y + 18.0) - (lbl_y - 2.0));
    let m3_hov = !ui.has_blocking_modal() && ui.is_hovered(&m3_hit);
    if m3_hov {
        fill_round_rect(rt, m3_hit, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "最长连续", "Longest Block"),
        &fonts.ui_small,
        rect_f(x2, lbl_y, c3_w, 16.0),
        if m3_hov { theme.accent } else { theme.muted },
    );
    let (longest_secs, longest_sub) = match &day.longest_deep {
        Some(b) => {
            let win = fmt_sod_range(b.start_sod, b.end_sod);
            let proj_part = b
                .primary_project
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|p| format!(" · {}", redactor.project(p)))
                .unwrap_or_default();
            (b.focus_secs, format!("{win}{proj_part}"))
        }
        None => {
            if let Some((best_s, _)) = &near_miss {
                if is_en {
                    (0, format!("Best {} · hover for why", fmt_duration(*best_s)))
                } else {
                    (0, format!("最接近 {} · 悬停看原因", fmt_duration(*best_s)))
                }
            } else if is_en {
                (0, format!("No ≥{deep_min_mins}m block · hover rules"))
            } else {
                (0, format!("暂无 ≥{deep_min_mins}m 段 · 悬停看规则"))
            }
        }
    };
    let longest_val = if longest_secs > 0 {
        fmt_duration_badge(longest_secs)
    } else {
        "—".to_string()
    };
    draw_text(
        rt,
        &longest_val,
        &fonts.mono_hero,
        rect_f(x2, val_y, c3_w, 32.0),
        if longest_secs > 0 { theme.text } else { theme.muted },
    );
    draw_text(rt, &longest_sub, &fonts.mono_small, rect_f(x2, sub_y, c3_w, 16.0), theme.sub);

    draw_hero_right_controls(factories, rt, fonts, theme, r, snapshot, ui, hits);

    if m2_hov || m3_hov {
        let anchor_x = if m3_hov { x2 + c3_w * 0.45 } else { x1 + (col_step - 14.0) * 0.45 };
        Some(RowTooltip {
            anchor_x,
            anchor_y: sub_y + 18.0,
            lines: build_deep_focus_rule_tooltip_lines(
                deep_min_mins,
                grace_secs,
                day.deep_focus_secs,
                Some(day.deep_blocks.len()),
                near_miss.map(|(_, line)| line),
                is_en,
            ),
        })
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_timeline_ribbon(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    redactor: &mut Redactor,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) -> (Option<ScrubberOverlay>, Option<RowTooltip>) {
    draw_card(rt, r, 10.0, theme);

    let is_en = snapshot.config.language.is_en();
    let day = &snapshot.day;
    let cw = r.right - r.left;
    let rh = r.bottom - r.top;
    let (win_s, win_e) = compute_timeline_window(day, ui.timeline_24h);
    let win_span = (win_e - win_s).max(3600) as f32;

    // --- Header Row (`y_in = 12..32`) ---
    let hy = r.top + 12.0;
    let title_w = if is_en { 66.0 } else { 52.0 };
    draw_text(
        rt,
        tr(is_en, "时间轴", "Timeline"),
        &fonts.ui_section,
        rect_f(r.left + 18.0, hy, title_w, 20.0),
        theme.text,
    );

    let range_lbl = if ui.timeline_24h {
        tr(is_en, "全天 00:00–24:00", "24h 00:00–24:00").to_string()
    } else {
        format!(
            "{:02}:00–{:02}:00",
            win_s / 3600,
            (win_e / 3600).min(24)
        )
    };
    let range_w = if ui.timeline_24h { 104.0 } else { 80.0 };
    let range_r = rect_f(r.left + 18.0 + title_w + 2.0, hy, range_w, 20.0);
    let range_hov = ui.is_hovered(&range_r);
    if range_hov {
        fill_round_rect(rt, range_r, 5.0, theme.hover);
    }
    draw_text(
        rt,
        &range_lbl,
        &fonts.mono_small_center,
        range_r,
        if range_hov { theme.text } else { theme.muted },
    );
    hits.push(range_r, HitId::TimelineRangeToggle);

    // Whisper-quiet `+ 补录` / `+ Log Offline` button next to the time range toggle
    let log_w = if is_en { 78.0 } else { 50.0 };
    let log_btn_r = rect_f(range_r.right + 6.0, hy, log_w, 20.0);
    let log_hov = ui.is_hovered(&log_btn_r);
    if log_hov {
        fill_round_rect(rt, log_btn_r, 5.0, theme.accent_soft);
        stroke_round_rect(rt, log_btn_r, 5.0, theme.accent.with_alpha(0.45), 0.8);
    } else {
        stroke_round_rect(rt, log_btn_r, 5.0, theme.border.with_alpha(0.7), 0.75);
    }
    draw_text(
        rt,
        tr(is_en, "+ 补录", "+ Log Offline"),
        &fonts.ui_micro_center,
        log_btn_r,
        if log_hov { theme.accent } else { theme.sub },
    );
    hits.push(log_btn_r, HitId::ToggleOfflineLog);

    // Interactive Category Filter Legend (right-aligned)
    let mut lx = r.right - 16.0;

    // Dynamic Interactive Category Legend (includes active custom categories + core built-ins!)
    let custom_filter_id = current_custom_cat_filter();
    let rules = &snapshot.rules;
    let mut legend_entries: Vec<(String, String, ColorF, ColorF, HitId)> = Vec::new();
    let core_cats = [
        Category::Engineering,
        Category::DesignWriting,
        Category::ResearchWeb,
        Category::CommsChat,
        Category::MediaMeeting,
    ];
    for cat in core_cats {
        let def = resolve_category(rules, cat, None);
        if def.hidden {
            let used_today = day.timeline.iter().any(|b| {
                !b.state.is_away()
                    && b.category_id
                        .as_deref()
                        .unwrap_or_else(|| b.category.builtin_id())
                        .eq_ignore_ascii_case(&def.id)
            }) || day.apps.iter().any(|a| {
                a.category_id
                    .as_deref()
                    .unwrap_or_else(|| a.category.builtin_id())
                    .eq_ignore_ascii_case(&def.id)
            });
            if !used_today && ui.timeline_cat_filter != Some(cat) {
                continue;
            }
        }
        legend_entries.push((
            def.id.clone(),
            redactor.category_short_name(&def),
            theme.palette_color(&def.color_key),
            theme.palette_soft(&def.color_key),
            HitId::TimelineCategoryFilter(cat),
        ));
    }
    // Append any user-created custom categories that actually appear in today's timeline/apps
    for (cat_idx, def) in rules.categories.iter().enumerate() {
        if def.builtin {
            continue;
        }
        let used_today = day.timeline.iter().any(|b| {
            !b.state.is_away() && b.category_id.as_deref() == Some(def.id.as_str())
        }) || day
            .apps
            .iter()
            .any(|a| a.category_id.as_deref() == Some(def.id.as_str()));
        if used_today && legend_entries.len() < 7 {
            legend_entries.push((
                def.id.clone(),
                redactor.category_short_name(def),
                theme.palette_color(&def.color_key),
                theme.palette_soft(&def.color_key),
                HitId::Custom(HIT_TIMELINE_CUSTOM_CAT, cat_idx),
            ));
        }
    }

    let min_legend_x = log_btn_r.right + 10.0;
    for (id, short_lbl, col, soft, hit_id) in legend_entries.into_iter().rev() {
        let text_w = factories.measure_text_width(&short_lbl, &fonts.ui_micro);
        let chip_w = (text_w + 22.0).clamp(44.0, 74.0);
        if lx - chip_w < min_legend_x {
            break;
        }
        let cr = rect_f(lx - chip_w, hy + 1.0, chip_w, 20.0);
        let is_active = match &hit_id {
            HitId::TimelineCategoryFilter(c) => {
                custom_filter_id.is_none() && ui.timeline_cat_filter == Some(*c)
            }
            HitId::Custom(HIT_TIMELINE_CUSTOM_CAT, _) => {
                custom_filter_id.as_deref() == Some(id.as_str())
            }
            _ => false,
        };
        let has_any_filter = ui.timeline_cat_filter.is_some() || custom_filter_id.is_some();
        let is_dimmed = has_any_filter && !is_active;
        let is_hov = ui.is_hovered(&cr);
        if is_active {
            fill_round_rect(rt, cr, 5.0, soft);
            stroke_round_rect(rt, cr, 5.0, col.with_alpha(0.6), 0.9);
        } else if is_hov {
            fill_round_rect(rt, cr, 5.0, theme.hover);
        }
        let dot_col = col.with_alpha(if is_dimmed { 0.32 } else { 1.0 });
        fill_circle(rt, cr.left + 9.0, cr.top + 10.0, 3.0, dot_col);
        let txt_col = if is_active {
            theme.text
        } else if is_dimmed {
            theme.muted.with_alpha(0.55)
        } else if is_hov {
            theme.text
        } else {
            theme.sub
        };
        draw_text(
            rt,
            &short_lbl,
            &fonts.ui_micro,
            rect_f(cr.left + 16.0, cr.top, chip_w - 18.0, 20.0),
            txt_col,
        );
        hits.push(cr, hit_id);
        lx -= chip_w + 4.0;
    }

    // Track geometry (clean serene ribbon without overhead bracket noise)
    let tx0 = r.left + 18.0;
    let tx1 = r.right - 18.0;
    let tw = (tx1 - tx0).max(120.0);
    let track_y = r.top + 42.0;
    let track_h = if rh < 118.0 { 38.0 } else { 42.0 };
    let track_r = rect_f(tx0, track_y, tw, track_h);
    let axis_y = track_r.bottom + 7.0;
    let seis_y = axis_y + 14.0;

    // Empty Day / First-Run Graceful State
    if day.active_secs == 0 && day.timeline.is_empty() {
        ui.timeline_ribbon_rect = None;
        draw_inset_well(rt, track_r, 6.0, theme);
        let today_str = Local::now().format("%Y-%m-%d").to_string();
        let is_today = snapshot.date == today_str;
        let msg = if is_today && !snapshot.is_demo {
            tr(
                is_en,
                "等待首个活动片段，正常切换窗口后将自动呈现专注时间轴",
                "Waiting for your first activity segment — switch windows normally to populate your timeline",
            )
        } else {
            tr(is_en, "该日暂无活动记录", "No activity recorded on this day")
        };
        draw_text(
            rt,
            msg,
            &fonts.ui_small_center,
            rect_f(track_r.left + 16.0, track_r.top + 4.0, tw - 32.0, track_h - 8.0),
            theme.sub,
        );
        return (None, None);
    }

    // Record exact interactive ribbon track rect for drag-to-measure pointer capture
    ui.timeline_ribbon_rect = Some(track_r);

    let inner_x0 = track_r.left + 3.0;
    let inner_w = (tw - 6.0).max(10.0);
    let sod_to_x = |sod: u32| -> f32 {
        let f = (sod as f32 - win_s as f32) / win_span;
        inner_x0 + f.clamp(0.0, 1.0) * inner_w
    };

    // --- Recessed Main Ribbon Track (clean Mac Trace surface, zero border boxiness) ---
    fill_round_rect(rt, track_r, 8.0, theme.surface_subtle);

    // Hourly vertical gridlines & half-hour inner ticks
    let start_h = win_s / 3600;
    let end_h = win_e / 3600;
    for h in start_h..=end_h {
        let sod = h * 3600;
        if sod > win_s && sod < win_e {
            let gx = snap_half(sod_to_x(sod));
            draw_line(rt, gx, track_r.top + 2.0, gx, track_r.bottom - 2.0, theme.grid, 1.0);
        }
        if h < end_h {
            let half_sod = sod + 1800;
            if half_sod > win_s && half_sod < win_e {
                let hx = snap_half(sod_to_x(half_sod));
                draw_line(
                    rt,
                    hx,
                    track_r.bottom - 5.0,
                    hx,
                    track_r.bottom - 1.5,
                    theme.grid,
                    1.0,
                );
            }
        }
    }

    // Center quiet dotted baseline for AFK / Lock-screen gaps
    draw_dashed_line(
        factories,
        rt,
        track_r.left + 6.0,
        track_r.top + track_h * 0.5,
        track_r.right - 6.0,
        track_r.top + track_h * 0.5,
        theme.muted.with_alpha(0.30),
        1.0,
    );

    // --- 3. Activity Segments ---
    // Pinned block always takes priority over hover so moving the cursor toward pinned popover
    // action buttons never steals focus to an adjacent segment.
    let active_scrubber_idx = ui.pinned_timeline_idx.or(ui.hovered_timeline_idx);
    let mut overlay: Option<ScrubberOverlay> = None;
    let has_timeline_filter = custom_filter_id.is_some()
        || ui.timeline_cat_filter.is_some()
        || ui.selected_project.is_some()
        || ui.selected_app.is_some();
    let neutral_ghost = theme
        .muted
        .with_alpha(if theme.is_dark { 0.13 } else { 0.11 })
        .over(theme.surface_subtle);

    // Two-pass rendering: Pass 0 draws recessed, desaturated opaque ghost bars (preventing
    // compound alpha stacking across dense switch clusters); Pass 1 draws matching spotlight
    // segments on top so narrow filtered slices are never occluded and win hit-test priority.
    for pass in 0..2u8 {
        for (idx, blk) in day.timeline.iter().enumerate() {
            if blk.category.is_idle() || blk.state.is_away() || blk.duration_secs == 0 {
                continue;
            }
            if blk.end_sod <= win_s || blk.start_sod >= win_e {
                continue;
            }
            let cat_dim = if let Some(ref cid) = custom_filter_id {
                blk.category_id.as_deref() != Some(cid.as_str())
            } else {
                ui.timeline_cat_filter.is_some_and(|c| {
                    let blk_cid = blk
                        .category_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| blk.category.builtin_id());
                    !blk_cid.eq_ignore_ascii_case(c.builtin_id())
                })
            };
            let proj_dim = ui
                .selected_project
                .as_deref()
                .is_some_and(|p| blk.project.as_deref() != Some(p));
            let app_dim = !block_matches_selected_app(
                &ui.selected_app,
                &blk.app_exe,
                blk.domain.as_deref(),
            );
            let dimmed = cat_dim || proj_dim || app_dim;
            if (pass == 0) != dimmed {
                continue;
            }

            let bx0 = sod_to_x(blk.start_sod);
            let bx1 = sod_to_x(blk.end_sod);
            let min_w = if dimmed {
                1.3
            } else if has_timeline_filter {
                3.4
            } else {
                2.2
            };
            let bw_seg = (bx1 - bx0).max(min_w);
            let seg_r = if dimmed {
                rect_f(bx0, track_r.top + 8.5, bw_seg, (track_h - 17.0).max(8.0))
            } else if has_timeline_filter {
                rect_f(bx0, track_r.top + 2.5, bw_seg, track_h - 5.0)
            } else {
                rect_f(bx0, track_r.top + 4.0, bw_seg, track_h - 8.0)
            };

            let base_col =
                theme.category_def_color(rules, blk.category, blk.category_id.as_deref());
            let fill_col = if dimmed {
                base_col.with_alpha(0.03).over(neutral_ghost)
            } else {
                base_col
            };

            if has_timeline_filter && !dimmed {
                stroke_round_rect(
                    rt,
                    rect_f(
                        seg_r.left - 0.6,
                        seg_r.top - 0.6,
                        bw_seg + 1.2,
                        (seg_r.bottom - seg_r.top) + 1.2,
                    ),
                    3.0,
                    theme.surface_subtle,
                    1.1,
                );
            }

            if blk.state.is_passive_or_meeting() {
                let hc = theme.passive_hatch_color();
                let stripe = if dimmed {
                    hc.with_alpha(0.04).over(fill_col)
                } else {
                    hc
                };
                draw_hatched_round_rect(rt, seg_r, 2.5, fill_col, stripe, 6.0);
            } else {
                fill_round_rect(rt, seg_r, 2.5, fill_col);
            }

            // 2.5 DIP solid emerald crown stripe on qualifying deep-focus segments
            if blk.is_deep_focus && !dimmed {
                fill_round_rect(
                    rt,
                    rect_f(seg_r.left, seg_r.top, bw_seg, 2.5),
                    1.2,
                    theme.accent,
                );
            }

            if active_scrubber_idx == Some(idx) {
                stroke_round_rect(rt, seg_r, 2.5, theme.text, 1.4);
                let is_pinned_blk = ui.pinned_timeline_idx == Some(idx);
                let ax = if is_pinned_blk {
                    bx0 + bw_seg * 0.5
                } else if let Some((mx, my)) = ui.mouse_dip {
                    if ui.hovered_timeline_idx == Some(idx) && hit_rect(&track_r, mx, my) {
                        mx.clamp(bx0, bx0 + bw_seg)
                    } else {
                        bx0 + bw_seg * 0.5
                    }
                } else {
                    bx0 + bw_seg * 0.5
                };
                overlay = Some(ScrubberOverlay {
                    block_idx: idx,
                    anchor_x: ax,
                    crosshair_top: track_r.top - 2.0,
                    crosshair_bottom: seis_y + 9.0,
                    track_top: track_r.top,
                    track_bottom: track_r.bottom,
                });
            }

            // Generous clickable band across full track height
            hits.push(
                rect_f(bx0 - 0.8, track_r.top, bw_seg + 1.6, track_h),
                HitId::TimelineBlock(idx),
            );
        }
    }

    // --- 4. Live Current-Time Amber Needle (only when viewing today) ---
    let today_anchor = if snapshot.is_demo && !snapshot.rhythm.anchor_date.is_empty() {
        snapshot.rhythm.anchor_date.clone()
    } else {
        Local::now().format("%Y-%m-%d").to_string()
    };
    if snapshot.date == today_anchor {
        let now_sod = if snapshot.is_demo {
            // Anchor live needle cleanly at the ongoing 17:39 sprint edge
            17 * 3600 + 39 * 60
        } else {
            let now = Local::now();
            now.hour() * 3600 + now.minute() * 60 + now.second()
        };
        if now_sod >= win_s && now_sod <= win_e {
            let nx = snap_half(sod_to_x(now_sod));
            draw_line(
                rt,
                nx,
                track_r.top - 3.0,
                nx,
                track_r.bottom + 3.0,
                theme.amber,
                1.35,
            );
            fill_circle(rt, nx, track_r.top - 3.0, 2.7, theme.amber);
        }
    }

    // --- 5. Hour Axis Ticks ---
    let span_hours = end_h.saturating_sub(start_h);
    let step_h = if span_hours >= 18 {
        3
    } else if span_hours >= 14 && cw < 880.0 {
        3
    } else {
        2
    };
    let mut h = start_h;
    while h <= end_h {
        let gx = sod_to_x(h * 3600);
        let lbl_x = (gx - 18.0).clamp(tx0, tx1 - 36.0);
        draw_text(
            rt,
            &format!("{h:02}:00"),
            &fonts.mono_small_center,
            rect_f(lbl_x, axis_y, 36.0, 13.0),
            theme.muted,
        );
        h += step_h;
    }

    // Quiet hover-only/whisper distraction ticks (no noisy baseline stripe across card width)
    let _ = seis_y;
    let tick_alpha = if has_timeline_filter { 0.14 } else { 0.55 };
    for tick in &day.switch_ticks {
        if !tick.is_distraction || tick.sod < win_s || tick.sod > win_e {
            continue;
        }
        let sx = snap_half(sod_to_x(tick.sod));
        draw_line(
            rt,
            sx,
            track_r.bottom + 1.0,
            sx,
            track_r.bottom + 4.5,
            theme.danger.with_alpha(tick_alpha),
            1.15,
        );
    }

    // --- 7. Swiss Drafting Drag-Scrub Interval Measurement Band (0 pixels at rest!) ---
    let mut drag_tip: Option<RowTooltip> = None;
    if let Some((raw_x0, raw_x1)) = ui.timeline_drag_span_x() {
        let sx0 = raw_x0.clamp(inner_x0, inner_x0 + inner_w);
        let sx1 = raw_x1.clamp(inner_x0, inner_x0 + inner_w);
        if sx1 - sx0 >= 4.0 {
            // Suppress hover scrubber overlay while actively measuring an interval
            overlay = None;

            let band_r = rect_f(sx0, track_r.top - 2.0, sx1 - sx0, track_h + 4.0);
            fill_rect(
                rt,
                band_r,
                theme.accent.with_alpha(if theme.is_dark { 0.22 } else { 0.14 }),
            );
            let lx0 = snap_half(sx0);
            let lx1 = snap_half(sx1);
            draw_line(rt, lx0, band_r.top - 2.0, lx0, band_r.bottom + 2.0, theme.accent, 1.5);
            draw_line(rt, lx1, band_r.top - 2.0, lx1, band_r.bottom + 2.0, theme.accent, 1.5);
            // Tiny drafting caliper end caps at top
            draw_line(rt, lx0, snap_half(band_r.top - 2.0), lx0 + 4.0, snap_half(band_r.top - 2.0), theme.accent, 1.4);
            draw_line(rt, lx1 - 4.0, snap_half(band_r.top - 2.0), lx1, snap_half(band_r.top - 2.0), theme.accent, 1.4);

            let x_to_sod = |x: f32| -> u32 {
                let frac = ((x - inner_x0) / inner_w).clamp(0.0, 1.0);
                let raw = win_s as f32 + frac * win_span;
                (((raw / 60.0).round() as u32) * 60).clamp(win_s, win_e)
            };
            let sel_s = x_to_sod(sx0);
            let sel_e = x_to_sod(sx1).max(sel_s);
            LAST_DRAG_SPAN_SOD.with(|c| *c.borrow_mut() = Some((sel_s, sel_e)));
            let span_secs = sel_e.saturating_sub(sel_s);

            let mut active_in_span = 0u32;
            let mut deep_in_span = 0u32;
            let mut act_map: HashMap<String, u32> = HashMap::new();
            for blk in &day.timeline {
                if blk.category.is_idle() || blk.state.is_away() || blk.duration_secs == 0 {
                    continue;
                }
                let ov_s = blk.start_sod.max(sel_s);
                let ov_e = blk.end_sod.min(sel_e);
                if ov_e <= ov_s {
                    continue;
                }
                let dur = ov_e - ov_s;
                active_in_span = active_in_span.saturating_add(dur);
                if blk.is_deep_focus {
                    deep_in_span = deep_in_span.saturating_add(dur);
                }
                let label = match blk.project.as_deref().filter(|s| !s.is_empty()) {
                    Some(p) => redactor.project(p),
                    None => redactor.app_display_name(&blk.app_name, blk.domain.as_deref()),
                };
                *act_map.entry(label).or_insert(0) += dur;
            }

            let mut top_acts: Vec<(String, u32)> = act_map.into_iter().collect();
            top_acts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            let mut lines = vec![
                TooltipLine::title(if is_en {
                    format!(
                        "{} · Span {}",
                        fmt_sod_range(sel_s, sel_e),
                        fmt_duration(span_secs)
                    )
                } else {
                    format!(
                        "{} · 区间 {}",
                        fmt_sod_range(sel_s, sel_e),
                        fmt_duration(span_secs)
                    )
                }),
                TooltipLine::mono(
                    if is_en {
                        format!(
                            "Active {} · Deep {}",
                            fmt_duration(active_in_span),
                            fmt_duration(deep_in_span)
                        )
                    } else {
                        format!(
                            "活跃 {} · 深度 {}",
                            fmt_duration(active_in_span),
                            fmt_duration(deep_in_span)
                        )
                    },
                    Some(theme.accent),
                ),
            ];
            if !top_acts.is_empty() {
                let summary: Vec<String> = top_acts
                    .into_iter()
                    .take(2)
                    .map(|(n, s)| format!("{n} {}", fmt_duration(s)))
                    .collect();
                lines.push(TooltipLine::muted(summary.join(" · ")));
            }
            drag_tip = Some(RowTooltip {
                anchor_x: (sx0 + sx1) * 0.5,
                anchor_y: track_r.bottom + 8.0,
                lines,
            });
        }
    } else {
        LAST_DRAG_SPAN_SOD.with(|c| *c.borrow_mut() = None);
    }

    (overlay, drag_tip)
}

#[allow(clippy::too_many_arguments)]
fn draw_scrubber_overlay(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    body: D2D_RECT_F,
    rules: &RulesConfig,
    blk: &TimelineBlock,
    ov: ScrubberOverlay,
    is_pinned: bool,
    is_en: bool,
    redactor: &mut Redactor,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    // Crisp vertical crosshair through the hovered/pinned block
    let cx = snap_half(ov.anchor_x);
    draw_line(
        rt,
        cx,
        ov.crosshair_top,
        cx,
        ov.crosshair_bottom,
        theme.text.with_alpha(0.36),
        1.0,
    );

    let note_disp: Option<String> = blk
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| redactor.note(n));
    let has_note = note_disp.is_some();

    let box_w = if is_pinned {
        if is_en { 354.0_f32 } else { 342.0_f32 }
    } else if is_en {
        292.0_f32
    } else {
        276.0_f32
    }
    .min((body.right - body.left - 16.0).max(240.0));
    let box_h = 70.0
        + if has_note { 17.0 } else { 0.0 }
        + if is_pinned { 28.0 } else { 0.0 };

    // Prefer laying out ABOVE the timeline track so we never occlude the Projects/Apps card
    // headers or first rows beneath the ribbon.
    let above_y = ov.track_top - box_h - 6.0;
    let ty = if above_y >= body.top + 2.0 {
        above_y
    } else {
        (ov.track_bottom + 8.0)
            .clamp(body.top + 4.0, (body.bottom - box_h - 6.0).max(body.top + 4.0))
    };
    let tx = (ov.anchor_x - box_w * 0.5)
        .clamp(body.left + 8.0, (body.right - box_w - 8.0).max(body.left + 8.0));
    let tip_rect = rect_f(tx, ty, box_w, box_h);

    // Ambient shadow + opaque crisp T4 floating card (zero underlying text bleed-through)
    fill_round_rect(
        rt,
        rect_f(tx + 2.0, ty + 4.0, box_w, box_h),
        8.0,
        ColorF::rgba(0, 0, 0, 0.28 * theme.shadow_alpha),
    );
    fill_round_rect(rt, tip_rect, 8.0, theme.surface);
    fill_round_rect(rt, tip_rect, 8.0, theme.tooltip_bg);
    stroke_round_rect(
        rt,
        tip_rect,
        8.0,
        if is_pinned { theme.accent.with_alpha(0.45) } else { theme.border },
        1.0,
    );

    // Hit-shield FIRST when pinned so clicks on whitespace inside the floating card never
    // fall through to underlying timeline/KPI/card controls.
    if is_pinned {
        hits.push(tip_rect, HitId::ScrubberShield);
    }

    // Close button on pinned popover
    let close_reserve = if is_pinned {
        let close_r = rect_f(tip_rect.right - 24.0, tip_rect.top + 7.0, 18.0, 18.0);
        let close_hov = ui.is_hovered(&close_r);
        if close_hov {
            fill_round_rect(rt, close_r, 4.0, theme.hover);
        }
        draw_text(
            rt,
            "×",
            &fonts.ui_small_center,
            close_r,
            if close_hov { theme.text } else { theme.muted },
        );
        hits.push(close_r, HitId::ScrubberClose);
        22.0
    } else {
        0.0
    };

    // Line 1: Time range + duration + semantic status badge
    let line1 = format!(
        "{} · {}",
        fmt_sod_range(blk.start_sod, blk.end_sod),
        fmt_duration(blk.duration_secs)
    );
    let badge: Option<(&str, ColorF, ColorF)> = if blk.is_manual {
        Some((tr(is_en, "离线补录", "Offline"), theme.amber_soft, theme.amber_text))
    } else if blk.is_deep_focus {
        Some((tr(is_en, "深度专注", "Deep Focus"), theme.accent_soft, theme.accent))
    } else if blk.state.is_passive_or_meeting() {
        Some((tr(is_en, "会议/影音", "Media/Meet"), theme.surface_subtle, theme.sub))
    } else if blk.is_distraction {
        Some((tr(is_en, "分心打断", "Distraction"), theme.danger_soft, theme.danger))
    } else {
        None
    };
    let badge_reserve = if let Some((btxt, bg, fg)) = badge {
        let bw = if is_en { 66.0 } else { 56.0 };
        draw_pill_badge(
            rt,
            fonts,
            rect_f(tip_rect.right - 10.0 - close_reserve - bw, tip_rect.top + 9.0, bw, 16.0),
            btxt,
            bg,
            fg,
            None,
        );
        bw + 8.0
    } else {
        0.0
    };
    draw_text(
        rt,
        &line1,
        &fonts.ui_section,
        rect_f(
            tip_rect.left + 12.0,
            tip_rect.top + 8.0,
            (box_w - 24.0 - badge_reserve - close_reserve).max(90.0),
            18.0,
        ),
        theme.text,
    );

    // Line 2: Project (redacted in Privacy Mode) + Interactive Quick-Reclassify Category Pill when pinned!
    let cat_def = resolve_category(rules, blk.category, blk.category_id.as_deref());
    let cat_col = theme.palette_color(&cat_def.color_key);
    let cat_soft = theme.palette_soft(&cat_def.color_key);
    let cat_fg = theme.palette_text(&cat_def.color_key);

    if is_pinned {
        let pill_lbl = format!("{} ▾", redactor.category_short_name(&cat_def));
        let pill_w = (factories.measure_text_width(&pill_lbl, &fonts.ui_micro) + 14.0).clamp(48.0, 86.0);
        let pill_r = rect_f(tip_rect.right - 10.0 - pill_w, tip_rect.top + 28.0, pill_w, 17.0);
        let pill_hov = ui.is_hovered(&pill_r);
        draw_pill_badge(
            rt,
            fonts,
            pill_r,
            &pill_lbl,
            if pill_hov {
                cat_col.with_alpha(if theme.is_dark { 0.28 } else { 0.20 })
            } else {
                cat_soft
            },
            cat_fg,
            Some(cat_col.with_alpha(if pill_hov { 0.75 } else { 0.40 })),
        );
        POPOVER_CAT_ANCHOR.with(|a| *a.borrow_mut() = Some(pill_r));
        hits.push(pill_r, HitId::TodayPopoverQuickCat);

        let left_lbl = match blk.project.as_deref().filter(|s| !s.is_empty()) {
            Some(p) => redactor.project(p),
            None => redactor.category_name(&cat_def),
        };
        draw_text(
            rt,
            &left_lbl,
            &fonts.ui_small,
            rect_f(tip_rect.left + 12.0, tip_rect.top + 28.0, (pill_r.left - 8.0 - (tip_rect.left + 12.0)).max(60.0), 17.0),
            theme.text,
        );
    } else {
        let cat_disp = redactor.category_name(&cat_def);
        let line2 = match blk.project.as_deref().filter(|s| !s.is_empty()) {
            Some(p) => format!("{} · {}", redactor.project(p), cat_disp),
            None => cat_disp,
        };
        draw_text(
            rt,
            &line2,
            &fonts.ui_small,
            rect_f(tip_rect.left + 12.0, tip_rect.top + 28.0, box_w - 24.0, 16.0),
            theme.text,
        );
    }

    // Line 3: App + Window Title sample (redacted in Privacy Mode!)
    let app_disp = redactor.app_display_name(&blk.app_name, blk.domain.as_deref());
    let title_disp = redactor.title(&blk.title_sample, blk.category);
    let line3 = if title_disp.is_empty() {
        app_disp
    } else {
        format!("{app_disp} · {title_disp}")
    };
    draw_text(
        rt,
        &line3,
        &fonts.mono_small,
        rect_f(tip_rect.left + 12.0, tip_rect.top + 48.0, box_w - 24.0, 15.0),
        theme.sub,
    );

    // Optional Line 4: Segment manual note (strictly redacted in Privacy Mode!)
    let mut cur_y = tip_rect.top + 66.0;
    if let Some(ref note_txt) = note_disp {
        let note_line = if is_en {
            format!("Note: {note_txt}")
        } else {
            format!("备注：{note_txt}")
        };
        draw_text(
            rt,
            &note_line,
            &fonts.ui_micro,
            rect_f(tip_rect.left + 12.0, cur_y, box_w - 24.0, 15.0),
            theme.accent,
        );
        cur_y += 17.0;
    }

    // Pinned Footer Actions: Per-Segment Category (`改分类 ▾`), Project (`改项目 ▾`), Manual Edit/Undo, Note
    if is_pinned {
        draw_h_divider(rt, tip_rect.left + 10.0, tip_rect.right - 10.0, cur_y + 1.0, theme.border.with_alpha(0.75));
        let fy = cur_y + 5.0;

        let mut fx = tip_rect.left + 8.0;
        let seg_cat_r = rect_f(fx, fy, 68.0, 20.0);
        let seg_cat_hov = ui.is_hovered(&seg_cat_r);
        if seg_cat_hov {
            fill_round_rect(rt, seg_cat_r, 4.0, theme.hover);
        }
        draw_text(
            rt,
            crate::widgets::tr(is_en, "仅改分类 ▾", "Category ▾"),
            &fonts.ui_micro_center,
            seg_cat_r,
            if seg_cat_hov { theme.text } else { theme.sub },
        );
        POPOVER_SEG_CAT_ANCHOR.with(|a| *a.borrow_mut() = Some(seg_cat_r));
        hits.push(seg_cat_r, HitId::TodayPopoverSegmentCat);
        fx = seg_cat_r.right + 3.0;

        let seg_proj_r = rect_f(fx, fy, 58.0, 20.0);
        let seg_proj_hov = ui.is_hovered(&seg_proj_r);
        if seg_proj_hov {
            fill_round_rect(rt, seg_proj_r, 4.0, theme.hover);
        }
        draw_text(
            rt,
            crate::widgets::tr(is_en, "改项目 ▾", "Project ▾"),
            &fonts.ui_micro_center,
            seg_proj_r,
            if seg_proj_hov { theme.text } else { theme.sub },
        );
        POPOVER_SEG_PROJ_ANCHOR.with(|a| *a.borrow_mut() = Some(seg_proj_r));
        hits.push(seg_proj_r, HitId::TodayPopoverSegmentProject);
        fx = seg_proj_r.right + 3.0;

        let note_lbl = if has_note {
            crate::widgets::tr(is_en, "改备注", "Edit Note")
        } else {
            crate::widgets::tr(is_en, "+ 备注", "+ Note")
        };
        let note_w = if is_en { 56.0 } else { 48.0 };
        let note_r = rect_f(tip_rect.right - 8.0 - note_w, fy, note_w, 20.0);
        let note_hov = ui.is_hovered(&note_r);
        if note_hov {
            fill_round_rect(rt, note_r, 4.0, theme.accent_soft);
        }
        draw_text(
            rt,
            note_lbl,
            &fonts.ui_micro_center,
            note_r,
            if note_hov { theme.accent } else { theme.sub },
        );
        hits.push(note_r, HitId::TodayPopoverSegmentNote);

        if blk.is_manual && !redactor.is_enabled() {
            let edit_r = rect_f(fx, fy, 36.0, 20.0);
            if edit_r.right + 44.0 <= note_r.left {
                let edit_hov = ui.is_hovered(&edit_r);
                if edit_hov {
                    fill_round_rect(rt, edit_r, 4.0, theme.accent_soft);
                }
                draw_text(
                    rt,
                    crate::widgets::tr(is_en, "编辑", "Edit"),
                    &fonts.ui_micro_center,
                    edit_r,
                    if edit_hov { theme.accent } else { theme.sub },
                );
                hits.push(edit_r, HitId::EditOffline);
                fx = edit_r.right + 3.0;
            }

            let pending = ui.pending_offline_undo == Some((blk.start_unix, blk.end_unix));
            let undo_w: f32 = if pending { 54.0 } else { 40.0 };
            let undo = rect_f(fx, fy, undo_w.min((note_r.left - 3.0 - fx).max(34.0)), 20.0);
            let undo_hov = ui.is_hovered(&undo);
            if undo_hov || pending {
                fill_round_rect(rt, undo, 4.0, theme.danger_soft);
            }
            draw_text(
                rt,
                if pending {
                    crate::widgets::tr(is_en, "确认撤销", "Confirm")
                } else {
                    crate::widgets::tr(is_en, "撤销", "Undo")
                },
                &fonts.ui_micro_center,
                undo,
                if pending || undo_hov { theme.danger } else { theme.sub },
            );
            hits.push(undo, HitId::UndoOffline);
        }
    }
}

const OFFLINE_PRESETS: [(&str, Category, &str); 4] = [
    ("线下会议", Category::MediaMeeting, "media_meeting"),
    ("电话沟通", Category::CommsChat, "comms_chat"),
    ("纸质阅读", Category::ResearchWeb, "research_web"),
    ("白板讨论", Category::DesignWriting, "design_writing"),
];

const OFFLINE_PRESETS_EN: [&str; 4] = [
    "In-person Meet",
    "Phone Call",
    "Paper Reading",
    "Whiteboard",
];

/// Floating modal sheet for append-only offline activity logging (`annotations/YYYY-MM-DD.jsonl`).
#[allow(clippy::too_many_arguments)]
pub fn render_offline_log_modal(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    width_dip: f32,
    height_dip: f32,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    let scrim = ColorF::rgba(0, 0, 0, if theme.is_dark { 0.50 } else { 0.22 });
    fill_rect(rt, rect_f(0.0, 0.0, width_dip, height_dip), scrim);

    let is_edit = ui.offline_log_edit_orig.is_some();
    let card_w = (width_dip - 64.0).clamp(414.0, 492.0);
    let card_h = 304.0;
    let cx = ((width_dip - card_w) * 0.5).floor();
    let cy = ((height_dip - card_h) * 0.40).max(40.0).floor();
    let card = rect_f(cx, cy, card_w, card_h);
    ui.offline_log_card_bounds = Some(card);

    fill_round_rect(
        rt,
        rect_f(cx + 3.0, cy + 8.0, card_w, card_h),
        12.0,
        ColorF::rgba(0, 0, 0, 0.34 * theme.shadow_alpha),
    );
    fill_round_rect(rt, card, 12.0, theme.surface);
    stroke_round_rect(rt, card, 12.0, theme.border, 1.0);

    let pad = 18.0;
    // Header
    let hdr_w = if is_en { 156.0 } else { 120.0 };
    draw_text(
        rt,
        if is_edit {
            tr(is_en, "编辑离线活动", "Edit Offline Activity")
        } else {
            tr(is_en, "补录离线活动", "Log Offline Activity")
        },
        &fonts.ui_section,
        rect_f(card.left + pad, card.top + 14.0, hdr_w, 22.0),
        theme.text,
    );
    draw_text(
        rt,
        &snapshot.date,
        &fonts.mono_small,
        rect_f(card.left + pad + if is_en { 158.0 } else { 104.0 }, card.top + 16.0, 96.0, 18.0),
        theme.muted,
    );
    let close_r = rect_f(card.right - pad - 24.0, card.top + 13.0, 24.0, 24.0);
    let close_hov = ui.is_hovered(&close_r);
    if close_hov {
        fill_round_rect(rt, close_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        "×",
        &fonts.ui_section,
        rect_f(close_r.left + 6.0, close_r.top + 1.0, 14.0, 20.0),
        if close_hov { theme.text } else { theme.sub },
    );
    hits.push(close_r, HitId::OfflineLogCancel);

    // Row 1: 4 Quick Presets (auto-clamped so English labels never overflow right card edge)
    let mut px = card.left + pad;
    let py = card.top + 46.0;
    let preset_max_x = card.right - pad;
    for (idx, (lbl_zh, _, _)) in OFFLINE_PRESETS.iter().enumerate() {
        let lbl = if is_en { OFFLINE_PRESETS_EN[idx] } else { *lbl_zh };
        let remain = preset_max_x - px;
        if remain < 48.0 {
            break;
        }
        let pw = (factories.measure_text_width(lbl, &fonts.ui_micro) + 14.0)
            .max(54.0)
            .min(remain);
        let pr = rect_f(px, py, pw, 22.0);
        let act = ui.offline_log_title.trim() == lbl || ui.offline_log_title.trim() == *lbl_zh;
        let hov = ui.is_hovered(&pr);
        draw_pill_badge(
            rt,
            fonts,
            pr,
            lbl,
            if act {
                theme.accent_soft
            } else if hov {
                theme.hover
            } else {
                theme.surface_subtle
            },
            if act { theme.accent } else { theme.sub },
            Some(if act {
                theme.accent.with_alpha(0.55)
            } else {
                theme.border
            }),
        );
        hits.push(pr, HitId::OfflineLogPreset(idx as u8));
        px += pw + 6.0;
    }

    // Row 2: Title Input Well (`ui.offline_log_edit_rect`)
    let input_r = rect_f(card.left + pad, card.top + 78.0, card_w - pad * 2.0, 32.0);
    draw_inset_well(rt, input_r, 7.0, theme);
    stroke_round_rect(rt, input_r, 7.0, theme.accent.with_alpha(0.55), 1.0);
    let edit_r = rect_f(input_r.left + 10.0, input_r.top + 5.0, input_r.right - input_r.left - 20.0, 22.0);
    ui.offline_log_edit_rect = Some(edit_r);
    if ui.offline_log_title.is_empty() {
        draw_text(
            rt,
            tr(
                is_en,
                "输入活动标题，如：客户方案讨论 / 纸质书阅读…",
                "Activity title, e.g. Architecture review / Paper reading…",
            ),
            &fonts.ui_small,
            edit_r,
            theme.muted,
        );
    } else {
        draw_text(rt, &ui.offline_log_title, &fonts.ui_reg, edit_r, theme.text);
    }

    // Row 3: Fine Start / End Time Steppers (`-15` `-5` HH:MM `+5` `+15`  –  `-15` `-5` HH:MM `+5` `+15`)
    let ty = card.top + 120.0;
    let step_btn = |rt: &ID2D1RenderTarget, r: D2D_RECT_F, txt: &str, hov: bool| {
        fill_round_rect(rt, r, 5.0, if hov { theme.hover } else { theme.surface_subtle });
        stroke_round_rect(rt, r, 5.0, theme.border, 0.8);
        draw_text(rt, txt, &fonts.ui_micro_center, r, if hov { theme.text } else { theme.sub });
    };
    let s_m15 = rect_f(card.left + pad, ty, 30.0, 24.0);
    let s_m5 = rect_f(s_m15.right + 2.0, ty, 24.0, 24.0);
    let s_txt = rect_f(s_m5.right + 2.0, ty, 44.0, 24.0);
    let s_p5 = rect_f(s_txt.right + 2.0, ty, 24.0, 24.0);
    let s_p15 = rect_f(s_p5.right + 2.0, ty, 30.0, 24.0);
    let dash_r = rect_f(s_p15.right + 2.0, ty, 12.0, 24.0);
    let e_m15 = rect_f(dash_r.right + 2.0, ty, 30.0, 24.0);
    let e_m5 = rect_f(e_m15.right + 2.0, ty, 24.0, 24.0);
    let e_txt = rect_f(e_m5.right + 2.0, ty, 44.0, 24.0);
    let e_p5 = rect_f(e_txt.right + 2.0, ty, 24.0, 24.0);
    let e_p15 = rect_f(e_p5.right + 2.0, ty, 30.0, 24.0);

    step_btn(rt, s_m15, "-15", ui.is_hovered(&s_m15));
    step_btn(rt, s_m5, "-5", ui.is_hovered(&s_m5));
    draw_text(rt, &fmt_sod_hhmm(ui.offline_log_start_sod), &fonts.mono_small_center, s_txt, theme.text);
    step_btn(rt, s_p5, "+5", ui.is_hovered(&s_p5));
    step_btn(rt, s_p15, "+15", ui.is_hovered(&s_p15));
    draw_text(rt, "–", &fonts.mono_small_center, dash_r, theme.muted);
    step_btn(rt, e_m15, "-15", ui.is_hovered(&e_m15));
    step_btn(rt, e_m5, "-5", ui.is_hovered(&e_m5));
    draw_text(rt, &fmt_sod_hhmm(ui.offline_log_end_sod), &fonts.mono_small_center, e_txt, theme.text);
    step_btn(rt, e_p5, "+5", ui.is_hovered(&e_p5));
    step_btn(rt, e_p15, "+15", ui.is_hovered(&e_p15));

    hits.push(s_m15, HitId::OfflineLogStartDelta(-15));
    hits.push(s_m5, HitId::OfflineLogStartDelta(-5));
    hits.push(s_p5, HitId::OfflineLogStartDelta(5));
    hits.push(s_p15, HitId::OfflineLogStartDelta(15));
    hits.push(e_m15, HitId::OfflineLogEndDelta(-15));
    hits.push(e_m5, HitId::OfflineLogEndDelta(-5));
    hits.push(e_p5, HitId::OfflineLogEndDelta(5));
    hits.push(e_p15, HitId::OfflineLogEndDelta(15));

    // Row 3b: Quick Duration Chips (`15m | 30m | 45m | 60m`)
    let cur_dur = ui.offline_log_end_sod.saturating_sub(ui.offline_log_start_sod);
    let dur_y = card.top + 150.0;
    draw_text(
        rt,
        tr(is_en, "快速时长", "Duration"),
        &fonts.ui_micro,
        rect_f(card.left + pad, dur_y + 1.0, 52.0, 20.0),
        theme.muted,
    );
    let mut dx = card.left + pad + 56.0;
    for mins in [15u32, 30, 45, 60] {
        let dr = rect_f(dx, dur_y, 38.0, 22.0);
        let act = cur_dur == mins * 60;
        let hov = ui.is_hovered(&dr);
        draw_pill_badge(
            rt,
            fonts,
            dr,
            &format!("{mins}m"),
            if act { theme.accent_soft } else if hov { theme.hover } else { theme.surface_subtle },
            if act { theme.accent } else { theme.sub },
            Some(if act { theme.accent.with_alpha(0.55) } else { theme.border }),
        );
        hits.push(dr, HitId::OfflineLogDur(mins));
        dx += 44.0;
    }

    // Row 4: Category & Project Pills
    let cy4 = card.top + 184.0;
    let cat_lbl_w = if is_en { 48.0 } else { 30.0 };
    draw_text(
        rt,
        tr(is_en, "分类", "Category"),
        &fonts.ui_micro,
        rect_f(card.left + pad, cy4 + 1.0, cat_lbl_w, 22.0),
        theme.muted,
    );
    let mut redactor = make_seeded_redactor(snapshot, PeriodScope::Day, privacy_mode);
    let cdef = resolve_category(&snapshot.rules, ui.offline_log_cat, ui.offline_log_cat_id.as_deref());
    let c_col = theme.palette_color(&cdef.color_key);
    let c_soft = theme.palette_soft(&cdef.color_key);
    let c_fg = theme.palette_text(&cdef.color_key);
    let cat_r = rect_f(card.left + pad + cat_lbl_w + 4.0, cy4, 118.0, 24.0);
    draw_pill_badge(
        rt,
        fonts,
        cat_r,
        &format!("{} ▾", redactor.category_name(&cdef)),
        c_soft,
        c_fg,
        Some(c_col.with_alpha(0.55)),
    );
    hits.push(cat_r, HitId::OfflineLogCycleCat);

    let proj_lbl_x = cat_r.right + 14.0;
    let proj_lbl_w = if is_en { 40.0 } else { 30.0 };
    draw_text(
        rt,
        tr(is_en, "项目", "Project"),
        &fonts.ui_micro,
        rect_f(proj_lbl_x, cy4 + 1.0, proj_lbl_w, 22.0),
        theme.muted,
    );
    let has_proj = !ui.offline_log_project.trim().is_empty();
    let proj_txt = if has_proj {
        format!("{} ▾", redactor.project(ui.offline_log_project.trim()))
    } else {
        tr(is_en, "未关联项目 ▾", "No Project ▾").to_string()
    };
    let proj_x = proj_lbl_x + proj_lbl_w + 4.0;
    let proj_r = rect_f(proj_x, cy4, (card.right - pad - proj_x).max(100.0), 24.0);
    let proj_hov = ui.is_hovered(&proj_r);
    draw_pill_badge(
        rt,
        fonts,
        proj_r,
        &proj_txt,
        if has_proj { theme.accent_soft } else if proj_hov { theme.hover } else { theme.surface_subtle },
        if has_proj { theme.accent } else { theme.sub },
        Some(if has_proj { theme.accent.with_alpha(0.50) } else { theme.border }),
    );
    OFFLINE_PROJ_ANCHOR.with(|a| *a.borrow_mut() = Some(proj_r));
    hits.push(proj_r, HitId::OfflineLogCycleProject);

    let overlaps = overlaps_recording(snapshot, ui);
    let hint = if overlaps {
        if is_en {
            format!(
                "Duration {} · Overlaps recorded activity; saving overrides this window (undoable)",
                fmt_duration(cur_dur)
            )
        } else {
            format!("时长 {} · 与已有活动重叠，保存将覆盖该时段的统计，可撤销", fmt_duration(cur_dur))
        }
    } else if is_edit {
        if is_en {
            format!("Duration {} · Saving replaces the original offline entry", fmt_duration(cur_dur))
        } else {
            format!("时长 {} · 保存后原离线补录段将被替换为新内容", fmt_duration(cur_dur))
        }
    } else if is_en {
        format!("Duration {} · Click the block on the timeline later to edit or undo", fmt_duration(cur_dur))
    } else {
        format!("时长 {} · 保存后可在时间轴中点选编辑或撤销", fmt_duration(cur_dur))
    };
    draw_text(
        rt,
        &hint,
        &fonts.ui_micro,
        rect_f(card.left + pad, card.top + 220.0, card_w - pad * 2.0, 18.0),
        if overlaps { theme.amber_text } else { theme.muted },
    );
    draw_h_divider(rt, card.left + 1.0, card.right - 1.0, card.bottom - 50.0, theme.border);

    let save_w = if is_en { 104.0 } else { 92.0 };
    let save_r = rect_f(card.right - pad - save_w, card.bottom - 38.0, save_w, 28.0);
    let cancel_r = rect_f(save_r.left - 8.0 - 64.0, card.bottom - 38.0, 64.0, 28.0);
    draw_secondary_button(
        rt,
        fonts,
        theme,
        cancel_r,
        tr(is_en, "取消", "Cancel"),
        ui.is_hovered(&cancel_r),
    );
    let confirmed = ui.pending_overlap == Some((ui.offline_log_start_sod as i64, ui.offline_log_end_sod as i64));
    let save_text = if overlaps && confirmed {
        tr(is_en, "确认覆盖", "Overwrite")
    } else if is_edit {
        tr(is_en, "保存修改", "Save Changes")
    } else {
        tr(is_en, "保存补录", "Save Entry")
    };
    draw_primary_button(rt, fonts, theme, save_r, save_text, ui.is_hovered(&save_r));
    hits.push(cancel_r, HitId::OfflineLogCancel);
    hits.push(save_r, HitId::OfflineLogSave);
}

/// Floating modal popover for adding/editing/clearing a per-segment text note.
#[allow(clippy::too_many_arguments)]
pub fn render_segment_note_modal(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    width_dip: f32,
    height_dip: f32,
    privacy_mode: bool,
    is_en: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let scrim = ColorF::rgba(0, 0, 0, if theme.is_dark { 0.48 } else { 0.20 });
    fill_rect(rt, rect_f(0.0, 0.0, width_dip, height_dip), scrim);

    let card_w = (width_dip - 64.0).clamp(360.0, 430.0);
    let card_h = 160.0;
    let cx = ((width_dip - card_w) * 0.5).floor();
    let cy = ((height_dip - card_h) * 0.42).max(48.0).floor();
    let card = rect_f(cx, cy, card_w, card_h);
    ui.seg_note_card_bounds = Some(card);

    fill_round_rect(
        rt,
        rect_f(cx + 3.0, cy + 8.0, card_w, card_h),
        12.0,
        ColorF::rgba(0, 0, 0, 0.32 * theme.shadow_alpha),
    );
    fill_round_rect(rt, card, 12.0, theme.surface);
    stroke_round_rect(rt, card, 12.0, theme.border, 1.0);

    let pad = 18.0;
    let hdr_w = if is_en { 108.0 } else { 76.0 };
    draw_text(
        rt,
        tr(is_en, "时段备注", "Segment Note"),
        &fonts.ui_section,
        rect_f(card.left + pad, card.top + 14.0, hdr_w, 22.0),
        theme.text,
    );
    let label_disp = if privacy_mode {
        tr(is_en, "隐私脱敏已开启", "Redaction Active")
    } else {
        ui.seg_note_label.as_str()
    };
    draw_text(
        rt,
        label_disp,
        &fonts.mono_small,
        rect_f(
            card.left + pad + hdr_w,
            card.top + 16.0,
            card_w - pad * 2.0 - hdr_w - 28.0,
            18.0,
        ),
        if privacy_mode { theme.amber_text } else { theme.muted },
    );
    let close_r = rect_f(card.right - pad - 24.0, card.top + 13.0, 24.0, 24.0);
    let close_hov = ui.is_hovered(&close_r);
    if close_hov {
        fill_round_rect(rt, close_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        "×",
        &fonts.ui_section,
        rect_f(close_r.left + 6.0, close_r.top + 1.0, 14.0, 20.0),
        if close_hov { theme.text } else { theme.sub },
    );
    hits.push(close_r, HitId::SegmentNoteCancel);

    let input_r = rect_f(card.left + pad, card.top + 48.0, card_w - pad * 2.0, 32.0);
    draw_inset_well(rt, input_r, 7.0, theme);
    stroke_round_rect(
        rt,
        input_r,
        7.0,
        if privacy_mode {
            theme.amber.with_alpha(0.55)
        } else {
            theme.accent.with_alpha(0.55)
        },
        1.0,
    );
    let edit_r = rect_f(input_r.left + 10.0, input_r.top + 5.0, input_r.right - input_r.left - 20.0, 22.0);
    if privacy_mode {
        // Double guard: never expose plaintext note or mount native Win32 EDIT while Privacy Mode is ON.
        ui.seg_note_edit_rect = None;
        draw_text(
            rt,
            tr(
                is_en,
                "隐私模式下已隐藏备注内容（请先按 P 关闭脱敏）",
                "Note hidden while Redact Mode is active (press P to disable)",
            ),
            &fonts.ui_small,
            edit_r,
            theme.amber_text,
        );
    } else {
        ui.seg_note_edit_rect = Some(edit_r);
        if ui.seg_note_text.is_empty() {
            draw_text(
                rt,
                tr(
                    is_en,
                    "记录本段工作要点或说明（留空保存可清除）…",
                    "Add a note for this segment (leave blank and save to clear)…",
                ),
                &fonts.ui_small,
                edit_r,
                theme.muted,
            );
        } else {
            draw_text(rt, &ui.seg_note_text, &fonts.ui_reg, edit_r, theme.text);
        }
    }

    draw_h_divider(rt, card.left + 1.0, card.right - 1.0, card.bottom - 48.0, theme.border);
    if privacy_mode {
        let close_btn = rect_f(card.right - pad - 72.0, card.bottom - 37.0, 72.0, 27.0);
        draw_secondary_button(
            rt,
            fonts,
            theme,
            close_btn,
            tr(is_en, "关闭", "Close"),
            ui.is_hovered(&close_btn),
        );
        hits.push(close_btn, HitId::SegmentNoteCancel);
    } else {
        let save_r = rect_f(card.right - pad - 92.0, card.bottom - 37.0, 92.0, 27.0);
        let cancel_r = rect_f(save_r.left - 8.0 - 62.0, card.bottom - 37.0, 62.0, 27.0);
        draw_secondary_button(
            rt,
            fonts,
            theme,
            cancel_r,
            tr(is_en, "取消", "Cancel"),
            ui.is_hovered(&cancel_r),
        );
        draw_primary_button(
            rt,
            fonts,
            theme,
            save_r,
            tr(is_en, "保存备注", "Save Note"),
            ui.is_hovered(&save_r),
        );
        hits.push(cancel_r, HitId::SegmentNoteCancel);
        hits.push(save_r, HitId::SegmentNoteSave);
    }
}

/// Anchored popover for starting custom-duration focus sprints, breaks, or controlling an active timer.
#[allow(clippy::too_many_arguments)]
pub fn render_focus_launcher_popover(
    _factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    width_dip: f32,
    height_dip: f32,
    snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    let active = active_daemon_timer(snapshot);
    let card_w = 260.0;
    let card_h = if active.is_some() { 202.0 } else { 156.0 };
    let anchor = FOCUS_BTN_ANCHOR
        .with(|a| *a.borrow())
        .unwrap_or_else(|| rect_f(width_dip - card_w - 20.0, 108.0, 112.0, 28.0));
    let cx = (anchor.right - card_w).clamp(12.0, (width_dip - card_w - 12.0).max(12.0));
    let cy = (anchor.bottom + 6.0).clamp(48.0, (height_dip - card_h - 12.0).max(48.0));
    let card = rect_f(cx, cy, card_w, card_h);
    ui.focus_popover_bounds = Some(card);

    fill_round_rect(
        rt,
        rect_f(cx + 2.0, cy + 6.0, card_w, card_h),
        10.0,
        ColorF::rgba(0, 0, 0, 0.30 * theme.shadow_alpha),
    );
    fill_round_rect(rt, card, 10.0, theme.surface);
    stroke_round_rect(rt, card, 10.0, theme.border, 1.0);

    let pad = 12.0;
    let mut y = card.top + 10.0;
    draw_text(
        rt,
        tr(is_en, "专注倒计时", "Focus Timer"),
        &fonts.ui_reg_semi,
        rect_f(card.left + pad, y, 120.0, 18.0),
        theme.text,
    );
    let fs = &snapshot.day.focus_sessions;
    if fs.completed_rounds > 0 {
        let rounds_lbl = if is_en {
            format!("{} today", fs.completed_rounds)
        } else {
            format!("今日 {} 轮", fs.completed_rounds)
        };
        draw_text(
            rt,
            &rounds_lbl,
            &fonts.mono_small_right,
            rect_f(card.right - pad - 88.0, y + 1.0, 88.0, 16.0),
            theme.accent,
        );
    }
    y += 26.0;

    if let Some((phase, rem_secs, _tot, dist)) = active {
        let status_txt = match phase {
            FocusTimerPhase::Focusing => {
                if is_en {
                    format!("Focusing · {} · {} distract", fmt_countdown_mmss(rem_secs), dist)
                } else {
                    format!("专注中 · {} · 分心 {} 次", fmt_countdown_mmss(rem_secs), dist)
                }
            }
            FocusTimerPhase::Paused => {
                if is_en {
                    format!("Paused · {} left", fmt_countdown_mmss(rem_secs))
                } else {
                    format!("已暂停 · 剩余 {}", fmt_countdown_mmss(rem_secs))
                }
            }
            FocusTimerPhase::Breaking => {
                if is_en {
                    format!("Break · {} left", fmt_countdown_mmss(rem_secs))
                } else {
                    format!("休息中 · 剩余 {}", fmt_countdown_mmss(rem_secs))
                }
            }
            FocusTimerPhase::FocusDone => {
                if is_en {
                    format!("Round done · {} distract", dist)
                } else {
                    format!("本轮完成 · 分心 {} 次", dist)
                }
            }
            FocusTimerPhase::Idle => String::new(),
        };
        let box_r = rect_f(card.left + pad, y, card_w - pad * 2.0, 44.0);
        fill_round_rect(
            rt,
            box_r,
            6.0,
            if phase == FocusTimerPhase::Paused { theme.amber_soft } else { theme.accent_soft },
        );
        draw_text(
            rt,
            &status_txt,
            &fonts.mono_small,
            rect_f(box_r.left + 8.0, box_r.top + 4.0, box_r.right - box_r.left - 16.0, 15.0),
            if phase == FocusTimerPhase::Paused { theme.amber_text } else { theme.accent },
        );
        let btn_y = box_r.top + 21.0;
        let b1 = rect_f(box_r.left + 6.0, btn_y, 74.0, 20.0);
        let b2 = rect_f(b1.right + 4.0, btn_y, 60.0, 20.0);
        let b3 = rect_f(box_r.right - 52.0, btn_y, 46.0, 20.0);
        let (b1_lbl, b1_cmd) = match phase {
            FocusTimerPhase::Focusing => (tr(is_en, "暂停", "Pause"), FocusTimerIpcCmd::TogglePause),
            FocusTimerPhase::Paused => (tr(is_en, "继续", "Resume"), FocusTimerIpcCmd::TogglePause),
            FocusTimerPhase::FocusDone => (tr(is_en, "休息 5m", "Break 5m"), FocusTimerIpcCmd::StartBreak(5)),
            FocusTimerPhase::Breaking | FocusTimerPhase::Idle => {
                (tr(is_en, "重开 25m", "Start 25m"), FocusTimerIpcCmd::StartFocus(25))
            }
        };
        draw_secondary_button(rt, fonts, theme, b1, b1_lbl, ui.is_hovered(&b1));
        hits.push(b1, HitId::FocusTimerCmd(b1_cmd));
        draw_secondary_button(rt, fonts, theme, b2, tr(is_en, "+5 分钟", "+5 min"), ui.is_hovered(&b2));
        hits.push(b2, HitId::FocusTimerCmd(FocusTimerIpcCmd::ExtendFocus(5)));
        draw_secondary_button(rt, fonts, theme, b3, tr(is_en, "结束", "Stop"), ui.is_hovered(&b3));
        hits.push(b3, HitId::FocusTimerCmd(FocusTimerIpcCmd::Stop));
        y = box_r.bottom + 8.0;
    }

    // Preset row: 25m / 45m / 60m
    let btn_w = ((card_w - pad * 2.0 - 12.0) / 3.0).floor();
    let mut px = card.left + pad;
    for mins in [25u32, 45, 60] {
        let br = rect_f(px, y, btn_w, 26.0);
        let preset_lbl = if is_en {
            format!("{mins} min")
        } else {
            format!("{mins} 分钟")
        };
        draw_secondary_button(rt, fonts, theme, br, &preset_lbl, ui.is_hovered(&br));
        hits.push(br, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(mins)));
        px += btn_w + 6.0;
    }
    y += 34.0;

    // Custom duration stepper: `-5` [35m] `+5` [开始 / Start]
    let cust_w = if is_en { 44.0 } else { 38.0 };
    draw_text(
        rt,
        tr(is_en, "自定义", "Custom"),
        &fonts.ui_micro,
        rect_f(card.left + pad, y + 3.0, cust_w, 20.0),
        theme.muted,
    );
    let m_r = rect_f(card.left + pad + cust_w + 2.0, y, 26.0, 24.0);
    let val_r = rect_f(m_r.right + 3.0, y, 42.0, 24.0);
    let p_r = rect_f(val_r.right + 3.0, y, 26.0, 24.0);
    let go_r = rect_f(p_r.right + 6.0, y, (card.right - pad - (p_r.right + 6.0)).max(44.0), 24.0);
    draw_secondary_button(rt, fonts, theme, m_r, "-5", ui.is_hovered(&m_r));
    draw_text(rt, &format!("{}m", ui.focus_custom_mins), &fonts.mono_small_center, val_r, theme.text);
    draw_secondary_button(rt, fonts, theme, p_r, "+5", ui.is_hovered(&p_r));
    draw_primary_button(rt, fonts, theme, go_r, tr(is_en, "开始", "Start"), ui.is_hovered(&go_r));
    hits.push(m_r, HitId::FocusCustomMinsDelta(-5));
    hits.push(p_r, HitId::FocusCustomMinsDelta(5));
    hits.push(go_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(ui.focus_custom_mins)));
    y += 32.0;

    // Quick break row
    let brk_r = rect_f(card.left + pad, y, card_w - pad * 2.0, 24.0);
    draw_secondary_button(
        rt,
        fonts,
        theme,
        brk_r,
        tr(is_en, "发起 5 分钟短暂休息", "Start 5-minute break"),
        ui.is_hovered(&brk_r),
    );
    hits.push(brk_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartBreak(5)));
}

/// Modal drawer showing multi-day per-project trend, app shares, and historical notes (`ProjectDossier`).
/// Under Privacy Mode (`P`), all project names, browser site suffixes, and notes are scrubbed via
/// `Redactor::redact_project_dossier`.
#[allow(clippy::too_many_arguments)]
pub fn render_project_dossier_modal(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    width_dip: f32,
    height_dip: f32,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let Some(ref raw_dossier) = ui.dossier_data else {
        return;
    };
    let is_en = snapshot.config.language.is_en();
    let mut redactor = make_seeded_redactor(snapshot, PeriodScope::Day, privacy_mode);
    let dossier = redactor.redact_project_dossier(raw_dossier);

    let scrim = ColorF::rgba(0, 0, 0, if theme.is_dark { 0.52 } else { 0.24 });
    fill_rect(rt, rect_f(0.0, 0.0, width_dip, height_dip), scrim);

    let card_w = (width_dip - 64.0).clamp(540.0, 720.0);
    let card_h = (height_dip - 56.0).clamp(390.0, 520.0);
    let cx = ((width_dip - card_w) * 0.5).floor();
    let cy = ((height_dip - card_h) * 0.5).floor();
    let card = rect_f(cx, cy, card_w, card_h);
    ui.dossier_card_bounds = Some(card);

    fill_round_rect(
        rt,
        rect_f(cx + 3.0, cy + 8.0, card_w, card_h),
        12.0,
        ColorF::rgba(0, 0, 0, 0.34 * theme.shadow_alpha),
    );
    fill_round_rect(rt, card, 12.0, theme.surface);
    stroke_round_rect(rt, card, 12.0, theme.border, 1.0);

    let pad = 20.0;
    // Header: Project Name + Sensitive Lock Pill + Window Days Toggle (`14天 | 30天 | 90天`) + Close
    let close_r = rect_f(card.right - pad - 24.0, card.top + 14.0, 24.0, 24.0);
    let close_hov = ui.is_hovered(&close_r);
    if close_hov {
        fill_round_rect(rt, close_r, 6.0, theme.hover);
    }
    draw_text(rt, "×", &fonts.ui_section, rect_f(close_r.left + 6.0, close_r.top + 1.0, 14.0, 20.0), theme.sub);
    hits.push(close_r, HitId::DossierClose);

    let mut wx = close_r.left - 8.0;
    for days in [90u32, 30, 14] {
        let wr = rect_f(wx - 44.0, card.top + 15.0, 44.0, 22.0);
        let act = ui.dossier_window_days == days;
        let hov = ui.is_hovered(&wr);
        let day_lbl = if is_en {
            format!("{days}d")
        } else {
            format!("{days}天")
        };
        draw_pill_badge(
            rt,
            fonts,
            wr,
            &day_lbl,
            if act { theme.accent_soft } else if hov { theme.hover } else { theme.surface_subtle },
            if act { theme.accent } else { theme.sub },
            Some(if act { theme.accent.with_alpha(0.55) } else { theme.border }),
        );
        hits.push(wr, HitId::DossierWindowDays(days));
        wx = wr.left - 5.0;
    }

    let title_max_w = (wx - 12.0 - (card.left + pad)).max(120.0);
    let title_txt = if is_en {
        format!("{} · Dossier", dossier.project_name)
    } else {
        format!("{} · 投入档案", dossier.project_name)
    };
    let title_w = factories.measure_text_width(&title_txt, &fonts.ui_brand).min(title_max_w);
    draw_text(
        rt,
        &title_txt,
        &fonts.ui_brand,
        rect_f(card.left + pad, card.top + 13.0, title_w + 4.0, 24.0),
        theme.text,
    );
    let sens_w = if is_en { 142.0 } else { 122.0 };
    if dossier.sensitive && card.left + pad + title_w + sens_w + 14.0 < wx {
        draw_pill_badge(
            rt,
            fonts,
            rect_f(card.left + pad + title_w + 10.0, card.top + 16.0, sens_w, 18.0),
            tr(is_en, "敏感 · 导出自动匿名", "Sensitive · Auto-masked"),
            theme.amber_soft,
            theme.amber_text,
            Some(theme.amber.with_alpha(0.45)),
        );
    }
    let span_sub = if is_en {
        format!(
            "{} to {} · Last {} days",
            dossier.start_date, dossier.end_date, dossier.window_days
        )
    } else {
        format!("{} 至 {} · 近 {} 天汇总", dossier.start_date, dossier.end_date, dossier.window_days)
    };
    draw_text(
        rt,
        &span_sub,
        &fonts.mono_small,
        rect_f(card.left + pad, card.top + 38.0, card_w - pad * 2.0, 16.0),
        theme.muted,
    );
    draw_h_divider(rt, card.left + 1.0, card.right - 1.0, card.top + 60.0, theme.border);

    // KPI Summary Strip (4 open metrics)
    let kpi_y = card.top + 70.0;
    let col_w = ((card_w - pad * 2.0) / 4.0).floor();
    let deep_pct = pct_u8(dossier.deep_secs, dossier.total_secs);
    let metrics = [
        (
            tr(is_en, "累计投入", "Total Time"),
            fmt_duration(dossier.total_secs),
            theme.text,
        ),
        (
            tr(is_en, "深度专注", "Deep Focus"),
            format!("{} ({deep_pct}%)", fmt_duration(dossier.deep_secs)),
            theme.accent,
        ),
        (
            tr(is_en, "活跃天数", "Active Days"),
            if is_en {
                format!("{} / {}d", dossier.active_days, dossier.window_days)
            } else {
                format!("{} / {} 天", dossier.active_days, dossier.window_days)
            },
            theme.text,
        ),
        (
            tr(is_en, "活跃日均", "Daily Avg"),
            fmt_duration(dossier.avg_active_day_secs),
            theme.text,
        ),
    ];
    for (i, (lbl, val, col)) in metrics.iter().enumerate() {
        let mx = card.left + pad + i as f32 * col_w;
        draw_text(rt, lbl, &fonts.ui_micro, rect_f(mx, kpi_y, col_w - 8.0, 14.0), theme.muted);
        draw_text(rt, val, &fonts.mono_med, rect_f(mx, kpi_y + 16.0, col_w - 8.0, 22.0), *col);
    }

    // Daily Trend Bar Chart
    let chart_top = kpi_y + 46.0;
    let chart_h = 84.0;
    let chart_r = rect_f(card.left + pad, chart_top, card_w - pad * 2.0, chart_h);
    draw_inset_well(rt, chart_r, 8.0, theme);
    if dossier.daily_series.is_empty() || dossier.total_secs == 0 {
        draw_text(
            rt,
            tr(is_en, "该窗口内暂无投入记录", "No activity in this window"),
            &fonts.ui_small_center,
            chart_r,
            theme.muted,
        );
    } else {
        let max_s = dossier.daily_series.iter().map(|d| d.total_secs).max().unwrap_or(1).max(1) as f32;
        let plot = rect_f(chart_r.left + 12.0, chart_r.top + 10.0, chart_r.right - chart_r.left - 24.0, chart_h - 28.0);
        let n = dossier.daily_series.len().max(1);
        let slot_w = (plot.right - plot.left) / n as f32;
        let bar_w = (slot_w * 0.65).clamp(2.5, 16.0);
        for (idx, pt) in dossier.daily_series.iter().enumerate() {
            let bx = plot.left + idx as f32 * slot_w + (slot_w - bar_w) * 0.5;
            let th = (pt.total_secs as f32 / max_s * (plot.bottom - plot.top)).min(plot.bottom - plot.top);
            let dh = (pt.deep_secs as f32 / max_s * (plot.bottom - plot.top)).min(th);
            if th >= 1.0 {
                fill_round_rect(rt, rect_f(bx, plot.bottom - th, bar_w, th), 1.5, theme.cat_engineering.with_alpha(0.35));
            }
            if dh >= 1.0 {
                fill_round_rect(rt, rect_f(bx, plot.bottom - dh, bar_w, dh), 1.5, theme.accent);
            }
            if idx == 0 || idx + 1 == n || idx == n / 2 {
                let md = pt.date.get(5..).unwrap_or(&pt.date);
                draw_text(rt, md, &fonts.mono_small_center, rect_f(bx - 16.0, plot.bottom + 3.0, 36.0, 12.0), theme.muted);
            }
        }
    }

    // Bottom 2 Columns: Left = App Breakdown Shares | Right = Scrollable Recent Notes
    let body_top = chart_r.bottom + 14.0;
    let body_h = (card.bottom - pad - body_top).max(110.0);
    let col_gap = 16.0;
    let left_w = ((card_w - pad * 2.0 - col_gap) * 0.48).floor();
    let right_w = card_w - pad * 2.0 - col_gap - left_w;
    let apps_r = rect_f(card.left + pad, body_top, left_w, body_h);
    let notes_r = rect_f(apps_r.right + col_gap, body_top, right_w, body_h);

    draw_text(
        rt,
        tr(is_en, "主要使用软件", "Top Apps"),
        &fonts.ui_reg_semi,
        rect_f(apps_r.left, apps_r.top, left_w, 18.0),
        theme.text,
    );
    let mut ay = apps_r.top + 24.0;
    if dossier.apps.is_empty() {
        draw_text(
            rt,
            tr(is_en, "暂无软件分布", "No app breakdown"),
            &fonts.ui_small,
            rect_f(apps_r.left, ay, left_w, 20.0),
            theme.muted,
        );
    } else {
        for app in dossier.apps.iter().take(6) {
            if ay + 24.0 > apps_r.bottom {
                break;
            }
            draw_text(rt, &app.display_name, &fonts.ui_small, rect_f(apps_r.left, ay, left_w - 86.0, 16.0), theme.text);
            draw_text(
                rt,
                &format!("{} ({}%)", fmt_duration(app.total_secs), app.share_pct),
                &fonts.mono_small_right,
                rect_f(apps_r.right - 84.0, ay, 84.0, 16.0),
                theme.sub,
            );
            let frac = (app.share_pct as f32 / 100.0).clamp(0.02, 1.0);
            fill_round_rect(rt, rect_f(apps_r.left, ay + 18.0, left_w, 3.5), 1.75, theme.grid);
            fill_round_rect(rt, rect_f(apps_r.left, ay + 18.0, left_w * frac, 3.5), 1.75, theme.accent);
            ay += 27.0;
        }
    }

    let notes_hdr = if is_en {
        format!("Recent Notes ({})", dossier.recent_notes.len())
    } else {
        format!("历史备注 ({})", dossier.recent_notes.len())
    };
    draw_text(
        rt,
        &notes_hdr,
        &fonts.ui_reg_semi,
        rect_f(notes_r.left, notes_r.top, right_w, 18.0),
        theme.text,
    );
    let notes_vp = rect_f(notes_r.left, notes_r.top + 24.0, right_w, (body_h - 24.0).max(40.0));
    if dossier.recent_notes.is_empty() {
        draw_inset_well(rt, notes_vp, 7.0, theme);
        draw_text(
            rt,
            tr(
                is_en,
                "暂无时段备注 · 可在时间轴点选片段添加",
                "No segment notes yet · click a timeline block to add one",
            ),
            &fonts.ui_micro_center,
            notes_vp,
            theme.muted,
        );
    } else {
        let item_h = 38.0;
        let content_h = dossier.recent_notes.len() as f32 * item_h;
        let view_h = notes_vp.bottom - notes_vp.top;
        ui.dossier_scroll = ui.dossier_scroll.clamp(0.0, (content_h - view_h).max(0.0));
        push_clip(rt, notes_vp);
        for (i, n) in dossier.recent_notes.iter().enumerate() {
            let ny = notes_vp.top + i as f32 * item_h - ui.dossier_scroll;
            if ny + item_h < notes_vp.top || ny > notes_vp.bottom {
                continue;
            }
            let nr = rect_f(notes_vp.left, ny, right_w - 8.0, item_h - 4.0);
            fill_round_rect(rt, nr, 6.0, theme.surface_subtle);
            draw_text(
                rt,
                &format!("{} · {}", n.date, fmt_sod_range(n.start_sod, n.end_sod)),
                &fonts.mono_small,
                rect_f(nr.left + 8.0, nr.top + 3.0, nr.right - nr.left - 16.0, 14.0),
                theme.muted,
            );
            draw_text(
                rt,
                &n.note,
                &fonts.ui_micro,
                rect_f(nr.left + 8.0, nr.top + 17.0, nr.right - nr.left - 16.0, 15.0),
                theme.text,
            );
        }
        pop_clip(rt);
        draw_scrollbar(rt, rect_f(notes_vp.right - 5.0, notes_vp.top, 5.0, view_h), content_h, view_h, ui.dossier_scroll, theme);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_projects_card(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    projects: &[ProjectBreakdown],
    rules: &RulesConfig,
    redactor: &mut Redactor,
    is_en: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) -> Option<RowTooltip> {
    draw_card(rt, r, 12.0, theme);

    let cw = r.right - r.left;
    let header_h = 36.0;

    draw_text(
        rt,
        tr(is_en, "项目", "Projects"),
        &fonts.ui_section,
        rect_f(r.left + 18.0, r.top + 10.0, 96.0, 20.0),
        theme.text,
    );

    // Quiet borderless text sort toggle (`时长  深度` / `Time  Deep`)
    let s_w = if is_en { 38.0 } else { 32.0 };
    let s2_r = rect_f(r.right - 16.0 - s_w, r.top + 10.0, s_w, 20.0);
    let s1_r = rect_f(s2_r.left - 4.0 - s_w, r.top + 10.0, s_w, 20.0);
    for (sr, lbl, active, val) in [
        (s1_r, tr(is_en, "时长", "Time"), !ui.project_sort_deep, false),
        (s2_r, tr(is_en, "深度", "Deep"), ui.project_sort_deep, true),
    ] {
        let hov = ui.is_hovered(&sr);
        draw_text(
            rt,
            lbl,
            &fonts.ui_small_center,
            sr,
            if active {
                theme.text
            } else if hov {
                theme.sub
            } else {
                theme.muted
            },
        );
        hits.push(sr, HitId::ProjectSortToggle(val));
    }

    let raw_h = (r.bottom - r.top - header_h - 10.0).max(44.0);
    let row_h = 44.0;
    let vis_rows = (raw_h / row_h).floor().max(1.0);
    let fitted_h = (vis_rows * row_h).min(raw_h);
    let vp_top = (r.top + header_h + 6.0).floor();
    let vp = rect_f(r.left + 8.0, vp_top, cw - 16.0, fitted_h);
    let view_h = vp.bottom - vp.top;

    if projects.is_empty() {
        draw_text(
            rt,
            tr(is_en, "暂无项目投入记录", "No project activity recorded"),
            &fonts.ui_small_center,
            vp,
            theme.muted,
        );
        return None;
    }

    let mut ordered: Vec<(usize, &ProjectBreakdown)> = projects.iter().enumerate().collect();
    if ui.project_sort_deep {
        ordered.sort_by(|a, b| {
            b.1.deep_secs
                .cmp(&a.1.deep_secs)
                .then_with(|| b.1.total_secs.cmp(&a.1.total_secs))
        });
    } else {
        ordered.sort_by(|a, b| b.1.total_secs.cmp(&a.1.total_secs));
    }

    let max_secs = projects
        .iter()
        .map(|p| p.total_secs)
        .max()
        .unwrap_or(1)
        .max(1) as f32;

    let content_h = ordered.len() as f32 * row_h;
    let max_scroll = (content_h - view_h).max(0.0);
    ui.project_scroll = ui.project_scroll.clamp(0.0, max_scroll);

    let sb_pad = if content_h > view_h + 1.0 { 9.0 } else { 0.0 };
    let row_w = (vp.right - vp.left - sb_pad).max(120.0);
    let mouse_in_vp = ui.cat_picker.is_none()
        && ui
            .mouse_dip
            .map(|(mx, my)| hit_rect(&vp, mx, my))
            .unwrap_or(false);

    let mut hover_tip: Option<RowTooltip> = None;

    let any_proj_sel = ui.selected_project.is_some();
    push_clip(rt, vp);
    for (vis_idx, (orig_idx, proj)) in ordered.iter().enumerate() {
        let ry = vp.top + vis_idx as f32 * row_h - ui.project_scroll;
        if ry + row_h < vp.top || ry > vp.bottom {
            continue;
        }
        let rr = rect_f(vp.left, ry, row_w, row_h - 4.0);
        let is_selected = ui.selected_project.as_deref() == Some(proj.name.as_str());
        let is_hov = mouse_in_vp && ui.is_hovered(&rr);
        let row_dim = any_proj_sel && !is_selected && !is_hov;

        if is_selected {
            fill_round_rect(rt, rr, 6.0, theme.accent_soft);
            stroke_round_rect(rt, rr, 6.0, theme.accent.with_alpha(0.70), 1.15);
            fill_round_rect(
                rt,
                rect_f(rr.left + 2.5, rr.top + 8.0, 3.0, (rr.bottom - rr.top - 16.0).max(12.0)),
                1.5,
                theme.accent,
            );
        } else if is_hov {
            fill_round_rect(rt, rr, 6.0, theme.hover);
        }

        let cat_col = theme.category_def_color(rules, proj.category, proj.category_id.as_deref());
        fill_round_rect(
            rt,
            rect_f(rr.left + 8.5, rr.top + 10.5, 7.0, 7.0),
            2.0,
            if row_dim { cat_col.with_alpha(0.26) } else { cat_col },
        );

        let disp_name = redactor.project(&proj.name);
        let dur_str = fmt_duration(proj.total_secs);
        let pct_str = format!("{}%", proj.share_pct);

        let pct_w = 30.0;
        let dur_w = 50.0;
        let dossier_w = if is_en { 46.0 } else { 34.0 };
        let right_edge = rr.right - 8.0;
        let dossier_r = rect_f(right_edge - dossier_w, rr.top + 5.0, dossier_w, 18.0);
        let dossier_hov = mouse_in_vp && ui.is_hovered(&dossier_r);
        if dossier_hov || is_selected || is_hov {
            fill_round_rect(
                rt,
                dossier_r,
                4.0,
                if dossier_hov { theme.accent_soft } else { theme.surface_subtle },
            );
        }
        draw_text(
            rt,
            tr(is_en, "档案", "Dossier"),
            &fonts.ui_micro_center,
            dossier_r,
            if dossier_hov {
                theme.accent
            } else if is_hov || is_selected {
                theme.sub
            } else if row_dim {
                theme.muted.with_alpha(0.35)
            } else {
                theme.muted.with_alpha(0.75)
            },
        );
        let metrics_right = dossier_r.left - 4.0;
        draw_text(
            rt,
            &pct_str,
            &fonts.mono_small_right,
            rect_f(metrics_right - pct_w, rr.top + 5.0, pct_w, 18.0),
            if row_dim { theme.muted.with_alpha(0.45) } else { theme.sub },
        );
        draw_text(
            rt,
            &dur_str,
            &fonts.mono_med_right,
            rect_f(metrics_right - pct_w - dur_w - 4.0, rr.top + 5.0, dur_w, 18.0),
            if row_dim { theme.sub.with_alpha(0.48) } else { theme.text },
        );

        let name_x = rr.left + 21.0;
        let name_zone_right = metrics_right - pct_w - dur_w - 10.0;
        let name_avail = (name_zone_right - name_x).max(40.0);
        let measured_name = factories
            .measure_text_width(&disp_name, &fonts.ui_reg_semi)
            .min(name_avail);

        draw_text(
            rt,
            &disp_name,
            &fonts.ui_reg_semi,
            rect_f(name_x, rr.top + 5.0, measured_name + 2.0, 18.0),
            if row_dim { theme.sub.with_alpha(0.50) } else { theme.text },
        );

        // Cross-app source chips (scrubbed through Redactor in Privacy Mode)
        let mut scrubbed = Vec::new();
        for s in &proj.sources {
            let sc = redactor.source_chip(s);
            if !sc.is_empty() && !scrubbed.contains(&sc) {
                scrubbed.push(sc);
            }
        }
        let src_x = name_x + measured_name + 8.0;
        let src_avail = name_zone_right - src_x;
        if src_avail >= 44.0 && !scrubbed.is_empty() {
            let src_txt = scrubbed.join(" · ");
            draw_text(
                rt,
                &src_txt,
                &fonts.ui_micro,
                rect_f(src_x, rr.top + 6.0, src_avail, 16.0),
                if row_dim { theme.muted.with_alpha(0.38) } else { theme.muted },
            );
        }

        // Single clean full-width thin dual-layer progress bar (deep detail moves cleanly to hover!)
        let bar_x = name_x;
        let bar_w = (right_edge - bar_x).max(60.0);
        let total_frac = proj.total_secs as f32 / max_secs;
        let deep_frac = proj.deep_secs as f32 / max_secs;
        draw_dual_bar(
            rt,
            rect_f(bar_x, rr.top + 28.0, bar_w, 4.5),
            total_frac,
            deep_frac,
            theme.grid,
            cat_col.with_alpha(if row_dim { 0.14 } else { 0.38 }),
            if row_dim { theme.accent.with_alpha(0.22) } else { theme.accent },
        );

        if is_hov {
            let mut lines = vec![
                TooltipLine::title(disp_name.clone()),
                TooltipLine::mono(
                    if is_en {
                        format!(
                            "Total {} ({}%) · Deep {} · {} switches",
                            dur_str,
                            proj.share_pct,
                            fmt_duration(proj.deep_secs),
                            proj.switches
                        )
                    } else {
                        format!(
                            "总计 {} ({}%) · 深度 {} · {} 次切换",
                            dur_str,
                            proj.share_pct,
                            fmt_duration(proj.deep_secs),
                            proj.switches
                        )
                    },
                    Some(theme.accent),
                ),
            ];
            if !scrubbed.is_empty() {
                lines.push(TooltipLine::muted(if is_en {
                    format!("Sources: {}", scrubbed.join(" · "))
                } else {
                    format!("来源：{}", scrubbed.join(" · "))
                }));
            }
            let (mx, my) = ui.mouse_dip.unwrap_or((rr.left + 120.0, rr.top + 20.0));
            hover_tip = Some(RowTooltip {
                anchor_x: mx,
                anchor_y: my - 10.0,
                lines,
            });
        }

        let hit_r = D2D_RECT_F {
            left: rr.left,
            top: rr.top.max(vp.top),
            right: rr.right,
            bottom: rr.bottom.min(vp.bottom),
        };
        if hit_r.bottom > hit_r.top {
            hits.push(hit_r, HitId::ProjectRow(*orig_idx));
            let d_hit = D2D_RECT_F {
                left: dossier_r.left,
                top: dossier_r.top.max(vp.top),
                right: dossier_r.right,
                bottom: dossier_r.bottom.min(vp.bottom),
            };
            if d_hit.bottom > d_hit.top {
                hits.push(d_hit, HitId::OpenProjectDossier(proj.name.clone()));
            }
        }
    }
    pop_clip(rt);

    draw_scrollbar(
        rt,
        rect_f(vp.right - 5.0, vp.top, 5.0, view_h),
        content_h,
        view_h,
        ui.project_scroll,
        theme,
    );

    hover_tip
}

#[allow(clippy::too_many_arguments)]
fn draw_apps_card(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    apps: &[AppBreakdown],
    day_for_drilldown: Option<&DaySummary>,
    app_paths: &BTreeMap<String, String>,
    rules: &RulesConfig,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    icon_cache: &mut AppIconCache,
    redactor: &mut Redactor,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) -> Option<RowTooltip> {
    draw_card(rt, r, 12.0, theme);
    TODAY_APP_PILL_RECTS.with(|m| m.borrow_mut().clear());

    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let header_h = 36.0;

    let hdr_w = if is_en { 96.0 } else { 56.0 };
    draw_text(
        rt,
        tr(is_en, "应用", "Apps & Sites"),
        &fonts.ui_section,
        rect_f(r.left + 18.0, r.top + 10.0, hdr_w, 20.0),
        theme.text,
    );

    // Quiet borderless text sort toggle (`时长  打断` / `Time  Interrupts`)
    let s1_w = if is_en { 36.0 } else { 32.0 };
    let s2_w = if is_en { 62.0 } else { 32.0 };
    let s2_r = rect_f(r.right - 16.0 - s2_w, r.top + 10.0, s2_w, 20.0);
    let sort_left = s2_r.left - 4.0 - s1_w;
    let s1_r = rect_f(sort_left, r.top + 10.0, s1_w, 20.0);
    for (sr, lbl, active, val) in [
        (s1_r, tr(is_en, "时长", "Time"), !ui.app_sort_interrupts, false),
        (s2_r, tr(is_en, "打断", "Interrupts"), ui.app_sort_interrupts, true),
    ] {
        let hov = ui.is_hovered(&sr);
        draw_text(
            rt,
            lbl,
            &fonts.ui_small_center,
            sr,
            if active {
                theme.text
            } else if hov {
                theme.sub
            } else {
                theme.muted
            },
        );
        hits.push(sr, HitId::AppSortToggle(val));
    }

    // Active Filter Pill ONLY when a filter is active (zero inert header clutter!)
    let custom_filter_id = current_custom_cat_filter();
    let filter_x = r.left + if is_en { 112.0 } else { 64.0 };
    let filter_max_w = (sort_left - filter_x - 8.0).max(0.0);
    if let Some(sel_p) = ui.selected_project.as_deref() {
        let lbl = format!("{} ×", redactor.project(sel_p));
        let pw = (factories.measure_text_width(&lbl, &fonts.ui_micro) + 16.0)
            .clamp(56.0, filter_max_w.max(56.0));
        if filter_max_w >= 56.0 {
            let pr = rect_f(filter_x, r.top + 9.0, pw, 20.0);
            draw_pill_badge(
                rt,
                fonts,
                pr,
                &lbl,
                theme.accent_soft,
                theme.accent,
                Some(theme.accent.with_alpha(0.5)),
            );
            hits.push(pr, HitId::AppClearFilter);
        }
    } else if let Some(ref cid) = custom_filter_id {
        let def = resolve_category(rules, Category::from_id(cid), Some(cid));
        let lbl = format!("{} ×", redactor.category_short_name(&def));
        let pw = (factories.measure_text_width(&lbl, &fonts.ui_micro) + 16.0)
            .clamp(56.0, filter_max_w.max(56.0));
        if filter_max_w >= 56.0 {
            let pr = rect_f(filter_x, r.top + 9.0, pw, 20.0);
            let col = theme.palette_color(&def.color_key);
            draw_pill_badge(
                rt,
                fonts,
                pr,
                &lbl,
                theme.palette_soft(&def.color_key),
                theme.palette_text(&def.color_key),
                Some(col.with_alpha(0.5)),
            );
            hits.push(pr, HitId::AppClearFilter);
        }
    } else if let Some(cat) = ui.timeline_cat_filter {
        let def = resolve_category(rules, cat, None);
        let lbl = format!("{} ×", redactor.category_short_name(&def));
        let pw = (factories.measure_text_width(&lbl, &fonts.ui_micro) + 16.0)
            .clamp(56.0, filter_max_w.max(56.0));
        if filter_max_w >= 56.0 {
            let pr = rect_f(filter_x, r.top + 9.0, pw, 20.0);
            let col = theme.palette_color(&def.color_key);
            draw_pill_badge(
                rt,
                fonts,
                pr,
                &lbl,
                theme.palette_soft(&def.color_key),
                theme.palette_text(&def.color_key),
                Some(col.with_alpha(0.5)),
            );
            hits.push(pr, HitId::AppClearFilter);
        }
    }

    // Contextual zero-nag browser domain tip when real user has large unsplit browser usage
    let show_uia_tip = day_for_drilldown.is_some() && should_show_browser_uia_tip(snapshot, ui);
    let mut extra_top = 0.0;
    if show_uia_tip {
        let tip_r = rect_f(r.left + 14.0, r.top + header_h + 2.0, cw - 28.0, 26.0);
        fill_round_rect(rt, tip_r, 6.0, theme.accent_soft);
        draw_text(
            rt,
            tr(
                is_en,
                "检测到浏览器未拆分站点 · 开启仅读主机名",
                "Unsplit browser detected · Enable hostname-only split",
            ),
            &fonts.ui_micro,
            rect_f(tip_r.left + 10.0, tip_r.top, cw - 116.0, 26.0),
            theme.sub,
        );
        let en_w = if is_en { 46.0 } else { 40.0 };
        let en_r = rect_f(tip_r.right - 26.0 - en_w, tip_r.top + 3.0, en_w, 20.0);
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

        let dis_r = rect_f(tip_r.right - 22.0, tip_r.top + 3.0, 18.0, 20.0);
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
        extra_top = 32.0;
    }

    let raw_h = (r.bottom - r.top - header_h - extra_top - 10.0).max(40.0);
    let base_row_h = 40.0;
    let expand_extra = 32.0;
    let vis_rows = (raw_h / base_row_h).floor().max(1.0);
    let fitted_h = if ui.selected_app.is_some() {
        raw_h
    } else {
        (vis_rows * base_row_h).min(raw_h)
    };
    let vp_top = (r.top + header_h + extra_top + 4.0).floor();
    let vp = rect_f(r.left + 10.0, vp_top, cw - 20.0, fitted_h);
    let view_h = vp.bottom - vp.top;

    let project = ui.selected_project.as_deref();
    let mut filtered: Vec<(usize, &AppBreakdown)> = apps
        .iter()
        .enumerate()
        .filter(|(_, a)| {
            if a.usage(project).0 == 0 {
                return false;
            }
            if let Some(ref cid) = custom_filter_id {
                if a.category_id.as_deref() != Some(cid.as_str()) {
                    return false;
                }
            } else if let Some(cat) = ui.timeline_cat_filter {
                let app_cid = a
                    .category_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| a.category.builtin_id());
                if !app_cid.eq_ignore_ascii_case(cat.builtin_id()) {
                    return false;
                }
            }
            true
        })
        .collect();

    if ui.app_sort_interrupts {
        filtered.sort_by(|a, b| {
            b.1.is_distraction
                .cmp(&a.1.is_distraction)
                .then_with(|| b.1.usage(project).1.cmp(&a.1.usage(project).1))
                .then_with(|| b.1.usage(project).0.cmp(&a.1.usage(project).0))
        });
    } else {
        filtered.sort_by(|a, b| b.1.usage(project).0.cmp(&a.1.usage(project).0));
    }

    if filtered.is_empty() {
        draw_text(
            rt,
            if ui.selected_project.is_some()
                || ui.timeline_cat_filter.is_some()
                || custom_filter_id.is_some()
            {
                tr(is_en, "当前筛选条件下无应用记录", "No apps match the current filter")
            } else {
                tr(is_en, "暂无应用活动记录", "No app activity recorded")
            },
            &fonts.ui_small_center,
            vp,
            theme.muted,
        );
        return None;
    }

    let content_h: f32 = filtered
        .iter()
        .map(|(_, app)| {
            let is_sel = ui
                .selected_app
                .as_ref()
                .is_some_and(|(e, d)| app.app_exe.eq_ignore_ascii_case(e) && app.domain == *d);
            if is_sel {
                base_row_h + expand_extra
            } else {
                base_row_h
            }
        })
        .sum();
    let max_scroll = (content_h - view_h).max(0.0);
    ui.app_scroll = ui.app_scroll.clamp(0.0, max_scroll);

    let sb_pad = if content_h > view_h + 1.0 { 9.0 } else { 0.0 };
    let row_w = (vp.right - vp.left - sb_pad).max(120.0);
    let mouse_in_vp = ui.cat_picker.is_none()
        && ui
            .mouse_dip
            .map(|(mx, my)| hit_rect(&vp, mx, my))
            .unwrap_or(false);

    let mut hover_tip: Option<RowTooltip> = None;

    let max_app_secs = filtered
        .iter()
        .map(|(_, a)| a.usage(project).0)
        .max()
        .unwrap_or(1)
        .max(1) as f32;

    let any_app_sel = ui.selected_app.is_some();
    push_clip(rt, vp);
    let mut cur_y = vp.top - ui.app_scroll;
    for (orig_idx, app) in filtered.iter() {
        let is_selected = ui
            .selected_app
            .as_ref()
            .is_some_and(|(e, d)| app.app_exe.eq_ignore_ascii_case(e) && app.domain == *d);
        let row_h = if is_selected {
            base_row_h + expand_extra
        } else {
            base_row_h
        };
        let ry = cur_y;
        cur_y += row_h;
        if ry + row_h < vp.top || ry > vp.bottom {
            continue;
        }
        let rr = rect_f(vp.left, ry, row_w, row_h - 3.0);
        let is_picker_target = matches!(
            &ui.cat_picker,
            Some(CategoryPickerState {
                target: CategoryPickerTarget::TodayApp { app_exe, domain, .. },
                ..
            }) if app_exe.eq_ignore_ascii_case(&app.app_exe) && *domain == app.domain
        );
        let is_hov = mouse_in_vp && ui.is_hovered(&rr);
        let row_dim = any_app_sel && !is_selected && !is_hov && !is_picker_target;
        if is_picker_target || is_selected {
            fill_round_rect(rt, rr, 7.0, theme.accent_soft);
            stroke_round_rect(rt, rr, 7.0, theme.accent.with_alpha(0.68), 1.15);
            if is_selected {
                fill_round_rect(
                    rt,
                    rect_f(rr.left + 2.5, rr.top + 9.0, 3.0, 18.0),
                    1.5,
                    theme.accent,
                );
            }
        } else if is_hov {
            fill_round_rect(rt, rr, 7.0, theme.hover);
        }

        let cat_def = resolve_category(rules, app.category, app.category_id.as_deref());
        let cat_col = theme.palette_color(&cat_def.color_key);
        let cat_soft = theme.palette_soft(&cat_def.color_key);
        let cat_fg = theme.palette_text(&cat_def.color_key);

        // Element 1: Crisp 18×18 Native Windows App Icon (or Swiss Monogram) — no cluttered left bar tick
        let disp_app = redactor.app_display_name(&app.display_name, None);
        let exe_key = app.app_exe.to_ascii_lowercase();
        let full_path = if privacy_mode {
            None
        } else {
            app_paths.get(&exe_key).map(String::as_str)
        };
        let icon_r = rect_f(rr.left + 8.0, rr.top + 9.0, 18.0, 18.0);
        draw_app_icon_or_monogram(
            rt,
            fonts,
            theme,
            icon_cache,
            icon_r,
            &app.app_exe,
            full_path,
            &disp_app,
            cat_col,
        );

        // Element 3 (rightmost): Tabular duration
        let right_edge = rr.right - 10.0;
        let dur_w = 54.0;
        let dur_x = right_edge - dur_w;
        draw_text(
            rt,
            &fmt_duration(app.usage(project).0),
            &fonts.mono_med_right,
            rect_f(dur_x, rr.top + 5.0, dur_w, 18.0),
            if row_dim { theme.sub.with_alpha(0.48) } else { theme.text },
        );

        // Hover-only (or selected-row) quick-recategorize pill (`def.short_name ▾`)
        let mut left_limit = dur_x - 8.0;
        let mut pill_r_opt: Option<D2D_RECT_F> = None;
        let mut pill_hov = false;
        if is_hov || is_picker_target || is_selected {
            let pill_lbl = format!("{} ▾", redactor.category_short_name(&cat_def));
            let pill_w = (factories.measure_text_width(&pill_lbl, &fonts.ui_micro) + 14.0)
                .clamp(46.0, if row_w < 410.0 { 66.0 } else { 78.0 });
            let pill_x = dur_x - pill_w - 8.0;
            let pill_r = rect_f(pill_x, rr.top + 5.0, pill_w, 18.0);
            pill_hov = mouse_in_vp && ui.is_hovered(&pill_r);
            draw_pill_badge(
                rt,
                fonts,
                pill_r,
                &pill_lbl,
                if pill_hov || is_picker_target {
                    cat_col.with_alpha(if theme.is_dark { 0.28 } else { 0.20 })
                } else {
                    cat_soft
                },
                cat_fg,
                if is_picker_target {
                    Some(theme.accent)
                } else {
                    None
                },
            );
            TODAY_APP_PILL_RECTS.with(|m| {
                m.borrow_mut().insert(*orig_idx, pill_r);
            });
            pill_r_opt = Some(pill_r);
            left_limit = pill_x - 8.0;
        } else if ui.app_sort_interrupts && app.is_distraction && app.usage(project).1 >= 3 {
            let sw_lbl = format!("×{}", app.usage(project).1);
            let sw_w = 28.0;
            if left_limit - sw_w - (rr.left + 36.0) >= 72.0 {
                draw_text(
                    rt,
                    &sw_lbl,
                    &fonts.mono_small_right,
                    rect_f(left_limit - sw_w, rr.top + 6.0, sw_w, 16.0),
                    theme.danger,
                );
                left_limit -= sw_w + 6.0;
            }
        }

        // Element 2: Clean App / Site display name
        let name_x = rr.left + 35.0;
        let avail = (left_limit - name_x).max(48.0);
        draw_text(
            rt,
            &disp_app,
            &fonts.ui_reg,
            rect_f(name_x, rr.top + 5.0, avail, 18.0),
            if row_dim { theme.sub.with_alpha(0.50) } else { theme.text },
        );

        // Element 4: Sleek 3.5 DIP proportional duration bar in category color (Trace/ScreenTime style)
        let bar_w = (right_edge - name_x).max(48.0);
        let frac = (app.usage(project).0 as f32 / max_app_secs).clamp(0.02, 1.0);
        let bar_r = rect_f(name_x, rr.top + 27.5, bar_w, 3.5);
        fill_round_rect(rt, bar_r, 1.75, theme.grid);
        fill_round_rect(
            rt,
            rect_f(bar_r.left, bar_r.top, (bar_w * frac).max(3.5), 3.5),
            1.75,
            cat_col.with_alpha(if row_dim {
                if theme.is_dark { 0.22 } else { 0.18 }
            } else if theme.is_dark {
                0.85
            } else {
                0.78
            }),
        );

        // In-place App Drilldown Drawer when row is clicked (shows exact spans + title hint!)
        if is_selected {
            let detail = if let Some(day) = day_for_drilldown {
                let (cnt, spans) = summarize_app_spans(day, &app.app_exe, app.domain.as_deref(), project, 3);
                if !spans.is_empty() {
                    if is_en {
                        format!("{cnt} spans · {spans}")
                    } else {
                        format!("{cnt} 段 · {spans}")
                    }
                } else {
                    let cat_disp = redactor.category_name(&cat_def);
                    if is_en {
                        format!("{cat_disp} · {} switches", app.usage(project).1)
                    } else {
                        format!("{cat_disp} · {} 次切入", app.usage(project).1)
                    }
                }
            } else {
                let cat_disp = redactor.category_name(&cat_def);
                if is_en {
                    format!("{cat_disp} · {} switches", app.usage(project).1)
                } else {
                    format!("{cat_disp} · {} 次切入", app.usage(project).1)
                }
            };
            draw_text(
                rt,
                &detail,
                &fonts.mono_small,
                rect_f(name_x, rr.top + 38.0, bar_w, 18.0),
                theme.sub,
            );
        }

        // Hover tooltip reveals full window title (when P OFF) + category + switch count
        if is_hov && !pill_hov {
            let mut lines = vec![TooltipLine::title(disp_app.clone())];
            if !privacy_mode && project.is_none()
                && !app.top_hint.is_empty()
                && !app.top_hint.eq_ignore_ascii_case(&app.display_name)
            {
                lines.push(TooltipLine::mono(app.top_hint.clone(), Some(theme.text)));
            }
            let cat_disp = redactor.category_name(&cat_def);
            lines.push(TooltipLine::muted(if is_en {
                format!(
                    "{} · {} · {} switches",
                    cat_disp,
                    fmt_duration(app.usage(project).0),
                    app.usage(project).1
                )
            } else {
                format!(
                    "{} · {} · {} 次切入",
                    cat_disp,
                    fmt_duration(app.usage(project).0),
                    app.usage(project).1
                )
            }));
            let (mx, my) = ui.mouse_dip.unwrap_or((rr.left + 120.0, rr.top + 16.0));
            hover_tip = Some(RowTooltip {
                anchor_x: mx,
                anchor_y: my - 10.0,
                lines,
            });
        }

        // Register AppRow FIRST and TodayAppQuickCat SECOND so reverse hit-test prioritizes the pill!
        let hit_r = D2D_RECT_F {
            left: rr.left,
            top: rr.top.max(vp.top),
            right: rr.right,
            bottom: rr.bottom.min(vp.bottom),
        };
        if hit_r.bottom > hit_r.top {
            hits.push(hit_r, HitId::AppRow(*orig_idx));
            if let Some(pill_r) = pill_r_opt {
                let pill_hit = D2D_RECT_F {
                    left: pill_r.left,
                    top: pill_r.top.max(vp.top),
                    right: pill_r.right,
                    bottom: pill_r.bottom.min(vp.bottom),
                };
                if pill_hit.bottom > pill_hit.top {
                    hits.push(pill_hit, HitId::TodayAppQuickCat(*orig_idx));
                }
            }
        }
    }
    pop_clip(rt);

    draw_scrollbar(
        rt,
        rect_f(vp.right - 5.0, vp.top, 5.0, view_h),
        content_h,
        view_h,
        ui.app_scroll,
        theme,
    );

    hover_tip
}

fn active_apps<'a>(snapshot: &'a DashboardSnapshot, scope: PeriodScope) -> &'a [AppBreakdown] {
    match active_period(snapshot, scope) {
        Some(p) => &p.apps,
        None => &snapshot.day.apps,
    }
}

fn active_projects<'a>(
    snapshot: &'a DashboardSnapshot,
    scope: PeriodScope,
) -> &'a [ProjectBreakdown] {
    match active_period(snapshot, scope) {
        Some(p) => &p.projects,
        None => &snapshot.day.projects,
    }
}

pub fn handle_click(
    hit: &HitId,
    snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
) -> PanelAction {
    handle_click_with_privacy(hit, snapshot, snapshot.config.privacy_mode, ui)
}

pub fn handle_click_with_privacy(
    hit: &HitId,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
) -> PanelAction {
    match hit {
        HitId::FocusTimerCmd(cmd) => {
            ui.close_focus_popover();
            PanelAction::FocusTimerCmd(*cmd)
        }
        HitId::ToggleFocusPopover => {
            if ui.focus_popover_open {
                ui.close_focus_popover();
            } else {
                ui.close_cat_picker();
                ui.close_proj_picker();
                ui.focus_popover_open = true;
            }
            PanelAction::Redraw
        }
        HitId::FocusCustomMinsDelta(delta) => {
            let next = (ui.focus_custom_mins as i32 + *delta).clamp(5, 180) as u32;
            ui.focus_custom_mins = next;
            PanelAction::Redraw
        }
        HitId::ScrubberShield => PanelAction::None,
        HitId::ScrubberClose => {
            ui.pinned_timeline_idx = None;
            ui.pending_offline_undo = None;
            ui.close_cat_picker();
            ui.close_proj_picker();
            PanelAction::Redraw
        }
        HitId::CustomRangePreset(days) => {
            let end = NaiveDate::parse_from_str(&snapshot.date, "%Y-%m-%d")
                .unwrap_or_else(|_| Local::now().date_naive());
            let span = (*days).clamp(1, 90) as i64 - 1;
            let start = end - chrono::Duration::days(span);
            let s_str = start.format("%Y-%m-%d").to_string();
            let e_str = end.format("%Y-%m-%d").to_string();
            ui.custom_range_start = Some(s_str.clone());
            ui.custom_range_end = Some(e_str.clone());
            ui.period_scope = PeriodScope::Custom;
            PanelAction::LoadCustomRange { start: s_str, end: e_str }
        }
        HitId::CustomRangeStartDelta(delta) => {
            let today = NaiveDate::parse_from_str(&snapshot.date, "%Y-%m-%d")
                .unwrap_or_else(|_| Local::now().date_naive());
            let mut end = ui
                .custom_range_end
                .as_deref()
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                .unwrap_or(today);
            let cur_s = ui
                .custom_range_start
                .as_deref()
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                .unwrap_or_else(|| end - chrono::Duration::days(6));
            let mut start = cur_s + chrono::Duration::days(*delta as i64);
            if start > end {
                start = end;
            }
            if (end - start).num_days() > 89 {
                end = start + chrono::Duration::days(89);
            }
            let s_str = start.format("%Y-%m-%d").to_string();
            let e_str = end.format("%Y-%m-%d").to_string();
            ui.custom_range_start = Some(s_str.clone());
            ui.custom_range_end = Some(e_str.clone());
            PanelAction::LoadCustomRange { start: s_str, end: e_str }
        }
        HitId::CustomRangeEndDelta(delta) => {
            let today = NaiveDate::parse_from_str(&snapshot.date, "%Y-%m-%d")
                .unwrap_or_else(|_| Local::now().date_naive());
            let mut start = ui
                .custom_range_start
                .as_deref()
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                .unwrap_or_else(|| today - chrono::Duration::days(6));
            let cur_e = ui
                .custom_range_end
                .as_deref()
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                .unwrap_or(today);
            let mut end = cur_e + chrono::Duration::days(*delta as i64);
            if end < start {
                end = start;
            }
            if (end - start).num_days() > 89 {
                start = end - chrono::Duration::days(89);
            }
            let s_str = start.format("%Y-%m-%d").to_string();
            let e_str = end.format("%Y-%m-%d").to_string();
            ui.custom_range_start = Some(s_str.clone());
            ui.custom_range_end = Some(e_str.clone());
            PanelAction::LoadCustomRange { start: s_str, end: e_str }
        }
        HitId::OpenProjectDossier(project) => {
            ui.close_cat_picker();
            ui.close_proj_picker();
            ui.close_focus_popover();
            ui.dossier_open = true;
            ui.dossier_project = project.clone();
            ui.dossier_scroll = 0.0;
            PanelAction::OpenProjectDossier {
                project: project.clone(),
                window_days: ui.dossier_window_days,
            }
        }
        HitId::DossierWindowDays(days) => {
            ui.dossier_window_days = *days;
            ui.dossier_scroll = 0.0;
            if !ui.dossier_project.is_empty() {
                PanelAction::OpenProjectDossier {
                    project: ui.dossier_project.clone(),
                    window_days: *days,
                }
            } else {
                PanelAction::Redraw
            }
        }
        HitId::DossierClose => {
            ui.close_dossier();
            PanelAction::Redraw
        }
        HitId::TimelineRangeToggle => {
            ui.timeline_24h = !ui.timeline_24h;
            ui.clear_timeline_drag();
            PanelAction::Redraw
        }
        HitId::TimelineCategoryFilter(cat) => {
            set_custom_cat_filter(None);
            if ui.timeline_cat_filter == Some(*cat) {
                ui.timeline_cat_filter = None;
            } else {
                ui.timeline_cat_filter = Some(*cat);
            }
            ui.app_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::Custom(HIT_TIMELINE_CUSTOM_CAT, cat_idx) => {
            if let Some(def) = snapshot.rules.categories.get(*cat_idx) {
                let cur = current_custom_cat_filter();
                if cur.as_deref() == Some(def.id.as_str()) {
                    set_custom_cat_filter(None);
                } else {
                    ui.timeline_cat_filter = None;
                    set_custom_cat_filter(Some(def.id.clone()));
                }
                ui.app_scroll = 0.0;
                return PanelAction::Redraw;
            }
            PanelAction::None
        }
        HitId::Custom(HIT_PERIOD_BAR, bar_idx) => {
            let date_opt = PERIOD_BAR_DATES.with(|v| v.borrow().get(*bar_idx).cloned()).or_else(|| {
                active_period(snapshot, ui.period_scope)
                    .and_then(|p| p.daily_bars.get(*bar_idx))
                    .map(|b| b.date.clone())
            });
            if let Some(date) = date_opt {
                ui.period_scope = PeriodScope::Day;
                ui.selected_project = None;
                ui.pinned_timeline_idx = None;
                ui.project_scroll = 0.0;
                ui.app_scroll = 0.0;
                return PanelAction::JumpToDate(date);
            }
            PanelAction::None
        }
        HitId::TodayPopoverQuickCat => {
            if let Some(idx) = ui.pinned_timeline_idx {
                if let Some(blk) = snapshot.day.timeline.get(idx) {
                    let def = resolve_category(
                        &snapshot.rules,
                        blk.category,
                        blk.category_id.as_deref(),
                    );
                    let anchor = POPOVER_CAT_ANCHOR
                        .with(|a| *a.borrow())
                        .unwrap_or_else(|| {
                            let (mx, my) = ui.mouse_dip.unwrap_or((420.0, 290.0));
                            rect_f(mx - 30.0, my - 9.0, 64.0, 18.0)
                        });
                    let target = if blk.is_manual {
                        CategoryPickerTarget::Segment {
                            date: snapshot.date.clone(),
                            start_unix: blk.start_unix,
                            end_unix: blk.end_unix,
                            label: fmt_sod_range(blk.start_sod, blk.end_sod),
                        }
                    } else {
                        let display_name = match blk.domain.as_deref().filter(|s| !s.is_empty()) {
                            Some(dom) => format!("{} · {}", blk.app_name, dom),
                            None => blk.app_name.clone(),
                        };
                        CategoryPickerTarget::TodayApp {
                            app_exe: blk.app_exe.clone(),
                            domain: blk.domain.clone(),
                            display_name,
                        }
                    };
                    ui.cat_picker = Some(CategoryPickerState {
                        target,
                        anchor,
                        current_cat_id: def.id,
                    });
                    return PanelAction::Redraw;
                }
            }
            PanelAction::None
        }
        HitId::TodayPopoverSegmentCat => {
            if let Some(idx) = ui.pinned_timeline_idx {
                if let Some(blk) = snapshot.day.timeline.get(idx) {
                    let def = resolve_category(
                        &snapshot.rules,
                        blk.category,
                        blk.category_id.as_deref(),
                    );
                    let anchor = POPOVER_SEG_CAT_ANCHOR
                        .with(|a| *a.borrow())
                        .unwrap_or_else(|| {
                            let (mx, my) = ui.mouse_dip.unwrap_or((420.0, 320.0));
                            rect_f(mx - 30.0, my - 9.0, 88.0, 19.0)
                        });
                    ui.cat_picker = Some(CategoryPickerState {
                        target: CategoryPickerTarget::Segment {
                            date: snapshot.date.clone(),
                            start_unix: blk.start_unix,
                            end_unix: blk.end_unix,
                            label: fmt_sod_range(blk.start_sod, blk.end_sod),
                        },
                        anchor,
                        current_cat_id: def.id,
                    });
                    return PanelAction::Redraw;
                }
            }
            PanelAction::None
        }
        HitId::TodayPopoverSegmentProject => {
            let is_en = snapshot.config.language.is_en();
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可修改归属项目，请先按 P 关闭脱敏",
                        "Disable Redact Mode (P) before changing segment project",
                    )
                    .into(),
                );
            }
            if let Some(idx) = ui.pinned_timeline_idx {
                if let Some(blk) = snapshot.day.timeline.get(idx) {
                    let anchor = POPOVER_SEG_PROJ_ANCHOR
                        .with(|a| *a.borrow())
                        .unwrap_or_else(|| {
                            let (mx, my) = ui.mouse_dip.unwrap_or((420.0, 240.0));
                            rect_f(mx - 28.0, my - 9.0, 62.0, 20.0)
                        });
                    ui.close_cat_picker();
                    ui.proj_picker_scroll = 0.0;
                    ui.proj_picker_new_text.clear();
                    ui.proj_picker = Some(ProjectPickerState {
                        target: ProjectPickerTarget::Segment {
                            date: snapshot.date.clone(),
                            start_unix: blk.start_unix,
                            end_unix: blk.end_unix,
                        },
                        anchor,
                        current_project: blk.project.clone().unwrap_or_default(),
                    });
                    return PanelAction::Redraw;
                }
            }
            PanelAction::None
        }
        HitId::EditOffline => {
            let is_en = snapshot.config.language.is_en();
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "请先关闭脱敏再编辑离线活动",
                        "Disable Redact Mode (P) before editing offline entries",
                    )
                    .into(),
                );
            }
            if let Some(blk) = ui
                .pinned_timeline_idx
                .and_then(|i| snapshot.day.timeline.get(i))
                .filter(|b| b.is_manual)
            {
                open_offline_log_edit_sheet(blk, ui);
                return PanelAction::Redraw;
            }
            PanelAction::None
        }
        HitId::TodayPopoverSegmentNote => {
            let is_en = snapshot.config.language.is_en();
            if privacy_mode {
                ui.seg_note_open = false;
                ui.seg_note_label.clear();
                ui.seg_note_text.clear();
                ui.seg_note_edit_rect = None;
                ui.seg_note_card_bounds = None;
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可编辑时段备注，请先按 P 关闭脱敏",
                        "Disable Redact Mode (P) before editing segment notes",
                    )
                    .into(),
                );
            }
            if let Some(idx) = ui.pinned_timeline_idx {
                if let Some(blk) = snapshot.day.timeline.get(idx) {
                    ui.close_cat_picker();
                    ui.close_inline_editors();
                    ui.seg_note_date = snapshot.date.clone();
                    ui.seg_note_start_unix = blk.start_unix;
                    ui.seg_note_end_unix = blk.end_unix;
                    ui.seg_note_label = format!(
                        "{} · {}",
                        fmt_sod_range(blk.start_sod, blk.end_sod),
                        blk.app_name
                    );
                    ui.seg_note_text = blk.note.clone().unwrap_or_default();
                    ui.seg_note_open = true;
                    return PanelAction::Redraw;
                }
            }
            PanelAction::None
        }
        HitId::UndoOffline if !privacy_mode => {
            let is_en = snapshot.config.language.is_en();
            let Some(blk) = ui.pinned_timeline_idx.and_then(|i| snapshot.day.timeline.get(i))
                .filter(|b| b.is_manual) else { return PanelAction::None };
            let span = (blk.start_unix, blk.end_unix);
            if ui.pending_offline_undo == Some(span) {
                ui.pending_offline_undo = None;
                PanelAction::UndoOffline { start: span.0, end: span.1 }
            } else {
                ui.pending_offline_undo = Some(span);
                PanelAction::ShowToast(
                    tr(
                        is_en,
                        "再次点击确认撤销本段补录，恢复原时段",
                        "Click Undo again to remove this offline entry",
                    )
                    .into(),
                )
            }
        }
        HitId::ToggleOfflineLog | HitId::AfkReturnLog | HitId::OfflineLogSave if privacy_mode => {
            let is_en = snapshot.config.language.is_en();
            PanelAction::ShowToast(
                tr(
                    is_en,
                    "请先关闭脱敏再补录",
                    "Disable Redact Mode (P) before logging offline activity",
                )
                .into(),
            )
        }
        HitId::ToggleOfflineLog => {
            open_offline_log_sheet(snapshot, ui, None);
            PanelAction::Redraw
        }
        HitId::AfkReturnLog => {
            let span = snapshot.live.as_ref().and_then(|l| l.recent_away_span);
            open_offline_log_sheet(snapshot, ui, span);
            PanelAction::Redraw
        }
        HitId::AfkReturnDismiss => {
            ui.afk_banner_dismissed_span = snapshot.live.as_ref().and_then(|l| l.recent_away_span);
            PanelAction::Redraw
        }
        HitId::OfflineLogPreset(idx) => {
            let is_en = snapshot.config.language.is_en();
            if let Some((lbl, cat, cid)) = OFFLINE_PRESETS.get(*idx as usize) {
                let preset_lbl = if is_en {
                    OFFLINE_PRESETS_EN.get(*idx as usize).copied().unwrap_or(*lbl)
                } else {
                    *lbl
                };
                ui.offline_log_title = preset_lbl.to_string();
                ui.offline_log_cat = *cat;
                ui.offline_log_cat_id = Some((*cid).to_string());
            }
            PanelAction::Redraw
        }
        HitId::OfflineLogStartDelta(delta_mins) => {
            let next = (ui.offline_log_start_sod as i64 + (*delta_mins as i64) * 60)
                .clamp(0, 86_100) as u32;
            ui.offline_log_start_sod = next;
            if ui.offline_log_end_sod <= ui.offline_log_start_sod + 300 {
                ui.offline_log_end_sod = (ui.offline_log_start_sod + 900).min(86_400);
            }
            PanelAction::Redraw
        }
        HitId::OfflineLogEndDelta(delta_mins) => {
            let min_e = (ui.offline_log_start_sod + 300).min(86_400);
            let next = (ui.offline_log_end_sod as i64 + (*delta_mins as i64) * 60)
                .clamp(min_e as i64, 86_400) as u32;
            ui.offline_log_end_sod = next;
            PanelAction::Redraw
        }
        HitId::OfflineLogDur(mins) => {
            let dur = (*mins).saturating_mul(60);
            let next_e = (ui.offline_log_start_sod + dur).min(86_400);
            if next_e > ui.offline_log_start_sod {
                ui.offline_log_end_sod = next_e;
            } else {
                ui.offline_log_start_sod = 86_400u32.saturating_sub(dur);
                ui.offline_log_end_sod = 86_400;
            }
            PanelAction::Redraw
        }
        HitId::OfflineLogCycleCat => {
            let visible_cats: Vec<&daydial_core::model::CategoryDef> = snapshot
                .rules
                .categories
                .iter()
                .filter(|c| !c.hidden)
                .collect();
            if visible_cats.is_empty() {
                ui.offline_log_cat = ui.offline_log_cat.next_assignable();
                ui.offline_log_cat_id = Some(ui.offline_log_cat.builtin_id().to_string());
            } else {
                let cur_id = ui
                    .offline_log_cat_id
                    .as_deref()
                    .unwrap_or_else(|| ui.offline_log_cat.builtin_id());
                let cur_idx = visible_cats
                    .iter()
                    .position(|c| c.id.eq_ignore_ascii_case(cur_id))
                    .unwrap_or(0);
                let next = visible_cats[(cur_idx + 1) % visible_cats.len()];
                ui.offline_log_cat_id = Some(next.id.clone());
                ui.offline_log_cat =
                    Category::from_builtin_id(&next.id).unwrap_or(Category::Uncategorized);
            }
            PanelAction::Redraw
        }
        HitId::OfflineLogCycleProject => {
            let is_en = snapshot.config.language.is_en();
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "请先关闭脱敏再关联项目",
                        "Disable Redact Mode (P) before linking a project",
                    )
                    .into(),
                );
            }
            let anchor = OFFLINE_PROJ_ANCHOR
                .with(|a| *a.borrow())
                .unwrap_or_else(|| {
                    let (mx, my) = ui.mouse_dip.unwrap_or((540.0, 380.0));
                    rect_f(mx - 48.0, my - 12.0, 120.0, 24.0)
                });
            ui.proj_picker_scroll = 0.0;
            ui.proj_picker_new_text.clear();
            ui.proj_picker = Some(ProjectPickerState {
                target: ProjectPickerTarget::OfflineLog,
                anchor,
                current_project: ui.offline_log_project.clone(),
            });
            PanelAction::Redraw
        }
        HitId::OfflineLogCancel => {
            ui.offline_log_open = false;
            ui.offline_log_edit_orig = None;
            ui.pending_overlap = None;
            ui.offline_log_edit_rect = None;
            ui.offline_log_card_bounds = None;
            ui.close_proj_picker();
            PanelAction::Redraw
        }
        HitId::OfflineLogSave => {
            let is_en = snapshot.config.language.is_en();
            let Ok(d) = NaiveDate::parse_from_str(&snapshot.date, "%Y-%m-%d") else {
                ui.offline_log_open = false;
                ui.offline_log_edit_orig = None;
                return PanelAction::Redraw;
            };
            let d0 = local_day_start_unix(d);
            let start_unix = d0 + ui.offline_log_start_sod as i64;
            let end_unix = d0 + ui.offline_log_end_sod as i64;
            if end_unix <= start_unix {
                return PanelAction::ShowToast(
                    tr(is_en, "结束时间必须晚于开始时间", "End time must be after start time").into(),
                );
            }
            let span = (ui.offline_log_start_sod as i64, ui.offline_log_end_sod as i64);
            if overlaps_recording(snapshot, ui) && ui.pending_overlap != Some(span) {
                ui.pending_overlap = Some(span);
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "与已有活动重叠，请再次确认覆盖",
                        "Overlaps recorded activity — click Overwrite to confirm",
                    )
                    .into(),
                );
            }
            ui.pending_overlap = None;
            let title = {
                let t = ui.offline_log_title.trim();
                if t.is_empty() {
                    tr(is_en, "离线活动", "Offline Activity").to_string()
                } else {
                    t.to_string()
                }
            };
            let def = resolve_category(
                &snapshot.rules,
                ui.offline_log_cat,
                ui.offline_log_cat_id.as_deref(),
            );
            let category = Category::from_builtin_id(&def.id).unwrap_or(ui.offline_log_cat);
            let project = {
                let p = ui.offline_log_project.trim();
                if p.is_empty() { None } else { Some(p.to_string()) }
            };
            let edit_orig = ui.offline_log_edit_orig.take();
            ui.offline_log_open = false;
            ui.offline_log_edit_rect = None;
            ui.offline_log_card_bounds = None;
            ui.close_proj_picker();
            if let Some((orig_start, orig_end)) = edit_orig {
                PanelAction::EditOfflineActivity {
                    date: snapshot.date.clone(),
                    orig_start,
                    orig_end,
                    start_unix,
                    end_unix,
                    title,
                    category,
                    category_id: Some(def.id),
                    project,
                }
            } else {
                PanelAction::AddOfflineActivity {
                    date: snapshot.date.clone(),
                    start_unix,
                    end_unix,
                    title,
                    category,
                    category_id: Some(def.id),
                    project,
                }
            }
        }
        HitId::SegmentNoteCancel => {
            ui.seg_note_open = false;
            ui.seg_note_edit_rect = None;
            ui.seg_note_card_bounds = None;
            PanelAction::Redraw
        }
        HitId::SegmentNoteSave => {
            if privacy_mode {
                ui.seg_note_open = false;
                ui.seg_note_label.clear();
                ui.seg_note_text.clear();
                ui.seg_note_edit_rect = None;
                ui.seg_note_card_bounds = None;
                return PanelAction::Redraw;
            }
            let date = ui.seg_note_date.clone();
            let start_unix = ui.seg_note_start_unix;
            let end_unix = ui.seg_note_end_unix;
            let note = ui.seg_note_text.trim().to_string();
            ui.seg_note_open = false;
            ui.seg_note_edit_rect = None;
            ui.seg_note_card_bounds = None;
            if end_unix <= start_unix || date.is_empty() {
                return PanelAction::Redraw;
            }
            PanelAction::SaveSegmentOverride {
                date,
                start_unix,
                end_unix,
                category: None,
                category_id: None,
                project: None,
                note: Some(note),
            }
        }
        HitId::TodayAppQuickCat(orig_idx) => {
            if let Some(app) = active_apps(snapshot, ui.period_scope).get(*orig_idx) {
                let def = resolve_category(
                    &snapshot.rules,
                    app.category,
                    app.category_id.as_deref(),
                );
                let anchor = TODAY_APP_PILL_RECTS
                    .with(|m| m.borrow().get(orig_idx).copied())
                    .unwrap_or_else(|| {
                        let (mx, my) = ui.mouse_dip.unwrap_or((760.0, 400.0));
                        rect_f(mx - 30.0, my - 9.0, 60.0, 18.0)
                    });
                ui.cat_picker = Some(CategoryPickerState {
                    target: CategoryPickerTarget::TodayApp {
                        app_exe: app.app_exe.clone(),
                        domain: app.domain.clone(),
                        display_name: app.display_name.clone(),
                    },
                    anchor,
                    current_cat_id: def.id,
                });
                return PanelAction::Redraw;
            }
            PanelAction::None
        }
        HitId::TimelineBlock(idx) => {
            ui.pending_offline_undo = None;
            if ui.pinned_timeline_idx == Some(*idx) {
                ui.pinned_timeline_idx = None;
                ui.selected_project = None;
            } else {
                ui.pinned_timeline_idx = Some(*idx);
                ui.selected_project = None;
                ui.selected_app = None;
                if let Some(blk) = snapshot.day.timeline.get(*idx) {
                    if let Some(ref p) = blk.project {
                        ui.selected_project = Some(p.clone());
                        ui.app_scroll = 0.0;
                    }
                }
            }
            PanelAction::Redraw
        }
        HitId::ProjectSortToggle(deep) => {
            ui.project_sort_deep = *deep;
            ui.project_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::ProjectRow(idx) => {
            if let Some(proj) = active_projects(snapshot, ui.period_scope).get(*idx) {
                ui.selected_app = None;
                ui.pinned_timeline_idx = None;
                if ui.selected_project.as_deref() == Some(proj.name.as_str()) {
                    ui.selected_project = None;
                } else {
                    ui.selected_project = Some(proj.name.clone());
                }
                ui.app_scroll = 0.0;
            }
            PanelAction::Redraw
        }
        HitId::AppSortToggle(interrupts) => {
            ui.app_sort_interrupts = *interrupts;
            ui.app_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::AppClearFilter => {
            reset_day_filters(ui);
            PanelAction::Redraw
        }
        HitId::AppRow(idx) => {
            if let Some(app) = active_apps(snapshot, ui.period_scope).get(*idx) {
                let key = (app.app_exe.to_ascii_lowercase(), app.domain.clone());
                if ui.selected_app.as_ref() == Some(&key) {
                    ui.selected_app = None;
                } else {
                    ui.selected_app = Some(key);
                }
            }
            PanelAction::Redraw
        }
        HitId::EmptyJumpToday => PanelAction::JumpToday,
        _ => PanelAction::None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use daydial_core::demo::{build_demo_snapshot, default_demo_date};
    use daydial_core::model::{Category, DashboardSnapshot, DashboardTab, ReportScope, ReportVerbosity, ThemeMode};

    use crate::d2d::{render_offscreen_png, D2DFactories, Fonts};
    use crate::panel::{PanelAction, PanelView};
    use crate::widgets::HitId;

    fn render_shot(
        factories: &D2DFactories,
        fonts: &Fonts,
        view: &mut PanelView,
        snap: &DashboardSnapshot,
        w_dip: f32,
        h_dip: f32,
        dpi: f32,
        name: &str,
    ) {
        let scale = dpi / 96.0;
        let px_w = (w_dip * scale).round() as u32;
        let px_h = (h_dip * scale).round() as u32;
        let (out_path, keep) = match std::env::var("DAYDIAL_AUDIT_DIR") {
            Ok(dir) if !dir.trim().is_empty() => (PathBuf::from(dir).join(name), true),
            _ => (
                std::env::temp_dir().join(format!("daydial_view_test_{}_{}", std::process::id(), name)),
                false,
            ),
        };
        render_offscreen_png(factories, px_w, px_h, dpi, &out_path, |rt| {
            view.render_to_target(factories, rt, fonts, w_dip, h_dip, snap);
        })
        .expect("offscreen panel render");
        let bytes = std::fs::read(&out_path).expect("read rendered png");
        assert!(bytes.len() > 2048, "shot {name} too small: {}", bytes.len());
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        if !keep {
            let _ = std::fs::remove_file(&out_path);
        }
    }

    #[test]
    fn all_four_views_render_cleanly_at_default_and_min_dimensions() {
        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");
        let anchor = default_demo_date();
        let snap_light = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        let snap_dark = build_demo_snapshot(anchor, ThemeMode::Obsidian, false);
        let snap_priv = build_demo_snapshot(anchor, ThemeMode::Paper, true);
        let snap_empty = DashboardSnapshot {
            date: "2026-11-30".to_string(),
            ..DashboardSnapshot::default()
        };

        // 1. Today Light + pinned hover on longest morning deep block
        let mut v1 = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        let hero_idx = snap_light
            .day
            .timeline
            .iter()
            .position(|b| b.is_deep_focus && b.start_sod >= 9 * 3600 + 40 * 60);
        v1.hovered_timeline_idx = hero_idx;
        render_shot(&factories, &fonts, &mut v1, &snap_light, 1040.0, 680.0, 144.0, "v1-today-light.png");

        // 2. Today Dark
        let mut v1d = PanelView::new(DashboardTab::Today, ThemeMode::Obsidian, false);
        render_shot(&factories, &fonts, &mut v1d, &snap_dark, 1040.0, 680.0, 144.0, "v1-today-dark.png");

        // 3. Today Privacy Mode Light + toast
        let mut v1p = PanelView::new(DashboardTab::Today, ThemeMode::Paper, true);
        v1p.hovered_timeline_idx = hero_idx;
        v1p.set_capture_toast("脱敏保护已开启 · 同步覆盖面板、分享卡、剪贴板与导出文件", true);
        render_shot(&factories, &fonts, &mut v1p, &snap_priv, 1040.0, 680.0, 144.0, "v1-today-privacy.png");

        // 4. Rhythm Dark + Personal Best spotlight hovered
        let mut v2d = PanelView::new(DashboardTab::Rhythm, ThemeMode::Obsidian, false);
        v2d.hovered_heatmap_date = Some("2026-11-18".to_string());
        render_shot(&factories, &fonts, &mut v2d, &snap_dark, 1040.0, 680.0, 144.0, "v2-rhythm-dark.png");

        // 5. Rhythm Light
        let mut v2l = PanelView::new(DashboardTab::Rhythm, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut v2l, &snap_light, 1040.0, 680.0, 144.0, "v2-rhythm-light.png");

        // 6. Projects & Rules Light (normal + drawer open + privacy mode)
        let mut v3 = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut v3, &snap_light, 1040.0, 680.0, 144.0, "v3-projects-light.png");
        v3.ui.rule_editor_open = true;
        v3.ui.rule_editor_pattern = "bilibili.com".to_string();
        render_shot(&factories, &fonts, &mut v3, &snap_light, 1040.0, 680.0, 144.0, "v3-projects-drawer.png");
        let mut v3p = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, true);
        render_shot(&factories, &fonts, &mut v3p, &snap_priv, 1040.0, 680.0, 144.0, "v3-projects-privacy.png");

        // 7. Share & Reports Dark + Privacy Mode ON
        let mut v4 = PanelView::new(DashboardTab::Share, ThemeMode::Obsidian, true);
        render_shot(&factories, &fonts, &mut v4, &snap_priv, 1040.0, 680.0, 144.0, "v4-share-dark-privacy.png");

        // 8. Responsive 880×580 @ 100% DPI across all 4 views + empty state
        let mut v1_min = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut v1_min, &snap_light, 880.0, 580.0, 96.0, "min-880-today.png");
        let mut v2_min = PanelView::new(DashboardTab::Rhythm, ThemeMode::Obsidian, false);
        render_shot(&factories, &fonts, &mut v2_min, &snap_dark, 880.0, 580.0, 96.0, "min-880-rhythm.png");
        let mut v3_min = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut v3_min, &snap_light, 880.0, 580.0, 96.0, "min-880-projects.png");
        let mut v4_min = PanelView::new(DashboardTab::Share, ThemeMode::Obsidian, true);
        render_shot(&factories, &fonts, &mut v4_min, &snap_priv, 880.0, 580.0, 96.0, "min-880-share.png");
        let mut v1_empty = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut v1_empty, &snap_empty, 1040.0, 680.0, 96.0, "v1-empty.png");
    }

    #[test]
    fn view_click_handlers_emit_expected_actions() {
        let snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let mut ui = crate::widgets::PanelUiState::default();

        // Today clicks
        assert_eq!(
            super::handle_click(&HitId::TimelineRangeToggle, &snap, &mut ui),
            PanelAction::Redraw
        );
        assert!(ui.timeline_24h);
        assert_eq!(
            super::handle_click(&HitId::TimelineCategoryFilter(Category::Engineering), &snap, &mut ui),
            PanelAction::Redraw
        );
        assert_eq!(ui.timeline_cat_filter, Some(Category::Engineering));

        // Rhythm clicks
        assert_eq!(
            crate::panel::rhythm::handle_click(&HitId::HeatmapMetric(1), &snap, &mut ui),
            PanelAction::Redraw
        );
        assert_eq!(ui.heatmap_metric, 1);
        assert_eq!(
            crate::panel::rhythm::handle_click(
                &HitId::SpotlightOpenDay("2026-11-18".into()),
                &snap,
                &mut ui
            ),
            PanelAction::JumpToDate("2026-11-18".into())
        );

        // Projects & Rules clicks
        assert!(matches!(
            crate::panel::projects::handle_click(&HitId::ToggleBrowserUia, &snap, &mut ui),
            PanelAction::SaveConfig(cfg) if cfg.collector.enable_browser_uia
        ));
        assert!(matches!(
            crate::panel::projects::handle_click(&HitId::RuleToggleDistraction(0), &snap, &mut ui),
            PanelAction::SaveRules(_)
        ));
        ui.rule_editor_open = true;
        ui.rule_editor_pattern = "example.com".into();
        ui.rule_editor_cat = Category::ResearchWeb;
        ui.rule_editor_distraction = true;
        assert!(matches!(
            crate::panel::projects::handle_click(&HitId::RuleEditorSave, &snap, &mut ui),
            PanelAction::SaveRules(r) if r.rules.iter().any(|x| x.match_domain.contains(&"example.com".to_string()))
        ));

        // Share clicks (verify Privacy Mode redacts Markdown payload!)
        assert_eq!(
            crate::panel::share::handle_click(
                &HitId::ReportVerbosityToggle(ReportVerbosity::Detailed),
                &snap,
                true,
                ThemeMode::Obsidian,
                &mut ui
            ),
            PanelAction::Redraw
        );
        let act = crate::panel::share::handle_click(
            &HitId::CopyMarkdown,
            &snap,
            true,
            ThemeMode::Obsidian,
            &mut ui,
        );
        match act {
            PanelAction::CopyMarkdown(md) => {
                assert!(!md.contains("daydial-rs"), "privacy leak in copied markdown");
                assert!(md.contains("项目 A"), "expected redacted alias in markdown");
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert_eq!(
            crate::panel::share::handle_click(
                &HitId::ShareExportPng,
                &snap,
                true,
                ThemeMode::Obsidian,
                &mut ui
            ),
            PanelAction::ExportCardPng {
                scope: ReportScope::Daily,
                theme: ThemeMode::Obsidian,
            }
        );
    }

    #[test]
    fn today_quick_categorize_popover_and_custom_category_end_to_end() {
        use daydial_core::model::FocusRole;
        use daydial_core::rules::create_custom_category;

        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let study = create_custom_category(&mut snap.rules, "学习", "emerald", FocusRole::Deep);
        let study_id = study.id.clone();

        // Assign one timeline block + app entry + category_id_secs to custom "学习" category
        if let Some(blk) = snap.day.timeline.iter_mut().find(|b| b.category == Category::ResearchWeb) {
            blk.category_id = Some(study_id.clone());
        }
        if let Some(app) = snap.day.apps.iter_mut().find(|a| a.category == Category::ResearchWeb) {
            app.category_id = Some(study_id.clone());
        }
        snap.day.category_id_secs.insert(study_id.clone(), 2400);

        let mut snap_dark = snap.clone();
        snap_dark.config.theme = ThemeMode::Obsidian;

        // 1. Render Today Light to populate TODAY_APP_PILL_RECTS, then open popover on app 0
        let mut v1 = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut v1, &snap, 1040.0, 680.0, 144.0, "v1-custom-light.png");
        let open_act = super::handle_click(&HitId::TodayAppQuickCat(0), &snap, &mut v1.ui);
        assert_eq!(open_act, PanelAction::Redraw);
        assert!(v1.ui.cat_picker.is_some(), "TodayAppQuickCat should open Floating Category Picker");

        // Render with Floating Category Picker Popover open (Light + Dark + 880x580)
        render_shot(&factories, &fonts, &mut v1, &snap, 1040.0, 680.0, 144.0, "v1-cat-picker-light.png");

        let mut v1d = PanelView::new(DashboardTab::Today, ThemeMode::Obsidian, false);
        render_shot(&factories, &fonts, &mut v1d, &snap_dark, 1040.0, 680.0, 144.0, "v1-custom-dark.png");
        let _ = super::handle_click(&HitId::TodayAppQuickCat(1), &snap_dark, &mut v1d.ui);
        render_shot(&factories, &fonts, &mut v1d, &snap_dark, 1040.0, 680.0, 144.0, "v1-cat-picker-dark.png");

        let mut v1min = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut v1min, &snap, 880.0, 580.0, 96.0, "min-880-today-custom.png");
        let _ = super::handle_click(&HitId::TodayAppQuickCat(0), &snap, &mut v1min.ui);
        render_shot(&factories, &fonts, &mut v1min, &snap, 880.0, 580.0, 96.0, "min-880-today-picker.png");

        // 2. End-to-end click on the custom "学习" option inside the rendered popover
        let picker_bounds = v1.ui.cat_picker_bounds.expect("popover bounds recorded");
        let mut clicked_custom = false;
        let step_x = (picker_bounds.left + picker_bounds.right) * 0.5;
        let mut y = picker_bounds.top + 8.0;
        while y < picker_bounds.bottom - 4.0 {
            if matches!(v1.hits.hit_test(step_x, y), Some(HitId::CatPickerSelect(id)) if id == &study_id)
            {
                let res = v1.on_click(step_x, y, &snap);
                match res {
                    PanelAction::SaveRules(next_rules) => {
                        assert!(
                            next_rules.rules.iter().any(|r| {
                                r.id.starts_with("user-quick-")
                                    && r.category_id.as_deref() == Some(study_id.as_str())
                            }),
                            "quick-assign rule for custom category must be emitted"
                        );
                        assert!(v1.ui.cat_picker.is_none(), "picker closes after selection");
                        assert!(v1.toast_text.as_deref().unwrap_or("").contains("学习"));
                        clicked_custom = true;
                        break;
                    }
                    other => panic!("expected SaveRules from popover click, got {other:?}"),
                }
            }
            y += 6.0;
        }
        assert!(clicked_custom, "should find and click custom category row inside rendered popover");

        // 3. Verify View 4 Share Card renders custom category swatch cleanly
        let mut v4 = PanelView::new(DashboardTab::Share, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut v4, &snap, 1040.0, 680.0, 144.0, "v4-custom-swatch.png");
    }

    #[test]
    fn competitive_upgrades_week_month_drag_popover_and_ready_state() {
        use daydial_core::model::{ActivitySegment, LiveState, PeriodScope, SegmentState};

        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);

        // Seed a real Windows system exe icon path for a browser-domain row to verify native icons
        // render even when `app.domain.is_some()` (and stay strictly suppressed in privacy mode).
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
        let explorer = format!("{windir}\\explorer.exe");
        let seeded_browser_exe = if std::path::Path::new(&explorer).is_file() {
            if let Some(browser_app) = snap.day.apps.iter().find(|a| a.domain.is_some()) {
                snap.app_paths
                    .insert(browser_app.app_exe.to_ascii_lowercase(), explorer.clone());
                Some(browser_app.app_exe.to_ascii_lowercase())
            } else if let Some(first_app) = snap.day.apps.first() {
                snap.app_paths
                    .insert(first_app.app_exe.to_ascii_lowercase(), explorer.clone());
                Some(first_app.app_exe.to_ascii_lowercase())
            } else {
                None
            }
        } else {
            None
        };
        let mut snap_dark = snap.clone();
        snap_dark.config.theme = ThemeMode::Obsidian;

        // 1. Week & Month Rollup views (Light 1040, Dark 1040, Responsive 880) + bar drilldown click
        let mut vw = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        vw.ui.period_scope = PeriodScope::Week;
        render_shot(&factories, &fonts, &mut vw, &snap, 1040.0, 680.0, 144.0, "v1-week-light.png");
        assert!(vw.ui.timeline_ribbon_rect.is_none(), "drag ribbon rect must be None in Week mode");

        let drill = super::handle_click(&HitId::Custom(super::HIT_PERIOD_BAR, 0), &snap, &mut vw.ui);
        assert!(
            matches!(drill, PanelAction::JumpToDate(ref d) if !d.is_empty()),
            "clicking a period bar should JumpToDate, got {drill:?}"
        );
        assert_eq!(vw.ui.period_scope, PeriodScope::Day, "period bar click switches back to Day");

        let mut vm = PanelView::new(DashboardTab::Today, ThemeMode::Obsidian, false);
        vm.ui.period_scope = PeriodScope::Month;
        render_shot(&factories, &fonts, &mut vm, &snap_dark, 1040.0, 680.0, 144.0, "v1-month-dark.png");

        let mut vw_min = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        vw_min.ui.period_scope = PeriodScope::Week;
        render_shot(&factories, &fonts, &mut vw_min, &snap, 880.0, 580.0, 96.0, "min-880-week.png");

        // 2. Day mode Drag-Scrub Interval Measurement
        let mut vd = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut vd, &snap, 1040.0, 680.0, 144.0, "v1-day-icons-light.png");
        if seeded_browser_exe.is_some() {
            assert_eq!(
                vd.icon_cache.len(),
                1,
                "browser-domain row with cached exe path should populate native icon cache"
            );
            let mut vd_priv = PanelView::new(DashboardTab::Today, ThemeMode::Paper, true);
            render_shot(
                &factories,
                &fonts,
                &mut vd_priv,
                &snap,
                1040.0,
                680.0,
                144.0,
                "v1-day-icons-privacy.png",
            );
            assert!(
                vd_priv.icon_cache.is_empty(),
                "privacy mode must never extract or cache native exe icons"
            );
        }
        let rib = vd
            .ui
            .timeline_ribbon_rect
            .expect("timeline_ribbon_rect populated in Day mode");
        let mid_y = (rib.top + rib.bottom) * 0.5;
        let x0 = rib.left + (rib.right - rib.left) * 0.16;
        let x1 = rib.left + (rib.right - rib.left) * 0.34;
        assert!(vd.on_mouse_down(x0, mid_y));
        assert!(vd.on_mouse_move(x1, mid_y, &snap));
        assert_eq!(vd.on_mouse_up(x1, mid_y, &snap), PanelAction::Redraw);
        assert!(vd.ui.timeline_drag_span_x().is_some());
        render_shot(&factories, &fonts, &mut vd, &snap, 1040.0, 680.0, 144.0, "v1-drag-measure.png");

        // 3. Pinned Timeline Popover Quick Reclassify (`TodayPopoverQuickCat`)
        vd.ui.clear_timeline_drag();
        let hero_idx = snap
            .day
            .timeline
            .iter()
            .position(|b| b.is_deep_focus && b.start_sod >= 9 * 3600 + 40 * 60)
            .expect("hero deep block");
        vd.ui.pinned_timeline_idx = Some(hero_idx);
        render_shot(&factories, &fonts, &mut vd, &snap, 1040.0, 680.0, 144.0, "v1-pinned-quickcat.png");
        let quick_act = super::handle_click(&HitId::TodayPopoverQuickCat, &snap, &mut vd.ui);
        assert_eq!(quick_act, PanelAction::Redraw);
        assert!(
            matches!(
                vd.ui.cat_picker.as_ref().map(|p| &p.target),
                Some(crate::widgets::CategoryPickerTarget::TodayApp { .. })
            ),
            "TodayPopoverQuickCat should open CategoryPickerTarget::TodayApp"
        );

        // 4. First-Minute "仪器就绪" Ready Empty State (Light, Dark, 880x580)
        let mut snap_ready = DashboardSnapshot {
            date: chrono::Local::now().format("%Y-%m-%d").to_string(),
            is_demo: false,
            live: Some(LiveState {
                current_segment: Some(ActivitySegment {
                    v: 1,
                    s: 100,
                    e: 105,
                    app: "Code.exe".into(),
                    name: "VS Code".into(),
                    title: "main.rs".into(),
                    proj: None,
                    dom: None,
                    src: None,
                    cat: Some(Category::Engineering),
                    cat_id: None,
                    note: None,
                    manual: false,
                    state: SegmentState::Active,
                }),
                ..LiveState::default()
            }),
            ..DashboardSnapshot::default()
        };
        let mut vr = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut vr, &snap_ready, 1040.0, 680.0, 144.0, "v1-ready-empty-light.png");
        snap_ready.config.autostart = true;
        let mut vrd = PanelView::new(DashboardTab::Today, ThemeMode::Obsidian, false);
        render_shot(&factories, &fonts, &mut vrd, &snap_ready, 1040.0, 680.0, 144.0, "v1-ready-empty-dark.png");
        let mut vr_min = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        render_shot(&factories, &fonts, &mut vr_min, &snap_ready, 880.0, 580.0, 96.0, "min-880-ready-empty.png");
    }

    #[test]
    fn wave2_scrubber_shield_project_override_offline_edit_custom_range_and_dossier() {
        use daydial_core::demo::{build_demo_project_dossier_with_rules, build_demo_range_summary};
        use daydial_core::model::{DaemonRuntimeState, FocusTimerPhase, PeriodScope, SegmentState, TimelineBlock};

        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");
        let anchor = default_demo_date();
        let mut snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        // Add a synthetic manual offline block so EditOffline can be tested end-to-end
        let d0 = daydial_core::merger::local_day_start_unix(anchor);
        let manual_idx = snap.day.timeline.len();
        snap.day.timeline.push(TimelineBlock {
            start_sod: 12 * 3600 + 1800,
            end_sod: 13 * 3600,
            start_unix: d0 + 12 * 3600 + 1800,
            end_unix: d0 + 13 * 3600,
            duration_secs: 1800,
            category: Category::MediaMeeting,
            category_id: Some("media_meeting".into()),
            project: Some("daydial-rs".into()),
            app_exe: "offline".into(),
            app_name: "白板讨论".into(),
            domain: None,
            title_sample: "白板讨论".into(),
            note: None,
            is_manual: true,
            state: SegmentState::Active,
            is_deep_focus: false,
            is_distraction: false,
            switches_inside: 0,
        });
        snap.daemon_runtime = Some(DaemonRuntimeState {
            timer_phase: FocusTimerPhase::Focusing,
            timer_remaining_secs: 1125,
            timer_total_secs: 1500,
            timer_distractions: 1,
            updated_at: chrono::Local::now().timestamp(),
            ..DaemonRuntimeState::default()
        });
        snap.period_custom = Some(build_demo_range_summary(
            anchor - chrono::Duration::days(6),
            anchor,
            &snap.rules,
        ));

        // 1. Pinned scrubber takes priority over hover, places shield above track, and supports project override
        let mut v = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        v.ui.pinned_timeline_idx = Some(manual_idx);
        v.ui.hovered_timeline_idx = Some(0);
        render_shot(&factories, &fonts, &mut v, &snap, 1040.0, 680.0, 144.0, "w2-pinned-scrubber.png");
        assert!(
            v.hits.has_hit(|h| matches!(h, HitId::ScrubberShield)),
            "pinned scrubber must register ScrubberShield to block click-through"
        );
        assert!(
            v.hits.has_hit(|h| matches!(h, HitId::TodayPopoverSegmentProject)),
            "pinned scrubber must expose project override button"
        );
        assert_eq!(
            super::handle_click(&HitId::ScrubberShield, &snap, &mut v.ui),
            PanelAction::None
        );

        // Open project picker on pinned block and select clear sentinel `""`
        assert_eq!(
            super::handle_click(&HitId::TodayPopoverSegmentProject, &snap, &mut v.ui),
            PanelAction::Redraw
        );
        assert!(v.ui.proj_picker.is_some());
        render_shot(&factories, &fonts, &mut v, &snap, 1040.0, 680.0, 144.0, "w2-proj-picker.png");
        let target = v.ui.proj_picker.take().unwrap().target;
        let clear_act = v.apply_proj_picker_selection(target, None);
        assert!(
            matches!(clear_act, PanelAction::SaveSegmentOverride { project: Some(ref p), .. } if p.is_empty()),
            "ProjPickerClear must emit Some(\"\") sentinel, got {clear_act:?}"
        );

        // 2. Edit offline activity pre-fills existing manual block and emits EditOfflineActivity
        v.ui.pinned_timeline_idx = Some(manual_idx);
        assert_eq!(
            super::handle_click(&HitId::EditOffline, &snap, &mut v.ui),
            PanelAction::Redraw
        );
        assert!(v.ui.offline_log_open);
        assert_eq!(v.ui.offline_log_edit_orig, Some((d0 + 12 * 3600 + 1800, d0 + 13 * 3600)));
        v.ui.offline_log_title = "架构白板评审".into();
        let save_act = super::handle_click(&HitId::OfflineLogSave, &snap, &mut v.ui);
        assert!(
            matches!(save_act, PanelAction::EditOfflineActivity { ref title, .. } if title == "架构白板评审"),
            "saving edited manual block must emit EditOfflineActivity, got {save_act:?}"
        );

        // 3. Custom range preset emits LoadCustomRange and renders cleanly
        let cr_act = super::handle_click(&HitId::CustomRangePreset(14), &snap, &mut v.ui);
        assert!(matches!(cr_act, PanelAction::LoadCustomRange { .. }));
        assert_eq!(v.ui.period_scope, PeriodScope::Custom);
        render_shot(&factories, &fonts, &mut v, &snap, 1040.0, 680.0, 144.0, "w2-custom-range.png");

        // 4. Project Dossier modal renders cleanly under normal and privacy modes
        let dossier = build_demo_project_dossier_with_rules("Q4-架构设计", anchor, 30, &snap.rules);
        v.ui.dossier_open = true;
        v.ui.dossier_project = "Q4-架构设计".into();
        v.ui.dossier_data = Some(dossier);
        render_shot(&factories, &fonts, &mut v, &snap, 880.0, 580.0, 96.0, "w2-dossier-min.png");
        v.privacy_mode = true;
        render_shot(&factories, &fonts, &mut v, &snap, 1040.0, 680.0, 144.0, "w2-dossier-priv.png");
    }

    #[test]
    fn english_language_mode_renders_all_tabs_popover_modals_and_share_exports_cleanly() {
        use crate::panel::popover::{POPOVER_H_DIP, POPOVER_W_DIP};
        use crate::widgets::{ProjectsRightMode, SettingsCardMode};
        use daydial_core::demo::{build_demo_project_dossier_with_rules, build_demo_range_summary};
        use daydial_core::model::{
            DaemonRuntimeState, FocusTimerPhase, LanguageMode, PeriodScope, PurgePreview,
            ReportScope, ReportVerbosity, SearchHit,
        };
        use daydial_core::privacy::Redactor;
        use daydial_core::report::generate_snapshot_report;

        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");
        let anchor = default_demo_date();
        let mut snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        snap.config.language = LanguageMode::En;
        snap.period_custom = Some(build_demo_range_summary(
            anchor - chrono::Duration::days(13),
            anchor,
            &snap.rules,
        ));
        snap.daemon_runtime = Some(DaemonRuntimeState {
            timer_phase: FocusTimerPhase::Focusing,
            timer_remaining_secs: 900,
            timer_total_secs: 1500,
            timer_distractions: 1,
            updated_at: chrono::Local::now().timestamp(),
            ..DaemonRuntimeState::default()
        });

        // 1. All 4 Dashboard tabs across Light/Dark + Normal/Privacy + Default/Min dimensions
        for theme in [ThemeMode::Paper, ThemeMode::Obsidian] {
            for privacy in [false, true] {
                for tab in DashboardTab::ALL {
                    let mut v = PanelView::new(tab, theme, privacy);
                    v.is_en = true;
                    render_shot(
                        &factories,
                        &fonts,
                        &mut v,
                        &snap,
                        1040.0,
                        680.0,
                        144.0,
                        "en-tab-default.png",
                    );
                    render_shot(
                        &factories,
                        &fonts,
                        &mut v,
                        &snap,
                        840.0,
                        540.0,
                        96.0,
                        "en-tab-min.png",
                    );
                }
            }
        }

        // 2. Period scopes (Week, Month, Custom) + Today modals (Scrubber, Offline, Note, Focus, Dossier) + Search
        let mut v_today = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        v_today.is_en = true;
        for scope in [PeriodScope::Week, PeriodScope::Month, PeriodScope::Custom] {
            v_today.ui.period_scope = scope;
            render_shot(&factories, &fonts, &mut v_today, &snap, 1040.0, 680.0, 144.0, "en-period.png");
        }
        v_today.ui.period_scope = PeriodScope::Day;
        v_today.ui.pinned_timeline_idx = Some(0);
        v_today.ui.focus_popover_open = true;
        render_shot(&factories, &fonts, &mut v_today, &snap, 1040.0, 680.0, 144.0, "en-focus-pop.png");
        v_today.ui.focus_popover_open = false;

        super::open_offline_log_sheet(&snap, &mut v_today.ui, None);
        render_shot(&factories, &fonts, &mut v_today, &snap, 1040.0, 680.0, 144.0, "en-offline.png");
        v_today.ui.offline_log_open = false;

        v_today.ui.seg_note_open = true;
        v_today.ui.seg_note_label = "10:00–11:15 · VS Code · daydial-rs".into();
        render_shot(&factories, &fonts, &mut v_today, &snap, 1040.0, 680.0, 144.0, "en-note.png");
        v_today.ui.seg_note_open = false;

        v_today.ui.dossier_open = true;
        v_today.ui.dossier_project = "daydial-rs".into();
        v_today.ui.dossier_data = Some(build_demo_project_dossier_with_rules(
            "daydial-rs",
            anchor,
            30,
            &snap.rules,
        ));
        render_shot(&factories, &fonts, &mut v_today, &snap, 1040.0, 680.0, 144.0, "en-dossier.png");
        v_today.ui.dossier_open = false;

        v_today.ui.search_open = true;
        v_today.ui.search_query = "daydial".into();
        v_today.ui.search_hits.push(SearchHit {
            date: snap.date.clone(),
            start_unix: 100,
            end_unix: 1900,
            duration_secs: 1800,
            app: "Code.exe".into(),
            display_name: "VS Code".into(),
            domain: None,
            project: Some("daydial-rs".into()),
            title: "panel/today.rs - daydial-rs".into(),
            note: Some("Bilingual UI polish".into()),
            is_manual: false,
        });
        render_shot(&factories, &fonts, &mut v_today, &snap, 1040.0, 680.0, 144.0, "en-search.png");

        // 3. Preferences Advanced Studio modes + Project Editor + Purge modal in English
        let mut v_pref = PanelView::new(DashboardTab::Projects, ThemeMode::Obsidian, false);
        v_pref.is_en = true;
        v_pref.ui.settings_advanced_open = true;
        for (right_mode, card_mode) in [
            (ProjectsRightMode::Rules, SettingsCardMode::Collector),
            (ProjectsRightMode::Categories, SettingsCardMode::Capsule),
        ] {
            v_pref.ui.projects_right_mode = right_mode;
            v_pref.ui.settings_card_mode = card_mode;
            render_shot(&factories, &fonts, &mut v_pref, &snap, 1040.0, 680.0, 144.0, "en-adv.png");
        }
        v_pref.ui.proj_editor_open = true;
        render_shot(&factories, &fonts, &mut v_pref, &snap, 1040.0, 680.0, 144.0, "en-proj-ed.png");
        v_pref.ui.proj_editor_open = false;
        v_pref.ui.purge_modal_open = true;
        v_pref.ui.purge_preview = Some(PurgePreview {
            files: 3,
            segments: 24,
            total_secs: 5400,
        });
        render_shot(&factories, &fonts, &mut v_pref, &snap, 1040.0, 680.0, 144.0, "en-purge.png");

        // 4. 416×544 Tray Popover in English (Apps & Projects tabs + Privacy)
        for privacy in [false, true] {
            let mut pop = PanelView::new_popover(ThemeMode::Paper, privacy);
            pop.is_en = true;
            pop.ui.popover_show_projects = false;
            render_shot(
                &factories,
                &fonts,
                &mut pop,
                &snap,
                POPOVER_W_DIP,
                POPOVER_H_DIP,
                144.0,
                "en-pop-apps.png",
            );
            pop.ui.popover_show_projects = true;
            render_shot(
                &factories,
                &fonts,
                &mut pop,
                &snap,
                POPOVER_W_DIP,
                POPOVER_H_DIP,
                144.0,
                "en-pop-projs.png",
            );
        }

        // 5. English 3× PNG Focus Card export + English Markdown report generation
        let card_out = std::env::temp_dir().join(format!("daydial_en_card_{}.png", std::process::id()));
        PanelView::export_focus_card_png(
            &factories,
            &fonts,
            &snap,
            ReportScope::Daily,
            ThemeMode::Obsidian,
            true,
            card_out.clone(),
        )
        .expect("export English 3x PNG Focus Card");
        let png_bytes = std::fs::read(&card_out).expect("read exported English PNG");
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let _ = std::fs::remove_file(&card_out);

        let mut redactor_en = Redactor::for_export(false, LanguageMode::En, &snap.rules);
        let md_en = generate_snapshot_report(
            &snap,
            ReportScope::Daily,
            ReportVerbosity::Detailed,
            &mut redactor_en,
            LanguageMode::En,
        );
        assert!(md_en.contains("Focus Report"));
        assert!(md_en.contains("Active") && md_en.contains("Deep Focus"));
        assert!(md_en.contains("### Top Projects"));
        assert!(
            !md_en.contains("Q4-架构设计"),
            "sensitive demo project must remain masked in English Markdown report"
        );
    }
}
