//! View 2: Rhythm — Streak & Personal Best KPI strip, 20-Week Alpine-Emerald Focus Intensity
//! Heatmap with inline Day Spotlight, 24-Hour Chronotype curve, and 8-Week Deep vs Fragmentation bars.

use chrono::{Datelike, NaiveDate};
use daydial_core::model::{DashboardSnapshot, HeatmapDay, RhythmSummary, WeeklyTrendPoint};
use daydial_core::privacy::Redactor;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    draw_area_series, draw_line, draw_text, fill_circle, fill_rect, fill_round_rect, rect_f,
    snap_half, stroke_round_rect, D2DFactories, DashFonts,
};
use crate::panel::PanelAction;
use crate::theme::{ColorF, Theme};
use crate::widgets::{
    draw_card, draw_h_divider, draw_inset_well, draw_pill_badge, draw_tooltip_card,
    draw_v_divider, fmt_duration, fmt_duration_badge, fmt_sod_range, fmt_weekday, month_short_en,
    tr, HitId, HitRegistry, PanelUiState, TooltipLine,
};

const GUTTER: f32 = 14.0;

struct ChartTooltip {
    anchor_x: f32,
    anchor_y: f32,
    lines: Vec<TooltipLine>,
}

fn make_seeded_redactor(snapshot: &DashboardSnapshot, privacy_mode: bool) -> Redactor {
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

fn pct_u8(part: u32, total: u32) -> u8 {
    if total == 0 {
        return 0;
    }
    ((part as u64 * 100 + total as u64 / 2) / total as u64).min(100) as u8
}

fn metric_level(day: &HeatmapDay, metric: u8) -> u8 {
    match metric {
        1 => match day.active_secs {
            0 => 0,
            1..=7_199 => 1,
            7_200..=14_399 => 2,
            14_400..=21_599 => 3,
            _ => 4,
        },
        _ => day.intensity_level.min(4),
    }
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
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let bw = (body.right - body.left).max(320.0);
    let bh = (body.bottom - body.top).max(260.0);

    let kpi_h = 74.0;
    let hm_h = if bh < 540.0 { 216.0 } else { 234.0 };
    let kpi_rect = rect_f(body.left, body.top, bw, kpi_h);
    let hm_rect = rect_f(body.left, kpi_rect.bottom + GUTTER, bw, hm_h);
    let bottom_y = hm_rect.bottom + GUTTER;
    let bottom_h = (body.bottom - bottom_y).max(138.0);

    let is_en = snapshot.config.language.is_en();
    let mut redactor = make_seeded_redactor(snapshot, privacy_mode);

    // Band A: Streak & Personal Best Strip
    draw_streak_kpi_strip(
        rt,
        fonts,
        theme,
        kpi_rect,
        &snapshot.rhythm,
        snapshot.config.collector.daily_deep_goal_secs,
        is_en,
    );

    // Band B: 20-Week Emerald Focus Intensity Heatmap + Inline Day Spotlight
    draw_heatmap_and_spotlight(
        rt,
        fonts,
        theme,
        hm_rect,
        snapshot,
        &mut redactor,
        is_en,
        ui,
        hits,
    );

    // Band C: Dual-Column Chronotype Curve & 8-Week Deep vs Fragmentation Bars
    let left_w = ((bw - GUTTER) * 0.5).floor();
    let right_w = bw - GUTTER - left_w;
    let chrono_rect = rect_f(body.left, bottom_y, left_w, bottom_h);
    let weekly_rect = rect_f(chrono_rect.right + GUTTER, bottom_y, right_w, bottom_h);

    let tip_chrono = draw_chronotype_card(
        factories,
        rt,
        fonts,
        theme,
        chrono_rect,
        &snapshot.rhythm,
        is_en,
        ui,
        hits,
    );
    let tip_weekly = draw_weekly_trends_card(
        rt,
        fonts,
        theme,
        weekly_rect,
        &snapshot.rhythm,
        is_en,
        ui,
        hits,
    );

    // Topmost Chart Tooltips
    if let Some(tip) = tip_chrono {
        draw_tooltip_card(rt, fonts, theme, tip.anchor_x, tip.anchor_y, body, &tip.lines);
    }
    if let Some(tip) = tip_weekly {
        draw_tooltip_card(rt, fonts, theme, tip.anchor_x, tip.anchor_y, body, &tip.lines);
    }
}

fn draw_streak_kpi_strip(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    rhythm: &RhythmSummary,
    daily_deep_goal_secs: u32,
    is_en: bool,
) {
    // Open-canvas borderless editorial typography matching Today view
    let bw = r.right - r.left;
    let x0 = r.left + 2.0;
    let col_step = ((bw - 170.0) / 3.0).clamp(175.0, 250.0);
    let x1 = x0 + col_step;
    let x2 = x1 + col_step;

    let lbl_y = r.top + 2.0;
    let val_y = r.top + 19.0;
    let sub_y = r.top + 53.0;

    // Metric 1: Current Streak (Chronometer Emerald)
    draw_text(
        rt,
        tr(is_en, "连续达标", "Goal Streak"),
        &fonts.ui_small,
        rect_f(x0, lbl_y, col_step - 16.0, 16.0),
        theme.muted,
    );
    let streak_val = if is_en {
        format!("{}d", rhythm.current_streak_days)
    } else {
        format!("{} 天", rhythm.current_streak_days)
    };
    draw_text(
        rt,
        &streak_val,
        &fonts.mono_hero,
        rect_f(x0, val_y, col_step - 16.0, 32.0),
        if rhythm.current_streak_days > 0 { theme.accent } else { theme.muted },
    );
    let goal_secs = daily_deep_goal_secs.max(600);
    let goal_lbl = if goal_secs % 3600 == 0 {
        format!("{}h", goal_secs / 3600)
    } else {
        fmt_duration(goal_secs)
    };
    let streak_sub = if is_en {
        format!("Daily ≥{goal_lbl} · Best {}d", rhythm.longest_streak_days)
    } else {
        format!("每日 ≥{goal_lbl} · 最长 {} 天", rhythm.longest_streak_days)
    };
    draw_text(
        rt,
        &streak_sub,
        &fonts.ui_small,
        rect_f(x0, sub_y, col_step - 16.0, 16.0),
        theme.sub,
    );

    // Metric 2: Single-Day Deep Personal Best (Amber)
    draw_text(
        rt,
        tr(is_en, "单日纪录", "Personal Best"),
        &fonts.ui_small,
        rect_f(x1, lbl_y, col_step - 16.0, 16.0),
        theme.muted,
    );
    if let Some(pb) = &rhythm.personal_best {
        draw_text(
            rt,
            &fmt_duration(pb.deep_focus_secs),
            &fonts.mono_hero,
            rect_f(x1, val_y, col_step - 16.0, 32.0),
            theme.amber_text,
        );
        let pb_sub = if pb.longest_deep_secs > 0 {
            if is_en {
                format!("{} · Longest {}", pb.date, fmt_duration_badge(pb.longest_deep_secs))
            } else {
                format!("{} · 最长 {}", pb.date, fmt_duration_badge(pb.longest_deep_secs))
            }
        } else if is_en {
            format!("{} · Active {}", pb.date, fmt_duration(pb.active_secs))
        } else {
            format!("{} · 活跃 {}", pb.date, fmt_duration(pb.active_secs))
        };
        draw_text(rt, &pb_sub, &fonts.mono_small, rect_f(x1, sub_y, col_step - 16.0, 16.0), theme.sub);
    } else {
        draw_text(rt, "—", &fonts.mono_hero, rect_f(x1, val_y, col_step - 16.0, 32.0), theme.muted);
        draw_text(
            rt,
            tr(is_en, "持续记录后自动更新", "Updates as you track"),
            &fonts.ui_small,
            rect_f(x1, sub_y, col_step - 16.0, 16.0),
            theme.sub,
        );
    }

    // Metric 3: Golden Chronotype Focus Window
    let c3_w = (r.right - 160.0 - x2).max(140.0);
    draw_text(
        rt,
        tr(is_en, "黄金时段", "Peak Window"),
        &fonts.ui_small,
        rect_f(x2, lbl_y, c3_w, 16.0),
        theme.muted,
    );
    let win_txt = format!(
        "{:02}:00–{:02}:00",
        rhythm.golden_window_start_hour, rhythm.golden_window_end_hour
    );
    draw_text(
        rt,
        &win_txt,
        &fonts.mono_hero,
        rect_f(x2, val_y, c3_w, 32.0),
        if rhythm.total_active_secs > 0 { theme.text } else { theme.muted },
    );
    let win_sub = if is_en {
        format!("30d window focus {}%", rhythm.golden_window_focus_pct)
    } else {
        format!("近 30 日窗口专注度 {}%", rhythm.golden_window_focus_pct)
    };
    draw_text(
        rt,
        &win_sub,
        &fonts.ui_small,
        rect_f(x2, sub_y, c3_w, 16.0),
        theme.sub,
    );

    // Quiet right-aligned 20-week total block (secondary weight)
    let rw = 160.0;
    let rx = r.right - rw;
    draw_text(
        rt,
        tr(is_en, "近 20 周总计", "20-Week Total"),
        &fonts.ui_small_right,
        rect_f(rx, lbl_y + 2.0, rw, 16.0),
        theme.muted,
    );
    draw_text(
        rt,
        &fmt_duration(rhythm.total_active_secs),
        &fonts.mono_med_right,
        rect_f(rx, val_y + 8.0, rw, 20.0),
        if rhythm.total_active_secs > 0 { theme.text } else { theme.muted },
    );
    let deep_pct = pct_u8(rhythm.total_deep_secs, rhythm.total_active_secs);
    let tot_sub = if is_en {
        format!(
            "Deep {}% · Avg {}",
            deep_pct,
            fmt_duration(rhythm.avg_daily_active_secs)
        )
    } else {
        format!(
            "深度 {}% · 日均 {}",
            deep_pct,
            fmt_duration(rhythm.avg_daily_active_secs)
        )
    };
    draw_text(
        rt,
        &tot_sub,
        &fonts.ui_small_right,
        rect_f(rx, sub_y, rw, 16.0),
        theme.sub,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_heatmap_and_spotlight(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    redactor: &mut Redactor,
    is_en: bool,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    draw_card(rt, r, 12.0, theme);

    let rhythm = &snapshot.rhythm;
    let bw = r.right - r.left;
    let bh = r.bottom - r.top;

    // Responsive internal split: Left Heatmap + Vertical Hairline + Right Day Spotlight
    let left_w = (bw * 0.595).floor().clamp(480.0, 600.0);
    let split_x = r.left + left_w;
    draw_v_divider(rt, split_x, r.top + 16.0, r.bottom - 16.0, theme.border);

    // --- Left Sub-Panel: 20-Week Heatmap ---
    let pad_l = 18.0;
    draw_text(
        rt,
        tr(is_en, "近 20 周专注热力图", "20-Week Focus Heatmap"),
        &fonts.ui_section,
        rect_f(r.left + pad_l, r.top + 12.0, 184.0, 20.0),
        theme.text,
    );

    // Quiet borderless text toggle (`深度专注  总活跃` / `Deep Focus  Active`)
    let (m1_w, m2_w) = if is_en { (72.0, 48.0) } else { (56.0, 46.0) };
    let m2_r = rect_f(split_x - 16.0 - m2_w, r.top + 12.0, m2_w, 20.0);
    let m1_r = rect_f(m2_r.left - 6.0 - m1_w, r.top + 12.0, m1_w, 20.0);
    for (idx, (mr, lbl)) in [
        (m1_r, tr(is_en, "深度专注", "Deep Focus")),
        (m2_r, tr(is_en, "总活跃", "Active")),
    ]
    .into_iter()
    .enumerate()
    {
        let act = ui.heatmap_metric.min(1) as usize == idx;
        let hov = ui.is_hovered(&mr);
        draw_text(
            rt,
            lbl,
            &fonts.ui_small_center,
            mr,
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
                rect_f(mr.left + 10.0, mr.bottom - 1.5, (mr.right - mr.left - 20.0).max(16.0), 1.8),
                0.9,
                theme.accent,
            );
        }
        hits.push(mr, HitId::HeatmapMetric(idx as u8));
    }

    // Active spotlight date resolution
    let pb_date = rhythm.personal_best.as_ref().map(|p| p.date.as_str());
    let active_spot_date = ui
        .hovered_heatmap_date
        .as_deref()
        .or(ui.selected_heatmap_date.as_deref())
        .or(pb_date)
        .or_else(|| rhythm.heatmap.last().map(|d| d.date.as_str()));

    if rhythm.heatmap.is_empty() {
        draw_text(
            rt,
            tr(is_en, "暂无 20 周历史数据", "No 20-week history yet"),
            &fonts.ui_small_center,
            rect_f(r.left + 16.0, r.top + 48.0, left_w - 32.0, bh - 64.0),
            theme.muted,
        );
    } else {
        let first_wd = rhythm.heatmap[0].weekday_mon0 as usize;
        let num_cols = ((first_wd + rhythm.heatmap.len().saturating_sub(1)) / 7) + 1;

        // Dynamically fit cell & gap so both 20-col and 21-col calendars fit cleanly from 880 to 1040+
        let avail_w = (left_w - 58.0).max(260.0);
        let avail_h = (bh - 78.0).max(96.0);
        let gap = if left_w < 540.0 || bh < 224.0 { 3.8 } else { 4.5 };
        let cell_by_w = (avail_w - (num_cols.saturating_sub(1) as f32) * gap) / num_cols as f32;
        let cell_by_h = (avail_h - 6.0 * gap) / 7.0;
        let cell = cell_by_w.min(cell_by_h).clamp(11.0, 18.0);
        let step = cell + gap;

        let grid_w = num_cols as f32 * cell + num_cols.saturating_sub(1) as f32 * gap;
        let grid_h = 7.0 * cell + 6.0 * gap;
        let gx0 = (r.left + 38.0 + ((left_w - 54.0 - grid_w) * 0.5).max(0.0)).floor();
        let gy0 = (r.top + if bh < 224.0 { 48.0 } else { 53.0 }).floor();

        // Weekday labels on left edge (ensure >= 15 DIP box height so labels never clip vertically)
        for (row_idx, lbl) in [
            (0usize, tr(is_en, "一", "Mon")),
            (2, tr(is_en, "三", "Wed")),
            (4, tr(is_en, "五", "Fri")),
            (6, tr(is_en, "日", "Sun")),
        ] {
            let lbl_h = cell.max(15.0);
            let wy = gy0 + row_idx as f32 * step + (cell - lbl_h) * 0.5;
            draw_text(
                rt,
                lbl,
                &fonts.ui_micro_right,
                rect_f(gx0 - 30.0, wy, 25.0, lbl_h),
                theme.muted,
            );
        }

        // Month headers above columns (suppressed if closer than 34 DIP)
        let mut last_month = 0u32;
        let mut last_month_x = f32::NEG_INFINITY;

        for (i, cell_day) in rhythm.heatmap.iter().enumerate() {
            let col = (first_wd + i) / 7;
            let row = (cell_day.weekday_mon0 as usize).min(6);
            let cx = gx0 + col as f32 * step;
            let cy = gy0 + row as f32 * step;

            if row == 0 || i == 0 {
                if let Ok(d) = NaiveDate::parse_from_str(&cell_day.date, "%Y-%m-%d") {
                    let m = d.month();
                    if m != last_month {
                        if cx - last_month_x >= 34.0 {
                            let m_lbl = if is_en {
                                month_short_en(m).to_string()
                            } else {
                                format!("{m}月")
                            };
                            draw_text(
                                rt,
                                &m_lbl,
                                &fonts.mono_small,
                                rect_f(cx, gy0 - 15.0, 32.0, 13.0),
                                theme.muted,
                            );
                            last_month_x = cx;
                        }
                        last_month = m;
                    }
                }
            }

            let cr = rect_f(cx, cy, cell, cell);
            let lvl = metric_level(cell_day, ui.heatmap_metric);
            fill_round_rect(rt, cr, 3.0, theme.heatmap_level_color(lvl));

            let is_pb = pb_date == Some(cell_day.date.as_str());
            let is_spot = active_spot_date == Some(cell_day.date.as_str());
            let is_today = cell_day.date == rhythm.anchor_date || cell_day.date == snapshot.date;

            if is_pb && is_spot {
                stroke_round_rect(
                    rt,
                    rect_f(cx + 0.6, cy + 0.6, cell - 1.2, cell - 1.2),
                    2.6,
                    theme.amber,
                    1.3,
                );
                stroke_round_rect(
                    rt,
                    rect_f(cx - 1.2, cy - 1.2, cell + 2.4, cell + 2.4),
                    3.6,
                    theme.text,
                    1.4,
                );
            } else if is_pb {
                stroke_round_rect(rt, cr, 3.0, theme.amber, 1.3);
            } else if is_spot {
                stroke_round_rect(
                    rt,
                    rect_f(cx - 0.5, cy - 0.5, cell + 1.0, cell + 1.0),
                    3.2,
                    theme.text,
                    1.5,
                );
            }
            if is_today {
                let pin_col = if lvl >= 3 {
                    ColorF::rgb(255, 255, 255)
                } else {
                    theme.text
                };
                fill_circle(rt, cx + cell * 0.5, cy + cell * 0.5, 2.0, pin_col);
            }

            hits.push(cr, HitId::HeatmapDay(cell_day.date.clone()));
        }

        // Bottom Date Range & 5-Level Legend
        let leg_y = gy0 + grid_h + 7.0;
        let range_str = format!("{} – {}", rhythm.start_date, rhythm.anchor_date);
        draw_text(
            rt,
            &range_str,
            &fonts.mono_small,
            rect_f(gx0, leg_y, 180.0, 14.0),
            theme.muted,
        );

        let right_end = gx0 + grid_w;
        let more_w = if is_en { 28.0 } else { 14.0 };
        let less_w = if is_en { 26.0 } else { 14.0 };
        draw_text(
            rt,
            tr(is_en, "多", "More"),
            &fonts.ui_micro_right,
            rect_f(right_end - more_w, leg_y, more_w, 14.0),
            theme.muted,
        );
        let sq = 9.0;
        let sq_gap = 3.5;
        let mut sx = right_end - more_w - 4.0 - 5.0 * sq - 4.0 * sq_gap;
        draw_text(
            rt,
            tr(is_en, "少", "Less"),
            &fonts.ui_micro_right,
            rect_f(sx - less_w - 4.0, leg_y, less_w, 14.0),
            theme.muted,
        );
        for lvl in 0..=4u8 {
            fill_round_rect(
                rt,
                rect_f(sx, leg_y + 2.5, sq, sq),
                2.0,
                theme.heatmap_level_color(lvl),
            );
            sx += sq + sq_gap;
        }
    }

    // --- Right Sub-Panel: Inline Day Spotlight ---
    let sp_pad = 16.0;
    let sp_x = split_x + sp_pad;
    let sp_w = (r.right - sp_pad - sp_x).max(160.0);

    let spot_day = active_spot_date
        .and_then(|d| rhythm.heatmap.iter().find(|h| h.date == d))
        .or_else(|| rhythm.personal_best.as_ref())
        .or_else(|| rhythm.heatmap.last());

    let Some(spot) = spot_day else {
        draw_text(
            rt,
            tr(is_en, "悬停或点击任意日期查看速览", "Hover or click any day to inspect"),
            &fonts.ui_small_center,
            rect_f(sp_x, r.top + 40.0, sp_w, bh - 80.0),
            theme.muted,
        );
        return;
    };

    // Row 1: Date & Weekday + subtle PB/Today tag only (no subjective score badge!)
    let wd = fmt_weekday(&spot.date, is_en);
    let title_str = if wd.is_empty() {
        spot.date.clone()
    } else {
        format!("{} · {wd}", spot.date)
    };
    let is_pb = pb_date == Some(spot.date.as_str());
    let is_today = spot.date == rhythm.anchor_date;
    let badge_w = 58.0;
    draw_text(
        rt,
        &title_str,
        &fonts.ui_section,
        rect_f(sp_x, r.top + 11.0, (sp_w - badge_w - 8.0).max(80.0), 20.0),
        theme.text,
    );
    if is_pb {
        draw_pill_badge(
            rt,
            fonts,
            rect_f(sp_x + sp_w - badge_w, r.top + 12.0, badge_w, 18.0),
            tr(is_en, "个人纪录", "Best"),
            theme.amber_soft,
            theme.amber_text,
            Some(theme.amber.with_alpha(0.55)),
        );
    } else if is_today {
        let td_w = if is_en { 48.0 } else { 42.0 };
        draw_pill_badge(
            rt,
            fonts,
            rect_f(sp_x + sp_w - td_w, r.top + 12.0, td_w, 18.0),
            tr(is_en, "今日", "Today"),
            theme.accent_soft,
            theme.accent,
            None,
        );
    }

    // Row 2: Flat Editorial 2-Stat Summary (ZERO nested box-inside-box!)
    let stat_y = r.top + 42.0;
    let half_w = (sp_w * 0.5).floor();
    draw_text(
        rt,
        tr(is_en, "深度专注", "Deep Focus"),
        &fonts.ui_micro,
        rect_f(sp_x, stat_y, half_w - 8.0, 13.0),
        theme.muted,
    );
    draw_text(
        rt,
        &fmt_duration(spot.deep_focus_secs),
        &fonts.mono_kpi_lg,
        rect_f(sp_x, stat_y + 15.0, half_w - 8.0, 26.0),
        if spot.deep_focus_secs > 0 {
            theme.accent
        } else {
            theme.muted
        },
    );

    draw_v_divider(
        rt,
        sp_x + half_w - 4.0,
        stat_y + 4.0,
        stat_y + 39.0,
        theme.grid,
    );

    let rx = sp_x + half_w + 8.0;
    let rw = (sp_x + sp_w - rx).max(60.0);
    draw_text(
        rt,
        tr(is_en, "总活跃时长", "Active Time"),
        &fonts.ui_micro,
        rect_f(rx, stat_y, rw, 13.0),
        theme.muted,
    );
    draw_text(
        rt,
        &fmt_duration(spot.active_secs),
        &fonts.mono_kpi_lg,
        rect_f(rx, stat_y + 15.0, rw, 26.0),
        if spot.active_secs > 0 {
            theme.text
        } else {
            theme.muted
        },
    );

    // Row 3: Longest Continuous Deep Block Window
    let deep_min_mins = snapshot.config.collector.deep_focus_min_secs.max(60).div_ceil(60);
    let row3_y = stat_y + if bh < 224.0 { 46.0 } else { 50.0 };
    let longest_line = if spot.longest_deep_secs > 0 {
        if is_en {
            format!(
                "Longest {} ({})",
                fmt_duration_badge(spot.longest_deep_secs),
                fmt_sod_range(spot.longest_deep_start_sod, spot.longest_deep_end_sod)
            )
        } else {
            format!(
                "最长连续 {} ({})",
                fmt_duration_badge(spot.longest_deep_secs),
                fmt_sod_range(spot.longest_deep_start_sod, spot.longest_deep_end_sod)
            )
        }
    } else if spot.active_secs > 0 {
        if is_en {
            format!("No ≥{deep_min_mins}m deep focus block")
        } else {
            format!("当日无 ≥{deep_min_mins}m 连续深度段")
        }
    } else {
        tr(is_en, "休整日，暂无专注记录", "Rest day · no tracked activity").to_string()
    };
    draw_text(
        rt,
        &longest_line,
        &fonts.mono_small,
        rect_f(sp_x, row3_y, sp_w, 16.0),
        theme.sub,
    );

    // Row 4: Mini Day Timeline Ribbon
    let mini_y = row3_y + 22.0;
    let mini_h = 18.0;
    let mini_r = rect_f(sp_x, mini_y, sp_w, mini_h);
    draw_inset_well(rt, mini_r, 4.0, theme);

    if !spot.mini_ribbon.is_empty() {
        let win_s = 8.0 * 3600.0;
        let win_span = 14.0 * 3600.0; // 08:00..22:00
        let in_w = (sp_w - 6.0).max(10.0);
        for &(s_sod, e_sod, cat) in &spot.mini_ribbon {
            if cat.is_idle() || e_sod <= s_sod {
                continue;
            }
            let sf = (s_sod as f32 - win_s) / win_span;
            let ef = (e_sod as f32 - win_s) / win_span;
            if ef <= 0.0 || sf >= 1.0 {
                continue;
            }
            let bx0 = mini_r.left + 3.0 + sf.clamp(0.0, 1.0) * in_w;
            let bx1 = mini_r.left + 3.0 + ef.clamp(0.0, 1.0) * in_w;
            let bw_s = (bx1 - bx0).max(2.0);
            fill_round_rect(
                rt,
                rect_f(bx0, mini_r.top + 3.0, bw_s, mini_h - 6.0),
                2.0,
                theme.category_color(cat),
            );
        }
    } else if spot.active_secs > 0 {
        let frac = (spot.active_secs as f32 / (8.0 * 3600.0)).clamp(0.08, 1.0);
        fill_round_rect(
            rt,
            rect_f(mini_r.left + 3.0, mini_r.top + 3.0, (sp_w - 6.0) * frac, mini_h - 6.0),
            2.0,
            theme.accent.with_alpha(0.7),
        );
    }

    // Row 5: Top 2 Projects (left) + Quiet Right-Aligned Text Link `查看当日 ›` / `View Day ›`
    let foot_y = r.bottom - 32.0;
    let link_w = if is_en { 70.0 } else { 64.0 };
    let link_r = rect_f(sp_x + sp_w - link_w, foot_y, link_w, 20.0);
    let link_hov = ui.is_hovered(&link_r);
    if link_hov {
        fill_round_rect(rt, link_r, 4.0, theme.accent_soft);
    }
    draw_text(
        rt,
        tr(is_en, "查看当日 ›", "View Day ›"),
        &fonts.ui_small_center,
        link_r,
        if link_hov { theme.accent } else { theme.sub },
    );
    hits.push(link_r, HitId::SpotlightOpenDay(spot.date.clone()));

    let proj_w = (link_r.left - 8.0 - sp_x).max(80.0);
    let proj_line = if spot.top_projects.is_empty() {
        "—".to_string()
    } else {
        let joined: Vec<String> = spot
            .top_projects
            .iter()
            .take(2)
            .map(|(name, secs)| format!("{} {}", redactor.project(name), fmt_duration(*secs)))
            .collect();
        joined.join(" · ")
    };
    let proj_r = rect_f(sp_x, foot_y + 1.0, proj_w, 18.0);
    let proj_hov = !spot.top_projects.is_empty() && ui.is_hovered(&proj_r);
    draw_text(
        rt,
        &proj_line,
        &fonts.ui_small,
        proj_r,
        if proj_hov { theme.accent } else { theme.sub },
    );
    if let Some((top_name, _)) = spot.top_projects.first() {
        hits.push(proj_r, HitId::OpenProjectDossier(top_name.clone()));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_chronotype_card(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    rhythm: &RhythmSummary,
    is_en: bool,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) -> Option<ChartTooltip> {
    draw_card(rt, r, 10.0, theme);

    let cw = r.right - r.left;
    let header_h = 38.0;

    draw_text(
        rt,
        tr(is_en, "分时专注节律", "24h Chronotype"),
        &fonts.ui_section,
        rect_f(r.left + 16.0, r.top + 8.0, 140.0, 22.0),
        theme.text,
    );

    // Quiet inline legend right-aligned in card header (no duplicate golden pill or subtitle!)
    let leg_y = r.top + 12.0;
    let rx = r.right - 16.0;
    let act_w = if is_en { 40.0 } else { 38.0 };
    let deep_w = if is_en { 38.0 } else { 50.0 };
    draw_text(
        rt,
        tr(is_en, "总活跃", "Active"),
        &fonts.ui_micro,
        rect_f(rx - act_w, leg_y, act_w, 14.0),
        theme.muted,
    );
    fill_circle(rt, rx - act_w - 6.0, leg_y + 7.0, 3.0, theme.sub.with_alpha(0.55));
    let deep_x = rx - act_w - 14.0 - deep_w;
    draw_text(
        rt,
        tr(is_en, "深度专注", "Deep"),
        &fonts.ui_micro,
        rect_f(deep_x, leg_y, deep_w, 14.0),
        theme.sub,
    );
    fill_circle(rt, deep_x - 6.0, leg_y + 7.0, 3.0, theme.accent);

    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    // Decide visible hour window (06..=23 normally; expand to 00..=23 if night activity exists)
    let has_late_night = rhythm.chronotype[0..6]
        .iter()
        .any(|h| h.avg_active_mins >= 3);
    let h_start: usize = if has_late_night { 0 } else { 6 };
    let h_end: usize = 23;
    let count = h_end - h_start + 1;

    let plot = rect_f(
        r.left + 40.0,
        r.top + header_h + 14.0,
        (cw - 58.0).max(120.0),
        (r.bottom - (r.top + header_h + 14.0) - 26.0).max(70.0),
    );
    let pw = plot.right - plot.left;
    let ph = plot.bottom - plot.top;

    // Horizontal Y gridlines (0m, 30m, 60m)
    let max_m = 60.0_f32;
    for &(val, lbl) in &[(0.0, "0m"), (30.0, "30m"), (60.0, "60m")] {
        let gy = snap_half(plot.bottom - (val / max_m) * ph);
        draw_line(rt, plot.left, gy, plot.right, gy, theme.grid, 1.0);
        draw_text(
            rt,
            lbl,
            &fonts.mono_small_right,
            rect_f(r.left + 6.0, gy - 7.0, 28.0, 14.0),
            theme.muted,
        );
    }

    let hour_to_x = |h: usize| -> f32 {
        let idx = h.saturating_sub(h_start);
        plot.left + (idx as f32 / (count.saturating_sub(1).max(1)) as f32) * pw
    };

    // Golden Chronotype Peak Window Highlight Band
    let gs = (rhythm.golden_window_start_hour as usize).clamp(h_start, h_end);
    let ge = (rhythm.golden_window_end_hour as usize).clamp(gs, h_end);
    if ge > gs {
        let bx0 = hour_to_x(gs);
        let bx1 = hour_to_x(ge);
        fill_rect(
            rt,
            rect_f(bx0, plot.top, (bx1 - bx0).max(4.0), ph),
            theme.accent.with_alpha(0.08),
        );
        draw_line(
            rt,
            bx0,
            snap_half(plot.top),
            bx1,
            snap_half(plot.top),
            theme.accent.with_alpha(0.40),
            1.2,
        );
    }

    // Build active & deep point series
    let mut active_pts = Vec::with_capacity(count);
    let mut deep_pts = Vec::with_capacity(count);
    for h in h_start..=h_end {
        let item = rhythm.chronotype[h];
        let x = hour_to_x(h);
        let ya = plot.bottom - (item.avg_active_mins as f32 / max_m).clamp(0.0, 1.0) * ph;
        let yd = plot.bottom - (item.avg_deep_mins as f32 / max_m).clamp(0.0, 1.0) * ph;
        active_pts.push((x, ya));
        deep_pts.push((x, yd));
    }

    draw_area_series(
        factories,
        rt,
        &active_pts,
        plot.bottom,
        plot.top,
        theme.sub.with_alpha(0.45),
        1.1,
        0.12,
    );
    draw_area_series(
        factories,
        rt,
        &deep_pts,
        plot.bottom,
        plot.top,
        theme.accent,
        2.0,
        0.24,
    );

    // X-axis hour labels & per-hour hover hit bands
    let slot_w = pw / (count.saturating_sub(1).max(1)) as f32;
    let step_lbl = if count > 18 || cw < 420.0 { 3 } else { 2 };
    let mut tip = None;

    for h in h_start..=h_end {
        let x = hour_to_x(h);
        let hr_r = rect_f(
            (x - slot_w * 0.5).max(plot.left),
            plot.top,
            slot_w,
            ph + 18.0,
        );
        hits.push(hr_r, HitId::ChronoHour(h as u8));

        if (h - h_start) % step_lbl == 0 {
            draw_text(
                rt,
                &format!("{h:02}h"),
                &fonts.mono_small_center,
                rect_f(
                    (x - 14.0).clamp(plot.left - 4.0, plot.right - 24.0),
                    plot.bottom + 6.0,
                    28.0,
                    13.0,
                ),
                theme.muted,
            );
        }

        if ui.hovered_chrono_hour == Some(h as u8) {
            let item = rhythm.chronotype[h];
            let yd = plot.bottom - (item.avg_deep_mins as f32 / max_m).clamp(0.0, 1.0) * ph;
            let ya = plot.bottom - (item.avg_active_mins as f32 / max_m).clamp(0.0, 1.0) * ph;
            let sx = snap_half(x);
            draw_line(rt, sx, plot.top, sx, plot.bottom, theme.text.with_alpha(0.32), 1.0);
            fill_circle(rt, x, ya, 3.0, theme.sub);
            fill_circle(rt, x, yd, 4.8, theme.surface);
            fill_circle(rt, x, yd, 3.4, theme.accent);

            let sw_avg = item.avg_switches_x10 as f32 / 10.0;
            tip = Some(ChartTooltip {
                anchor_x: x,
                anchor_y: (yd - 30.0).max(plot.top),
                lines: if is_en {
                    vec![
                        TooltipLine::title(format!("{:02}:00–{:02}:00 Hourly Avg", h, (h + 1) % 24)),
                        TooltipLine::mono(
                            format!("Avg deep focus: {}m", item.avg_deep_mins),
                            Some(theme.accent),
                        ),
                        TooltipLine::mono(
                            format!(
                                "Avg active: {}m · Avg switches {:.1}",
                                item.avg_active_mins, sw_avg
                            ),
                            Some(theme.sub),
                        ),
                    ]
                } else {
                    vec![
                        TooltipLine::title(format!("{:02}:00–{:02}:00 分时均值", h, (h + 1) % 24)),
                        TooltipLine::mono(
                            format!("平均深度专注：{}m", item.avg_deep_mins),
                            Some(theme.accent),
                        ),
                        TooltipLine::mono(
                            format!(
                                "平均总活跃：{}m · 平均切换 {:.1} 次",
                                item.avg_active_mins, sw_avg
                            ),
                            Some(theme.sub),
                        ),
                    ]
                },
            });
        }
    }

    tip
}

#[allow(clippy::too_many_arguments)]
fn draw_weekly_trends_card(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    rhythm: &RhythmSummary,
    is_en: bool,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) -> Option<ChartTooltip> {
    draw_card(rt, r, 10.0, theme);

    let cw = r.right - r.left;
    let header_h = 38.0;

    draw_text(
        rt,
        tr(is_en, "每周专注分布", "Weekly Focus Mix"),
        &fonts.ui_section,
        rect_f(r.left + 16.0, r.top + 8.0, 140.0, 22.0),
        theme.text,
    );

    // Quiet right-aligned 3-dot legend symmetrical with Chronotype card header
    let leg_y = r.top + 12.0;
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
        fill_circle(rt, lx + 3.0, leg_y + 7.0, 3.0, col);
        draw_text(
            rt,
            lbl,
            &fonts.ui_micro,
            rect_f(lx + 9.0, leg_y, w_it - 9.0, 14.0),
            theme.sub,
        );
        lx += w_it + 4.0;
    }

    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    let plot = rect_f(
        r.left + 38.0,
        r.top + header_h + 14.0,
        (cw - 56.0).max(120.0),
        (r.bottom - (r.top + header_h + 14.0) - 26.0).max(70.0),
    );
    let pw = plot.right - plot.left;
    let ph = plot.bottom - plot.top;

    let weeks: &[WeeklyTrendPoint] = if rhythm.weekly_trends.len() > 8 {
        &rhythm.weekly_trends[rhythm.weekly_trends.len() - 8..]
    } else {
        &rhythm.weekly_trends
    };

    if weeks.is_empty() {
        draw_text(
            rt,
            tr(is_en, "暂无周趋势数据", "No weekly trend data yet"),
            &fonts.ui_small_center,
            plot,
            theme.muted,
        );
        return None;
    }

    let slot_w = pw / weeks.len() as f32;
    let mut tip = None;

    // Pure crisp 8-week stacked bars (`深度 / 常规 / 分心`), zero dual-axis chart-junk!
    let max_hrs = weeks
        .iter()
        .map(|w| (w.deep_secs + w.normal_secs + w.distraction_secs) as f32 / 3600.0)
        .fold(0.0_f32, f32::max);
    let y_max = ((max_hrs / 10.0).ceil() * 10.0).max(10.0);

    for &(frac, hrs) in &[(0.0, 0.0), (0.5, y_max * 0.5), (1.0, y_max)] {
        let gy = snap_half(plot.bottom - frac * ph);
        draw_line(rt, plot.left, gy, plot.right, gy, theme.grid, 1.0);
        draw_text(
            rt,
            &format!("{:.0}h", hrs),
            &fonts.mono_small_right,
            rect_f(r.left + 4.0, gy - 7.0, 28.0, 14.0),
            theme.muted,
        );
    }

    let bar_w = (slot_w * 0.46).clamp(15.0, 24.0);

    for (i, wk) in weeks.iter().enumerate() {
        let slot_x = plot.left + i as f32 * slot_w;
        let cx = slot_x + slot_w * 0.5;
        let slot_r = rect_f(slot_x + 2.0, plot.top, (slot_w - 4.0).max(8.0), ph + 18.0);
        let is_hov = ui.hovered_week_idx == Some(i);
        if is_hov {
            fill_round_rect(rt, slot_r, 5.0, theme.accent.with_alpha(0.07));
        }

        let bx = (cx - bar_w * 0.5).floor();
        let deep_h = ((wk.deep_secs as f32 / 3600.0) / y_max * ph).min(ph);
        let norm_h = ((wk.normal_secs as f32 / 3600.0) / y_max * ph).min((ph - deep_h).max(0.0));
        let dist_h = ((wk.distraction_secs as f32 / 3600.0) / y_max * ph)
            .min((ph - deep_h - norm_h).max(0.0));

        let mut cur_b = plot.bottom;
        if deep_h >= 1.0 {
            let h_seg = deep_h.max(2.0);
            let r_seg = rect_f(bx, cur_b - h_seg, bar_w, h_seg);
            fill_round_rect(
                rt,
                r_seg,
                if norm_h < 1.0 && dist_h < 1.0 { 3.0 } else { 1.5 },
                theme.accent,
            );
            cur_b -= h_seg + 1.0;
        }
        if norm_h >= 1.0 {
            let h_seg = norm_h.max(2.0).min((cur_b - plot.top).max(0.0));
            if h_seg >= 1.0 {
                let r_seg = rect_f(bx, cur_b - h_seg, bar_w, h_seg);
                fill_round_rect(
                    rt,
                    r_seg,
                    if dist_h < 1.0 { 3.0 } else { 1.2 },
                    theme.cat_engineering.with_alpha(0.65),
                );
                cur_b -= h_seg + 1.0;
            }
        }
        if dist_h >= 1.0 {
            let h_seg = dist_h.max(2.0).min((cur_b - plot.top).max(0.0));
            if h_seg >= 1.0 {
                let r_seg = rect_f(bx, cur_b - h_seg, bar_w, h_seg);
                fill_round_rect(rt, r_seg, 3.0, theme.danger);
                cur_b -= h_seg;
            }
        }

        draw_text(
            rt,
            &wk.iso_week_label,
            &fonts.mono_small_center,
            rect_f(cx - 18.0, plot.bottom + 6.0, 36.0, 13.0),
            if is_hov { theme.text } else { theme.muted },
        );

        if is_hov {
            tip = Some(build_week_tooltip(
                wk,
                cx,
                (cur_b - 24.0).max(plot.top),
                theme,
                is_en,
            ));
        }

        hits.push(slot_r, HitId::WeeklyBar(i));
    }

    tip
}

fn build_week_tooltip(
    wk: &WeeklyTrendPoint,
    anchor_x: f32,
    anchor_y: f32,
    theme: &Theme,
    is_en: bool,
) -> ChartTooltip {
    let total = wk.deep_secs + wk.normal_secs + wk.distraction_secs;
    let deep_pct = pct_u8(wk.deep_secs, total);
    let summary = if is_en {
        format!(
            "Deep {:.1}h ({}%) · Normal {:.1}h · Distract {:.1}h",
            wk.deep_secs as f32 / 3600.0,
            deep_pct,
            wk.normal_secs as f32 / 3600.0,
            wk.distraction_secs as f32 / 3600.0
        )
    } else {
        format!(
            "深度 {:.1}h ({}%) · 常规 {:.1}h · 分心 {:.1}h",
            wk.deep_secs as f32 / 3600.0,
            deep_pct,
            wk.normal_secs as f32 / 3600.0,
            wk.distraction_secs as f32 / 3600.0
        )
    };
    ChartTooltip {
        anchor_x,
        anchor_y,
        lines: vec![
            TooltipLine::title(format!("{} · {}", wk.iso_week_label, wk.date_range)),
            TooltipLine::mono(summary, Some(theme.text)),
        ],
    }
}

pub fn handle_click(
    hit: &HitId,
    _snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
) -> PanelAction {
    match hit {
        HitId::HeatmapMetric(m) => {
            ui.heatmap_metric = (*m).min(1);
            PanelAction::Redraw
        }
        HitId::HeatmapDay(date) => {
            if ui.selected_heatmap_date.as_deref() == Some(date.as_str()) {
                PanelAction::JumpToDate(date.clone())
            } else {
                ui.selected_heatmap_date = Some(date.clone());
                PanelAction::Redraw
            }
        }
        HitId::SpotlightOpenDay(date) => PanelAction::JumpToDate(date.clone()),
        HitId::OpenProjectDossier(project) => PanelAction::OpenProjectDossier {
            project: project.clone(),
            window_days: ui.dossier_window_days,
        },
        _ => PanelAction::None,
    }
}
