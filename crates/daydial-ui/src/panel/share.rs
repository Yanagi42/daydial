//! View 4: Share & Reports — Live WYSIWYG Privacy-Safe 3:2 Shareable Focus Card Preview
//! (Light & Dark, 3× PNG & Vector SVG export), Live Privacy Redaction Audit Checklist,
//! and Live Scrollable Markdown Standup Report Preview with 1-Click Clipboard Copy.

use std::cell::RefCell;

use chrono::{Days, NaiveDate};
use daydial_core::model::{DashboardSnapshot, ReportScope, ReportVerbosity, ThemeMode};
use daydial_core::privacy::Redactor;
use daydial_core::report::generate_snapshot_report;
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
    draw_scrollbar, draw_secondary_button, draw_segmented_control, draw_share_focus_card_dash, tr,
    HitId, HitRegistry, PanelUiState,
};

const GUTTER: f32 = 12.0;
const CARD_BASE_W: f32 = 456.0;
const CARD_BASE_H: f32 = 304.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MdLineKind {
    Heading,
    HeadingRedacted,
    Redacted,
    Highlight,
    Quote,
    Body,
}

fn classify_md_line(line: &str, redaction_active: bool) -> MdLineKind {
    let trimmed = line.trim_start();
    if trimmed.starts_with("# ") || trimmed.starts_with("##") {
        if redaction_active
            && (trimmed.contains("已脱敏")
                || trimmed.contains("隐私脱敏")
                || trimmed.contains("已匿名")
                || trimmed.contains("Privacy Mode")
                || trimmed.contains("Redacted"))
        {
            return MdLineKind::HeadingRedacted;
        }
        return MdLineKind::Heading;
    }
    if trimmed.starts_with('>') {
        return MdLineKind::Quote;
    }
    if redaction_active
        && (trimmed.contains("项目 ")
            || trimmed.contains("Project ")
            || trimmed.contains("site-")
            || trimmed.contains("已脱敏")
            || trimmed.contains("隐私脱敏")
            || trimmed.contains("已匿名"))
    {
        return MdLineKind::Redacted;
    }
    if trimmed.contains("/100")
        || trimmed.contains("深度专注")
        || trimmed.contains("最长连续")
        || trimmed.contains("专注冲刺")
        || trimmed.contains("Deep Focus")
        || trimmed.contains("Longest")
        || trimmed.contains("Focus Sprints")
    {
        return MdLineKind::Highlight;
    }
    MdLineKind::Body
}

#[inline]
fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '%' | ':' | '+')
}

#[inline]
fn is_wrap_break_after(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '·' | '、' | '，' | '。' | '；' | ':' | '/' | '|' | ')' | ']' | '】' | ',' | '–'
        )
}

/// Finds a word- and token-boundary-aware UTF-8 cut index `<= max_cut` inside `rest`,
/// preventing mid-word splits such as `"4h 48m"` -> `"4" + "h 48m"`, `"VS Code"` -> `"VS C" + "ode"`,
/// or `"Figma"` -> `"Figm" + "a"`.
fn find_preferred_wrap_cut(rest: &str, max_cut: usize) -> usize {
    if max_cut >= rest.len() || max_cut == 0 {
        return max_cut.min(rest.len());
    }
    // Never split an ASCII word/number/duration token (`4h`, `48m`, `Code`, `Figma`, `2026-12-01`)
    let prev_ch = rest[..max_cut].chars().next_back();
    let next_ch = rest[max_cut..].chars().next();
    let min_soft = (max_cut as f32 * 0.35) as usize;

    // 1. If max_cut lands inside an ASCII word, back up to the start of that token first.
    let mut candidate = max_cut;
    if prev_ch.is_some_and(is_ascii_word_char) && next_ch.is_some_and(is_ascii_word_char) {
        let mut idx = max_cut;
        for (ci, ch) in rest[..max_cut].char_indices().rev() {
            if is_ascii_word_char(ch) {
                idx = ci;
            } else {
                break;
            }
        }
        if idx > 0 {
            // Also avoid stranding a bare opening bracket/quote right at line end
            let trimmed_idx = idx;
            // If backing up lands right after `"4h "` in `"4h 48m"`, prefer breaking cleanly at the space
            candidate = trimmed_idx;
        }
    }

    // 2. If candidate is already a clean boundary (after whitespace/punctuation or CJK transition), take it.
    let c_prev = rest[..candidate].chars().next_back();
    let c_next = rest[candidate..].chars().next();
    if candidate > 0
        && candidate < rest.len()
        && (c_prev.is_some_and(is_wrap_break_after)
            || c_next.is_some_and(char::is_whitespace)
            || !(c_prev.is_some_and(is_ascii_word_char) && c_next.is_some_and(is_ascii_word_char)))
    {
        return candidate;
    }

    // 3. Otherwise search backward within the soft window for a whitespace or separator boundary.
    for (ci, ch) in rest[..max_cut].char_indices().rev() {
        let after = ci + ch.len_utf8();
        if after < min_soft {
            break;
        }
        if is_wrap_break_after(ch) && after < rest.len() {
            return after;
        }
    }

    // Fallback: single unbroken token wider than line width -> use max_cut cleanly.
    max_cut
}

