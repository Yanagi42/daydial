//! Headless offscreen WIC + Direct2D visual QA capture runner (`--capture <dir> --demo`).
//!
//! Produces ALL 10 deterministic verification screenshots from `docs/DESIGN.md` Section 6
//! plus the 6-state CPU-SDF Capsule contact sheet and standalone SVG/PNG Shareable Focus Cards
//! with ZERO visible GUI windows (100% safe on hidden desktops).

use std::io::Write as _;
use std::path::PathBuf;

use daydial_core::analytics::build_focus_card_data_with_rules;
use daydial_core::card_svg::render_focus_card_svg;
use daydial_core::demo::{build_demo_snapshot, default_demo_date};
use daydial_core::model::{DashboardSnapshot, DashboardTab, PeriodScope, ReportScope, ThemeMode};
use daydial_core::privacy::Redactor;
use daydial_ui::capsule::CapsuleRenderer;
use daydial_ui::d2d::{encode_bgra_png_wic, render_offscreen_png, D2DFactories, Fonts};
use daydial_ui::panel::popover::{POPOVER_H_DIP, POPOVER_W_DIP};
use daydial_ui::panel::{PanelView, DEFAULT_H_DIP, DEFAULT_W_DIP};
use daydial_ui::platform::enable_dpi_awareness;
use daydial_ui::widgets::SettingsCardMode;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

use crate::cli::{attach_console_if_needed, AppOptions};

