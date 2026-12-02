//! View 4: Share & Reports — Live WYSIWYG Privacy-Safe 3:2 Shareable Focus Card Preview
//! (Light & Dark, 3× PNG & Vector SVG export), Live Privacy Redaction Audit Checklist,
//! and Live Scrollable Markdown Standup Report Preview with 1-Click Clipboard Copy.

use std::cell::RefCell;

use daydial_core::model::{DashboardSnapshot, ReportScope, ReportVerbosity, ThemeMode};
use daydial_core::privacy::Redactor;
use daydial_core::report::generate_markdown_report;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    draw_text, fill_circle, fill_round_rect, pop_clip, push_clip, rect_f, stroke_circle,
    stroke_round_rect, D2DFactories, DashFonts,
};
use crate::panel::PanelAction;
use crate::theme::{theme_for, ColorF, Theme};
use crate::widgets::{
    build_focus_card_data, draw_card, draw_h_divider, draw_inset_well, draw_primary_button,
    draw_scrollbar, draw_secondary_button, draw_segmented_control, draw_share_focus_card_dash,
    HitId, HitRegistry, PanelUiState,
};

const GUTTER: f32 = 12.0;
const CARD_BASE_W: f32 = 456.0;
const CARD_BASE_H: f32 = 304.0;

#[derive(Clone, Copy)]
enum MdLineKind {
    Heading,
    HeadingRedacted,
    Redacted,
    Highlight,
    Quote,
    Body,
}

fn classify_md_line(line: &str, privacy_mode: bool) -> MdLineKind {
    let trimmed = line.trim_start();
    if trimmed.starts_with("##") {
        if privacy_mode && (trimmed.contains("已脱敏") || trimmed.contains("Privacy Mode")) {
            return MdLineKind::HeadingRedacted;
        }
        return MdLineKind::Heading;
    }
    if trimmed.starts_with('>') {
        return MdLineKind::Quote;
    }
    if privacy_mode
        && (trimmed.contains("项目 ")
            || trimmed.contains("Project ")
            || trimmed.contains("site-")
            || trimmed.contains("已脱敏"))
    {
        return MdLineKind::Redacted;
    }
    if trimmed.contains("/100") || trimmed.contains("深度专注") || trimmed.contains("最长连续") {
        return MdLineKind::Highlight;
    }
    MdLineKind::Body
}

struct WrappedMdCache {
    md: String,
    max_w_tenths: i32,
    privacy_mode: bool,
    lines: Vec<(String, MdLineKind)>,
}

thread_local! {
    static WRAPPED_MD_CACHE: RefCell<Option<WrappedMdCache>> = const { RefCell::new(None) };
}

