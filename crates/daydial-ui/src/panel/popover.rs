//! Tray-Anchored Compact Popover (`416 × 544 DIP`).
//!
//! Designed as DayDial's primary daily interaction surface: calm open-canvas typography,
//! two hero metrics (Active & Deep Focus), one clean Trace-style color timeline with hover
//! scrubbing, a spacious ranked list with thin proportional bars and hover-only recategorize
//! pills, and a quiet action footer for starting a focus sprint or expanding the full review.

use std::cell::RefCell;
use std::collections::HashMap;

use chrono::{Local, Timelike};
use daydial_core::model::{DashboardSnapshot, DashboardTab, DaySummary, FocusTimerPhase};
use daydial_core::privacy::Redactor;
use daydial_core::rules::resolve_category;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    clear, draw_app_icon_or_monogram, draw_line, draw_text, fill_circle, fill_rect,
    fill_round_rect, hit_rect, pop_clip, push_clip, rect_f, snap_half, stroke_round_rect,
    AppIconCache, D2DFactories, DashFonts,
};
use crate::panel::PanelAction;
use crate::platform::FocusTimerIpcCmd;
use crate::theme::Theme;
use crate::widgets::{
    active_daemon_timer, draw_chevron, draw_daydial_brand_mark, draw_dual_bar, draw_expand_icon,
    draw_h_divider, draw_hatched_round_rect, draw_pill_badge, draw_play_icon, draw_scrollbar,
    draw_secondary_button, draw_theme_icon, draw_tooltip_card_measured, fmt_countdown_mmss,
    fmt_date_nav,
    fmt_duration, fmt_sod_range, tr, CategoryPickerState, CategoryPickerTarget, HitId, HitRegistry,
    PanelUiState, TooltipLine,
};

pub const POPOVER_W_DIP: f32 = 416.0;
pub const POPOVER_H_DIP: f32 = 544.0;
const PAD_X: f32 = 20.0;

thread_local! {
    static POPOVER_APP_PILL_RECTS: RefCell<HashMap<usize, D2D_RECT_F>> = RefCell::new(HashMap::new());
}

fn compute_window(day: &DaySummary, full_24h: bool) -> (u32, u32) {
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

fn reference_today_str(snapshot: &DashboardSnapshot) -> String {
    if snapshot.is_demo && !snapshot.rhythm.anchor_date.is_empty() {
        snapshot.rhythm.anchor_date.clone()
    } else {
        Local::now().format("%Y-%m-%d").to_string()
    }
}

fn pct_u8(part: u32, total: u32) -> u8 {
    if total == 0 {
        return 0;
    }
    ((part as u64 * 100 + total as u64 / 2) / total as u64).min(100) as u8
}

pub(crate) fn is_browser_exe_lower(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "arc.exe"
            | "vivaldi.exe"
            | "opera.exe"
            | "zen.exe"
            | "chromium.exe"
    )
}

/// True only on real (non-demo) data when UIA hostname capture is OFF and an unsplit browser
/// represents a meaningful share of today's activity (>= 15m or >= 25% of >= 5m active time).
pub(crate) fn should_show_browser_uia_tip(
    snapshot: &DashboardSnapshot,
    ui: &PanelUiState,
) -> bool {
    if snapshot.is_demo
        || snapshot.config.collector.enable_browser_uia
        || ui.browser_uia_tip_dismissed
        || snapshot.day.active_secs < 300
    {
        return false;
    }
    let unsplit_browser_secs: u32 = snapshot
        .day
        .apps
        .iter()
        .filter(|a| a.domain.is_none() && is_browser_exe_lower(&a.app_exe.to_ascii_lowercase()))
        .map(|a| a.total_secs)
        .sum();
    unsplit_browser_secs >= 900 || unsplit_browser_secs * 4 >= snapshot.day.active_secs
}

pub(crate) fn block_matches_selected_app(
    selected: &Option<(String, Option<String>)>,
    app_exe: &str,
    domain: Option<&str>,
) -> bool {
    let Some((sel_exe, sel_dom)) = selected else {
        return true;
    };
    app_exe.eq_ignore_ascii_case(sel_exe) && domain == sel_dom.as_deref()
}