pub fn run_capture(opts: &AppOptions) -> i32 {
    attach_console_if_needed();
    enable_dpi_awareness();

    let out_dir = opts
        .capture_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("captures"));
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!(
            "daydial --capture: failed to create {}: {e}",
            out_dir.display()
        );
        return 1;
    }

    let anchor = opts.date.unwrap_or_else(default_demo_date);
    let scale = opts.capture_scale.clamp(1.0, 3.0);
    let dpi = 96.0 * scale;
    let w_px = (DEFAULT_W_DIP * scale).round() as u32;
    let h_px = (DEFAULT_H_DIP * scale).round() as u32;
    let pop_w_px = (POPOVER_W_DIP * scale).round() as u32;
    let pop_h_px = (POPOVER_H_DIP * scale).round() as u32;

    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };

    let res = (|| -> windows::core::Result<()> {
        let factories = D2DFactories::new()?;
        let fonts = Fonts::new(&factories)?;
        fonts.prewarm(&factories)?;

        let snap_light = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        let snap_dark = build_demo_snapshot(anchor, ThemeMode::Obsidian, false);
        let snap_priv_light = build_demo_snapshot(anchor, ThemeMode::Paper, true);
        let snap_priv_dark = build_demo_snapshot(anchor, ThemeMode::Obsidian, true);
        let mut snap_empty = DashboardSnapshot::default();
        snap_empty.date = anchor.format("%Y-%m-%d").to_string();
        snap_empty.day.date = snap_empty.date.clone();
        snap_empty.config.theme = ThemeMode::Paper;

        let pb_date = snap_dark
            .rhythm
            .personal_best
            .as_ref()
            .map(|b| b.date.clone());
        let longest_idx = snap_light
            .day
            .timeline
            .iter()
            .enumerate()
            .filter(|(_, b)| !b.category.is_idle() && !b.state.is_away() && b.is_deep_focus)
            .max_by_key(|(_, b)| b.duration_secs)
            .map(|(i, _)| i);

        let capture_panel = |filename: &str,
                             pw: u32,
                             ph: u32,
                             shot_dpi: f32,
                             tab: DashboardTab,
                             theme: ThemeMode,
                             privacy: bool,
                             snap: &daydial_core::model::DashboardSnapshot,
                             toast: Option<&str>,
                             hover_tl: Option<usize>,
                             hover_hm: Option<&str>|
         -> windows::core::Result<()> {
            let mut view = PanelView::new(tab, theme, privacy);
            if let Some(t) = toast {
                view.set_capture_toast(t, privacy);
            }
            view.hovered_timeline_idx = hover_tl;
            view.hovered_heatmap_date = hover_hm.map(str::to_string);
            let s = (shot_dpi / 96.0).max(1.0);
            let w_dip = pw as f32 / s;
            let h_dip = ph as f32 / s;
            let path = out_dir.join(filename);
            render_offscreen_png(&factories, pw, ph, shot_dpi, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, w_dip, h_dip, snap);
            })?;
            println!("  [OK] {}", path.display());
            Ok(())
        };

        // 00: Primary 416×544 Tray Popover (Light, Dark, Privacy)
        for (fname, theme, privacy, snap) in [
            ("00-popover-light.png", ThemeMode::Paper, false, &snap_light),
            ("00-popover-dark.png", ThemeMode::Obsidian, false, &snap_dark),
            ("00-popover-privacy-light.png", ThemeMode::Paper, true, &snap_priv_light),
        ] {
            let mut pv = PanelView::new_popover(theme, privacy);
            let path = out_dir.join(fname);
            render_offscreen_png(&factories, pop_w_px, pop_h_px, dpi, &path, |rt| {
                pv.render_to_target(&factories, rt, &fonts, POPOVER_W_DIP, POPOVER_H_DIP, snap);
            })?;
            println!("  [OK] {}", path.display());
        }

        // 01: View 1 Today Light (scrubber pinned on longest deep block)
        capture_panel(
            "01-today-light.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Today,
            ThemeMode::Paper,
            false,
            &snap_light,
            None,
            longest_idx,
            None,
        )?;
        // 02: View 1 Today Dark
        capture_panel(
            "02-today-dark.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Today,
            ThemeMode::Obsidian,
            false,
            &snap_dark,
            None,
            None,
            None,
        )?;
        // 03: View 1 Privacy Active Light + persistent amber privacy toast
        capture_panel(
            "03-privacy-active-light.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Today,
            ThemeMode::Paper,
            true,
            &snap_priv_light,
            Some("已开启脱敏 · 面板与导出已匿名"),
            None,
            None,
        )?;
        // 04: View 2 Rhythm Dark (Personal Best hovered in Day Spotlight)
        capture_panel(
            "04-rhythm-dark.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Rhythm,
            ThemeMode::Obsidian,
            false,
            &snap_dark,
            None,
            None,
            pb_date.as_deref(),
        )?;
        // 05: View 2 Rhythm Light
        capture_panel(
            "05-rhythm-light.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Rhythm,
            ThemeMode::Paper,
            false,
            &snap_light,
            None,
            None,
            pb_date.as_deref(),
        )?;
        // 06: View 3 Projects & Rules Light
        capture_panel(
            "06-projects-rules-light.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Projects,
            ThemeMode::Paper,
            false,
            &snap_light,
            None,
            None,
            None,
        )?;
        // 07: View 4 Share & Reports Dark (Privacy ON)
        capture_panel(
            "07-share-reports-dark.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Share,
            ThemeMode::Obsidian,
            true,
            &snap_priv_dark,
            None,
            None,
            None,
        )?;
        // 08: Exported 3x Shareable Focus Card PNG + standalone Light/Dark SVGs
        let card_png_main = out_dir.join("08-share-card-exported.png");
        let card_png_priv = out_dir.join("share-card-privacy.png");
        PanelView::export_focus_card_png(
            &factories,
            &fonts,
            &snap_priv_dark,
            ReportScope::Daily,
            ThemeMode::Obsidian,
            true,
            card_png_main.clone(),
        )?;
        println!("  [OK] {}", card_png_main.display());
        PanelView::export_focus_card_png(
            &factories,
            &fonts,
            &snap_priv_light,
            ReportScope::Daily,
            ThemeMode::Paper,
            true,
            card_png_priv.clone(),
        )?;
        println!("  [OK] {}", card_png_priv.display());

        let mut card_data_priv = build_focus_card_data_with_rules(
            &snap_priv_dark.day,
            &snap_priv_dark.rhythm,
            &snap_priv_dark.rules,
            ReportScope::Daily,
            true,
        );
        let mut svg_redactor = Redactor::new(true, snap_priv_dark.config.language);
        card_data_priv = svg_redactor.redact_focus_card(&card_data_priv);
        let svg_light_path = out_dir.join("share-card-light.svg");
        let svg_dark_path = out_dir.join("share-card-dark.svg");
        let _ = std::fs::write(
            &svg_light_path,
            render_focus_card_svg(&card_data_priv, ThemeMode::Paper),
        );
        let _ = std::fs::write(
            &svg_dark_path,
            render_focus_card_svg(&card_data_priv, ThemeMode::Obsidian),
        );
        println!("  [OK] {}", svg_light_path.display());
        println!("  [OK] {}", svg_dark_path.display());

        // 09: 6-state CPU-SDF Micro Focus Capsule Contact Sheet (Light & Dark + Hover Card)
        let (sheet_w, sheet_h, sheet_bgra) = CapsuleRenderer::render_contact_sheet_bgra(144.0);
        let sheet_main = out_dir.join("09-capsule-states-sheet.png");
        let sheet_alias = out_dir.join("capsule-states.png");
        encode_bgra_png_wic(&sheet_main, sheet_w as u32, sheet_h as u32, &sheet_bgra)?;
        encode_bgra_png_wic(&sheet_alias, sheet_w as u32, sheet_h as u32, &sheet_bgra)?;
        println!("  [OK] {}", sheet_main.display());
        println!("  [OK] {}", sheet_alias.display());

        // 10: Minimum width 880x580 @ 100% DPI (96 DPI) edge-case audit
        capture_panel(
            "10-min-width-880.png",
            880,
            580,
            96.0,
            DashboardTab::Today,
            ThemeMode::Paper,
            true,
            &snap_priv_light,
            None,
            None,
            None,
        )?;
        // 11: View 3 Projects & Rules Dark
        capture_panel(
            "11-projects-rules-dark.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Projects,
            ThemeMode::Obsidian,
            false,
            &snap_dark,
            None,
            None,
            None,
        )?;
        // 12: View 4 Share & Reports Light
        capture_panel(
            "12-share-reports-light.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Share,
            ThemeMode::Paper,
            false,
            &snap_light,
            None,
            None,
            None,
        )?;
        // 13: Empty / First-Run State Light
        capture_panel(
            "13-empty-state-light.png",
            w_px,
            h_px,
            dpi,
            DashboardTab::Today,
            ThemeMode::Paper,
            false,
            &snap_empty,
            None,
            None,
            None,
        )?;
        // 14: View 1 Week Rollup Light (`日 | 周 | 月` Week scope + full 7-day stacked bars)
        {
            let full_week_end = anchor
                .checked_sub_days(chrono::Days::new(2))
                .unwrap_or(anchor);
            let snap_week_light = build_demo_snapshot(full_week_end, ThemeMode::Paper, false);
            let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
            view.ui.period_scope = PeriodScope::Week;
            let s = (dpi / 96.0).max(1.0);
            let w_dip = w_px as f32 / s;
            let h_dip = h_px as f32 / s;
            let path = out_dir.join("14-week-light.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, w_dip, h_dip, &snap_week_light);
            })?;
            println!("  [OK] {}", path.display());
        }
        // 15: View 3 Projects -> Floating Pill & Smart Nudges Settings Tab Light
        {
            let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            view.ui.settings_card_mode = SettingsCardMode::Capsule;
            let s = (dpi / 96.0).max(1.0);
            let w_dip = w_px as f32 / s;
            let h_dip = h_px as f32 / s;
            let path = out_dir.join("15-projects-capsule-light.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, w_dip, h_dip, &snap_light);
            })?;
            println!("  [OK] {}", path.display());
        }

        Ok(())
    })();

    if com_ok {
        unsafe {
            CoUninitialize();
        }
    }

    let _ = std::io::stdout().flush();
    match res {
        Ok(()) => {
            println!("DAYDIAL_CAPTURE_OK dir={}", out_dir.display());
            let _ = std::io::stdout().flush();
            0
        }
        Err(e) => {
            eprintln!("DAYDIAL_CAPTURE_FAIL: {e}");
            let _ = std::io::stderr().flush();
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capsule_contact_sheet_generates_valid_bgra_buffer() {
        let (w, h, bgra) = CapsuleRenderer::render_contact_sheet_bgra(144.0);
        assert!(w >= 1000 && h >= 700);
        assert_eq!(bgra.len(), (w * h * 4) as usize);
        assert!(bgra.iter().skip(3).step_by(4).any(|&a| a > 200));
    }
}
