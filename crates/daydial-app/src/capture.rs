//! Headless offscreen WIC + Direct2D visual QA capture runner (`--capture <dir> --demo`).
//!
//! Produces ALL 10 deterministic verification screenshots from `docs/DESIGN.md` Section 6
//! plus the 6-state CPU-SDF Capsule contact sheet and standalone SVG/PNG Shareable Focus Cards
//! with ZERO visible GUI windows (100% safe on hidden desktops).

use std::io::Write as _;
use std::path::PathBuf;

use daydial_core::analytics::build_focus_card_data_with_rules_in_lang;
use daydial_core::card_svg::render_focus_card_svg;
use daydial_core::demo::{
    build_demo_project_dossier_with_rules, build_demo_range_summary, build_demo_snapshot,
    build_demo_snapshot_with_rules, default_demo_date,
};
use daydial_core::model::{
    Category, DaemonRuntimeState, DashboardSnapshot, DashboardTab, FocusGroup, FocusTimerPhase,
    LanguageMode, MatchRule, PeriodScope, ReportScope, RuleSelector, ThemeMode,
};
use daydial_core::privacy::Redactor;
use daydial_ui::capsule::CapsuleRenderer;
use daydial_ui::d2d::{encode_bgra_png_wic, render_offscreen_png, rect_f, D2DFactories, Fonts};
use daydial_ui::panel::popover::{POPOVER_H_DIP, POPOVER_W_DIP};
use daydial_ui::panel::{PanelView, DEFAULT_H_DIP, DEFAULT_W_DIP};
use daydial_ui::platform::enable_dpi_awareness;
use daydial_ui::widgets::{
    CategoryPickerState, CategoryPickerTarget, ProjectsRightMode,
    SettingsCardMode, SettingsSubpage,
};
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
        let cap_lang = opts.lang.unwrap_or(LanguageMode::Zh);
        let is_en = cap_lang.is_en();
        let factories = D2DFactories::new()?;
        let fonts = Fonts::new_for_lang(&factories, is_en)?;
        fonts.prewarm(&factories)?;
        let mut snap_light = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        snap_light.config.language = cap_lang;
        let mut snap_dark = build_demo_snapshot(anchor, ThemeMode::Obsidian, false);
        snap_dark.config.language = cap_lang;
        let mut snap_priv_light = build_demo_snapshot(anchor, ThemeMode::Paper, true);
        snap_priv_light.config.language = cap_lang;
        let mut snap_priv_dark = build_demo_snapshot(anchor, ThemeMode::Obsidian, true);
        snap_priv_dark.config.language = cap_lang;
        let mut snap_empty = DashboardSnapshot::default();
        snap_empty.date = anchor.format("%Y-%m-%d").to_string();
        snap_empty.day.date = snap_empty.date.clone();
        snap_empty.config.theme = ThemeMode::Paper;
        snap_empty.config.language = cap_lang;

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
            Some(if is_en {
                "Redaction ON · UI & exports anonymized"
            } else {
                "已开启脱敏 · 面板与导出已匿名"
            }),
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

        let mut card_data_priv = build_focus_card_data_with_rules_in_lang(
            &snap_priv_dark.day,
            &snap_priv_dark.rhythm,
            &snap_priv_dark.rules,
            ReportScope::Daily,
            true,
            cap_lang,
        );
        let mut svg_redactor = Redactor::for_export(
            true,
            snap_priv_dark.config.language,
            &snap_priv_dark.rules,
        );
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
            let mut snap_week_light = build_demo_snapshot(full_week_end, ThemeMode::Paper, false);
            snap_week_light.config.language = cap_lang;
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
        // Minimum-size layout checks, including overflow in the ignored app list.
        for advanced in [false, true] {
            let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            view.ui.settings_subpage = if advanced {
                SettingsSubpage::RulesStudio
            } else {
                SettingsSubpage::Main
            };
            let path = out_dir.join(if advanced { "17-min-rules.png" } else { "16-min-settings.png" });
            let mut sample = snap_light.clone();
            sample.rules.ignore_apps.extend((0..16).map(|i| format!("sample-{i}.exe")));
            render_offscreen_png(&factories, 840, 540, 96.0, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, 840.0, 540.0, &sample);
            })?;
            println!("  [OK] {}", path.display());
        }
        for (tab, name) in [
            (DashboardTab::Today, "18-min-day.png"),
            (DashboardTab::Rhythm, "19-min-rhythm.png"),
            (DashboardTab::Share, "20-min-weekly-share.png"),
        ] {
            let mut view = PanelView::new(tab, ThemeMode::Paper, true);
            view.ui.card_scope = ReportScope::Weekly;
            view.ui.report_scope = ReportScope::Weekly;
            let path = out_dir.join(name);
            render_offscreen_png(&factories, 840, 540, 96.0, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, 840.0, 540.0, &snap_light);
            })?;
            println!("  [OK] {}", path.display());
        }
        {
            let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            view.ui.settings_subpage = SettingsSubpage::RulesStudio;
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

        // Wave 2 visual QA captures (21..26): pinned scrubber above track, custom range,
        // project dossier modal, running focus timer, scrolled preferences & 840x540 dossier.
        let s_main = (dpi / 96.0).max(1.0);
        let w_dip_main = w_px as f32 / s_main;
        let h_dip_main = h_px as f32 / s_main;

        // 21: Pinned timeline scrubber (rendered ABOVE track, zero occlusion of cards below)
        {
            let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
            view.ui.pinned_timeline_idx = longest_idx;
            let path = out_dir.join("21-today-pinned-scrubber.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, w_dip_main, h_dip_main, &snap_light);
            })?;
            println!("  [OK] {}", path.display());
        }

        // 22: Custom 14-day range rollup (`PeriodScope::Custom`)
        {
            let mut snap_custom = snap_light.clone();
            let start_d = anchor - chrono::Duration::days(13);
            snap_custom.period_custom = Some(build_demo_range_summary(
                start_d,
                anchor,
                &snap_custom.rules,
            ));
            let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
            view.ui.period_scope = PeriodScope::Custom;
            view.ui.custom_range_start = Some(start_d.format("%Y-%m-%d").to_string());
            view.ui.custom_range_end = Some(anchor.format("%Y-%m-%d").to_string());
            let path = out_dir.join("22-today-custom-range.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, w_dip_main, h_dip_main, &snap_custom);
            })?;
            println!("  [OK] {}", path.display());
        }

        // 23: Single-Project Cross-Day Dossier Modal (Light, 1040×680)
        {
            let dossier =
                build_demo_project_dossier_with_rules("Q4-架构设计", anchor, 30, &snap_light.rules);
            let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
            view.ui.dossier_open = true;
            view.ui.dossier_project = "Q4-架构设计".to_string();
            view.ui.dossier_window_days = 30;
            view.ui.dossier_data = Some(dossier);
            let path = out_dir.join("23-project-dossier-light.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, w_dip_main, h_dip_main, &snap_light);
            })?;
            println!("  [OK] {}", path.display());
        }

        // 24: Today with active daemon focus countdown in Hero header
        {
            let mut snap_focus = snap_light.clone();
            snap_focus.daemon_runtime = Some(DaemonRuntimeState {
                timer_phase: FocusTimerPhase::Focusing,
                timer_remaining_secs: 1125,
                timer_total_secs: 1500,
                timer_distractions: 1,
                updated_at: chrono::Local::now().timestamp(),
                ..DaemonRuntimeState::default()
            });
            let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
            let path = out_dir.join("24-today-focus-running.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, w_dip_main, h_dip_main, &snap_focus);
            })?;
            println!("  [OK] {}", path.display());
        }

        // 25: Scrollable Preferences showing Global Hotkeys, Ignored Apps, Retention & Backup
        {
            let mut snap_pref = snap_light.clone();
            snap_pref.config.hotkeys.enabled = true;
            snap_pref.config.collector.retention_days = 180;
            snap_pref.rules.ignore_apps.push("WeChat.exe".into());
            snap_pref.daemon_runtime = Some(DaemonRuntimeState {
                hotkey_warning: Some(
                    if is_en {
                        "Ctrl+Alt+P is already in use by another app"
                    } else {
                        "Ctrl+Alt+P 已被其他应用占用"
                    }
                    .into(),
                ),
                ..DaemonRuntimeState::default()
            });
            let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            view.ui.settings_subpage = SettingsSubpage::Main;
            view.ui.preferences_scroll = 260.0;
            let path = out_dir.join("25-preferences-scrolled-light.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, w_dip_main, h_dip_main, &snap_pref);
            })?;
            println!("  [OK] {}", path.display());
        }

        // 26: Minimum 840×540 Project Dossier Modal edge-case check
        {
            let dossier =
                build_demo_project_dossier_with_rules("daydial-rs", anchor, 30, &snap_light.rules);
            let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
            view.ui.dossier_open = true;
            view.ui.dossier_project = "daydial-rs".to_string();
            view.ui.dossier_window_days = 30;
            view.ui.dossier_data = Some(dossier);
            let path = out_dir.join("26-min-840-dossier.png");
            render_offscreen_png(&factories, 840, 540, 96.0, &path, |rt| {
                view.render_to_target(&factories, rt, &fonts, 840.0, 540.0, &snap_light);
            })?;
            println!("  [OK] {}", path.display());
        }

        // Wave 3 (v0.4.2) visual QA captures (27..32): FocusGroups Studio (Light/Dark/840x540)
        // and 84px Folder Rules Studio Drawer + Privacy Mode path redaction.
        {
            let app_sel = |exe: &str| RuleSelector {
                match_app: vec![exe.to_string()],
                ..RuleSelector::default()
            };
            let web_sel = |dom: &str| RuleSelector {
                match_app: vec!["@browser".to_string()],
                match_domain: vec![dom.to_string()],
                ..RuleSelector::default()
            };
            let mut fg_rules = snap_light.rules.clone();
            fg_rules.focus_groups = vec![
                FocusGroup {
                    id: "fg-a104c81e".into(),
                    name: if is_en {
                        "Design & Engineering".into()
                    } else {
                        "全栈设计与实现".into()
                    },
                    enabled: true,
                    members: vec![
                        app_sel("Figma.exe"),
                        app_sel("Obsidian.exe"),
                        app_sel("Code.exe"),
                        web_sel("figma.com"),
                        web_sel("learn.microsoft.com"),
                        RuleSelector {
                            match_path: vec!["D:\\Work\\daydial-tools".into()],
                            ..RuleSelector::default()
                        },
                    ],
                },
                FocusGroup {
                    id: "fg-72be9104".into(),
                    name: if is_en {
                        "Writing & Research".into()
                    } else {
                        "写作调研".into()
                    },
                    enabled: true,
                    members: vec![
                        app_sel("Obsidian.exe"),
                        app_sel("Zotero.exe"),
                        web_sel("scholar.google.com"),
                        web_sel("arxiv.org"),
                        web_sel("cnki.net"),
                        web_sel("chatgpt.com"),
                    ],
                },
            ];
            fg_rules.rules.insert(
                0,
                MatchRule {
                    id: "user-rule-9c41ef02".into(),
                    priority: 1000,
                    enabled: true,
                    builtin: false,
                    match_app: vec![],
                    match_domain: vec![],
                    match_title_contains: vec![],
                    match_path: vec!["D:\\SteamLibrary\\steamapps\\common".into()],
                    exclude_app: vec![],
                    exclude_domain: vec![],
                    exclude_title_contains: vec![],
                    exclude_path: vec![],
                    assign_category: Category::MediaMeeting,
                    category_id: Some("media_meeting".into()),
                    assign_project: None,
                    mark_distraction: Some(true),
                },
            );
            fg_rules.rules.insert(
                0,
                MatchRule {
                    id: "user-rule-3f801a5b".into(),
                    priority: 1200,
                    enabled: true,
                    builtin: false,
                    match_app: vec!["python.exe".into()],
                    match_domain: vec![],
                    match_title_contains: vec![],
                    match_path: vec!["D:\\Work\\daydial-rs".into()],
                    exclude_app: vec![],
                    exclude_domain: vec![],
                    exclude_title_contains: vec![],
                    exclude_path: vec![],
                    assign_category: Category::Engineering,
                    category_id: Some("engineering".into()),
                    assign_project: Some("daydial-rs".into()),
                    mark_distraction: Some(false),
                },
            );

            let mut snap_fg_light =
                build_demo_snapshot_with_rules(anchor, ThemeMode::Paper, false, fg_rules.clone());
            snap_fg_light.config.language = cap_lang;
            snap_fg_light.app_paths.insert(
                "obsidian.exe".into(),
                "C:\\Users\\demo\\scoop\\apps\\obsidian\\current\\Obsidian.exe".into(),
            );
            snap_fg_light.app_paths.insert(
                "code.exe".into(),
                "D:\\Tools\\Microsoft VS Code\\Code.exe".into(),
            );

            let mut snap_fg_dark =
                build_demo_snapshot_with_rules(anchor, ThemeMode::Obsidian, false, fg_rules);
            snap_fg_dark.config.language = cap_lang;
            snap_fg_dark.app_paths = snap_fg_light.app_paths.clone();

            // 27: FocusGroups Studio (Paper Light)
            let mut v_fg_l = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            v_fg_l.ui.settings_subpage = SettingsSubpage::FocusGroups;
            let p27 = out_dir.join("27-focus-groups-light.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &p27, |rt| {
                v_fg_l.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    w_dip_main,
                    h_dip_main,
                    &snap_fg_light,
                );
            })?;
            println!("  [OK] {}", p27.display());

            // 28: FocusGroups Studio (Obsidian Dark)
            let mut v_fg_d = PanelView::new(DashboardTab::Projects, ThemeMode::Obsidian, false);
            v_fg_d.ui.settings_subpage = SettingsSubpage::FocusGroups;
            v_fg_d.ui.selected_focus_group_id = Some("fg-72be9104".into());
            let p28 = out_dir.join("28-focus-groups-dark.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &p28, |rt| {
                v_fg_d.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    w_dip_main,
                    h_dip_main,
                    &snap_fg_dark,
                );
            })?;
            println!("  [OK] {}", p28.display());

            // 29: Rules Studio with 84px Folder Drawer Open + Folder Icons (Paper Light)
            let mut v_rl_l = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            v_rl_l.ui.settings_subpage = SettingsSubpage::RulesStudio;
            v_rl_l.ui.projects_right_mode = ProjectsRightMode::Rules;
            v_rl_l.ui.rule_editor_open = true;
            v_rl_l.ui.rule_editor_pattern = "dir:\"D:\\Work\\daydial-rs\" python.exe".into();
            v_rl_l.ui.rule_editor_project = "daydial-rs".into();
            let p29 = out_dir.join("29-rules-folder-drawer-light.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &p29, |rt| {
                v_rl_l.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    w_dip_main,
                    h_dip_main,
                    &snap_fg_light,
                );
            })?;
            println!("  [OK] {}", p29.display());

            // 30: Rules Studio with 84px Folder Drawer Open + Folder Icons (Obsidian Dark)
            let mut v_rl_d = PanelView::new(DashboardTab::Projects, ThemeMode::Obsidian, false);
            v_rl_d.ui.settings_subpage = SettingsSubpage::RulesStudio;
            v_rl_d.ui.projects_right_mode = ProjectsRightMode::Rules;
            v_rl_d.ui.rule_editor_open = true;
            v_rl_d.ui.rule_editor_pattern =
                "dir:C:\\Program Files\\WindowsApps\\Claude_*_pzs8sxrjxfjjc".into();
            let p30 = out_dir.join("30-rules-folder-drawer-dark.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &p30, |rt| {
                v_rl_d.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    w_dip_main,
                    h_dip_main,
                    &snap_fg_dark,
                );
            })?;
            println!("  [OK] {}", p30.display());

            // 31: Minimum 840×540 FocusGroups Studio responsive check
            let mut v_fg_min = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            v_fg_min.ui.settings_subpage = SettingsSubpage::FocusGroups;
            let p31 = out_dir.join("31-min-840-focus-groups.png");
            render_offscreen_png(&factories, 840, 540, 96.0, &p31, |rt| {
                v_fg_min.render_to_target(&factories, rt, &fonts, 840.0, 540.0, &snap_fg_light);
            })?;
            println!("  [OK] {}", p31.display());

            // 32: Privacy Mode (`P`) redaction check on RulesStudio with folder rules
            let mut v_rl_priv = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, true);
            v_rl_priv.ui.settings_subpage = SettingsSubpage::RulesStudio;
            v_rl_priv.ui.projects_right_mode = ProjectsRightMode::Rules;
            let p32 = out_dir.join("32-rules-folder-privacy.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &p32, |rt| {
                v_rl_priv.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    w_dip_main,
                    h_dip_main,
                    &snap_fg_light,
                );
            })?;
            println!("  [OK] {}", p32.display());

            // Wave 4 (Zero-Code Batch Folder Classification UX) visual QA captures (33..37):
            // 1-click detected libraries (`Steam 游戏库` -> `游戏与娱乐`, `D:\Games`, `Scoop 软件库`, `D:\Tools`),
            // active folder rules with matched app counts & level chips, 840x540 min-width, P-mode,
            // and in-place Today Category Picker Scope Bar (`[仅 VS Code]` vs `[上级 D:\Tools]`).
            let mut folder_ux_rules = snap_light.rules.clone();
            folder_ux_rules.rules.push(MatchRule {
                id: "user-rule-7c210e44".into(),
                priority: 1000,
                enabled: true,
                builtin: false,
                match_path: vec!["D:\\Epic Games".into()],
                assign_category: Category::Uncategorized,
                category_id: Some("games_play".into()),
                mark_distraction: Some(true),
                ..MatchRule::default()
            });
            folder_ux_rules.rules.push(MatchRule {
                id: "user-rule-3f801a5b".into(),
                priority: 1200,
                enabled: true,
                builtin: false,
                match_app: vec!["python.exe".into()],
                match_path: vec!["D:\\Work\\daydial-rs".into()],
                assign_category: Category::Engineering,
                category_id: Some("engineering".into()),
                assign_project: Some("daydial-rs".into()),
                mark_distraction: Some(false),
                ..MatchRule::default()
            });

            let mut snap_fux_light = build_demo_snapshot_with_rules(
                anchor,
                ThemeMode::Paper,
                false,
                folder_ux_rules.clone(),
            );
            snap_fux_light.config.language = cap_lang;
            let mut snap_fux_dark = build_demo_snapshot_with_rules(
                anchor,
                ThemeMode::Obsidian,
                false,
                folder_ux_rules.clone(),
            );
            snap_fux_dark.config.language = cap_lang;
            let mut snap_fux_priv =
                build_demo_snapshot_with_rules(anchor, ThemeMode::Paper, true, folder_ux_rules);
            snap_fux_priv.config.language = cap_lang;

            // 33: Zero-Code Folders Studio (Paper Light — unconfigured Steam Library 1-click CTA + active folder rules)
            let mut v_fux_l = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            v_fux_l.ui.settings_subpage = SettingsSubpage::RulesStudio;
            v_fux_l.ui.projects_right_mode = ProjectsRightMode::Folders;
            let p33 = out_dir.join("33-folders-studio-light.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &p33, |rt| {
                v_fux_l.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    w_dip_main,
                    h_dip_main,
                    &snap_fux_light,
                );
            })?;
            println!("  [OK] {}", p33.display());

            // 34: Zero-Code Folders Studio (Obsidian Dark)
            let mut v_fux_d = PanelView::new(DashboardTab::Projects, ThemeMode::Obsidian, false);
            v_fux_d.ui.settings_subpage = SettingsSubpage::RulesStudio;
            v_fux_d.ui.projects_right_mode = ProjectsRightMode::Folders;
            let p34 = out_dir.join("34-folders-studio-dark.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &p34, |rt| {
                v_fux_d.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    w_dip_main,
                    h_dip_main,
                    &snap_fux_dark,
                );
            })?;
            println!("  [OK] {}", p34.display());

            // 35: Minimum 840×540 Zero-Code Folders Studio responsive layout check
            let mut v_fux_min = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            v_fux_min.ui.settings_subpage = SettingsSubpage::RulesStudio;
            v_fux_min.ui.projects_right_mode = ProjectsRightMode::Folders;
            let p35 = out_dir.join("35-min-840-folders-studio.png");
            render_offscreen_png(&factories, 840, 540, 96.0, &p35, |rt| {
                v_fux_min.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    840.0,
                    540.0,
                    &snap_fux_light,
                );
            })?;
            println!("  [OK] {}", p35.display());

            // 36: Privacy Mode (`P`) Zero-Leak Folders Studio check (`目录 [路径已隐藏]`, discoveries hidden)
            let mut v_fux_priv = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, true);
            v_fux_priv.ui.settings_subpage = SettingsSubpage::RulesStudio;
            v_fux_priv.ui.projects_right_mode = ProjectsRightMode::Folders;
            let p36 = out_dir.join("36-folders-studio-privacy.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &p36, |rt| {
                v_fux_priv.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    w_dip_main,
                    h_dip_main,
                    &snap_fux_priv,
                );
            })?;
            println!("  [OK] {}", p36.display());

            // 37: Today In-Place Category Picker Scope Bar (`[仅 VS Code]` vs `[📁 上级 D:\Tools]` & Steam scope)
            let mut v_today_scope = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
            v_today_scope.ui.cat_picker_scope_idx = 1;
            v_today_scope.ui.cat_picker = Some(CategoryPickerState {
                target: CategoryPickerTarget::TodayApp {
                    app_exe: "Blender.exe".into(),
                    domain: None,
                    display_name: "Blender".into(),
                },
                anchor: rect_f(720.0, 290.0, 68.0, 22.0),
                current_cat_id: "design_writing".into(),
            });
            let p37 = out_dir.join("37-today-picker-folder-scope.png");
            render_offscreen_png(&factories, w_px, h_px, dpi, &p37, |rt| {
                v_today_scope.render_to_target(
                    &factories,
                    rt,
                    &fonts,
                    w_dip_main,
                    h_dip_main,
                    &snap_fux_light,
                );
            })?;
            println!("  [OK] {}", p37.display());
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