struct WrappedMdCache {
    md: String,
    max_w_tenths: i32,
    redaction_active: bool,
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
    redaction_active: bool,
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
        let kind = classify_md_line(raw, redaction_active);
        let fmt = match kind {
            MdLineKind::Heading | MdLineKind::HeadingRedacted => &fonts.ui_reg_semi,
            _ => &fonts.mono_small,
        };
        // Use uncached measurement so long markdown lines never pollute or thrash MeasureCache.
        if factories.measure_text_width_uncached(raw, fmt) <= safe_w {
            out.push((raw.to_string(), kind));
            continue;
        }

        // O(log L) binary-search + word-boundary wrap preserving continuation indentation.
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
            let max_cut = char_bounds[lo - 1];
            let cut = find_preferred_wrap_cut(rest, max_cut).max(char_bounds[0]);
            let piece = rest[..cut].trim_end_matches(' ');
            scratch.clear();
            scratch.push_str(prefix);
            scratch.push_str(if piece.is_empty() { &rest[..cut] } else { piece });
            out.push((scratch.clone(), kind));
            rest = rest[cut..].trim_start_matches(' ');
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
    redaction_active: bool,
    f: impl FnOnce(&[(String, MdLineKind)]) -> R,
) -> R {
    let max_w_tenths = (max_w.max(120.0) * 10.0).round() as i32;
    WRAPPED_MD_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let hit = slot.as_ref().is_some_and(|c| {
            c.max_w_tenths == max_w_tenths
                && c.redaction_active == redaction_active
                && c.md == md
        });
        if !hit {
            let lines = build_wrapped_markdown(factories, &md, fonts, max_w, redaction_active);
            *slot = Some(WrappedMdCache {
                md,
                max_w_tenths,
                redaction_active,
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

    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let pad = 16.0;
    let header_h = 40.0;

    // Header: Title + Scope Toggle + Theme Override Toggle
    draw_text(
        rt,
        tr(is_en, "专注分享卡", "Focus Card"),
        &fonts.ui_section,
        rect_f(r.left + pad, r.top + 9.0, 96.0, 22.0),
        theme.text,
    );

    let theme_seg_w = if is_en {
        if cw < 450.0 { 114.0 } else { 126.0 }
    } else if cw < 450.0 {
        102.0
    } else {
        116.0
    };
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
        if is_en {
            &["Auto", "Dark", "Light"]
        } else {
            &["跟随", "深色", "浅色"]
        },
        theme_idx,
        ui.mouse_dip,
    );
    if theme_segs.len() == 3 {
        hits.push(theme_segs[0], HitId::ShareCardTheme(None));
        hits.push(theme_segs[1], HitId::ShareCardTheme(Some(ThemeMode::Obsidian)));
        hits.push(theme_segs[2], HitId::ShareCardTheme(Some(ThemeMode::Paper)));
    }

    let scope_seg_w = if is_en {
        if cw < 450.0 { 122.0 } else { 134.0 }
    } else if cw < 450.0 {
        96.0
    } else {
        106.0
    };
    let scope_seg_r = rect_f(theme_seg_r.left - 6.0 - scope_seg_w, r.top + 9.0, scope_seg_w, 22.0);
    let scope_idx = match ui.card_scope {
        ReportScope::Daily => 0,
        ReportScope::Weekly => 1,
        ReportScope::Custom => 2,
    };
    let scope_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        scope_seg_r,
        if is_en {
            &["Daily", "Weekly", "Range"]
        } else {
            &["单日", "周报", "区间"]
        },
        scope_idx,
        ui.mouse_dip,
    );
    if scope_segs.len() == 3 {
        hits.push(scope_segs[0], HitId::ShareCardScope(ReportScope::Daily));
        hits.push(scope_segs[1], HitId::ShareCardScope(ReportScope::Weekly));
        hits.push(scope_segs[2], HitId::ShareCardScope(ReportScope::Custom));
    }

    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    let card_data = build_focus_card_data(snapshot, ui.card_scope, privacy_mode);
    let card_theme = theme_for(ui.card_theme_override.unwrap_or(theme_mode));

    // Bottom Export Action Bar (`h = 36`): PNG (3×) | SVG | JSON | CSV
    let inner_w = cw - pad * 2.0;
    let action_h = 36.0;
    let action_y = r.bottom - 14.0 - action_h;

    let btn_gap = 6.0;
    let png_w = ((inner_w - btn_gap * 3.0) * 0.35).floor().max(114.0);
    let rem_w = (inner_w - btn_gap * 3.0 - png_w).max(180.0);
    let svg_w = (rem_w * 0.34).floor();
    let json_w = (rem_w * 0.33).floor();
    let csv_w = (rem_w - svg_w - json_w).max(56.0);

    let png_r = rect_f(r.left + pad, action_y, png_w, action_h);
    let svg_r = rect_f(png_r.right + btn_gap, action_y, svg_w, action_h);
    let json_r = rect_f(svg_r.right + btn_gap, action_y, json_w, action_h);
    let csv_r = rect_f(json_r.right + btn_gap, action_y, csv_w, action_h);

    draw_primary_button(
        rt,
        fonts,
        theme,
        png_r,
        if png_w < 148.0 {
            "PNG (3×)"
        } else {
            tr(is_en, "保存 PNG (3×)", "Save PNG (3×)")
        },
        ui.is_hovered(&png_r),
    );
    draw_secondary_button(
        rt,
        fonts,
        theme,
        svg_r,
        if svg_w < 92.0 {
            "SVG"
        } else {
            tr(is_en, "导出 SVG", "Export SVG")
        },
        ui.is_hovered(&svg_r),
    );
    draw_secondary_button(
        rt,
        fonts,
        theme,
        json_r,
        if json_w < 96.0 {
            "JSON"
        } else {
            tr(is_en, "导出 JSON", "Export JSON")
        },
        ui.is_hovered(&json_r),
    );
    draw_secondary_button(
        rt,
        fonts,
        theme,
        csv_r,
        if csv_w < 92.0 {
            "CSV"
        } else {
            tr(is_en, "导出 CSV", "Export CSV")
        },
        ui.is_hovered(&csv_r),
    );
    hits.push(png_r, HitId::ShareExportPng);
    hits.push(svg_r, HitId::ShareExportSvg);
    hits.push(json_r, HitId::ShareExportJson);
    hits.push(csv_r, HitId::ShareExportCsv);

    // Quiet single-line Privacy Status Caption (distinguishes Global P vs Sensitive Project Lock)
    let status_h = 20.0;
    let status_y = action_y - 10.0 - status_h;
    let toggle_w = if is_en { 66.0 } else { 56.0 };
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
            tr(
                is_en,
                "已脱敏: 项目与标题已匿名(按 P 切换)",
                "Redacted: projects & titles masked (press P)",
            ),
            &fonts.ui_micro,
            rect_f(caption_x, status_y + 1.0, caption_w, 18.0),
            theme.amber_text,
        );
        draw_text(
            rt,
            tr(is_en, "关闭隐私模式", "Unredact"),
            &fonts.ui_micro_center,
            toggle_r,
            if toggle_hov { theme.amber_text } else { theme.sub },
        );
    } else if card_data.sensitive_redacted_count > 0 {
        fill_circle(rt, dot_cx, dot_cy, 3.0, theme.amber);
        let msg = if is_en {
            format!(
                "{} sensitive project(s) auto-masked (press P for all)",
                card_data.sensitive_redacted_count
            )
        } else {
            format!(
                "已自动匿名 {} 个敏感项目(按 P 切全局隐私模式)",
                card_data.sensitive_redacted_count
            )
        };
        draw_text(
            rt,
            &msg,
            &fonts.ui_micro,
            rect_f(caption_x, status_y + 1.0, caption_w, 18.0),
            theme.amber_text,
        );
        draw_text(
            rt,
            tr(is_en, "全局隐私模式", "Redact All"),
            &fonts.ui_micro_center,
            toggle_r,
            if toggle_hov { theme.accent } else { theme.sub },
        );
    } else {
        stroke_circle(rt, dot_cx, dot_cy, 3.0, theme.muted, 1.1);
        draw_text(
            rt,
            tr(is_en, "按 P 开启隐私模式后晒图", "Press P to anonymize projects & titles"),
            &fonts.ui_micro,
            rect_f(caption_x, status_y + 1.0, caption_w, 18.0),
            theme.muted,
        );
        draw_text(
            rt,
            tr(is_en, "开启隐私模式", "Redact"),
            &fonts.ui_micro_center,
            toggle_r,
            if toggle_hov { theme.accent } else { theme.sub },
        );
    }
    hits.push(toggle_r, HitId::TogglePrivacy);

    // Exhibition Stage (`y = header + 10 .. status_y - 8`)
    let stage_top = r.top + header_h + 10.0;
    let stage_h = (status_y - 8.0 - stage_top).max(160.0);
    let stage_r = rect_f(r.left + pad, stage_top, inner_w, stage_h);
    draw_inset_well(rt, stage_r, 8.0, theme);

    // Uniformly fit calibrated 456×304 (3:2) Focus Card inside the exhibition mat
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

    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let pad = 16.0;
    let header_h = 40.0;

    // Header: Title + Scope (`单日|周报|区间`) + Verbosity (`精简|详细`)
    let verb_w = if is_en { 118.0 } else { 74.0 };
    let verb_r = rect_f(r.right - pad - verb_w, r.top + 9.0, verb_w, 22.0);
    let scope_w = if is_en { 126.0 } else { 102.0 };
    let scope_r = rect_f(verb_r.left - 6.0 - scope_w, r.top + 9.0, scope_w, 22.0);
    let title_avail = (scope_r.left - 6.0 - (r.left + pad)).max(54.0);
    draw_text(
        rt,
        if is_en {
            if title_avail < 92.0 { "Draft" } else { "Report Draft" }
        } else if title_avail < 104.0 {
            "报告草稿"
        } else {
            "日报 / 区间草稿"
        },
        &fonts.ui_section,
        rect_f(r.left + pad, r.top + 9.0, title_avail, 22.0),
        theme.text,
    );

    let verb_idx = match ui.report_verbosity {
        ReportVerbosity::Compact => 0,
        ReportVerbosity::Detailed => 1,
    };
    let verb_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        verb_r,
        if is_en {
            &["Compact", "Detailed"]
        } else {
            &["精简", "详细"]
        },
        verb_idx,
        ui.mouse_dip,
    );
    if verb_segs.len() == 2 {
        hits.push(verb_segs[0], HitId::ReportVerbosityToggle(ReportVerbosity::Compact));
        hits.push(verb_segs[1], HitId::ReportVerbosityToggle(ReportVerbosity::Detailed));
    }

    let scope_idx = match ui.report_scope {
        ReportScope::Daily => 0,
        ReportScope::Weekly => 1,
        ReportScope::Custom => 2,
    };
    let scope_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        scope_r,
        if is_en {
            &["Daily", "Weekly", "Range"]
        } else {
            &["单日", "周报", "区间"]
        },
        scope_idx,
        ui.mouse_dip,
    );
    if scope_segs.len() == 3 {
        hits.push(scope_segs[0], HitId::ReportScopeToggle(ReportScope::Daily));
        hits.push(scope_segs[1], HitId::ReportScopeToggle(ReportScope::Weekly));
        hits.push(scope_segs[2], HitId::ReportScopeToggle(ReportScope::Custom));
    }

    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    // Bottom Copy & Save Action Bar (`h = 36`)
    let inner_w = cw - pad * 2.0;
    let action_h = 36.0;
    let action_y = r.bottom - 14.0 - action_h;

    let save_w = 86.0;
    let copy_w = (inner_w - save_w - 8.0).max(140.0);
    let copy_r = rect_f(r.left + pad, action_y, copy_w, action_h);
    let save_r = rect_f(copy_r.right + 8.0, action_y, save_w, action_h);

    if ui.is_copied_flash_active() {
        fill_round_rect(rt, copy_r, 6.0, theme.accent_soft);
        stroke_round_rect(rt, copy_r, 6.0, theme.accent, 1.1);
        draw_text(
            rt,
            tr(is_en, "✓ 已复制到剪贴板", "✓ Copied to Clipboard"),
            &fonts.ui_reg_center,
            copy_r,
            theme.accent,
        );
    } else {
        let copy_lbl = match ui.report_scope {
            ReportScope::Daily => tr(
                is_en,
                "复制 Markdown 日报 (Ctrl+C)",
                "Copy Daily Markdown (Ctrl+C)",
            ),
            ReportScope::Weekly => tr(
                is_en,
                "复制 Markdown 周报 (Ctrl+C)",
                "Copy Weekly Markdown (Ctrl+C)",
            ),
            ReportScope::Custom => tr(
                is_en,
                "复制区间 Markdown (Ctrl+C)",
                "Copy Range Markdown (Ctrl+C)",
            ),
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
        tr(is_en, "保存 .md", "Save .md"),
        ui.is_hovered(&save_r),
    );
    hits.push(copy_r, HitId::CopyMarkdown);
    hits.push(save_r, HitId::SaveMarkdown);

    // Scrollable Live Markdown Ledger Well
    let ledger_top = r.top + header_h + 10.0;
    let ledger_h = (action_y - 12.0 - ledger_top).max(120.0);
    let ledger_r = rect_f(r.left + pad, ledger_top, inner_w, ledger_h);
    draw_inset_well(rt, ledger_r, 7.0, theme);

    let mut redactor =
        Redactor::for_export(privacy_mode, snapshot.config.language, &snapshot.rules);
    let redaction_active = redactor.has_active_redaction();
    let md = generate_snapshot_report(
        snapshot,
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
        redaction_active,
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

fn default_custom_range_pair(snapshot: &DashboardSnapshot, ui: &mut PanelUiState) -> (String, String) {
    let end = ui
        .custom_range_end
        .clone()
        .unwrap_or_else(|| snapshot.date.clone());
    let start = ui.custom_range_start.clone().unwrap_or_else(|| {
        NaiveDate::parse_from_str(&end, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.checked_sub_days(Days::new(13)))
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| end.clone())
    });
    ui.custom_range_start = Some(start.clone());
    ui.custom_range_end = Some(end.clone());
    (start, end)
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
            if *scope == ReportScope::Custom && snapshot.period_custom.is_none() {
                let (start, end) = default_custom_range_pair(snapshot, ui);
                return PanelAction::LoadCustomRange { start, end };
            }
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
        HitId::ShareExportJson => PanelAction::ExportDayJson(ui.card_scope),
        HitId::ShareExportCsv => PanelAction::ExportCsv(ui.card_scope),
        HitId::ReportScopeToggle(scope) => {
            ui.report_scope = *scope;
            ui.report_scroll = 0.0;
            if *scope == ReportScope::Custom && snapshot.period_custom.is_none() {
                let (start, end) = default_custom_range_pair(snapshot, ui);
                return PanelAction::LoadCustomRange { start, end };
            }
            PanelAction::Redraw
        }
        HitId::ReportVerbosityToggle(v) => {
            ui.report_verbosity = *v;
            ui.report_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::CopyMarkdown => {
            let mut redactor =
                Redactor::for_export(privacy_mode, snapshot.config.language, &snapshot.rules);
            let md = generate_snapshot_report(
                snapshot,
                ui.report_scope,
                ui.report_verbosity,
                &mut redactor,
                snapshot.config.language,
            );
            PanelAction::CopyMarkdown(md)
        }
        HitId::SaveMarkdown => {
            let mut redactor =
                Redactor::for_export(privacy_mode, snapshot.config.language, &snapshot.rules);
            let md = generate_snapshot_report(
                snapshot,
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

#[cfg(test)]
mod tests {
    use super::*;
    use daydial_core::demo::{build_demo_snapshot, default_demo_date};

    #[test]
    fn classify_md_line_highlights_h1_headings_and_privacy_tags() {
        assert_eq!(
            classify_md_line("# 专注周报 · 2026-11-30 – 2026-12-01 [隐私脱敏]", true),
            MdLineKind::HeadingRedacted
        );
        assert_eq!(
            classify_md_line("# 专注周报 · 2026-11-30 – 2026-12-01", false),
            MdLineKind::Heading
        );
        assert_eq!(
            classify_md_line("## 专注日报 · 2026-12-01 (已脱敏)", true),
            MdLineKind::HeadingRedacted
        );
        assert_eq!(
            classify_md_line("- **项目 A**: 2h 30m", true),
            MdLineKind::Redacted
        );
    }

    #[test]
    fn word_boundary_wrap_never_splits_durations_or_app_names() {
        let s1 = "- **VS Code** 专注 4h 48m · Figma 设计评审";
        // Cut right inside "4h" (`4` | `h`) -> must back up before "4h"
        let idx_inside_4h = s1.find("4h").unwrap() + 1;
        let cut1 = find_preferred_wrap_cut(s1, idx_inside_4h);
        assert!(!s1[..cut1].ends_with('4'), "must not split `4h`: left=`{}`", &s1[..cut1]);

        // Cut right inside "Code" (`VS C` | `ode`) -> must back up before "Code"
        let idx_inside_code = s1.find("Code").unwrap() + 1;
        let cut2 = find_preferred_wrap_cut(s1, idx_inside_code);
        assert!(!s1[..cut2].ends_with("VS C"), "must not split `Code`: left=`{}`", &s1[..cut2]);

        // Cut right inside "Figma" (`Figm` | `a`) -> must back up before "Figma"
        let idx_inside_figma = s1.find("Figma").unwrap() + 4;
        let cut3 = find_preferred_wrap_cut(s1, idx_inside_figma);
        assert!(!s1[..cut3].ends_with("Figm"), "must not split `Figma`: left=`{}`", &s1[..cut3]);
    }

    #[test]
    fn share_copy_markdown_redacts_sensitive_project_even_when_global_privacy_off() {
        let snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let mut ui = PanelUiState::default();
        match handle_click(&HitId::CopyMarkdown, &snap, false, ThemeMode::Paper, &mut ui) {
            PanelAction::CopyMarkdown(md) => {
                assert!(
                    !md.contains("Q4-架构设计"),
                    "sensitive project must be redacted in exported Markdown even with global P OFF: {md}"
                );
                assert!(
                    md.contains("daydial-rs"),
                    "non-sensitive project must remain plaintext when global P is OFF"
                );
            }
            other => panic!("expected CopyMarkdown, got {other:?}"),
        }
        assert_eq!(
            handle_click(&HitId::ShareExportCsv, &snap, false, ThemeMode::Paper, &mut ui),
            PanelAction::ExportCsv(ReportScope::Daily)
        );

        // Regression (#20.2): Left-column JSON & CSV buttons must track `ui.card_scope`
        // independently of the right-column draft's `ui.report_scope`.
        ui.card_scope = ReportScope::Weekly;
        ui.report_scope = ReportScope::Daily;
        assert_eq!(
            handle_click(&HitId::ShareExportJson, &snap, false, ThemeMode::Paper, &mut ui),
            PanelAction::ExportDayJson(ReportScope::Weekly)
        );
        assert_eq!(
            handle_click(&HitId::ShareExportCsv, &snap, false, ThemeMode::Paper, &mut ui),
            PanelAction::ExportCsv(ReportScope::Weekly)
        );
    }
}