fn build_wrapped_markdown(
    factories: &D2DFactories,
    md: &str,
    fonts: &DashFonts,
    max_w: f32,
    privacy_mode: bool,
) -> Vec<(String, MdLineKind)> {
    let safe_w = max_w.max(120.0);
    let mut out = Vec::new();
    let mut char_bounds: Vec<usize> = Vec::new();
    let mut scratch = String::new();

    for raw in md.lines() {
        if raw.is_empty() {
            out.push((String::new(), MdLineKind::Body));
            continue;
        }
        let kind = classify_md_line(raw, privacy_mode);
        let fmt = match kind {
            MdLineKind::Heading | MdLineKind::HeadingRedacted => &fonts.ui_reg_semi,
            _ => &fonts.mono_small,
        };
        // Use uncached measurement so long markdown lines never pollute or thrash MeasureCache.
        if factories.measure_text_width_uncached(raw, fmt) <= safe_w {
            out.push((raw.to_string(), kind));
            continue;
        }

        // O(log L) binary-search wrap preserving identical continuation indentation.
        let indent = if raw.trim_start().starts_with("- ") {
            "  "
        } else {
            ""
        };
        let mut rest = raw;
        let mut is_first = true;
        while !rest.is_empty() {
            let prefix = if is_first { "" } else { indent };
            scratch.clear();
            scratch.push_str(prefix);
            scratch.push_str(rest);
            if factories.measure_text_width_uncached(&scratch, fmt) <= safe_w {
                out.push((scratch.clone(), kind));
                break;
            }
            char_bounds.clear();
            for (idx, ch) in rest.char_indices() {
                char_bounds.push(idx + ch.len_utf8());
            }
            // Binary search for largest count `k` in `1..=char_bounds.len()` fitting in `safe_w`.
            let mut lo = 1usize;
            let mut hi = char_bounds.len();
            while lo < hi {
                let mid = (lo + hi + 1) / 2;
                scratch.clear();
                scratch.push_str(prefix);
                scratch.push_str(&rest[..char_bounds[mid - 1]]);
                if factories.measure_text_width_uncached(&scratch, fmt) <= safe_w {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let cut = char_bounds[lo - 1];
            scratch.clear();
            scratch.push_str(prefix);
            scratch.push_str(&rest[..cut]);
            out.push((scratch.clone(), kind));
            rest = &rest[cut..];
            is_first = false;
        }
    }
    out
}

fn with_wrapped_markdown<R>(
    factories: &D2DFactories,
    md: String,
    fonts: &DashFonts,
    max_w: f32,
    privacy_mode: bool,
    f: impl FnOnce(&[(String, MdLineKind)]) -> R,
) -> R {
    let max_w_tenths = (max_w.max(120.0) * 10.0).round() as i32;
    WRAPPED_MD_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let hit = slot.as_ref().is_some_and(|c| {
            c.max_w_tenths == max_w_tenths
                && c.privacy_mode == privacy_mode
                && c.md == md
        });
        if !hit {
            let lines = build_wrapped_markdown(factories, &md, fonts, max_w, privacy_mode);
            *slot = Some(WrappedMdCache {
                md,
                max_w_tenths,
                privacy_mode,
                lines,
            });
        }
        f(&slot.as_ref().expect("wrapped markdown cached").lines)
    })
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
    theme_mode: ThemeMode,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let bw = (body.right - body.left).max(320.0);
    let bh = (body.bottom - body.top).max(260.0);

    let left_w = (bw * 0.516).floor().clamp(410.0, 520.0);
    let right_w = (bw - left_w - GUTTER).max(320.0);

    let left_rect = rect_f(body.left, body.top, left_w, bh);
    let right_rect = rect_f(left_rect.right + GUTTER, body.top, right_w, bh);

    draw_focus_card_studio(
        factories,
        rt,
        fonts,
        theme,
        left_rect,
        snapshot,
        privacy_mode,
        theme_mode,
        ui,
        hits,
    );

    draw_markdown_report_studio(
        factories,
        rt,
        fonts,
        theme,
        right_rect,
        snapshot,
        privacy_mode,
        ui,
        hits,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_focus_card_studio(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    theme_mode: ThemeMode,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    draw_card(rt, r, 10.0, theme);

    let cw = r.right - r.left;
    let pad = 16.0;
    let header_h = 40.0;

    // Header: Title + Scope Toggle + Theme Override Toggle
    draw_text(
        rt,
        "专注分享卡",
        &fonts.ui_section,
        rect_f(r.left + pad, r.top + 9.0, 82.0, 22.0),
        theme.text,
    );

    let theme_seg_w = if cw < 460.0 { 108.0 } else { 120.0 };
    let theme_seg_r = rect_f(r.right - pad - theme_seg_w, r.top + 9.0, theme_seg_w, 22.0);
    let theme_idx = match ui.card_theme_override {
        None => 0,
        Some(ThemeMode::Obsidian) => 1,
        Some(ThemeMode::Paper) => 2,
    };
    let theme_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        theme_seg_r,
        &["跟随", "深色", "浅色"],
        theme_idx,
        ui.mouse_dip,
    );
    if theme_segs.len() == 3 {
        hits.push(theme_segs[0], HitId::ShareCardTheme(None));
        hits.push(theme_segs[1], HitId::ShareCardTheme(Some(ThemeMode::Obsidian)));
        hits.push(theme_segs[2], HitId::ShareCardTheme(Some(ThemeMode::Paper)));
    }

    let scope_seg_w = 72.0;
    let scope_seg_r = rect_f(theme_seg_r.left - 8.0 - scope_seg_w, r.top + 9.0, scope_seg_w, 22.0);
    let scope_idx = match ui.card_scope {
        ReportScope::Daily => 0,
        ReportScope::Weekly => 1,
    };
    let scope_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        scope_seg_r,
        &["今日", "本周"],
        scope_idx,
        ui.mouse_dip,
    );
    if scope_segs.len() == 2 {
        hits.push(scope_segs[0], HitId::ShareCardScope(ReportScope::Daily));
        hits.push(scope_segs[1], HitId::ShareCardScope(ReportScope::Weekly));
    }

    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    // Bottom Export Action Bar (`h = 36`)
    let inner_w = cw - pad * 2.0;
    let action_h = 36.0;
    let action_y = r.bottom - 14.0 - action_h;

    let btn_gap = 8.0;
    let png_w = ((inner_w - btn_gap * 2.0) * 0.43).floor();
    let svg_w = ((inner_w - btn_gap * 2.0) * 0.32).floor();
    let json_w = (inner_w - btn_gap * 2.0 - png_w - svg_w).max(74.0);

    let png_r = rect_f(r.left + pad, action_y, png_w, action_h);
    let svg_r = rect_f(png_r.right + btn_gap, action_y, svg_w, action_h);
    let json_r = rect_f(svg_r.right + btn_gap, action_y, json_w, action_h);

    draw_primary_button(
        rt,
        fonts,
        theme,
        png_r,
        if png_w < 164.0 {
            "导出 3× PNG"
        } else {
            "保存高清 PNG (3×)"
        },
        ui.is_hovered(&png_r),
    );
    draw_secondary_button(
        rt,
        fonts,
        theme,
        svg_r,
        if svg_w < 118.0 {
            "导出 SVG"
        } else {
            "保存矢量 SVG"
        },
        ui.is_hovered(&svg_r),
    );
    draw_secondary_button(
        rt,
        fonts,
        theme,
        json_r,
        "导出 JSON",
        ui.is_hovered(&json_r),
    );
    hits.push(png_r, HitId::ShareExportPng);
    hits.push(svg_r, HitId::ShareExportSvg);
    hits.push(json_r, HitId::ShareExportJson);

    // Quiet single-line Privacy Status Caption (replaces bulky 58px warning box, giving +44 DIP gallery mat whitespace!)
    let status_h = 20.0;
    let status_y = action_y - 10.0 - status_h;
    let toggle_w = 56.0;
    let toggle_r = rect_f(r.right - pad - toggle_w, status_y, toggle_w, status_h);
    let toggle_hov = ui.is_hovered(&toggle_r);
    if toggle_hov {
        fill_round_rect(
            rt,
            toggle_r,
            4.0,
            if privacy_mode {
                theme.amber_soft
            } else {
                theme.hover
            },
        );
    }

    let dot_cx = r.left + pad + 5.0;
    let dot_cy = status_y + status_h * 0.5;
    let caption_x = r.left + pad + 15.0;
    let caption_w = (toggle_r.left - 8.0 - caption_x).max(80.0);

    if privacy_mode {
        fill_circle(rt, dot_cx, dot_cy, 3.0, theme.amber);
        draw_text(
            rt,
            "已脱敏：项目与标题已匿名（按 P 切换）",
            &fonts.ui_micro,
            rect_f(caption_x, status_y + 1.0, caption_w, 18.0),
            theme.amber_text,
        );
        draw_text(
            rt,
            "关闭脱敏",
            &fonts.ui_micro_center,
            toggle_r,
            if toggle_hov { theme.amber_text } else { theme.sub },
        );
    } else {
        stroke_circle(rt, dot_cx, dot_cy, 3.0, theme.muted, 1.1);
        draw_text(
            rt,
            "按 P 一键匿名脱敏后晒图",
            &fonts.ui_micro,
            rect_f(caption_x, status_y + 1.0, caption_w, 18.0),
            theme.muted,
        );
        draw_text(
            rt,
            "开启脱敏",
            &fonts.ui_micro_center,
            toggle_r,
            if toggle_hov { theme.accent } else { theme.sub },
        );
    }
    hits.push(toggle_r, HitId::TogglePrivacy);

    // Exhibition Stage (`y = header + 10 .. status_y - 8`) — +44 DIP calmer gallery mat breathing room!
    let stage_top = r.top + header_h + 10.0;
    let stage_h = (status_y - 8.0 - stage_top).max(160.0);
    let stage_r = rect_f(r.left + pad, stage_top, inner_w, stage_h);
    draw_inset_well(rt, stage_r, 8.0, theme);

    // Uniformly fit calibrated 456×304 (3:2) Focus Card inside the exhibition mat
    // (1.0× exact native at 1040×680; smoothly scaled with zero clipping down to 880×580!)
    let scale_x = ((inner_w - 22.0) / CARD_BASE_W).max(0.5);
    let scale_y = ((stage_h - 20.0) / CARD_BASE_H).max(0.5);
    let scale = scale_x.min(scale_y).min(1.0);
    let disp_w = CARD_BASE_W * scale;
    let disp_h = CARD_BASE_H * scale;
    let cx0 = (stage_r.left + (inner_w - disp_w) * 0.5).floor();
    let cy0 = (stage_r.top + (stage_h - disp_h) * 0.5).floor();

    // Soft ambient exhibition shadow under the framed 3:2 card
    fill_round_rect(
        rt,
        rect_f(cx0 + 2.0, cy0 + 5.0, disp_w, disp_h),
        12.0 * scale,
        ColorF::rgba(0, 0, 0, 0.24 * theme.shadow_alpha),
    );
    fill_round_rect(
        rt,
        rect_f(cx0, cy0 + 2.0, disp_w, disp_h),
        12.0 * scale,
        ColorF::rgba(0, 0, 0, 0.14 * theme.shadow_alpha),
    );

    let card_data = build_focus_card_data(snapshot, ui.card_scope, privacy_mode);
    let card_theme = theme_for(ui.card_theme_override.unwrap_or(theme_mode));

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
        let composed = Matrix3x2 {
            M11: prev.M11 * scale,
            M12: prev.M12 * scale,
            M21: prev.M21 * scale,
            M22: prev.M22 * scale,
            M31: prev.M31 + cx0 * prev.M11 + cy0 * prev.M21,
            M32: prev.M32 + cx0 * prev.M12 + cy0 * prev.M22,
        };
        rt.SetTransform(&composed);
        draw_share_focus_card_dash(
            factories,
            rt,
            fonts,
            card_theme,
            rect_f(0.0, 0.0, CARD_BASE_W, CARD_BASE_H),
            &card_data,
        );
        rt.SetTransform(&prev);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_markdown_report_studio(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    draw_card(rt, r, 10.0, theme);

    let cw = r.right - r.left;
    let pad = 16.0;
    let header_h = 40.0;

    // Header: Title + Scope (`今日|本周`) + Verbosity (`精简|详细`)
    draw_text(
        rt,
        "日报 / 周报草稿",
        &fonts.ui_section,
        rect_f(r.left + pad, r.top + 9.0, 114.0, 22.0),
        theme.text,
    );

    let verb_w = 72.0;
    let verb_r = rect_f(r.right - pad - verb_w, r.top + 9.0, verb_w, 22.0);
    let verb_idx = match ui.report_verbosity {
        ReportVerbosity::Compact => 0,
        ReportVerbosity::Detailed => 1,
    };
    let verb_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        verb_r,
        &["精简", "详细"],
        verb_idx,
        ui.mouse_dip,
    );
    if verb_segs.len() == 2 {
        hits.push(verb_segs[0], HitId::ReportVerbosityToggle(ReportVerbosity::Compact));
        hits.push(verb_segs[1], HitId::ReportVerbosityToggle(ReportVerbosity::Detailed));
    }

    let scope_w = 72.0;
    let scope_r = rect_f(verb_r.left - 6.0 - scope_w, r.top + 9.0, scope_w, 22.0);
    let scope_idx = match ui.report_scope {
        ReportScope::Daily => 0,
        ReportScope::Weekly => 1,
    };
    let scope_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        scope_r,
        &["今日", "本周"],
        scope_idx,
        ui.mouse_dip,
    );
    if scope_segs.len() == 2 {
        hits.push(scope_segs[0], HitId::ReportScopeToggle(ReportScope::Daily));
        hits.push(scope_segs[1], HitId::ReportScopeToggle(ReportScope::Weekly));
    }

    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    // Bottom Copy & Save Action Bar (`h = 36`)
    let inner_w = cw - pad * 2.0;
    let action_h = 36.0;
    let action_y = r.bottom - 14.0 - action_h;

    let save_w = 88.0;
    let copy_w = (inner_w - save_w - 8.0).max(150.0);
    let copy_r = rect_f(r.left + pad, action_y, copy_w, action_h);
    let save_r = rect_f(copy_r.right + 8.0, action_y, save_w, action_h);

    if ui.is_copied_flash_active() {
        fill_round_rect(rt, copy_r, 6.0, theme.accent_soft);
        stroke_round_rect(rt, copy_r, 6.0, theme.accent, 1.1);
        draw_text(
            rt,
            "✓ 已复制到剪贴板",
            &fonts.ui_reg_center,
            copy_r,
            theme.accent,
        );
    } else {
        let copy_lbl = match ui.report_scope {
            ReportScope::Daily => "复制 Markdown 日报 (Ctrl+C)",
            ReportScope::Weekly => "复制 Markdown 周报 (Ctrl+C)",
        };
        draw_primary_button(
            rt,
            fonts,
            theme,
            copy_r,
            copy_lbl,
            ui.is_hovered(&copy_r),
        );
    }
    draw_secondary_button(
        rt,
        fonts,
        theme,
        save_r,
        "保存 .md",
        ui.is_hovered(&save_r),
    );
    hits.push(copy_r, HitId::CopyMarkdown);
    hits.push(save_r, HitId::SaveMarkdown);

    // Scrollable Live Markdown Ledger Well
    let ledger_top = r.top + header_h + 10.0;
    let ledger_h = (action_y - 12.0 - ledger_top).max(120.0);
    let ledger_r = rect_f(r.left + pad, ledger_top, inner_w, ledger_h);
    draw_inset_well(rt, ledger_r, 7.0, theme);

    let mut redactor = Redactor::new(privacy_mode, snapshot.config.language);
    let md = generate_markdown_report(
        &snapshot.day,
        &snapshot.rhythm,
        ui.report_scope,
        ui.report_verbosity,
        &mut redactor,
        snapshot.config.language,
    );

    let text_pad_x = 14.0;
    let text_pad_y = 12.0;
    let vp = rect_f(
        ledger_r.left + text_pad_x,
        ledger_r.top + text_pad_y,
        (inner_w - text_pad_x * 2.0 - 8.0).max(120.0),
        (ledger_h - text_pad_y * 2.0).max(60.0),
    );
    let view_h = vp.bottom - vp.top;
    let line_h = 18.5;
    let content_h = with_wrapped_markdown(
        factories,
        md,
        fonts,
        vp.right - vp.left,
        privacy_mode,
        |wrapped| {
            let content_h = wrapped.len() as f32 * line_h;
            let max_scroll = (content_h - view_h).max(0.0);
            ui.report_scroll = ui.report_scroll.clamp(0.0, max_scroll);

            push_clip(rt, vp);
            for (idx, (line, kind)) in wrapped.iter().enumerate() {
                let ly = vp.top + idx as f32 * line_h - ui.report_scroll;
                if ly + line_h < vp.top || ly > vp.bottom {
                    continue;
                }
                if line.is_empty() {
                    continue;
                }
                let (fmt, col) = match kind {
                    MdLineKind::Heading => (&fonts.ui_reg_semi, theme.text),
                    MdLineKind::HeadingRedacted => (&fonts.ui_reg_semi, theme.amber_text),
                    MdLineKind::Redacted => (&fonts.mono_small, theme.amber_text),
                    MdLineKind::Highlight => (&fonts.mono_small, theme.accent),
                    MdLineKind::Quote => (&fonts.mono_small, theme.muted),
                    MdLineKind::Body => (&fonts.mono_small, theme.sub),
                };
                draw_text(
                    rt,
                    line,
                    fmt,
                    rect_f(vp.left, ly, vp.right - vp.left, line_h),
                    col,
                );
            }
            pop_clip(rt);
            content_h
        },
    );

    draw_scrollbar(
        rt,
        rect_f(ledger_r.right - 9.0, vp.top, 5.0, view_h),
        content_h,
        view_h,
        ui.report_scroll,
        theme,
    );
}

