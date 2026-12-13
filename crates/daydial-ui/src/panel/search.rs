//! Floating `Ctrl+F` Cross-Day History Search Overlay (`daydial_core::storage::search_history`).
//!
//! Renders above all dashboard tabs as a calm Swiss-instrument command overlay with a
//! native Win32 `EDIT` input slot (`ui.search_edit_rect`), scope pills (`30天 / 90天 / 全部`),
//! scrollable hit list (date + time + duration + app/project/title/note), and 1-click
//! jump-to-date drilldown into View 1 (`今日`).

use chrono::{Local, TimeZone, Timelike};
use daydial_core::model::DashboardSnapshot;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    draw_text, fill_rect, fill_round_rect, pop_clip, push_clip, rect_f, stroke_round_rect,
    D2DFactories, DashFonts,
};
use crate::panel::PanelAction;
use crate::theme::{ColorF, Theme};
use crate::widgets::{
    draw_h_divider, draw_inset_well, draw_pill_badge, draw_scrollbar, draw_search_icon,
    fmt_duration, tr, HitId, HitRegistry, PanelUiState,
};

fn fmt_unix_hhmm(unix: i64) -> String {
    Local
        .timestamp_opt(unix, 0)
        .earliest()
        .map(|dt| format!("{:02}:{:02}", dt.hour(), dt.minute()))
        .unwrap_or_else(|| "--:--".to_string())
}