/// Summarizes up to `max_spans` longest time spans today for an app drilldown drawer.
pub(crate) fn summarize_app_spans(
    day: &DaySummary,
    app_exe: &str,
    domain: Option<&str>,
    project: Option<&str>,
    max_spans: usize,
) -> (usize, String) {
    let mut spans: Vec<(u32, u32, u32)> = day
        .timeline
        .iter()
        .filter(|b| {
            !b.category.is_idle()
                && !b.state.is_away()
                && b.duration_secs > 0
                && b.app_exe.eq_ignore_ascii_case(app_exe)
                && project.is_none_or(|p| b.project.as_deref() == Some(p))
                && b.domain.as_deref() == domain
        })
        .map(|b| (b.start_sod, b.end_sod, b.duration_secs))
        .collect();
    let count = spans.len();
    spans.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    let parts: Vec<String> = spans
        .into_iter()
        .take(max_spans)
        .map(|(s, e, d)| format!("{} ({})", fmt_sod_range(s, e), fmt_duration(d)))
        .collect();
    (count, parts.join(" · "))
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    w: f32,
    h: f32,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    icon_cache: &mut AppIconCache,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    POPOVER_APP_PILL_RECTS.with(|m| m.borrow_mut().clear());
    ui.timeline_ribbon_rect = None;

    clear(rt, theme.bg);

    // Subtle 1 DIP hairline rim (clean on Win10 & headless PNG captures; blends with Win11 DWM border)
    stroke_round_rect(
        rt,
        rect_f(0.5, 0.5, (w - 1.0).max(1.0), (h - 1.0).max(1.0)),
        8.0,
        theme.border,
        1.0,
    );

    // Unmistakable 2 DIP Amber hairline across top when Privacy (P) is active
    if privacy_mode {
        fill_rect(rt, rect_f(0.0, 0.0, w, 2.0), theme.amber);
    }

    let is_en = snapshot.config.language.is_en();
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

    // =========================================================================
    // 1. Quiet Top Bar (`y = 0..46`)
    // =========================================================================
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
        PAD_X + 7.0,
        24.0,
        theme.is_dark,
        privacy_mode,
        is_idle,
    );

    // Borderless inline date navigator right next to brand emblem
    let today_str = reference_today_str(snapshot);
    let is_latest = snapshot.date.as_str() >= today_str.as_str();
    let nav_x = PAD_X + 20.0;
    let nav_y = 11.0;
    let nav_h = 26.0;

    let prev_r = rect_f(nav_x, nav_y, 22.0, nav_h);
    let prev_hov = ui.is_hovered(&prev_r);
    if prev_hov {
        fill_round_rect(rt, prev_r, 6.0, theme.hover);
    }
    draw_chevron(
        factories,
        rt,
        prev_r.left + 11.0,
        nav_y + nav_h * 0.5,
        true,
        if prev_hov { theme.text } else { theme.sub },
    );
    hits.push(prev_r, HitId::DatePrev);

    let date_lbl = fmt_date_nav(&snapshot.date, &today_str, is_en);
    let date_w = (factories.measure_text_width(&date_lbl, &fonts.ui_tab_active) + 14.0).clamp(84.0, 146.0);
    let mid_r = rect_f(prev_r.right + 1.0, nav_y, date_w, nav_h);
    let mid_hov = !is_latest && ui.is_hovered(&mid_r);
    if mid_hov {
        fill_round_rect(rt, mid_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        &date_lbl,
        &fonts.ui_tab_active,
        mid_r,
        if is_latest { theme.text } else { theme.accent },
    );
    if !is_latest {
        hits.push(mid_r, HitId::DateJumpToday);
    }

    let next_r = rect_f(mid_r.right + 1.0, nav_y, 22.0, nav_h);
    let next_hov = !is_latest && ui.is_hovered(&next_r);
    if next_hov {
        fill_round_rect(rt, next_r, 6.0, theme.hover);
    }
    draw_chevron(
        factories,
        rt,
        next_r.left + 11.0,
        nav_y + nav_h * 0.5,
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
        hits.push(next_r, HitId::DateNext);
    }

    // Right quiet icon utilities (`⤢` Expand, Theme, `EN/中`, `P` Privacy) with crisp hover tooltips
    let mut rx = w - PAD_X;
    let btn_sz = 26.0;
    let mut header_tip: Option<(f32, f32, &'static str)> = None;

    let exp_r = rect_f(rx - btn_sz, nav_y, btn_sz, btn_sz);
    let exp_hov = ui.is_hovered(&exp_r);
    if exp_hov {
        fill_round_rect(rt, exp_r, 6.0, theme.hover);
        header_tip = Some((
            exp_r.left + btn_sz * 0.5,
            nav_y + btn_sz + 6.0,
            tr(is_en, "展开完整复盘面板", "Open Full Dashboard"),
        ));
    }
    draw_expand_icon(
        factories,
        rt,
        exp_r.left + btn_sz * 0.5,
        exp_r.top + btn_sz * 0.5,
        if exp_hov { theme.text } else { theme.sub },
    );
    hits.push(exp_r, HitId::ExpandToFull(DashboardTab::Today));
    rx -= btn_sz + 4.0;

    let th_r = rect_f(rx - btn_sz, nav_y, btn_sz, btn_sz);
    let th_hov = ui.is_hovered(&th_r);
    if th_hov {
        fill_round_rect(rt, th_r, 6.0, theme.hover);
        header_tip = Some((
            th_r.left + btn_sz * 0.5,
            nav_y + btn_sz + 6.0,
            if theme.is_dark {
                tr(is_en, "切换浅色 (D)", "Light Theme (D)")
            } else {
                tr(is_en, "切换深色 (D)", "Dark Theme (D)")
            },
        ));
    }
    draw_theme_icon(
        rt,
        th_r.left + btn_sz * 0.5,
        th_r.top + btn_sz * 0.5,
        theme.is_dark,
        if th_hov { theme.text } else { theme.sub },
        if th_hov { theme.hover } else { theme.bg },
    );
    hits.push(th_r, HitId::ToggleTheme);
    rx -= btn_sz + 4.0;

    let lang_r = rect_f(rx - btn_sz, nav_y, btn_sz, btn_sz);
    let lang_hov = ui.is_hovered(&lang_r);
    if lang_hov {
        fill_round_rect(rt, lang_r, 6.0, theme.hover);
        header_tip = Some((
            lang_r.left + btn_sz * 0.5,
            nav_y + btn_sz + 6.0,
            tr(is_en, "Switch to English", "切换为中文"),
        ));
    }
    draw_text(
        rt,
        tr(is_en, "EN", "中"),
        if is_en {
            &fonts.ui_micro_center
        } else {
            &fonts.mono_small_center
        },
        lang_r,
        if lang_hov { theme.text } else { theme.sub },
    );
    hits.push(lang_r, HitId::ToggleLanguage);
    rx -= btn_sz + 4.0;

    let priv_w = if privacy_mode {
        if is_en { 64.0 } else { 56.0 }
    } else {
        btn_sz
    };
    let priv_r = rect_f(rx - priv_w, nav_y, priv_w, btn_sz);
    let priv_hov = ui.is_hovered(&priv_r);
    if priv_hov {
        header_tip = Some((
            priv_r.left + priv_w * 0.5,
            nav_y + btn_sz + 6.0,
            if privacy_mode {
                tr(is_en, "关闭脱敏 (P)", "Disable Redaction (P)")
            } else {
                tr(is_en, "一键脱敏 (P)", "Redact Screen (P)")
            },
        ));
    }
    if privacy_mode {
        fill_round_rect(rt, priv_r, 6.0, theme.amber_soft);
        stroke_round_rect(rt, priv_r, 6.0, theme.amber, 1.1);
        draw_text(
            rt,
            tr(is_en, "P 脱敏", "P Redact"),
            &fonts.ui_micro_center,
            priv_r,
            theme.amber_text,
        );
    } else {
        if priv_hov {
            fill_round_rect(rt, priv_r, 6.0, theme.hover);
        }
        draw_text(
            rt,
            "P",
            &fonts.mono_small_center,
            priv_r,
            if priv_hov { theme.text } else { theme.sub },
        );
    }
    hits.push(priv_r, HitId::TogglePrivacy);

    // =========================================================================
    // 2. Open-Canvas Hero Metric Pair (`y = 54..122`, ZERO borders)
    // =========================================================================
    let day = &snapshot.day;
    let hero_y = 54.0;
    let inner_w = (w - PAD_X * 2.0).max(260.0);
    let col_w = (inner_w - 16.0) * 0.5;
    let left_x = PAD_X;
    let right_x = PAD_X + col_w + 16.0;

    // Left Hero: Active Time
    draw_text(
        rt,
        tr(is_en, "活跃时长", "Active"),
        &fonts.ui_small,
        rect_f(left_x, hero_y, col_w, 16.0),
        theme.muted,
    );
    draw_text(
        rt,
        &fmt_duration(day.active_secs),
        &fonts.mono_hero,
        rect_f(left_x, hero_y + 17.0, col_w, 32.0),
        if day.active_secs > 0 {
            theme.text
        } else {
            theme.muted
        },
    );
    let sub_left = if let Some(delta) = day.prev_day_delta_secs {
        let sign = if delta >= 0 { "+" } else { "-" };
        if is_en {
            format!("{sign}{} vs prev day", fmt_duration(delta.unsigned_abs()))
        } else {
            format!("较前日 {sign}{}", fmt_duration(delta.unsigned_abs()))
        }
    } else if day.active_secs > 0 {
        if is_en {
            format!("{} switches", day.context_switches)
        } else {
            format!("{} 次切屏", day.context_switches)
        }
    } else {
        tr(is_en, "当日暂无活动", "No activity yet").to_string()
    };
    draw_text(
        rt,
        &sub_left,
        &fonts.ui_small,
        rect_f(left_x, hero_y + 51.0, col_w, 16.0),
        theme.sub,
    );

    // Right Hero: Deep Focus + Clean Goal Progress Hairline
    draw_text(
        rt,
        tr(is_en, "深度专注", "Deep Focus"),
        &fonts.ui_small,
        rect_f(right_x, hero_y, col_w, 16.0),
        theme.muted,
    );
    draw_text(
        rt,
        &fmt_duration(day.deep_focus_secs),
        &fonts.mono_hero,
        rect_f(right_x, hero_y + 17.0, col_w, 32.0),
        if day.deep_focus_secs > 0 {
            theme.accent
        } else {
            theme.muted
        },
    );
    let goal_secs = snapshot.config.collector.daily_deep_goal_secs.max(1800);
    let goal_pct = (u64::from(day.deep_focus_secs) * 100) / u64::from(goal_secs);
    let goal_frac = (day.deep_focus_secs as f32 / goal_secs as f32).clamp(0.0, 1.0);
    let goal_bar_r = rect_f(right_x, hero_y + 57.0, 56.0, 4.0);
    fill_round_rect(rt, goal_bar_r, 2.0, theme.grid);
    if goal_frac > 0.01 {
        fill_round_rect(
            rt,
            rect_f(
                goal_bar_r.left,
                goal_bar_r.top,
                (goal_bar_r.right - goal_bar_r.left) * goal_frac,
                4.0,
            ),
            2.0,
            theme.accent,
        );
    }
    let sub_right = if day.focus_sessions.completed_rounds > 0 {
        if is_en {
            format!("Goal {goal_pct}% · {}r", day.focus_sessions.completed_rounds)
        } else {
            format!("目标 {goal_pct}% · {}轮", day.focus_sessions.completed_rounds)
        }
    } else if day.active_secs > 0 {
        if is_en {
            format!("Goal {goal_pct}%")
        } else {
            format!("目标 {goal_pct}%")
        }
    } else {
        tr(is_en, "目标 0%", "Goal 0%").to_owned()
    };
    draw_text(
        rt,
        &sub_right,
        &fonts.ui_small,
        rect_f(right_x + 64.0, hero_y + 51.0, (col_w - 64.0).max(40.0), 16.0),
        theme.sub,
    );

    // =========================================================================
    // 3. Clean Trace-Style Mini Timeline (`y = 136..204`)
    // =========================================================================
    let tl_hdr_y = 136.0;
    draw_text(
        rt,
        tr(is_en, "时间轴", "Timeline"),
        &fonts.ui_small,
        rect_f(PAD_X, tl_hdr_y, 70.0, 16.0),
        theme.muted,
    );

    let (win_s, win_e) = compute_window(day, ui.timeline_24h);
    let win_span = (win_e - win_s).max(3600) as f32;
    let range_lbl = if ui.timeline_24h {
        "00:00–24:00".to_string()
    } else {
        format!("{:02}:00–{:02}:00", win_s / 3600, (win_e / 3600).min(24))
    };
    let range_r = rect_f(w - PAD_X - 78.0, tl_hdr_y - 1.0, 78.0, 18.0);
    let range_hov = ui.is_hovered(&range_r);
    if range_hov {
        fill_round_rect(rt, range_r, 4.0, theme.hover);
    }
    draw_text(
        rt,
        &range_lbl,
        &fonts.mono_small_right,
        rect_f(range_r.left, range_r.top, 74.0, 18.0),
        if range_hov { theme.text } else { theme.muted },
    );
    hits.push(range_r, HitId::TimelineRangeToggle);

    let track_r = rect_f(PAD_X, 156.0, inner_w, 30.0);
    let track_bg = if theme.is_dark {
        theme.surface
    } else {
        theme.surface_subtle
    };
    fill_round_rect(rt, track_r, 7.0, track_bg);

    let mut hovered_tip: Option<(f32, Vec<TooltipLine>)> = None;

    if day.active_secs == 0 && day.timeline.is_empty() {
        draw_text(
            rt,
            tr(is_en, "该日暂无活动时间轴", "No timeline activity yet"),
            &fonts.ui_small_center,
            track_r,
            theme.muted,
        );
    } else {
        let inner_x0 = track_r.left + 3.0;
        let inner_tw = (track_r.right - track_r.left - 6.0).max(20.0);
        let sod_to_x = |sod: u32| -> f32 {
            let f = (sod as f32 - win_s as f32) / win_span;
            inner_x0 + f.clamp(0.0, 1.0) * inner_tw
        };

        let active_idx = ui.pinned_timeline_idx.or(ui.hovered_timeline_idx);
        let rules = &snapshot.rules;
        let has_filter = ui.selected_project.is_some() || ui.selected_app.is_some();
        let neutral_ghost = theme
            .muted
            .with_alpha(if theme.is_dark { 0.13 } else { 0.11 })
            .over(track_bg);

        for pass in 0..2u8 {
            for (idx, blk) in day.timeline.iter().enumerate() {
                if blk.category.is_idle() || blk.state.is_away() || blk.duration_secs == 0 {
                    continue;
                }
                if blk.end_sod <= win_s || blk.start_sod >= win_e {
                    continue;
                }
                let proj_dim = ui
                    .selected_project
                    .as_deref()
                    .is_some_and(|p| blk.project.as_deref() != Some(p));
                let app_dim = !block_matches_selected_app(
                    &ui.selected_app,
                    &blk.app_exe,
                    blk.domain.as_deref(),
                );
                let dimmed = proj_dim || app_dim;
                if (pass == 0) != dimmed {
                    continue;
                }

                let bx0 = sod_to_x(blk.start_sod);
                let bx1 = sod_to_x(blk.end_sod);
                let min_w = if dimmed {
                    1.2
                } else if has_filter {
                    3.0
                } else {
                    2.0
                };
                let bw_seg = (bx1 - bx0).max(min_w);
                let seg_r = if dimmed {
                    rect_f(bx0, track_r.top + 7.5, bw_seg, 15.0)
                } else if has_filter {
                    rect_f(bx0, track_r.top + 3.0, bw_seg, 24.0)
                } else {
                    rect_f(bx0, track_r.top + 4.0, bw_seg, 22.0)
                };

                let base_col =
                    theme.category_def_color(rules, blk.category, blk.category_id.as_deref());
                let col = if dimmed {
                    base_col.with_alpha(0.03).over(neutral_ghost)
                } else {
                    base_col
                };

                if has_filter && !dimmed {
                    stroke_round_rect(
                        rt,
                        rect_f(seg_r.left - 0.5, seg_r.top - 0.5, bw_seg + 1.0, 25.0),
                        3.0,
                        track_bg,
                        1.0,
                    );
                }

                if blk.state.is_passive_or_meeting() {
                    let hc = theme.passive_hatch_color();
                    let stripe = if dimmed {
                        hc.with_alpha(0.04).over(col)
                    } else {
                        hc
                    };
                    draw_hatched_round_rect(rt, seg_r, 2.5, col, stripe, 5.0);
                } else {
                    fill_round_rect(rt, seg_r, 2.5, col);
                }
                if blk.is_deep_focus && !dimmed {
                    fill_round_rect(
                        rt,
                        rect_f(seg_r.left, seg_r.top, bw_seg, 2.0),
                        1.0,
                        theme.accent,
                    );
                }
                if active_idx == Some(idx) {
                    stroke_round_rect(rt, seg_r, 2.5, theme.text, 1.3);
                    let cat_def = resolve_category(rules, blk.category, blk.category_id.as_deref());
                    let name = if let Some(p) = blk.project.as_deref().filter(|s| !s.is_empty()) {
                        redactor.project(p)
                    } else {
                        redactor.app_display_name(&blk.app_name, blk.domain.as_deref())
                    };
                    let mut lines = vec![
                        TooltipLine::title(format!(
                            "{} · {}",
                            fmt_sod_range(blk.start_sod, blk.end_sod),
                            fmt_duration(blk.duration_secs)
                        )),
                        TooltipLine::mono(
                            format!("{name} · {}", redactor.category_short_name(&cat_def)),
                            Some(if blk.is_deep_focus {
                                theme.accent
                            } else {
                                theme.text
                            }),
                        ),
                    ];
                    if !privacy_mode {
                        let app_disp =
                            redactor.app_display_name(&blk.app_name, blk.domain.as_deref());
                        if app_disp != name {
                            lines.push(TooltipLine::muted(app_disp));
                        }
                    }
                    hovered_tip = Some((bx0 + bw_seg * 0.5, lines));
                }
                hits.push(
                    rect_f(
                        bx0 - 0.6,
                        track_r.top,
                        bw_seg + 1.2,
                        track_r.bottom - track_r.top,
                    ),
                    HitId::TimelineBlock(idx),
                );
            }
        }

        // Subtle live current-time needle on today
        if snapshot.date == today_str {
            let now_sod = if snapshot.is_demo {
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
                    track_r.top - 2.0,
                    nx,
                    track_r.bottom + 2.0,
                    theme.amber,
                    1.25,
                );
                fill_circle(rt, nx, track_r.top - 2.0, 2.3, theme.amber);
            }
        }

        // 4 calm evenly spaced hour ticks
        let start_h = win_s / 3600;
        let end_h = win_e / 3600;
        let span_h = end_h.saturating_sub(start_h).max(4);
        let step_h = if span_h >= 18 { 6 } else if span_h >= 12 { 4 } else { 3 };
        let mut hr = start_h;
        while hr <= end_h {
            let gx = sod_to_x(hr * 3600);
            let lx = (gx - 17.0).clamp(PAD_X, w - PAD_X - 34.0);
            draw_text(
                rt,
                &format!("{hr:02}:00"),
                &fonts.mono_small_center,
                rect_f(lx, track_r.bottom + 4.0, 34.0, 14.0),
                theme.muted,
            );
            hr += step_h;
        }
    }

    // =========================================================================
    // 4. Ranked List (`应用` / `项目`, `y = 214..482`)
    // =========================================================================
    draw_h_divider(rt, PAD_X, w - PAD_X, 212.0, theme.border);

    let tab_y = 220.0;
    let apps_w = if is_en { 44.0 } else { 40.0 };
    let proj_w = if is_en { 62.0 } else { 40.0 };
    let apps_tab_r = rect_f(PAD_X, tab_y, apps_w, 24.0);
    let proj_tab_r = rect_f(PAD_X + apps_w + 6.0, tab_y, proj_w, 24.0);
    let show_proj = ui.popover_show_projects;

    for (r_tab, lbl, active, mode_val) in [
        (apps_tab_r, tr(is_en, "应用", "Apps"), !show_proj, false),
        (proj_tab_r, tr(is_en, "项目", "Projects"), show_proj, true),
    ] {
        let hov = ui.is_hovered(&r_tab);
        draw_text(
            rt,
            lbl,
            if active {
                &fonts.ui_reg_semi
            } else {
                &fonts.ui_reg
            },
            r_tab,
            if active {
                theme.text
            } else if hov {
                theme.sub
            } else {
                theme.muted
            },
        );
        if active {
            fill_round_rect(
                rt,
                rect_f(r_tab.left + 2.0, r_tab.bottom - 2.0, 22.0, 2.0),
                1.0,
                theme.accent,
            );
        }
        hits.push(r_tab, HitId::PopoverListMode(mode_val));
    }

    // Active project filter clear chip OR quiet item count on the right
    if let Some(sel_p) = ui.selected_project.as_deref() {
        let lbl = format!("{} ×", redactor.project(sel_p));
        let pw = (factories.measure_text_width(&lbl, &fonts.ui_micro) + 14.0).clamp(54.0, 150.0);
        let pr = rect_f(w - PAD_X - pw, tab_y + 2.0, pw, 20.0);
        draw_pill_badge(
            rt,
            fonts,
            pr,
            &lbl,
            theme.accent_soft,
            theme.accent,
            Some(theme.accent.with_alpha(0.45)),
        );
        hits.push(pr, HitId::AppClearFilter);
    } else {
        let count = if show_proj {
            day.projects.len()
        } else {
            day.apps.len()
        };
        if count > 0 {
            let cnt_lbl = if is_en {
                if count == 1 {
                    "1 item".to_string()
                } else {
                    format!("{count} items")
                }
            } else {
                format!("共 {count} 项")
            };
            draw_text(
                rt,
                &cnt_lbl,
                &fonts.ui_small_right,
                rect_f(w - PAD_X - 78.0, tab_y + 2.0, 78.0, 20.0),
                theme.muted,
            );
        }
    }

    let footer_y = h - 54.0;
    let show_uia_tip = !show_proj && should_show_browser_uia_tip(snapshot, ui);
    let mut list_top = 252.0;
    if show_uia_tip {
        let tip_r = rect_f(PAD_X, 250.0, inner_w, 28.0);
        fill_round_rect(rt, tip_r, 7.0, theme.accent_soft);
        draw_text(
            rt,
            tr(is_en, "浏览器未拆分站点 · 仅读主机名", "Site split off · Hostname only"),
            &fonts.ui_micro,
            rect_f(tip_r.left + 10.0, tip_r.top, inner_w - 86.0, 28.0),
            theme.sub,
        );
        let en_w = if is_en { 46.0 } else { 40.0 };
        let en_r = rect_f(tip_r.right - 26.0 - en_w, tip_r.top + 4.0, en_w, 20.0);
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
            if en_hov {
                theme.surface
            } else {
                theme.accent
            },
        );
        hits.push(en_r, HitId::EnableBrowserUiaPrompt);

        let dis_r = rect_f(tip_r.right - 22.0, tip_r.top + 4.0, 18.0, 20.0);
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
        list_top = 284.0;
    }

    let row_h_fit = if show_proj { 39.0 } else { 37.0 };
    let raw_list_h = (footer_y - list_top - 6.0).max(row_h_fit);
    let vis_rows = (raw_list_h / row_h_fit).floor().max(1.0);
    let fitted_list_h = if !show_proj && ui.selected_app.is_some() {
        raw_list_h
    } else {
        (vis_rows * row_h_fit).min(raw_list_h)
    };
    let vp = rect_f(PAD_X - 6.0, list_top, inner_w + 12.0, fitted_list_h);
    let view_h = vp.bottom - vp.top;

    if day.active_secs == 0 && day.apps.is_empty() {
        // Serene First-Run / Empty State
        let cy = vp.top + view_h * 0.42;
        fill_circle(rt, w * 0.5 - 56.0, cy, 4.0, theme.accent);
        draw_text(
            rt,
            tr(is_en, "暂无活动记录", "No activity yet"),
            &fonts.ui_reg_semi,
            rect_f(w * 0.5 - 44.0, cy - 10.0, 124.0, 20.0),
            theme.text,
        );
        let demo_r = rect_f((w - 132.0) * 0.5, cy + 20.0, 132.0, 28.0);
        draw_secondary_button(
            rt,
            fonts,
            theme,
            demo_r,
            tr(is_en, "查看演示数据 ›", "Try Demo Data ›"),
            ui.is_hovered(&demo_r),
        );
        hits.push(demo_r, HitId::EmptyOpenDemo);
    } else if show_proj {
        render_popover_projects(
            factories,
            rt,
            fonts,
            theme,
            vp,
            snapshot,
            &mut redactor,
            ui,
            hits,
        );
    } else {
        render_popover_apps(
            factories,
            rt,
            fonts,
            theme,
            vp,
            snapshot,
            privacy_mode,
            icon_cache,
            &mut redactor,
            ui,
            hits,
        );
    }

    // =========================================================================
    // 5. Calm Action Footer (`y = h - 54 .. h`)
    // =========================================================================
    draw_h_divider(rt, PAD_X, w - PAD_X, footer_y, theme.border);
    let fy = footer_y + 12.0;
    let fh = 28.0;

    // Live Daemon Focus Timer Controls OR Quick Focus Sprint Launchers (`25m / 45m / 60m`)
    if let Some((phase, rem_secs, _, _)) = active_daemon_timer(snapshot) {
        let is_paused = phase == FocusTimerPhase::Paused;
        let is_done = phase == FocusTimerPhase::FocusDone;
        let pill_bg = if is_paused {
            theme.amber_soft
        } else {
            theme.accent_soft
        };
        let pill_fg = if is_paused {
            theme.amber_text
        } else {
            theme.accent
        };
        let status_txt = match phase {
            FocusTimerPhase::Focusing => format!("● {}", fmt_countdown_mmss(rem_secs)),
            FocusTimerPhase::Paused => format!("❚❚ {}", fmt_countdown_mmss(rem_secs)),
            FocusTimerPhase::Breaking => {
                if is_en {
                    format!("Brk {}", fmt_countdown_mmss(rem_secs))
                } else {
                    format!("歇 {}", fmt_countdown_mmss(rem_secs))
                }
            }
            FocusTimerPhase::FocusDone => tr(is_en, "✓ 完成", "✓ Done").to_string(),
            FocusTimerPhase::Idle => String::new(),
        };
        let st_r = rect_f(PAD_X, fy, 66.0, fh);
        fill_round_rect(rt, st_r, 7.0, pill_bg);
        draw_text(rt, &status_txt, &fonts.mono_small_center, st_r, pill_fg);

        let mut bx = st_r.right + 3.0;
        if matches!(phase, FocusTimerPhase::Focusing | FocusTimerPhase::Paused) {
            let pw = if is_en { 46.0 } else { 36.0 };
            let p_r = rect_f(bx, fy, pw, fh);
            let p_hov = ui.is_hovered(&p_r);
            if p_hov {
                fill_round_rect(rt, p_r, 6.0, theme.hover);
            }
            draw_text(
                rt,
                if is_paused {
                    tr(is_en, "继续", "Resume")
                } else {
                    tr(is_en, "暂停", "Pause")
                },
                &fonts.ui_micro_center,
                p_r,
                if p_hov { theme.text } else { theme.sub },
            );
            hits.push(p_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::TogglePause));
            bx = p_r.right + 2.0;

            let ext_r = rect_f(bx, fy, 30.0, fh);
            let ext_hov = ui.is_hovered(&ext_r);
            if ext_hov {
                fill_round_rect(rt, ext_r, 6.0, theme.hover);
            }
            draw_text(
                rt,
                "+5m",
                &fonts.mono_small_center,
                ext_r,
                if ext_hov { theme.text } else { theme.sub },
            );
            hits.push(ext_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::ExtendFocus(5)));
            bx = ext_r.right + 2.0;
        } else if is_done {
            let bw = if is_en { 56.0 } else { 42.0 };
            let brk_r = rect_f(bx, fy, bw, fh);
            let brk_hov = ui.is_hovered(&brk_r);
            if brk_hov {
                fill_round_rect(rt, brk_r, 6.0, theme.accent_soft);
            }
            draw_text(
                rt,
                tr(is_en, "歇 5m", "Break 5m"),
                &fonts.ui_micro_center,
                brk_r,
                theme.accent,
            );
            hits.push(brk_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartBreak(5)));
            bx = brk_r.right + 2.0;
        }
        let sw = if is_en { 36.0 } else { 34.0 };
        let stop_r = rect_f(bx, fy, sw, fh);
        let stop_hov = ui.is_hovered(&stop_r);
        if stop_hov {
            fill_round_rect(rt, stop_r, 6.0, theme.danger_soft);
        }
        draw_text(
            rt,
            if is_done {
                tr(is_en, "收起", "Done")
            } else {
                tr(is_en, "结束", "Stop")
            },
            &fonts.ui_micro_center,
            stop_r,
            if stop_hov { theme.danger } else { theme.muted },
        );
        hits.push(stop_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::Stop));
        let left_end_x = stop_r.right;

        // Right secondary links (`节律/Rhythm`, `设置/Settings`, `完整面板 ›/Dashboard ›`)
        let mut frx = w - PAD_X;
        let full_w = if is_en { 76.0 } else { 68.0 };
        let full_r = rect_f(frx - full_w, fy, full_w, fh);
        let full_hov = ui.is_hovered(&full_r);
        if full_hov {
            fill_round_rect(rt, full_r, 6.0, theme.hover);
        }
        draw_text(
            rt,
            tr(is_en, "完整面板 ›", "Dashboard ›"),
            &fonts.ui_small_center,
            full_r,
            if full_hov { theme.accent } else { theme.text },
        );
        hits.push(full_r, HitId::ExpandToFull(DashboardTab::Today));
        frx -= full_w + 3.0;

        let set_w = if is_en { 50.0 } else { 38.0 };
        if frx - set_w >= left_end_x + 4.0 {
            let set_r = rect_f(frx - set_w, fy, set_w, fh);
            let set_hov = ui.is_hovered(&set_r);
            if set_hov {
                fill_round_rect(rt, set_r, 6.0, theme.hover);
            }
            draw_text(
                rt,
                tr(is_en, "设置", "Settings"),
                &fonts.ui_small_center,
                set_r,
                if set_hov { theme.text } else { theme.sub },
            );
            hits.push(set_r, HitId::ExpandToFull(DashboardTab::Projects));
            frx -= set_w + 2.0;

            let rhy_w = if is_en { 46.0 } else { 38.0 };
            if frx - rhy_w >= left_end_x + 4.0 {
                let rhy_r = rect_f(frx - rhy_w, fy, rhy_w, fh);
                let rhy_hov = ui.is_hovered(&rhy_r);
                if rhy_hov {
                    fill_round_rect(rt, rhy_r, 6.0, theme.hover);
                }
                draw_text(
                    rt,
                    tr(is_en, "节律", "Rhythm"),
                    &fonts.ui_small_center,
                    rhy_r,
                    if rhy_hov { theme.text } else { theme.sub },
                );
                hits.push(rhy_r, HitId::ExpandToFull(DashboardTab::Rhythm));
            }
        }
    } else {
        let f25_w = if is_en { 92.0 } else { 88.0 };
        let f25_r = rect_f(PAD_X, fy, f25_w, fh);
        let f25_hov = ui.is_hovered(&f25_r);
        fill_round_rect(
            rt,
            f25_r,
            7.0,
            if f25_hov {
                theme.accent.with_alpha(if theme.is_dark { 0.28 } else { 0.20 })
            } else {
                theme.accent_soft
            },
        );
        draw_play_icon(factories, rt, f25_r.left + 13.0, fy + fh * 0.5, theme.accent);
        draw_text(
            rt,
            tr(is_en, "专注 25m", "Focus 25m"),
            &fonts.ui_small_center,
            rect_f(f25_r.left + 18.0, fy, f25_w - 22.0, fh),
            theme.accent,
        );
        hits.push(f25_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(25)));

        let f45_r = rect_f(f25_r.right + 4.0, fy, 34.0, fh);
        let f45_hov = ui.is_hovered(&f45_r);
        if f45_hov {
            fill_round_rect(rt, f45_r, 6.0, theme.hover);
        }
        draw_text(
            rt,
            "45m",
            &fonts.mono_small_center,
            f45_r,
            if f45_hov { theme.text } else { theme.sub },
        );
        hits.push(f45_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(45)));

        let f60_r = rect_f(f45_r.right + 2.0, fy, 34.0, fh);
        let f60_hov = ui.is_hovered(&f60_r);
        if f60_hov {
            fill_round_rect(rt, f60_r, 6.0, theme.hover);
        }
        draw_text(
            rt,
            "60m",
            &fonts.mono_small_center,
            f60_r,
            if f60_hov { theme.text } else { theme.sub },
        );
        hits.push(f60_r, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(60)));
        let left_end_x = f60_r.right;

        // Right secondary links (`节律/Rhythm`, `设置/Settings`, `完整面板 ›/Dashboard ›`)
        let mut frx = w - PAD_X;
        let full_w = if is_en { 76.0 } else { 68.0 };
        let full_r = rect_f(frx - full_w, fy, full_w, fh);
        let full_hov = ui.is_hovered(&full_r);
        if full_hov {
            fill_round_rect(rt, full_r, 6.0, theme.hover);
        }
        draw_text(
            rt,
            tr(is_en, "完整面板 ›", "Dashboard ›"),
            &fonts.ui_small_center,
            full_r,
            if full_hov { theme.accent } else { theme.text },
        );
        hits.push(full_r, HitId::ExpandToFull(DashboardTab::Today));
        frx -= full_w + 3.0;

        let set_w = if is_en { 50.0 } else { 38.0 };
        if frx - set_w >= left_end_x + 4.0 {
            let set_r = rect_f(frx - set_w, fy, set_w, fh);
            let set_hov = ui.is_hovered(&set_r);
            if set_hov {
                fill_round_rect(rt, set_r, 6.0, theme.hover);
            }
            draw_text(
                rt,
                tr(is_en, "设置", "Settings"),
                &fonts.ui_small_center,
                set_r,
                if set_hov { theme.text } else { theme.sub },
            );
            hits.push(set_r, HitId::ExpandToFull(DashboardTab::Projects));
            frx -= set_w + 2.0;

            let rhy_w = if is_en { 46.0 } else { 38.0 };
            if frx - rhy_w >= left_end_x + 4.0 {
                let rhy_r = rect_f(frx - rhy_w, fy, rhy_w, fh);
                let rhy_hov = ui.is_hovered(&rhy_r);
                if rhy_hov {
                    fill_round_rect(rt, rhy_r, 6.0, theme.hover);
                }
                draw_text(
                    rt,
                    tr(is_en, "节律", "Rhythm"),
                    &fonts.ui_small_center,
                    rhy_r,
                    if rhy_hov { theme.text } else { theme.sub },
                );
                hits.push(rhy_r, HitId::ExpandToFull(DashboardTab::Rhythm));
            }
        }
    }

    // Timeline or header-icon hover tooltip (rendered above list, below category picker)
    if ui.cat_picker.is_none() {
        let bounds = rect_f(8.0, 4.0, w - 16.0, h - 12.0);
        if let Some((ax, ay, lbl)) = header_tip {
            draw_tooltip_card_measured(
                factories,
                rt,
                fonts,
                theme,
                ax,
                ay,
                bounds,
                &[TooltipLine::title(lbl)],
            );
        } else if let Some((ax, lines)) = hovered_tip {
            draw_tooltip_card_measured(
                factories,
                rt,
                fonts,
                theme,
                ax,
                track_r.bottom + 8.0,
                bounds,
                &lines,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_popover_apps(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    vp: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    icon_cache: &mut AppIconCache,
    redactor: &mut Redactor,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    let day = &snapshot.day;
    let rules = &snapshot.rules;
    let project = ui.selected_project.as_deref();
    let mut items: Vec<(usize, &daydial_core::model::AppBreakdown)> = day
        .apps
        .iter()
        .enumerate()
        .filter(|(_, a)| a.usage(project).0 > 0)
        .collect();
    items.sort_by(|a, b| b.1.usage(project).0.cmp(&a.1.usage(project).0));

    if items.is_empty() {
        draw_text(
            rt,
            tr(is_en, "暂无应用记录", "No app activity"),
            &fonts.ui_small_center,
            vp,
            theme.muted,
        );
        return;
    }

    let base_row_h = 37.0;
    let expand_extra = 30.0;
    let view_h = vp.bottom - vp.top;
    let content_h: f32 = items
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
    ui.popover_scroll = ui.popover_scroll.clamp(0.0, max_scroll);

    let sb_pad = if content_h > view_h + 1.0 { 8.0 } else { 0.0 };
    let row_w = (vp.right - vp.left - sb_pad).max(160.0);
    let max_secs = items.first().map(|(_, a)| a.usage(project).0).unwrap_or(1).max(1) as f32;
    let total_active = items.iter().map(|(_, a)| a.usage(project).0).sum::<u32>().max(1);
    let mouse_in_vp = ui.cat_picker.is_none()
        && ui.mouse_dip.map(|(mx, my)| hit_rect(&vp, mx, my)).unwrap_or(false);

    let any_app_sel = ui.selected_app.is_some();
    push_clip(rt, vp);
    let mut cur_y = vp.top - ui.popover_scroll;
    for (orig_idx, app) in items.iter() {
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
            stroke_round_rect(rt, rr, 7.0, theme.accent.with_alpha(0.68), 1.1);
            if is_selected {
                fill_round_rect(
                    rt,
                    rect_f(rr.left + 2.0, rr.top + 8.0, 3.0, 17.0),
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

        let disp_app = redactor.app_display_name(&app.display_name, None);
        let exe_key = app.app_exe.to_ascii_lowercase();
        let full_path = if privacy_mode {
            None
        } else {
            snapshot.app_paths.get(&exe_key).map(String::as_str)
        };
        let icon_r = rect_f(rr.left + 8.0, rr.top + 8.0, 18.0, 18.0);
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

        let right_edge = rr.right - 8.0;
        let dur_w = 52.0;
        let dur_x = right_edge - dur_w;
        draw_text(
            rt,
            &fmt_duration(app.usage(project).0),
            &fonts.mono_med_right,
            rect_f(dur_x, rr.top + 3.0, dur_w, 18.5),
            if row_dim { theme.sub.with_alpha(0.48) } else { theme.text },
        );

        // Hover-only (or selected-row) quick recategorize pill
        let mut pill_hit_r: Option<D2D_RECT_F> = None;
        let name_right = if is_hov || is_picker_target || is_selected {
            let pill_lbl = format!("{} ▾", redactor.category_short_name(&cat_def));
            let pill_w = (factories.measure_text_width(&pill_lbl, &fonts.ui_micro) + 12.0)
                .clamp(42.0, 74.0);
            let pill_r = rect_f(dur_x - pill_w - 6.0, rr.top + 3.0, pill_w, 18.5);
            let pill_hov = mouse_in_vp && ui.is_hovered(&pill_r);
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
            POPOVER_APP_PILL_RECTS.with(|m| {
                m.borrow_mut().insert(*orig_idx, pill_r);
            });
            pill_hit_r = Some(pill_r);
            pill_r.left - 6.0
        } else {
            let pct_lbl = format!("{}%", pct_u8(app.usage(project).0, total_active));
            let pct_w = 28.0;
            draw_text(
                rt,
                &pct_lbl,
                &fonts.mono_small_right,
                rect_f(dur_x - pct_w - 4.0, rr.top + 5.0, pct_w, 16.0),
                if row_dim { theme.muted.with_alpha(0.45) } else { theme.muted },
            );
            dur_x - pct_w - 10.0
        };

        let name_x = rr.left + 34.0;
        draw_text(
            rt,
            &disp_app,
            &fonts.ui_reg,
            rect_f(name_x, rr.top + 3.0, (name_right - name_x).max(40.0), 18.5),
            if row_dim { theme.sub.with_alpha(0.50) } else { theme.text },
        );

        // Sleek proportional duration bar underneath
        let bar_w = (right_edge - name_x).max(40.0);
        let frac = (app.usage(project).0 as f32 / max_secs).clamp(0.02, 1.0);
        let bar_r = rect_f(name_x, rr.top + 25.0, bar_w, 3.5);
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

        // In-place drilldown detail line when row is clicked (shows exact time spans today!)
        if is_selected {
            let (span_cnt, spans_txt) =
                summarize_app_spans(day, &app.app_exe, app.domain.as_deref(), project, 2);
            let detail = if !spans_txt.is_empty() {
                if is_en {
                    format!("{span_cnt} spans · {spans_txt}")
                } else {
                    format!("{span_cnt} 段 · {spans_txt}")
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
                rect_f(name_x, rr.top + 35.0, bar_w, 18.0),
                theme.sub,
            );
        }

        let hit_r = D2D_RECT_F {
            left: rr.left,
            top: rr.top.max(vp.top),
            right: rr.right,
            bottom: rr.bottom.min(vp.bottom),
        };
        if hit_r.bottom > hit_r.top {
            hits.push(hit_r, HitId::AppRow(*orig_idx));
            if let Some(pr) = pill_hit_r {
                let pr_clamped = D2D_RECT_F {
                    left: pr.left,
                    top: pr.top.max(vp.top),
                    right: pr.right,
                    bottom: pr.bottom.min(vp.bottom),
                };
                if pr_clamped.bottom > pr_clamped.top {
                    hits.push(pr_clamped, HitId::PopoverAppQuickCat(*orig_idx));
                }
            }
        }
    }
    pop_clip(rt);

    draw_scrollbar(
        rt,
        rect_f(vp.right - 4.0, vp.top, 4.0, view_h),
        content_h,
        view_h,
        ui.popover_scroll,
        theme,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_popover_projects(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    vp: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    redactor: &mut Redactor,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    let day = &snapshot.day;
    let rules = &snapshot.rules;
    let mut items: Vec<(usize, &daydial_core::model::ProjectBreakdown)> =
        day.projects.iter().enumerate().collect();
    items.sort_by(|a, b| b.1.total_secs.cmp(&a.1.total_secs));

    if items.is_empty() {
        draw_text(
            rt,
            tr(is_en, "该日尚未识别到项目", "No projects detected on this day"),
            &fonts.ui_small_center,
            vp,
            theme.muted,
        );
        return;
    }

    let row_h = 39.0;
    let view_h = vp.bottom - vp.top;
    let content_h = items.len() as f32 * row_h;
    let max_scroll = (content_h - view_h).max(0.0);
    ui.popover_scroll = ui.popover_scroll.clamp(0.0, max_scroll);

    let sb_pad = if content_h > view_h + 1.0 { 8.0 } else { 0.0 };
    let row_w = (vp.right - vp.left - sb_pad).max(160.0);
    let max_secs = items.first().map(|(_, p)| p.total_secs).unwrap_or(1).max(1) as f32;
    let mouse_in_vp = ui.cat_picker.is_none()
        && ui.mouse_dip.map(|(mx, my)| hit_rect(&vp, mx, my)).unwrap_or(false);

    let any_proj_sel = ui.selected_project.is_some();
    push_clip(rt, vp);
    for (vis_idx, (orig_idx, proj)) in items.iter().enumerate() {
        let ry = vp.top + vis_idx as f32 * row_h - ui.popover_scroll;
        if ry + row_h < vp.top || ry > vp.bottom {
            continue;
        }
        let rr = rect_f(vp.left, ry, row_w, row_h - 3.0);
        let is_selected = ui.selected_project.as_deref() == Some(proj.name.as_str());
        let is_hov = mouse_in_vp && ui.is_hovered(&rr);
        let row_dim = any_proj_sel && !is_selected && !is_hov;
        if is_selected {
            fill_round_rect(rt, rr, 7.0, theme.accent_soft);
            stroke_round_rect(rt, rr, 7.0, theme.accent.with_alpha(0.68), 1.1);
            fill_round_rect(
                rt,
                rect_f(rr.left + 2.0, rr.top + 7.5, 3.0, 16.0),
                1.5,
                theme.accent,
            );
        } else if is_hov {
            fill_round_rect(rt, rr, 7.0, theme.hover);
        }

        let cat_col = theme.category_def_color(rules, proj.category, proj.category_id.as_deref());
        fill_round_rect(
            rt,
            rect_f(rr.left + 10.0, rr.top + 10.0, 8.0, 8.0),
            2.5,
            if row_dim { cat_col.with_alpha(0.26) } else { cat_col },
        );

        let right_edge = rr.right - 8.0;
        let pct_w = 28.0;
        let dur_w = 52.0;
        draw_text(
            rt,
            &format!("{}%", proj.share_pct),
            &fonts.mono_small_right,
            rect_f(right_edge - pct_w, rr.top + 5.0, pct_w, 16.0),
            if row_dim { theme.muted.with_alpha(0.45) } else { theme.muted },
        );
        draw_text(
            rt,
            &fmt_duration(proj.total_secs),
            &fonts.mono_med_right,
            rect_f(right_edge - pct_w - dur_w - 4.0, rr.top + 4.0, dur_w, 17.0),
            if row_dim { theme.sub.with_alpha(0.48) } else { theme.text },
        );

        let name_x = rr.left + 26.0;
        let name_limit = right_edge - pct_w - dur_w - 10.0;
        let disp_name = redactor.project(&proj.name);
        let name_w = factories
            .measure_text_width(&disp_name, &fonts.ui_reg_semi)
            .min((name_limit - name_x).max(40.0));
        draw_text(
            rt,
            &disp_name,
            &fonts.ui_reg_semi,
            rect_f(name_x, rr.top + 4.0, name_w + 2.0, 17.0),
            if row_dim { theme.sub.with_alpha(0.50) } else { theme.text },
        );

        // Quiet source hint when width allows
        let src_x = name_x + name_w + 8.0;
        let src_avail = name_limit - src_x;
        if src_avail >= 48.0 && !proj.sources.is_empty() {
            let mut srcs = Vec::new();
            for s in &proj.sources {
                let sc = redactor.source_chip(s);
                if !sc.is_empty() && !srcs.contains(&sc) {
                    srcs.push(sc);
                }
            }
            if !srcs.is_empty() {
                draw_text(
                    rt,
                    &srcs.join(" · "),
                    &fonts.ui_micro,
                    rect_f(src_x, rr.top + 5.0, src_avail, 16.0),
                    if row_dim { theme.muted.with_alpha(0.38) } else { theme.muted },
                );
            }
        }

        let bar_w = (right_edge - name_x).max(40.0);
        draw_dual_bar(
            rt,
            rect_f(name_x, rr.top + 26.0, bar_w, 3.5),
            proj.total_secs as f32 / max_secs,
            proj.deep_secs as f32 / max_secs,
            theme.grid,
            cat_col.with_alpha(if row_dim { 0.14 } else { 0.38 }),
            if row_dim { theme.accent.with_alpha(0.22) } else { theme.accent },
        );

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
        rect_f(vp.right - 4.0, vp.top, 4.0, view_h),
        content_h,
        view_h,
        ui.popover_scroll,
        theme,
    );
}

pub fn handle_click(
    hit: &HitId,
    snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
) -> PanelAction {
    match hit {
        HitId::PopoverListMode(show_proj) => {
            if ui.popover_show_projects != *show_proj {
                ui.popover_show_projects = *show_proj;
                ui.popover_scroll = 0.0;
            }
            PanelAction::Redraw
        }
        HitId::TimelineRangeToggle => {
            ui.timeline_24h = !ui.timeline_24h;
            PanelAction::Redraw
        }
        HitId::TimelineBlock(idx) => {
            if ui.pinned_timeline_idx == Some(*idx) {
                ui.pinned_timeline_idx = None;
            } else {
                ui.pinned_timeline_idx = Some(*idx);
            }
            PanelAction::Redraw
        }
        HitId::AppClearFilter => {
            ui.selected_project = None;
            ui.selected_app = None;
            ui.popover_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::AppRow(idx) => {
            if let Some(app) = snapshot.day.apps.get(*idx) {
                let key = (app.app_exe.to_ascii_lowercase(), app.domain.clone());
                if ui.selected_app.as_ref() == Some(&key) {
                    ui.selected_app = None;
                } else {
                    ui.selected_app = Some(key);
                }
            }
            PanelAction::Redraw
        }
        HitId::ProjectRow(idx) => {
            if let Some(proj) = snapshot.day.projects.get(*idx) {
                ui.selected_app = None;
                ui.popover_scroll = 0.0;
                if ui.selected_project.as_deref() == Some(proj.name.as_str()) {
                    ui.selected_project = None;
                } else {
                    ui.selected_project = Some(proj.name.clone());
                }
            }
            PanelAction::Redraw
        }
        HitId::PopoverAppQuickCat(idx) => {
            if let Some(app) = snapshot.day.apps.get(*idx) {
                let anchor = POPOVER_APP_PILL_RECTS
                    .with(|m| m.borrow().get(idx).copied())
                    .unwrap_or_else(|| rect_f(220.0, 280.0, 56.0, 18.0));
                let cur_def =
                    resolve_category(&snapshot.rules, app.category, app.category_id.as_deref());
                ui.cat_picker = Some(CategoryPickerState {
                    target: CategoryPickerTarget::TodayApp {
                        app_exe: app.app_exe.clone(),
                        domain: app.domain.clone(),
                        display_name: app.display_name.clone(),
                    },
                    anchor,
                    current_cat_id: cur_def.id,
                });
            }
            PanelAction::Redraw
        }
        HitId::FocusTimerCmd(cmd) => PanelAction::FocusTimerCmd(*cmd),
        HitId::EmptyOpenDemo => PanelAction::OpenDemo,
        _ => PanelAction::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d2d::{render_offscreen_png, D2DFactories, Fonts};
    use crate::panel::{PanelMode, PanelView};
    use daydial_core::demo::{build_demo_snapshot, default_demo_date};
    use daydial_core::model::ThemeMode;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    #[test]
    fn popover_renders_light_dark_privacy_projects_and_routes_actions() {
        let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        let factories = D2DFactories::new().expect("d2d factories");
        let fonts = Fonts::new(&factories).expect("fonts");
        let date = default_demo_date();
        let mut snap = build_demo_snapshot(date, ThemeMode::Paper, false);
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
        let explorer = format!("{windir}\\explorer.exe");
        let seeded_browser = if std::path::Path::new(&explorer).is_file() {
            if let Some(browser_app) = snap.day.apps.iter().find(|a| a.domain.is_some()) {
                snap.app_paths
                    .insert(browser_app.app_exe.to_ascii_lowercase(), explorer);
                true
            } else {
                false
            }
        } else {
            false
        };
        let snap_dark = build_demo_snapshot(date, ThemeMode::Obsidian, false);
        let mut empty = DashboardSnapshot::default();
        empty.date = date.format("%Y-%m-%d").to_string();

        let dir = std::env::temp_dir().join(format!("daydial_pop_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let mut pv = PanelView::new_popover(ThemeMode::Paper, false);
        assert_eq!(pv.mode, PanelMode::Popover);
        let p_light = dir.join("pop_light.png");
        render_offscreen_png(&factories, 416, 544, 96.0, &p_light, |rt| {
            pv.render_to_target(&factories, rt, &fonts, POPOVER_W_DIP, POPOVER_H_DIP, &snap);
        })
        .expect("popover light render");
        assert!(std::fs::metadata(&p_light).unwrap().len() > 3000);
        if seeded_browser {
            assert_eq!(
                pv.icon_cache.len(),
                1,
                "popover browser-domain row should render native browser icon when not in privacy mode"
            );
            let mut pv_priv = PanelView::new_popover(ThemeMode::Paper, true);
            let p_priv = dir.join("pop_priv.png");
            render_offscreen_png(&factories, 416, 544, 96.0, &p_priv, |rt| {
                pv_priv.render_to_target(&factories, rt, &fonts, POPOVER_W_DIP, POPOVER_H_DIP, &snap);
            })
            .expect("popover privacy render");
            assert!(
                pv_priv.icon_cache.is_empty(),
                "popover privacy mode must suppress native exe icon extraction"
            );
        }

        // Switch to Projects tab inside popover and verify click routing
        assert_eq!(
            handle_click(&HitId::PopoverListMode(true), &snap, &mut pv.ui),
            PanelAction::Redraw
        );
        assert!(pv.ui.popover_show_projects);
        assert_eq!(
            handle_click(&HitId::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(25)), &snap, &mut pv.ui),
            PanelAction::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(25))
        );
        let p_dark = dir.join("pop_dark.png");
        let mut pv_dark = PanelView::new_popover(ThemeMode::Obsidian, true);
        pv_dark.ui.popover_show_projects = true;
        render_offscreen_png(&factories, 416, 544, 96.0, &p_dark, |rt| {
            pv_dark.render_to_target(
                &factories,
                rt,
                &fonts,
                POPOVER_W_DIP,
                POPOVER_H_DIP,
                &snap_dark,
            );
        })
        .expect("popover dark render");

        let p_empty = dir.join("pop_empty.png");
        let mut pv_empty = PanelView::new_popover(ThemeMode::Paper, false);
        render_offscreen_png(&factories, 416, 544, 96.0, &p_empty, |rt| {
            pv_empty.render_to_target(&factories, rt, &fonts, POPOVER_W_DIP, POPOVER_H_DIP, &empty);
        })
        .expect("popover empty render");

        let _ = std::fs::remove_dir_all(&dir);
        if com_ok {
            unsafe {
                CoUninitialize();
            }
        }
    }
}
