//! View 1: Today — Hero Focus KPI Strip, interactive Full-Day Precision Timeline Ribbon
//! with deep-focus halos & seismograph switch ticks, and dual-column Project & App breakdowns.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use chrono::{Local, NaiveDate, Timelike};
use daydial_core::merger::local_day_start_unix;
use daydial_core::model::{
    AppBreakdown, Category, DashboardSnapshot, DaySummary, PeriodScope, PeriodSummary,
    ProjectBreakdown, RulesConfig, TimelineBlock,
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
use crate::theme::{ColorF, Theme};
use crate::widgets::{
    draw_card, draw_dual_bar, draw_h_divider, draw_hatched_round_rect, draw_inset_well,
    draw_pill_badge, draw_play_icon, draw_primary_button, draw_scrollbar, draw_secondary_button,
    draw_toggle_switch, draw_tooltip_card, fmt_duration, fmt_duration_badge, fmt_sod_hhmm,
    fmt_sod_range, fmt_weekday_zh, CategoryPickerState, CategoryPickerTarget, HitId, HitRegistry,
    PanelUiState, TooltipLine,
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
    /// Last ribbon drag selection `[start_sod, end_sod]` so `+ 补录` auto-prefills the dragged span.
    static LAST_DRAG_SPAN_SOD: RefCell<Option<(u32, u32)>> = const { RefCell::new(None) };
    /// Dates corresponding to `HIT_PERIOD_BAR` indices for 1-click drilldown from Week/Month bars to Day.
    static PERIOD_BAR_DATES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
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
    popover_y: f32,
}

struct RowTooltip {
    anchor_x: f32,
    anchor_y: f32,
    lines: Vec<TooltipLine>,
}

fn active_period(snapshot: &DashboardSnapshot, scope: PeriodScope) -> Option<&PeriodSummary> {
    match scope {
        PeriodScope::Day | PeriodScope::Custom => None,
        PeriodScope::Week => snapshot.period_week.as_ref(),
        PeriodScope::Month => snapshot.period_month.as_ref(),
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

    ui.offline_log_start_sod = start_sod;
    ui.offline_log_end_sod = end_sod;
    ui.offline_log_title.clear();
    ui.offline_log_cat = Category::MediaMeeting;
    ui.offline_log_cat_id = Some("media_meeting".to_string());
    ui.offline_log_project = ui.selected_project.clone().unwrap_or_default();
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

    let kpi_h = 74.0;
    let ribbon_h = if bh < 520.0 { 114.0 } else { 122.0 };
    let kpi_rect = rect_f(body.left, body.top, bw, kpi_h);
    let ribbon_rect = rect_f(body.left, kpi_rect.bottom + 10.0, bw, ribbon_h);
    let bottom_y = ribbon_rect.bottom + GUTTER;
    let bottom_h = (body.bottom - bottom_y).max(160.0);

    let mut redactor = make_seeded_redactor(snapshot, ui.period_scope, privacy_mode);

    // --- Week / Month Aggregated Rollup Mode (`日 · 周 · 月` toggle in open hero strip) ---
    if ui.period_scope != PeriodScope::Day {
        ui.timeline_ribbon_rect = None;
        POPOVER_CAT_ANCHOR.with(|a| *a.borrow_mut() = None);

        let empty_period = PeriodSummary {
            scope: ui.period_scope,
            ..PeriodSummary::default()
        };
        let period = active_period(snapshot, ui.period_scope).unwrap_or(&empty_period);

        // Band A: Open-Canvas Editorial Period Metrics
        draw_period_kpi_strip(
            factories,
            rt,
            fonts,
            theme,
            kpi_rect,
            period,
            snapshot.config.collector.deep_focus_min_secs,
            &mut redactor,
            ui,
            hits,
        );

        // Band B: 7-Day (Week) or Calendar-Month Stacked Daily Bars (click any bar -> JumpToDate!)
        let bar_tip = draw_period_bars_card(
            rt,
            fonts,
            theme,
            ribbon_rect,
            period,
            ui,
            hits,
        );

        // Band C: Dual-Column Project & App Breakdown Cards (complete with icons & 1-click `[分类 ▾]`)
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

        if ui.cat_picker.is_none() {
            if let Some(tip) = bar_tip.or(proj_tip).or(app_tip) {
                draw_tooltip_card(rt, fonts, theme, tip.anchor_x, tip.anchor_y, body, &tip.lines);
            }
        }
        return;
    }

    // --- Single-Day Precision View ---
    POPOVER_CAT_ANCHOR.with(|a| *a.borrow_mut() = None);
    POPOVER_SEG_CAT_ANCHOR.with(|a| *a.borrow_mut() = None);

    // Optional whisper-quiet single-line AFK return backfill prompt (0 px when absent)
    let afk_span = active_afk_return_span(snapshot, ui);
    let afk_bar_h = if afk_span.is_some() { 30.0 } else { 0.0 };
    let ribbon_rect = if afk_span.is_some() {
        rect_f(body.left, kpi_rect.bottom + 8.0 + afk_bar_h + 6.0, bw, ribbon_h)
    } else {
        ribbon_rect
    };
    let bottom_y = ribbon_rect.bottom + GUTTER;
    let bottom_h = (body.bottom - bottom_y).max(140.0);

    // Band A: Open-Canvas Editorial Hero Strip (borderless typography + inline `日 · 周 · 月` & Focus CTA)
    draw_kpi_strip(
        factories,
        rt,
        fonts,
        theme,
        kpi_rect,
        &snapshot.day,
        snapshot.config.collector.deep_focus_min_secs,
        &mut redactor,
        ui,
        hits,
    );

    if let Some((s_unix, e_unix, s_sod, e_sod)) = afk_span {
        let bar_r = rect_f(body.left, kpi_rect.bottom + 8.0, bw, afk_bar_h);
        draw_afk_return_banner(
            factories,
            rt,
            fonts,
            theme,
            bar_r,
            e_unix.saturating_sub(s_unix).clamp(0, u32::MAX as i64) as u32,
            s_sod,
            e_sod,
            ui,
            hits,
        );
    }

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

    // Band C: Serene First-Minute "仪器就绪" Status Card when live & empty, else Dual Project/App Cards
    let is_live_empty =
        snapshot.day.active_secs == 0 && snapshot.day.timeline.is_empty() && !snapshot.is_demo;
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

    // Topmost Floating Popovers (suppressed while modal Category Picker or sheet is open)
    if ui.cat_picker.is_none() && !ui.has_blocking_modal() {
        if let Some(tip) = drag_tip {
            draw_tooltip_card(rt, fonts, theme, tip.anchor_x, tip.anchor_y, body, &tip.lines);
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
                    &mut redactor,
                    ui,
                    hits,
                );
            }
        } else if let Some(tip) = proj_tip.or(app_tip) {
            draw_tooltip_card(rt, fonts, theme, tip.anchor_x, tip.anchor_y, body, &tip.lines);
        }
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
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    fill_round_rect(rt, r, 7.0, theme.amber_soft.with_alpha(if theme.is_dark { 0.48 } else { 0.55 }));
    stroke_round_rect(rt, r, 7.0, theme.amber.with_alpha(0.45), 0.9);
    fill_circle(rt, r.left + 14.0, r.top + (r.bottom - r.top) * 0.5, 3.0, theme.amber);

    let msg = format!(
        "刚才离开 {}（{}）· 要补录为离线活动吗？",
        fmt_duration(dur_secs),
        fmt_sod_range(start_sod, end_sod)
    );
    let close_r = rect_f(r.right - 28.0, r.top + 4.0, 22.0, 22.0);
    let log_w = (factories.measure_text_width("+ 补录", &fonts.ui_micro) + 16.0).max(52.0);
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
        "+ 补录",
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

/// Shared right-aligned quiet controls on the open hero strip: borderless `日 · 周 · 月`
/// scope selector + subtle `▶ 专注 25m` quick-start pill.
fn draw_hero_right_controls(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    // Top row: borderless `日   周   月` text selector right-aligned
    let scopes = [
        (PeriodScope::Day, "日"),
        (PeriodScope::Week, "周"),
        (PeriodScope::Month, "月"),
    ];
    let item_w = 28.0;
    let gap = 4.0;
    let total_w = item_w * 3.0 + gap * 2.0;
    let mut sx = r.right - total_w;
    let sy = r.top + 4.0;
    for (scope, lbl) in scopes {
        let sr = rect_f(sx, sy, item_w, 24.0);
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
            fill_round_rect(rt, rect_f(sx + 6.0, sr.bottom - 2.0, 16.0, 2.0), 1.0, theme.accent);
        }
        hits.push(sr, HitId::PeriodScope(scope));
        sx += item_w + gap;
    }

    // Bottom row: subtle quick Focus Sprint pill (`▶ 专注 25m`)
    let btn_w = 96.0;
    let btn_h = 28.0;
    let btn_r = rect_f(r.right - btn_w, r.top + 38.0, btn_w, btn_h);
    let hov = ui.is_hovered(&btn_r);
    fill_round_rect(
        rt,
        btn_r,
        7.0,
        if hov {
            theme.accent.with_alpha(if theme.is_dark { 0.28 } else { 0.20 })
        } else {
            theme.accent_soft
        },
    );
    draw_play_icon(factories, rt, btn_r.left + 15.0, btn_r.top + btn_h * 0.5, theme.accent);
    draw_text(
        rt,
        "专注 25m",
        &fonts.ui_small_center,
        rect_f(btn_r.left + 22.0, btn_r.top, 66.0, btn_h),
        theme.accent,
    );
    hits.push(btn_r, HitId::StartFocusTimer(25));
}

#[allow(clippy::too_many_arguments)]
fn draw_period_kpi_strip(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    period: &PeriodSummary,
    deep_focus_min_secs: u32,
    redactor: &mut Redactor,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    let deep_min_mins = deep_focus_min_secs.max(60).div_ceil(60);
    // Open-canvas borderless editorial typography (NO boxed card walls or vertical dividers)
    let x0 = r.left + 2.0;
    let col_step = (((r.right - r.left) - 130.0) / 3.0).clamp(170.0, 250.0);
    let x1 = x0 + col_step;
    let x2 = x1 + col_step;

    let lbl_y = r.top + 2.0;
    let val_y = r.top + 19.0;
    let sub_y = r.top + 53.0;

    // Metric 1: Period Active Total
    let lbl1 = match period.scope {
        PeriodScope::Week => "本周活跃",
        PeriodScope::Month => "本月活跃",
        PeriodScope::Day | PeriodScope::Custom => "周期活跃",
    };
    draw_text(rt, lbl1, &fonts.ui_small, rect_f(x0, lbl_y, col_step - 16.0, 16.0), theme.muted);
    draw_text(
        rt,
        &fmt_duration(period.active_secs),
        &fonts.mono_hero,
        rect_f(x0, val_y, col_step - 16.0, 32.0),
        if period.active_secs > 0 { theme.text } else { theme.muted },
    );
    let sub1 = if period.days_count > 0 {
        format!("活跃 {} / {} 天", period.active_days, period.days_count)
    } else {
        "暂无记录".to_string()
    };
    draw_text(rt, &sub1, &fonts.ui_small, rect_f(x0, sub_y, col_step - 16.0, 16.0), theme.sub);

    // Metric 2: Period Deep Focus (emerald)
    draw_text(rt, "深度专注", &fonts.ui_small, rect_f(x1, lbl_y, col_step - 16.0, 16.0), theme.muted);
    draw_text(
        rt,
        &fmt_duration(period.deep_focus_secs),
        &fonts.mono_hero,
        rect_f(x1, val_y, col_step - 16.0, 32.0),
        if period.deep_focus_secs > 0 { theme.accent } else { theme.muted },
    );
    let deep_pct = pct_u8(period.deep_focus_secs, period.active_secs);
    let avg_deep = period.deep_focus_secs / period.active_days.max(1);
    let sub2 = if period.active_secs > 0 {
        format!("占活跃 {}% · 日均 {}", deep_pct, fmt_duration(avg_deep))
    } else {
        format!("单段 ≥{deep_min_mins}m 计入深度")
    };
    draw_text(rt, &sub2, &fonts.ui_small, rect_f(x1, sub_y, col_step - 16.0, 16.0), theme.sub);

    // Metric 3: Longest Continuous Deep Block
    let c3_w = (r.right - 120.0 - x2).max(140.0);
    draw_text(rt, "最长连续", &fonts.ui_small, rect_f(x2, lbl_y, c3_w, 16.0), theme.muted);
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
        None => (0, format!("本周期暂无 ≥{deep_min_mins}m 深度段")),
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

    draw_hero_right_controls(factories, rt, fonts, theme, r, ui, hits);
}

#[allow(clippy::too_many_arguments)]
fn draw_period_bars_card(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    period: &PeriodSummary,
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
        PeriodScope::Week => "本周每日专注分布",
        PeriodScope::Month => "本月每日专注分布",
        PeriodScope::Day | PeriodScope::Custom => "每日专注分布",
    };
    draw_text(rt, title, &fonts.ui_section, rect_f(r.left + 16.0, hy, 130.0, 22.0), theme.text);

    if !period.start_date.is_empty() && !period.end_date.is_empty() && cw >= 620.0 {
        draw_text(
            rt,
            &format!("{} – {}", period.start_date, period.end_date),
            &fonts.mono_small,
            rect_f(r.left + 148.0, hy + 2.0, 170.0, 18.0),
            theme.muted,
        );
    }

    // Symmetrical 3-dot legend right-aligned in card header
    let leg_y = hy + 4.0;
    let items = [
        (theme.accent, "深度", 40.0),
        (theme.cat_engineering.with_alpha(0.65), "常规", 40.0),
        (theme.danger, "分心", 36.0),
    ];
    let mut lx = r.right - 16.0 - (40.0 + 40.0 + 36.0 + 8.0);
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
            PeriodScope::Week => "本周暂无活动记录",
            PeriodScope::Month => "本月暂无活动记录",
            PeriodScope::Day | PeriodScope::Custom => "暂无活动记录",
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
            draw_text(
                rt,
                &bar.label,
                &fonts.mono_small_center,
                rect_f(cx - 16.0, plot.bottom + 5.0, 32.0, 14.0),
                lbl_col,
            );
        }

        if is_hov {
            let wd = fmt_weekday_zh(&bar.date);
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
                        format!(
                            "活跃 {} · 深度 {} ({}%)",
                            fmt_duration(bar.active_secs),
                            fmt_duration(bar.deep_secs),
                            dp
                        ),
                        Some(theme.accent),
                    ),
                    TooltipLine::muted("点击查看当日详情"),
                ]
            } else {
                vec![
                    TooltipLine::title(title_line),
                    TooltipLine::muted("当日无活动记录"),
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

    let cw = r.right - r.left;
    let ch = r.bottom - r.top;
    let pad = 22.0;
    let header_h = 44.0;

    let is_paused = snapshot
        .live
        .as_ref()
        .map(|l| l.tracking_paused)
        .unwrap_or(false);
    let dot_col = if is_paused { theme.amber } else { theme.accent };
    fill_circle(rt, r.left + pad + 4.0, r.top + 22.0, 4.0, dot_col);
    draw_text(
        rt,
        if is_paused {
            "仪器已暂停"
        } else {
            "仪器就绪 · 无感记录中"
        },
        &fonts.ui_section,
        rect_f(r.left + pad + 16.0, r.top + 11.0, 220.0, 22.0),
        theme.text,
    );

    let demo_w = 112.0;
    let demo_r = rect_f(r.right - pad - demo_w, r.top + 10.0, demo_w, 24.0);
    draw_secondary_button(
        rt,
        fonts,
        theme,
        demo_r,
        "查看演示数据 ›",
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
        Some(seg) if !seg.name.is_empty() => {
            let shown = if privacy_mode {
                redactor.app_display_name(&seg.name, seg.dom.as_deref())
            } else {
                seg.name.clone()
            };
            format!("正在观察：{shown}")
        }
        _ => "等待首个窗口切换，几秒后自动呈现时间轴".to_string(),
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
        "开机自动启动",
        &fonts.ui_reg_semi,
        rect_f(lx + 4.0, auto_y + 8.0, 120.0, 20.0),
        theme.text,
    );
    if is_msix {
        let btn_w = 104.0;
        let btn_r = rect_f(lx + inner_w - btn_w - 4.0, auto_y + 6.0, btn_w, 24.0);
        let btn_hov = ui.is_hovered(&btn_r);
        draw_text(
            rt,
            "商店版在 Windows「启动应用」中管理",
            &fonts.ui_micro,
            rect_f(lx + 108.0, auto_y + 9.0, (btn_r.left - 10.0 - (lx + 108.0)).max(80.0), 18.0),
            theme.muted,
        );
        if btn_hov {
            fill_round_rect(rt, btn_r, 6.0, theme.hover);
        }
        draw_text(
            rt,
            "前往启动设置 ›",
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
            "静默驻留系统托盘，随时点开复盘",
            &fonts.ui_micro,
            rect_f(lx + 108.0, auto_y + 9.0, (sw_r.left - 12.0 - (lx + 108.0)).max(80.0), 18.0),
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
    let hints: [(&str, &str); 3] = [
        ("P", "一键脱敏"),
        ("点托盘", "快速开关面板"),
        ("1–4", "切换视图"),
    ];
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

#[allow(clippy::too_many_arguments)]
fn draw_kpi_strip(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    day: &DaySummary,
    deep_focus_min_secs: u32,
    redactor: &mut Redactor,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    let deep_min_mins = deep_focus_min_secs.max(60).div_ceil(60);
    // Open-canvas editorial hero metrics (zero box walls, generous horizontal rhythm)
    let x0 = r.left + 2.0;
    let col_step = (((r.right - r.left) - 130.0) / 3.0).clamp(170.0, 250.0);
    let x1 = x0 + col_step;
    let x2 = x1 + col_step;

    let lbl_y = r.top + 2.0;
    let val_y = r.top + 19.0;
    let sub_y = r.top + 53.0;

    // Metric 1: Active Time
    draw_text(rt, "活跃时长", &fonts.ui_small, rect_f(x0, lbl_y, col_step - 16.0, 16.0), theme.muted);
    draw_text(
        rt,
        &fmt_duration(day.active_secs),
        &fonts.mono_hero,
        rect_f(x0, val_y, col_step - 16.0, 32.0),
        if day.active_secs > 0 { theme.text } else { theme.muted },
    );
    let sub1 = if let Some(delta) = day.prev_day_delta_secs {
        let abs_s = delta.unsigned_abs();
        let sign = if delta >= 0 { "+" } else { "-" };
        format!("较昨日 {sign}{}", fmt_duration(abs_s))
    } else if day.away_secs > 0 {
        format!("离开 {}", fmt_duration(day.away_secs))
    } else if day.active_secs > 0 {
        format!("{} 次切屏", day.context_switches)
    } else {
        "暂无记录".to_string()
    };
    draw_text(rt, &sub1, &fonts.ui_small, rect_f(x0, sub_y, col_step - 16.0, 16.0), theme.sub);

    // Metric 2: Deep Focus (Chronometer Emerald)
    draw_text(rt, "深度专注", &fonts.ui_small, rect_f(x1, lbl_y, col_step - 16.0, 16.0), theme.muted);
    let deep_val = if day.deep_focus_secs > 0 {
        fmt_duration(day.deep_focus_secs)
    } else {
        "0m".to_string()
    };
    draw_text(
        rt,
        &deep_val,
        &fonts.mono_hero,
        rect_f(x1, val_y, col_step - 16.0, 32.0),
        if day.deep_focus_secs > 0 { theme.accent } else { theme.muted },
    );
    let deep_pct = pct_u8(day.deep_focus_secs, day.active_secs);
    let sub2 = if day.active_secs > 0 {
        format!("占活跃 {}% · {} 段", deep_pct, day.deep_blocks.len())
    } else {
        format!("单段 ≥{deep_min_mins}m 计入深度")
    };
    draw_text(rt, &sub2, &fonts.ui_small, rect_f(x1, sub_y, col_step - 16.0, 16.0), theme.sub);

    // Metric 3: Longest Continuous Deep Block
    let c3_w = (r.right - 120.0 - x2).max(140.0);
    draw_text(rt, "最长连续", &fonts.ui_small, rect_f(x2, lbl_y, c3_w, 16.0), theme.muted);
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
        None => (0, format!("暂无 ≥{deep_min_mins}m 深度段")),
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

    draw_hero_right_controls(factories, rt, fonts, theme, r, ui, hits);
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

    let day = &snapshot.day;
    let cw = r.right - r.left;
    let rh = r.bottom - r.top;
    let (win_s, win_e) = compute_timeline_window(day, ui.timeline_24h);
    let win_span = (win_e - win_s).max(3600) as f32;

    // --- Header Row (`y_in = 12..32`) ---
    let hy = r.top + 12.0;
    draw_text(
        rt,
        "时间轴",
        &fonts.ui_section,
        rect_f(r.left + 18.0, hy, 52.0, 20.0),
        theme.text,
    );

    let range_lbl = if ui.timeline_24h {
        "全天 00:00–24:00".to_string()
    } else {
        format!(
            "{:02}:00–{:02}:00",
            win_s / 3600,
            (win_e / 3600).min(24)
        )
    };
    let range_w = if ui.timeline_24h { 104.0 } else { 80.0 };
    let range_r = rect_f(r.left + 72.0, hy, range_w, 20.0);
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

    // Whisper-quiet `+ 补录` button next to the time range toggle (append-only offline activity)
    let log_btn_r = rect_f(range_r.right + 6.0, hy, 50.0, 20.0);
    let log_hov = ui.is_hovered(&log_btn_r);
    if log_hov {
        fill_round_rect(rt, log_btn_r, 5.0, theme.accent_soft);
        stroke_round_rect(rt, log_btn_r, 5.0, theme.accent.with_alpha(0.45), 0.8);
    } else {
        stroke_round_rect(rt, log_btn_r, 5.0, theme.border.with_alpha(0.7), 0.75);
    }
    draw_text(
        rt,
        "+ 补录",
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
        legend_entries.push((
            def.id.clone(),
            def.short_name.clone(),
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
                def.short_name.clone(),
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
            "等待首个活动片段，正常切换窗口后将自动呈现专注时间轴"
        } else {
            "该日暂无活动记录"
        };
        draw_text(
            rt,
            msg,
            &fonts.ui_small_center,
            rect_f(track_r.left + 16.0, track_r.top + 4.0, tw - 32.0, track_h - 8.0),
            theme.sub,
        );

        if !is_today {
            let btn_w = 112.0;
            let btn_r = rect_f(
                r.left + (cw - btn_w) * 0.5,
                track_r.bottom + 8.0,
                btn_w,
                24.0,
            );
            let btn_hov = ui.is_hovered(&btn_r);
            draw_secondary_button(rt, fonts, theme, btn_r, "回到今日 (T)", btn_hov);
            hits.push(btn_r, HitId::EmptyJumpToday);
        }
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
    let active_scrubber_idx = ui.hovered_timeline_idx.or(ui.pinned_timeline_idx);
    let mut overlay: Option<ScrubberOverlay> = None;

    for (idx, blk) in day.timeline.iter().enumerate() {
        if blk.category.is_idle() || blk.state.is_away() || blk.duration_secs == 0 {
            continue;
        }
        if blk.end_sod <= win_s || blk.start_sod >= win_e {
            continue;
        }
        let bx0 = sod_to_x(blk.start_sod);
        let bx1 = sod_to_x(blk.end_sod);
        let bw_seg = (bx1 - bx0).max(2.2);
        let seg_r = rect_f(bx0, track_r.top + 4.0, bw_seg, track_h - 8.0);

        let cat_dim = if let Some(ref cid) = custom_filter_id {
            blk.category_id.as_deref() != Some(cid.as_str())
        } else {
            ui.timeline_cat_filter
                .is_some_and(|c| c != blk.category)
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

        let base_col = theme.category_def_color(rules, blk.category, blk.category_id.as_deref());
        let fill_col = if dimmed {
            base_col.with_alpha(0.20)
        } else {
            base_col
        };

        if blk.state.is_passive_or_meeting() {
            let hc = theme.passive_hatch_color();
            let stripe = if dimmed { hc.with_alpha(0.08) } else { hc };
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
            let ax = if let Some((mx, my)) = ui.mouse_dip {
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
                popover_y: track_r.bottom + 8.0,
            });
        }

        // Generous clickable band across full track height
        hits.push(
            rect_f(bx0 - 0.8, track_r.top, bw_seg + 1.6, track_h),
            HitId::TimelineBlock(idx),
        );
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
            theme.danger.with_alpha(0.55),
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
                TooltipLine::title(format!(
                    "{} · 区间 {}",
                    fmt_sod_range(sel_s, sel_e),
                    fmt_duration(span_secs)
                )),
                TooltipLine::mono(
                    format!(
                        "活跃 {} · 深度 {}",
                        fmt_duration(active_in_span),
                        fmt_duration(deep_in_span)
                    ),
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

    let box_w = 276.0_f32.min((body.right - body.left - 24.0).max(220.0));
    let box_h = 70.0
        + if has_note { 17.0 } else { 0.0 }
        + if is_pinned { 27.0 } else { 0.0 };
    let tx = if ov.anchor_x + 12.0 + box_w <= body.right - 8.0 {
        ov.anchor_x + 12.0
    } else {
        (ov.anchor_x - box_w - 12.0).max(body.left + 8.0)
    };
    let ty = ov
        .popover_y
        .clamp(body.top + 8.0, (body.bottom - box_h - 8.0).max(body.top + 8.0));
    let tr = rect_f(tx, ty, box_w, box_h);

    // Ambient shadow + opaque crisp T4 floating card (zero underlying text bleed-through)
    fill_round_rect(
        rt,
        rect_f(tx + 2.0, ty + 4.0, box_w, box_h),
        8.0,
        ColorF::rgba(0, 0, 0, 0.28 * theme.shadow_alpha),
    );
    fill_round_rect(rt, tr, 8.0, theme.surface);
    fill_round_rect(rt, tr, 8.0, theme.tooltip_bg);
    stroke_round_rect(rt, tr, 8.0, theme.border, 1.0);

    // Line 1: Time range + duration + semantic status badge
    let line1 = format!(
        "{} · {}",
        fmt_sod_range(blk.start_sod, blk.end_sod),
        fmt_duration(blk.duration_secs)
    );
    let badge: Option<(&str, ColorF, ColorF)> = if blk.is_manual {
        Some(("离线补录", theme.amber_soft, theme.amber_text))
    } else if blk.is_deep_focus {
        Some(("深度专注", theme.accent_soft, theme.accent))
    } else if blk.state.is_passive_or_meeting() {
        Some(("会议/影音", theme.surface_subtle, theme.sub))
    } else if blk.is_distraction {
        Some(("分心打断", theme.danger_soft, theme.danger))
    } else {
        None
    };
    let badge_reserve = if let Some((btxt, bg, fg)) = badge {
        let bw = 56.0;
        draw_pill_badge(
            rt,
            fonts,
            rect_f(tr.right - 10.0 - bw, tr.top + 9.0, bw, 16.0),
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
        rect_f(tr.left + 12.0, tr.top + 8.0, box_w - 24.0 - badge_reserve, 18.0),
        theme.text,
    );

    // Line 2: Project (redacted in Privacy Mode) + Interactive Quick-Reclassify Category Pill when pinned!
    let cat_def = resolve_category(rules, blk.category, blk.category_id.as_deref());
    let cat_col = theme.palette_color(&cat_def.color_key);
    let cat_soft = theme.palette_soft(&cat_def.color_key);
    let cat_fg = theme.palette_text(&cat_def.color_key);

    if is_pinned {
        let pill_lbl = format!("{} ▾", cat_def.short_name);
        let pill_w = (factories.measure_text_width(&pill_lbl, &fonts.ui_micro) + 14.0).clamp(48.0, 82.0);
        let pill_r = rect_f(tr.right - 10.0 - pill_w, tr.top + 28.0, pill_w, 17.0);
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
            None => cat_def.name.clone(),
        };
        draw_text(
            rt,
            &left_lbl,
            &fonts.ui_small,
            rect_f(tr.left + 12.0, tr.top + 28.0, (pill_r.left - 8.0 - (tr.left + 12.0)).max(60.0), 17.0),
            theme.text,
        );
    } else {
        let line2 = match blk.project.as_deref().filter(|s| !s.is_empty()) {
            Some(p) => format!("{} · {}", redactor.project(p), cat_def.name),
            None => cat_def.name.clone(),
        };
        draw_text(
            rt,
            &line2,
            &fonts.ui_small,
            rect_f(tr.left + 12.0, tr.top + 28.0, box_w - 24.0, 16.0),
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
        rect_f(tr.left + 12.0, tr.top + 48.0, box_w - 24.0, 15.0),
        theme.sub,
    );

    // Optional Line 4: Segment manual note (strictly redacted in Privacy Mode!)
    let mut cur_y = tr.top + 66.0;
    if let Some(ref note_txt) = note_disp {
        draw_text(
            rt,
            &format!("备注：{note_txt}"),
            &fonts.ui_micro,
            rect_f(tr.left + 12.0, cur_y, box_w - 24.0, 15.0),
            theme.accent,
        );
        cur_y += 17.0;
    }

    // Pinned Footer Actions: Per-Segment Category Override (`仅改此段 ▾`) + Text Note (`+ 备注` / `编辑备注`)
    if is_pinned {
        draw_h_divider(rt, tr.left + 10.0, tr.right - 10.0, cur_y + 1.0, theme.border.with_alpha(0.75));
        let fy = cur_y + 5.0;
        let seg_cat_r = rect_f(tr.left + 10.0, fy, 88.0, 19.0);
        let seg_cat_hov = ui.is_hovered(&seg_cat_r);
        if seg_cat_hov {
            fill_round_rect(rt, seg_cat_r, 4.0, theme.hover);
        }
        draw_text(
            rt,
            "仅改此段分类 ▾",
            &fonts.ui_micro_center,
            seg_cat_r,
            if seg_cat_hov { theme.text } else { theme.sub },
        );
        POPOVER_SEG_CAT_ANCHOR.with(|a| *a.borrow_mut() = Some(seg_cat_r));
        hits.push(seg_cat_r, HitId::TodayPopoverSegmentCat);

        let note_lbl = if has_note { "编辑备注" } else { "+ 添加备注" };
        let note_r = rect_f(tr.right - 10.0 - 72.0, fy, 72.0, 19.0);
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
    }
}

const OFFLINE_PRESETS: [(&str, Category, &str); 4] = [
    ("线下会议", Category::MediaMeeting, "media_meeting"),
    ("电话沟通", Category::CommsChat, "comms_chat"),
    ("纸质阅读", Category::ResearchWeb, "research_web"),
    ("白板讨论", Category::DesignWriting, "design_writing"),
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
    let scrim = ColorF::rgba(0, 0, 0, if theme.is_dark { 0.50 } else { 0.22 });
    fill_rect(rt, rect_f(0.0, 0.0, width_dip, height_dip), scrim);

    let card_w = (width_dip - 64.0).clamp(390.0, 464.0);
    let card_h = 278.0;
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
    draw_text(
        rt,
        "补录离线活动",
        &fonts.ui_section,
        rect_f(card.left + pad, card.top + 14.0, 120.0, 22.0),
        theme.text,
    );
    draw_text(
        rt,
        &snapshot.date,
        &fonts.mono_small,
        rect_f(card.left + pad + 104.0, card.top + 16.0, 96.0, 18.0),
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

    // Row 1: 4 Quick Presets
    let mut px = card.left + pad;
    let py = card.top + 46.0;
    for (idx, (lbl, _, _)) in OFFLINE_PRESETS.iter().enumerate() {
        let pw = (factories.measure_text_width(lbl, &fonts.ui_micro) + 16.0).max(58.0);
        let pr = rect_f(px, py, pw, 22.0);
        let act = ui.offline_log_title.trim() == *lbl;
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
            "输入活动标题，如：客户方案讨论 / 纸质书阅读…",
            &fonts.ui_small,
            edit_r,
            theme.muted,
        );
    } else {
        draw_text(rt, &ui.offline_log_title, &fonts.ui_reg, edit_r, theme.text);
    }

    // Row 3: Start / End Time Steppers (`-15` HH:MM `+15`  –  `-15` HH:MM `+15`) + Quick Durations
    let ty = card.top + 122.0;
    let step_btn = |rt: &ID2D1RenderTarget, r: D2D_RECT_F, txt: &str, hov: bool| {
        fill_round_rect(rt, r, 5.0, if hov { theme.hover } else { theme.surface_subtle });
        stroke_round_rect(rt, r, 5.0, theme.border, 0.8);
        draw_text(rt, txt, &fonts.mono_small_center, r, if hov { theme.text } else { theme.sub });
    };
    let s_minus = rect_f(card.left + pad, ty, 24.0, 24.0);
    let s_txt = rect_f(s_minus.right + 2.0, ty, 46.0, 24.0);
    let s_plus = rect_f(s_txt.right + 2.0, ty, 24.0, 24.0);
    let dash_r = rect_f(s_plus.right + 2.0, ty, 14.0, 24.0);
    let e_minus = rect_f(dash_r.right + 2.0, ty, 24.0, 24.0);
    let e_txt = rect_f(e_minus.right + 2.0, ty, 46.0, 24.0);
    let e_plus = rect_f(e_txt.right + 2.0, ty, 24.0, 24.0);

    step_btn(rt, s_minus, "-", ui.is_hovered(&s_minus));
    draw_text(rt, &fmt_sod_hhmm(ui.offline_log_start_sod), &fonts.mono_small_center, s_txt, theme.text);
    step_btn(rt, s_plus, "+", ui.is_hovered(&s_plus));
    draw_text(rt, "–", &fonts.mono_small_center, dash_r, theme.muted);
    step_btn(rt, e_minus, "-", ui.is_hovered(&e_minus));
    draw_text(rt, &fmt_sod_hhmm(ui.offline_log_end_sod), &fonts.mono_small_center, e_txt, theme.text);
    step_btn(rt, e_plus, "+", ui.is_hovered(&e_plus));

    hits.push(s_minus, HitId::OfflineLogStartDelta(-15));
    hits.push(s_plus, HitId::OfflineLogStartDelta(15));
    hits.push(e_minus, HitId::OfflineLogEndDelta(-15));
    hits.push(e_plus, HitId::OfflineLogEndDelta(15));

    let cur_dur = ui.offline_log_end_sod.saturating_sub(ui.offline_log_start_sod);
    let mut dx = e_plus.right + 12.0;
    for mins in [15u32, 30, 60] {
        let dr = rect_f(dx, ty + 1.0, 36.0, 22.0);
        if dr.right > card.right - pad {
            break;
        }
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
        dx += 40.0;
    }

    // Row 4: Category & Project Pills
    let cy4 = card.top + 162.0;
    draw_text(rt, "分类", &fonts.ui_micro, rect_f(card.left + pad, cy4 + 1.0, 30.0, 22.0), theme.muted);
    let cdef = resolve_category(&snapshot.rules, ui.offline_log_cat, ui.offline_log_cat_id.as_deref());
    let c_col = theme.palette_color(&cdef.color_key);
    let c_soft = theme.palette_soft(&cdef.color_key);
    let c_fg = theme.palette_text(&cdef.color_key);
    let cat_r = rect_f(card.left + pad + 34.0, cy4, 112.0, 24.0);
    draw_pill_badge(
        rt,
        fonts,
        cat_r,
        &format!("{} ▾", cdef.name),
        c_soft,
        c_fg,
        Some(c_col.with_alpha(0.55)),
    );
    hits.push(cat_r, HitId::OfflineLogCycleCat);

    let proj_lbl_x = cat_r.right + 16.0;
    draw_text(rt, "项目", &fonts.ui_micro, rect_f(proj_lbl_x, cy4 + 1.0, 30.0, 22.0), theme.muted);
    let mut redactor = make_seeded_redactor(snapshot, PeriodScope::Day, privacy_mode);
    let has_proj = !ui.offline_log_project.trim().is_empty();
    let proj_txt = if has_proj {
        format!("{} ▾", redactor.project(ui.offline_log_project.trim()))
    } else {
        "未关联项目 ▾".to_string()
    };
    let proj_r = rect_f(proj_lbl_x + 34.0, cy4, (card.right - pad - (proj_lbl_x + 34.0)).max(96.0), 24.0);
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
    hits.push(proj_r, HitId::OfflineLogCycleProject);

    // Hint + Footer CTA
    draw_text(
        rt,
        &format!("时长 {} · 追加写入 annotations/，原采集日志保持只读", fmt_duration(cur_dur)),
        &fonts.ui_micro,
        rect_f(card.left + pad, card.top + 198.0, card_w - pad * 2.0, 18.0),
        theme.muted,
    );
    draw_h_divider(rt, card.left + 1.0, card.right - 1.0, card.bottom - 50.0, theme.border);

    let save_r = rect_f(card.right - pad - 92.0, card.bottom - 38.0, 92.0, 28.0);
    let cancel_r = rect_f(save_r.left - 8.0 - 60.0, card.bottom - 38.0, 60.0, 28.0);
    draw_secondary_button(rt, fonts, theme, cancel_r, "取消", ui.is_hovered(&cancel_r));
    draw_primary_button(rt, fonts, theme, save_r, "保存补录", ui.is_hovered(&save_r));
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
    draw_text(
        rt,
        "时段备注",
        &fonts.ui_section,
        rect_f(card.left + pad, card.top + 14.0, 76.0, 22.0),
        theme.text,
    );
    let label_disp = if privacy_mode {
        "隐私脱敏已开启"
    } else {
        ui.seg_note_label.as_str()
    };
    draw_text(
        rt,
        label_disp,
        &fonts.mono_small,
        rect_f(card.left + pad + 76.0, card.top + 16.0, card_w - pad * 2.0 - 104.0, 18.0),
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
            "隐私模式下已隐藏备注内容（请先按 P 关闭脱敏）",
            &fonts.ui_small,
            edit_r,
            theme.amber_text,
        );
    } else {
        ui.seg_note_edit_rect = Some(edit_r);
        if ui.seg_note_text.is_empty() {
            draw_text(
                rt,
                "记录本段工作要点或说明（留空保存可清除）…",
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
        draw_secondary_button(rt, fonts, theme, close_btn, "关闭", ui.is_hovered(&close_btn));
        hits.push(close_btn, HitId::SegmentNoteCancel);
    } else {
        let save_r = rect_f(card.right - pad - 88.0, card.bottom - 37.0, 88.0, 27.0);
        let cancel_r = rect_f(save_r.left - 8.0 - 58.0, card.bottom - 37.0, 58.0, 27.0);
        draw_secondary_button(rt, fonts, theme, cancel_r, "取消", ui.is_hovered(&cancel_r));
        draw_primary_button(rt, fonts, theme, save_r, "保存备注", ui.is_hovered(&save_r));
        hits.push(cancel_r, HitId::SegmentNoteCancel);
        hits.push(save_r, HitId::SegmentNoteSave);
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
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) -> Option<RowTooltip> {
    draw_card(rt, r, 12.0, theme);

    let cw = r.right - r.left;
    let header_h = 36.0;

    draw_text(
        rt,
        "项目",
        &fonts.ui_section,
        rect_f(r.left + 18.0, r.top + 10.0, 74.0, 20.0),
        theme.text,
    );

    // Quiet borderless text sort toggle (`时长  深度`)
    let s1_r = rect_f(r.right - 16.0 - 68.0, r.top + 10.0, 32.0, 20.0);
    let s2_r = rect_f(r.right - 16.0 - 32.0, r.top + 10.0, 32.0, 20.0);
    for (sr, lbl, active, val) in [
        (s1_r, "时长", !ui.project_sort_deep, false),
        (s2_r, "深度", ui.project_sort_deep, true),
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
            "暂无项目投入记录",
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

    push_clip(rt, vp);
    for (vis_idx, (orig_idx, proj)) in ordered.iter().enumerate() {
        let ry = vp.top + vis_idx as f32 * row_h - ui.project_scroll;
        if ry + row_h < vp.top || ry > vp.bottom {
            continue;
        }
        let rr = rect_f(vp.left, ry, row_w, row_h - 4.0);
        let is_selected = ui.selected_project.as_deref() == Some(proj.name.as_str());
        let is_hov = mouse_in_vp && ui.is_hovered(&rr);

        if is_selected {
            fill_round_rect(rt, rr, 6.0, theme.accent_soft);
            stroke_round_rect(rt, rr, 6.0, theme.accent.with_alpha(0.55), 1.0);
        } else if is_hov {
            fill_round_rect(rt, rr, 6.0, theme.hover);
        }

        let cat_col = theme.category_def_color(rules, proj.category, proj.category_id.as_deref());
        fill_round_rect(rt, rect_f(rr.left + 8.0, rr.top + 10.5, 7.0, 7.0), 2.0, cat_col);

        let disp_name = redactor.project(&proj.name);
        let dur_str = fmt_duration(proj.total_secs);
        let pct_str = format!("{}%", proj.share_pct);

        let pct_w = 32.0;
        let dur_w = 54.0;
        let right_edge = rr.right - 8.0;
        draw_text(
            rt,
            &pct_str,
            &fonts.mono_small_right,
            rect_f(right_edge - pct_w, rr.top + 5.0, pct_w, 18.0),
            theme.sub,
        );
        draw_text(
            rt,
            &dur_str,
            &fonts.mono_med_right,
            rect_f(right_edge - pct_w - dur_w - 4.0, rr.top + 5.0, dur_w, 18.0),
            theme.text,
        );

        let name_x = rr.left + 21.0;
        let name_zone_right = right_edge - pct_w - dur_w - 10.0;
        let name_avail = (name_zone_right - name_x).max(40.0);
        let measured_name = factories
            .measure_text_width(&disp_name, &fonts.ui_reg_semi)
            .min(name_avail);

        draw_text(
            rt,
            &disp_name,
            &fonts.ui_reg_semi,
            rect_f(name_x, rr.top + 5.0, measured_name + 2.0, 18.0),
            theme.text,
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
                theme.muted,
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
            cat_col.with_alpha(0.38),
            theme.accent,
        );

        if is_hov {
            let mut lines = vec![
                TooltipLine::title(disp_name.clone()),
                TooltipLine::mono(
                    format!(
                        "总计 {} ({}%) · 深度 {} · {} 次切换",
                        dur_str,
                        proj.share_pct,
                        fmt_duration(proj.deep_secs),
                        proj.switches
                    ),
                    Some(theme.accent),
                ),
            ];
            if !scrubbed.is_empty() {
                lines.push(TooltipLine::muted(format!("来源：{}", scrubbed.join(" · "))));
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

    let cw = r.right - r.left;
    let header_h = 36.0;

    draw_text(
        rt,
        "应用",
        &fonts.ui_section,
        rect_f(r.left + 18.0, r.top + 10.0, 56.0, 20.0),
        theme.text,
    );

    // Quiet borderless text sort toggle (`时长  打断`)
    let sort_left = r.right - 16.0 - 68.0;
    let s1_r = rect_f(sort_left, r.top + 10.0, 32.0, 20.0);
    let s2_r = rect_f(r.right - 16.0 - 32.0, r.top + 10.0, 32.0, 20.0);
    for (sr, lbl, active, val) in [
        (s1_r, "时长", !ui.app_sort_interrupts, false),
        (s2_r, "打断", ui.app_sort_interrupts, true),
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
    let filter_x = r.left + 64.0;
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
        let lbl = format!("{} ×", def.short_name);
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
        let lbl = format!("{} ×", def.short_name);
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
            "检测到浏览器未拆分站点 · 开启仅读主机名",
            &fonts.ui_micro,
            rect_f(tip_r.left + 10.0, tip_r.top, cw - 110.0, 26.0),
            theme.sub,
        );
        let en_r = rect_f(tip_r.right - 66.0, tip_r.top + 3.0, 40.0, 20.0);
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
            "开启",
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

    let mut filtered: Vec<(usize, &AppBreakdown)> = apps
        .iter()
        .enumerate()
        .filter(|(_, a)| {
            if let Some(ref p) = ui.selected_project {
                if a.project.as_deref() != Some(p.as_str()) {
                    return false;
                }
            }
            if let Some(ref cid) = custom_filter_id {
                if a.category_id.as_deref() != Some(cid.as_str()) {
                    return false;
                }
            } else if let Some(cat) = ui.timeline_cat_filter {
                if a.category != cat {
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
                .then_with(|| b.1.switches.cmp(&a.1.switches))
                .then_with(|| b.1.total_secs.cmp(&a.1.total_secs))
        });
    } else {
        filtered.sort_by(|a, b| b.1.total_secs.cmp(&a.1.total_secs));
    }

    if filtered.is_empty() {
        draw_text(
            rt,
            if ui.selected_project.is_some()
                || ui.timeline_cat_filter.is_some()
                || custom_filter_id.is_some()
            {
                "当前筛选条件下无应用记录"
            } else {
                "暂无应用活动记录"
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
        .map(|(_, a)| a.total_secs)
        .max()
        .unwrap_or(1)
        .max(1) as f32;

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
        if is_picker_target || is_selected {
            fill_round_rect(rt, rr, 7.0, theme.accent_soft);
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
            &fmt_duration(app.total_secs),
            &fonts.mono_med_right,
            rect_f(dur_x, rr.top + 5.0, dur_w, 18.0),
            theme.text,
        );

        // Hover-only (or selected-row) quick-recategorize pill (`def.short_name ▾`)
        let mut left_limit = dur_x - 8.0;
        let mut pill_r_opt: Option<D2D_RECT_F> = None;
        let mut pill_hov = false;
        if is_hov || is_picker_target || is_selected {
            let pill_lbl = format!("{} ▾", cat_def.short_name);
            let pill_w = (factories.measure_text_width(&pill_lbl, &fonts.ui_micro) + 14.0)
                .clamp(46.0, if row_w < 410.0 { 62.0 } else { 74.0 });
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
        } else if ui.app_sort_interrupts && app.is_distraction && app.switches >= 3 {
            let sw_lbl = format!("×{}", app.switches);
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
            theme.text,
        );

        // Element 4: Sleek 3.5 DIP proportional duration bar in category color (Trace/ScreenTime style)
        let bar_w = (right_edge - name_x).max(48.0);
        let frac = (app.total_secs as f32 / max_app_secs).clamp(0.02, 1.0);
        let bar_r = rect_f(name_x, rr.top + 27.5, bar_w, 3.5);
        fill_round_rect(rt, bar_r, 1.75, theme.grid);
        fill_round_rect(
            rt,
            rect_f(bar_r.left, bar_r.top, (bar_w * frac).max(3.5), 3.5),
            1.75,
            cat_col.with_alpha(if theme.is_dark { 0.85 } else { 0.78 }),
        );

        // In-place App Drilldown Drawer when row is clicked (shows exact spans + title hint!)
        if is_selected {
            let detail = if let Some(day) = day_for_drilldown {
                let (cnt, spans) = summarize_app_spans(day, &app.app_exe, app.domain.as_deref(), 3);
                if !spans.is_empty() {
                    format!("{cnt} 段 · {spans}")
                } else {
                    format!("{} · {} 次切入", cat_def.name, app.switches)
                }
            } else {
                format!("{} · {} 次切入", cat_def.name, app.switches)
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
            if !privacy_mode
                && !app.top_hint.is_empty()
                && !app.top_hint.eq_ignore_ascii_case(&app.display_name)
            {
                lines.push(TooltipLine::mono(app.top_hint.clone(), Some(theme.text)));
            }
            lines.push(TooltipLine::muted(format!(
                "{} · {} · {} 次切入",
                cat_def.name,
                fmt_duration(app.total_secs),
                app.switches
            )));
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
        HitId::StartFocusTimer(mins) => PanelAction::StartFocusTimer(*mins),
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
        HitId::TodayPopoverSegmentNote => {
            if privacy_mode {
                ui.seg_note_open = false;
                ui.seg_note_label.clear();
                ui.seg_note_text.clear();
                ui.seg_note_edit_rect = None;
                ui.seg_note_card_bounds = None;
                return PanelAction::ShowToast("隐私模式下不可编辑时段备注，请先按 P 关闭脱敏".into());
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
            if let Some((lbl, cat, cid)) = OFFLINE_PRESETS.get(*idx as usize) {
                ui.offline_log_title = (*lbl).to_string();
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
            let cats = &snapshot.rules.categories;
            if cats.is_empty() {
                ui.offline_log_cat = ui.offline_log_cat.next_assignable();
                ui.offline_log_cat_id = Some(ui.offline_log_cat.builtin_id().to_string());
            } else {
                let cur_id = ui
                    .offline_log_cat_id
                    .as_deref()
                    .unwrap_or_else(|| ui.offline_log_cat.builtin_id());
                let cur_idx = cats
                    .iter()
                    .position(|c| c.id.eq_ignore_ascii_case(cur_id))
                    .unwrap_or(0);
                let next = &cats[(cur_idx + 1) % cats.len()];
                ui.offline_log_cat_id = Some(next.id.clone());
                ui.offline_log_cat =
                    Category::from_builtin_id(&next.id).unwrap_or(Category::Uncategorized);
            }
            PanelAction::Redraw
        }
        HitId::OfflineLogCycleProject => {
            let mut projects: Vec<String> = Vec::new();
            for p in &snapshot.day.projects {
                if !projects.iter().any(|x| x.eq_ignore_ascii_case(&p.name)) {
                    projects.push(p.name.clone());
                }
            }
            for p in &snapshot.rules.projects {
                if !projects.iter().any(|x| x.eq_ignore_ascii_case(&p.name)) {
                    projects.push(p.name.clone());
                }
            }
            if projects.is_empty() {
                ui.offline_log_project.clear();
            } else {
                let cur = ui.offline_log_project.trim();
                if cur.is_empty() {
                    ui.offline_log_project = projects[0].clone();
                } else if let Some(pos) = projects.iter().position(|p| p.eq_ignore_ascii_case(cur))
                {
                    if pos + 1 < projects.len() {
                        ui.offline_log_project = projects[pos + 1].clone();
                    } else {
                        ui.offline_log_project.clear();
                    }
                } else {
                    ui.offline_log_project = projects[0].clone();
                }
            }
            PanelAction::Redraw
        }
        HitId::OfflineLogCancel => {
            ui.offline_log_open = false;
            ui.offline_log_edit_rect = None;
            ui.offline_log_card_bounds = None;
            PanelAction::Redraw
        }
        HitId::OfflineLogSave => {
            let Ok(d) = NaiveDate::parse_from_str(&snapshot.date, "%Y-%m-%d") else {
                ui.offline_log_open = false;
                return PanelAction::Redraw;
            };
            let d0 = local_day_start_unix(d);
            let start_unix = d0 + ui.offline_log_start_sod as i64;
            let end_unix = d0 + ui.offline_log_end_sod as i64;
            if end_unix <= start_unix {
                return PanelAction::ShowToast("结束时间必须晚于开始时间".into());
            }
            let title = {
                let t = ui.offline_log_title.trim();
                if t.is_empty() {
                    "离线活动".to_string()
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
            ui.offline_log_open = false;
            ui.offline_log_edit_rect = None;
            ui.offline_log_card_bounds = None;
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
            if ui.pinned_timeline_idx == Some(*idx) {
                ui.pinned_timeline_idx = None;
                ui.selected_project = None;
            } else {
                ui.pinned_timeline_idx = Some(*idx);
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
            ui.selected_project = None;
            ui.selected_app = None;
            ui.timeline_cat_filter = None;
            set_custom_cat_filter(None);
            ui.pinned_timeline_idx = None;
            ui.app_scroll = 0.0;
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
        HitId::EmptySwitchDemo => PanelAction::SwitchToDemo,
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
}