fn fmt_short_date(date_str: &str) -> &str {
    if date_str.len() == 10 && date_str.as_bytes()[4] == b'-' {
        &date_str[5..]
    } else {
        date_str
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    factories: &D2DFactories,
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
    // Calm modal backdrop scrim
    let scrim = ColorF::rgba(0, 0, 0, if theme.is_dark { 0.50 } else { 0.22 });
    fill_rect(rt, rect_f(0.0, 0.0, width_dip, height_dip), scrim);

    let card_w = (width_dip - 64.0).clamp(440.0, 580.0);
    let card_h = (height_dip - 84.0).clamp(320.0, 430.0);
    let cx = ((width_dip - card_w) * 0.5).floor();
    let cy = ((height_dip - card_h) * 0.36).max(36.0).floor();
    let card = rect_f(cx, cy, card_w, card_h);
    ui.search_card_bounds = Some(card);

    // Elevation shadow + opaque card body
    fill_round_rect(
        rt,
        rect_f(cx + 3.0, cy + 8.0, card_w, card_h),
        12.0,
        ColorF::rgba(0, 0, 0, 0.34 * theme.shadow_alpha),
    );
    fill_round_rect(rt, card, 12.0, theme.surface);
    stroke_round_rect(rt, card, 12.0, theme.border, 1.0);

    // --- Row 1: Search Input Bar + Close Button ---
    let pad = 16.0;
    let close_sz = 26.0;
    let close_r = rect_f(card.right - pad - close_sz, card.top + 15.0, close_sz, close_sz);
    let close_hov = ui.is_hovered(&close_r);
    if close_hov {
        fill_round_rect(rt, close_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        "×",
        &fonts.ui_section,
        rect_f(close_r.left + 7.0, close_r.top + 2.0, 16.0, 22.0),
        if close_hov { theme.text } else { theme.sub },
    );
    hits.push(close_r, HitId::SearchClose);

    let input_box = rect_f(
        card.left + pad,
        card.top + 12.0,
        (close_r.left - 8.0 - (card.left + pad)).max(180.0),
        32.0,
    );
    draw_inset_well(rt, input_box, 7.0, theme);
    stroke_round_rect(
        rt,
        input_box,
        7.0,
        theme.accent.with_alpha(0.55),
        1.1,
    );
    draw_search_icon(
        factories,
        rt,
        input_box.left + 15.0,
        input_box.top + 16.0,
        theme.accent,
    );

    // Inner edit rect handed to `panel_host`'s single native Win32 `EDIT` control
    let edit_r = rect_f(
        input_box.left + 28.0,
        input_box.top + 5.0,
        (input_box.right - input_box.left - 36.0).max(120.0),
        22.0,
    );
    ui.search_edit_rect = Some(edit_r);

    // Software fallback text rendering (visible in headless `--capture` & unit tests)
    if ui.search_query.is_empty() {
        draw_text(
            rt,
            tr(
                is_en,
                "搜索历史应用、标题、项目、域名或备注…",
                "Search apps, titles, projects, domains, or notes…",
            ),
            &fonts.ui_small,
            edit_r,
            theme.muted,
        );
    } else {
        draw_text(rt, if privacy_mode { "••••••" } else { &ui.search_query }, &fonts.ui_reg, edit_r, theme.text);
    }

    // --- Row 2: Scope Chips (`30天` | `90天` | `全部`) + Hit Summary ---
    let scope_y = card.top + 52.0;
    let mut sx = card.left + pad;
    for (days, label) in [
        (30u32, tr(is_en, "近 30 天", "Last 30d")),
        (90, tr(is_en, "近 90 天", "Last 90d")),
        (0, tr(is_en, "全部历史", "All History")),
    ] {
        let cw = (factories.measure_text_width(label, &fonts.ui_micro) + 16.0).max(52.0);
        let sr = rect_f(sx, scope_y, cw, 22.0);
        let act = ui.search_days == days;
        let hov = ui.is_hovered(&sr);
        draw_pill_badge(
            rt,
            fonts,
            sr,
            label,
            if act {
                theme.accent_soft
            } else if hov {
                theme.hover
            } else {
                theme.surface_subtle
            },
            if act {
                theme.accent
            } else if hov {
                theme.text
            } else {
                theme.sub
            },
            Some(if act {
                theme.accent.with_alpha(0.55)
            } else {
                theme.border
            }),
        );
        hits.push(sr, HitId::SearchDays(days));
        sx += cw + 6.0;
    }

    let total_hits = ui.search_hits.len();
    let total_secs: u32 = ui
        .search_hits
        .iter()
        .fold(0u32, |acc, h| acc.saturating_add(h.duration_secs));
    let status_txt = if ui.search_query.trim().is_empty() {
        if privacy_mode {
            tr(is_en, "脱敏模式 · 结果已匿名", "Redacted · aliases only").to_string()
        } else {
            tr(
                is_en,
                "输入关键词 · 点击结果跳转日期",
                "Type to search · click row to jump",
            )
            .to_string()
        }
    } else if total_hits == 0 {
        tr(is_en, "0 条匹配", "0 matches").to_string()
    } else if is_en {
        format!("{total_hits} hits · {}", fmt_duration(total_secs))
    } else {
        format!("共 {total_hits} 条 · 合计 {}", fmt_duration(total_secs))
    };
    let status_w = (card.right - pad - sx - 8.0).max(80.0);
    draw_text(
        rt,
        &status_txt,
        &fonts.mono_small_right,
        rect_f(card.right - pad - status_w, scope_y, status_w, 22.0),
        theme.muted,
    );

    let div_y = card.top + 82.0;
    draw_h_divider(rt, card.left + 1.0, card.right - 1.0, div_y, theme.border);

    // --- Row 3: Scrollable Results Viewport ---
    let vp = rect_f(
        card.left + 8.0,
        div_y + 4.0,
        card_w - 16.0,
        (card.bottom - div_y - 12.0).max(80.0),
    );
    let view_h = vp.bottom - vp.top;

    if ui.search_query.trim().is_empty() {
        draw_text(
            rt,
            tr(
                is_en,
                "跨天检索本地历史活动 · 支持应用名、窗口标题、项目、域名与手动备注",
                "Search local history across days by app, window title, project, domain, or note",
            ),
            &fonts.ui_small_center,
            rect_f(vp.left + 16.0, vp.top + view_h * 0.36, vp.right - vp.left - 32.0, 22.0),
            theme.muted,
        );
        draw_text(
            rt,
            tr(
                is_en,
                "Esc 关闭 · 点击任意条目立即跳转至该日时间轴",
                "Esc to close · Click any result to jump straight to that day's timeline",
            ),
            &fonts.ui_micro_center,
            rect_f(vp.left + 16.0, vp.top + view_h * 0.36 + 24.0, vp.right - vp.left - 32.0, 18.0),
            theme.muted.with_alpha(0.75),
        );
        return;
    }

    if ui.search_hits.is_empty() {
        draw_text(
            rt,
            tr(is_en, "未找到匹配记录", "No matching activity found"),
            &fonts.ui_reg_center,
            rect_f(vp.left + 16.0, vp.top + view_h * 0.36, vp.right - vp.left - 32.0, 22.0),
            theme.sub,
        );
        draw_text(
            rt,
            tr(
                is_en,
                "可尝试更短的关键词，或点击上方「全部历史」扩大范围",
                "Try a shorter keyword or click \"All History\" above to widen the range",
            ),
            &fonts.ui_micro_center,
            rect_f(vp.left + 16.0, vp.top + view_h * 0.36 + 24.0, vp.right - vp.left - 32.0, 18.0),
            theme.muted,
        );
        return;
    }

    let max_render = ui.search_hits.len().min(200);
    let row_h = 50.0;
    let content_h = max_render as f32 * row_h;
    let max_scroll = (content_h - view_h).max(0.0);
    ui.search_scroll = ui.search_scroll.clamp(0.0, max_scroll);

    push_clip(rt, vp);
    let row_w = vp.right - vp.left - 8.0;
    for (idx, hit) in ui.search_hits.iter().take(max_render).enumerate() {
        let ry = vp.top + idx as f32 * row_h - ui.search_scroll;
        if ry + row_h < vp.top - 2.0 || ry > vp.bottom + 2.0 {
            continue;
        }
        let rr = rect_f(vp.left + 2.0, ry + 2.0, row_w - 4.0, row_h - 4.0);
        let hov = ui.is_hovered(&rr);
        if hov {
            fill_round_rect(rt, rr, 7.0, theme.hover);
        }

        // Line 1: Date + Time Range + App + Project/Manual badges + Duration
        let dur_w = 54.0;
        let dur_r = rect_f(rr.right - 10.0 - dur_w, rr.top + 6.0, dur_w, 18.0);
        draw_text(
            rt,
            &fmt_duration(hit.duration_secs),
            &fonts.mono_small_right,
            dur_r,
            theme.text,
        );

        let date_time = format!(
            "{}  {}–{}",
            fmt_short_date(&hit.date),
            fmt_unix_hhmm(hit.start_unix),
            fmt_unix_hhmm(hit.end_unix)
        );
        let dt_w = 122.0;
        draw_text(
            rt,
            &date_time,
            &fonts.mono_small,
            rect_f(rr.left + 10.0, rr.top + 6.0, dt_w, 18.0),
            theme.accent,
        );

        let mut tx = rr.left + 10.0 + dt_w + 6.0;
        let max_tx = dur_r.left - 8.0;
        let off_w = if is_en { 46.0 } else { 32.0 };
        if hit.is_manual && tx + off_w + 6.0 < max_tx {
            let mr = rect_f(tx, rr.top + 7.0, off_w, 16.0);
            draw_pill_badge(
                rt,
                fonts,
                mr,
                tr(is_en, "离线", "Offline"),
                theme.amber_soft,
                theme.amber_text,
                Some(theme.amber.with_alpha(0.45)),
            );
            tx += off_w + 6.0;
        }
        if let Some(proj) = hit.project.as_deref().filter(|p| !p.trim().is_empty()) {
            let pw = (factories.measure_text_width(proj, &fonts.ui_micro) + 12.0).clamp(36.0, 110.0);
            if tx + pw + 6.0 < max_tx {
                let pr = rect_f(tx, rr.top + 7.0, pw, 16.0);
                draw_pill_badge(
                    rt,
                    fonts,
                    pr,
                    proj,
                    theme.surface_subtle,
                    theme.sub,
                    Some(theme.border),
                );
                tx += pw + 6.0;
            }
        }
        if tx < max_tx {
            draw_text(
                rt,
                &hit.display_name,
                &fonts.ui_small,
                rect_f(tx, rr.top + 6.0, (max_tx - tx).max(40.0), 18.0),
                theme.text,
            );
        }

        // Line 2: Window title + optional manual note
        let note_pfx = tr(is_en, "备注", "Note");
        let line2 = match hit.note.as_deref().filter(|n| !n.trim().is_empty()) {
            Some(note) if !hit.title.trim().is_empty() => {
                format!("{}  ·  {note_pfx}: {}", hit.title, note)
            }
            Some(note) => format!("{note_pfx}: {note}"),
            None => hit.title.clone(),
        };
        draw_text(
            rt,
            &line2,
            &fonts.ui_micro,
            rect_f(rr.left + 10.0, rr.top + 25.0, rr.right - rr.left - 20.0, 16.0),
            theme.muted,
        );

        hits.push(rr, HitId::SearchResultClick(idx));
        if idx + 1 < max_render {
            draw_h_divider(
                rt,
                rr.left + 10.0,
                rr.right - 10.0,
                ry + row_h - 0.5,
                theme.border.with_alpha(0.45),
            );
        }
    }
    pop_clip(rt);

    draw_scrollbar(
        rt,
        rect_f(vp.right - 5.0, vp.top, 5.0, view_h),
        content_h,
        view_h,
        ui.search_scroll,
        theme,
    );
}

pub fn handle_click(
    hit: &HitId,
    _snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
) -> PanelAction {
    match hit {
        HitId::SearchClose => {
            ui.search_open = false;
            ui.search_edit_rect = None;
            ui.search_card_bounds = None;
            PanelAction::Redraw
        }
        HitId::SearchDays(days) => {
            if ui.search_days != *days {
                ui.search_days = *days;
                ui.search_scroll = 0.0;
                return PanelAction::SearchQuery {
                    query: ui.search_query.clone(),
                    days: *days,
                };
            }
            PanelAction::Redraw
        }
        HitId::SearchResultClick(idx) => {
            if let Some(hit_item) = ui.search_hits.get(*idx).cloned() {
                ui.search_open = false;
                ui.search_edit_rect = None;
                ui.search_card_bounds = None;
                ui.period_scope = daydial_core::model::PeriodScope::Day;
                ui.pinned_timeline_idx = None;
                return PanelAction::JumpToDate(hit_item.date);
            }
            PanelAction::None
        }
        _ => PanelAction::None,
    }
}