pub fn handle_click(
    hit: &HitId,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    theme_mode: ThemeMode,
    ui: &mut PanelUiState,
) -> PanelAction {
    match hit {
        HitId::ShareCardScope(scope) => {
            ui.card_scope = *scope;
            PanelAction::Redraw
        }
        HitId::ShareCardTheme(override_mode) => {
            ui.card_theme_override = *override_mode;
            PanelAction::Redraw
        }
        HitId::ShareExportPng => PanelAction::ExportCardPng {
            scope: ui.card_scope,
            theme: ui.card_theme_override.unwrap_or(theme_mode),
        },
        HitId::ShareExportSvg => PanelAction::ExportCardSvg {
            scope: ui.card_scope,
            theme: ui.card_theme_override.unwrap_or(theme_mode),
        },
        HitId::ShareExportJson => PanelAction::ExportDayJson,
        HitId::ReportScopeToggle(scope) => {
            ui.report_scope = *scope;
            ui.report_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::ReportVerbosityToggle(v) => {
            ui.report_verbosity = *v;
            ui.report_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::CopyMarkdown => {
            let mut redactor = Redactor::new(privacy_mode, snapshot.config.language);
            let md = generate_markdown_report(
                &snapshot.day,
                &snapshot.rhythm,
                ui.report_scope,
                ui.report_verbosity,
                &mut redactor,
                snapshot.config.language,
            );
            PanelAction::CopyMarkdown(md)
        }
        HitId::SaveMarkdown => {
            let mut redactor = Redactor::new(privacy_mode, snapshot.config.language);
            let md = generate_markdown_report(
                &snapshot.day,
                &snapshot.rhythm,
                ui.report_scope,
                ui.report_verbosity,
                &mut redactor,
                snapshot.config.language,
            );
            PanelAction::SaveMarkdown(md)
        }
        _ => PanelAction::None,
    }
}
