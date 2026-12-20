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
    CategoryPickerState, CategoryPickerTarget, ProjectsRightMode, SettingsSubpage,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

use crate::cli::{attach_console_if_needed, AppOptions};

struct CaptureCtx<'a> {
    out_dir: &'a std::path::Path,
    factories: &'a D2DFactories,
    fonts: &'a Fonts,
    w_px: u32,
    h_px: u32,
    dpi: f32,
}

impl CaptureCtx<'_> {
    fn view(
        &self,
        filename: &str,
        pw: u32,
        ph: u32,
        shot_dpi: f32,
        mut view: PanelView,
        snap: &DashboardSnapshot,
    ) -> windows::core::Result<()> {
        let s = (shot_dpi / 96.0).max(1.0);
        let path = self.out_dir.join(filename);
        render_offscreen_png(self.factories, pw, ph, shot_dpi, &path, |rt| {
            view.render_to_target(
                self.factories,
                rt,
                self.fonts,
                pw as f32 / s,
                ph as f32 / s,
                snap,
            );
        })?;
        println!("  [OK] {}", path.display());
        Ok(())
    }

    fn panel_sized(
        &self,
        filename: &str,
        pw: u32,
        ph: u32,
        shot_dpi: f32,
        tab: DashboardTab,
        theme: ThemeMode,
        privacy: bool,
        snap: &DashboardSnapshot,
        configure: impl FnOnce(&mut PanelView),
    ) -> windows::core::Result<()> {
        let mut view = PanelView::new(tab, theme, privacy);
        configure(&mut view);
        self.view(filename, pw, ph, shot_dpi, view, snap)
    }

    fn panel(
        &self,
        filename: &str,
        tab: DashboardTab,
        theme: ThemeMode,
        privacy: bool,
        snap: &DashboardSnapshot,
        configure: impl FnOnce(&mut PanelView),
    ) -> windows::core::Result<()> {
        self.panel_sized(
            filename,
            self.w_px,
            self.h_px,
            self.dpi,
            tab,
            theme,
            privacy,
            snap,
            configure,
        )
    }
}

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

        let ctx = CaptureCtx {
            out_dir: &out_dir,
            factories: &factories,
            fonts: &fonts,
            w_px,
            h_px,
            dpi,
        };

        // 00: Primary 416×544 Tray Popover (Light, Dark, Privacy)
        for (fname, theme, privacy, snap) in [
            ("00-popover-light.png", ThemeMode::Paper, false, &snap_light),
            ("00-popover-dark.png", ThemeMode::Obsidian, false, &snap_dark),
            ("00-popover-privacy-light.png", ThemeMode::Paper, true, &snap_priv_light),
        ] {
            ctx.view(fname, pop_w_px, pop_h_px, dpi, PanelView::new_popover(theme, privacy), snap)?;
        }

        // 01: View 1 Today Light (scrubber pinned on longest deep block)
        ctx.panel("01-today-light.png", DashboardTab::Today, ThemeMode::Paper, false, &snap_light, |v| {
            v.hovered_timeline_idx = longest_idx;
        })?;
        // 02: View 1 Today Dark
        ctx.panel("02-today-dark.png", DashboardTab::Today, ThemeMode::Obsidian, false, &snap_dark, |_| {})?;
        // 03: View 1 Privacy Active Light + persistent amber privacy toast
        let priv_toast = if is_en {
            "Redaction ON · UI & exports anonymized"
        } else {
            "已开启隐私模式 · 面板与导出已匿名"
        };
        ctx.panel("03-privacy-active-light.png", DashboardTab::Today, ThemeMode::Paper, true, &snap_priv_light, |v| {
            v.set_capture_toast(priv_toast, true);
        })?;
        // 04: View 2 Rhythm Dark (Personal Best hovered in Day Spotlight)
        ctx.panel("04-rhythm-dark.png", DashboardTab::Rhythm, ThemeMode::Obsidian, false, &snap_dark, |v| {
            v.hovered_heatmap_date = pb_date.clone();
        })?;
        // 05: View 2 Rhythm Light
        ctx.panel("05-rhythm-light.png", DashboardTab::Rhythm, ThemeMode::Paper, false, &snap_light, |v| {
            v.hovered_heatmap_date = pb_date.clone();
        })?;
        // 06: View 3 Projects & Rules Light
        ctx.panel("06-projects-rules-light.png", DashboardTab::Projects, ThemeMode::Paper, false, &snap_light, |_| {})?;
        // 07: View 4 Share & Reports Dark (Privacy ON)
        ctx.panel("07-share-reports-dark.png", DashboardTab::Share, ThemeMode::Obsidian, true, &snap_priv_dark, |_| {})?;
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
        ctx.panel_sized("10-min-width-880.png", 880, 580, 96.0, DashboardTab::Today, ThemeMode::Paper, true, &snap_priv_light, |_| {})?;
        // 11: View 3 Projects & Rules Dark
        ctx.panel("11-projects-rules-dark.png", DashboardTab::Projects, ThemeMode::Obsidian, false, &snap_dark, |_| {})?;
        // 12: View 4 Share & Reports Light
        ctx.panel("12-share-reports-light.png", DashboardTab::Share, ThemeMode::Paper, false, &snap_light, |_| {})?;
        // 13: Empty / First-Run State Light
        ctx.panel("13-empty-state-light.png", DashboardTab::Today, ThemeMode::Paper, false, &snap_empty, |_| {})?;
        // 14: View 1 Week Rollup Light (`日 | 周 | 月` Week scope + full 7-day stacked bars)
        {
            let full_week_end = anchor
                .checked_sub_days(chrono::Days::new(2))
                .unwrap_or(anchor);
            let mut snap_week_light = build_demo_snapshot(full_week_end, ThemeMode::Paper, false);
            snap_week_light.config.language = cap_lang;
            ctx.panel("14-week-light.png", DashboardTab::Today, ThemeMode::Paper, false, &snap_week_light, |v| {
                v.ui.period_scope = PeriodScope::Week;
            })?;
        }
        // Minimum-size layout checks, including overflow in the ignored app list.
        {
            let mut sample = snap_light.clone();
            sample.rules.ignore_apps.extend((0..16).map(|i| format!("sample-{i}.exe")));
            for (subpage, name) in [
                (SettingsSubpage::Main, "16-min-settings.png"),
                (SettingsSubpage::RulesStudio, "17-min-rules.png"),
            ] {
                ctx.panel_sized(name, 840, 540, 96.0, DashboardTab::Projects, ThemeMode::Paper, false, &sample, |v| {
                    v.ui.settings_subpage = subpage;
                })?;
            }
        }
        for (tab, name) in [
            (DashboardTab::Today, "18-min-day.png"),
            (DashboardTab::Rhythm, "19-min-rhythm.png"),
            (DashboardTab::Share, "20-min-weekly-share.png"),
        ] {
            ctx.panel_sized(name, 840, 540, 96.0, tab, ThemeMode::Paper, true, &snap_light, |v| {
                v.ui.card_scope = ReportScope::Weekly;
                v.ui.report_scope = ReportScope::Weekly;
            })?;
        }
        // 15: View 3 Calm Preferences scrolled to Card 2 (Focus Capsule display mode & nudges)
        ctx.panel("15-projects-capsule-light.png", DashboardTab::Projects, ThemeMode::Paper, false, &snap_light, |v| {
            v.ui.settings_subpage = SettingsSubpage::Main;
            v.ui.preferences_scroll = 360.0;
        })?;

        // Wave 2 visual QA captures (21..26): pinned scrubber above track, custom range,
        // project dossier modal, running focus timer, scrolled preferences & 840x540 dossier.
        ctx.panel("21-today-pinned-scrubber.png", DashboardTab::Today, ThemeMode::Paper, false, &snap_light, |v| {
            v.ui.pinned_timeline_idx = longest_idx;
        })?;

        // 22: Custom 14-day range rollup (`PeriodScope::Custom`)
        {
            let mut snap_custom = snap_light.clone();
            let start_d = anchor - chrono::Duration::days(13);
            snap_custom.period_custom = Some(build_demo_range_summary(
                start_d,
                anchor,
                &snap_custom.rules,
            ));
            ctx.panel("22-today-custom-range.png", DashboardTab::Today, ThemeMode::Paper, false, &snap_custom, |v| {
                v.ui.period_scope = PeriodScope::Custom;
                v.ui.custom_range_start = Some(start_d.format("%Y-%m-%d").to_string());
                v.ui.custom_range_end = Some(anchor.format("%Y-%m-%d").to_string());
            })?;
        }

        // 23: Single-Project Cross-Day Dossier Modal (Light, 1040×680)
        {
            let dossier =
                build_demo_project_dossier_with_rules("Q4-架构设计", anchor, 30, &snap_light.rules);
            ctx.panel("23-project-dossier-light.png", DashboardTab::Today, ThemeMode::Paper, false, &snap_light, |v| {
                v.ui.dossier_open = true;
                v.ui.dossier_project = "Q4-架构设计".to_string();
                v.ui.dossier_window_days = 30;
                v.ui.dossier_data = Some(dossier);
            })?;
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
            ctx.panel("24-today-focus-running.png", DashboardTab::Today, ThemeMode::Paper, false, &snap_focus, |_| {})?;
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
            ctx.panel("25-preferences-scrolled-light.png", DashboardTab::Projects, ThemeMode::Paper, false, &snap_pref, |v| {
                v.ui.settings_subpage = SettingsSubpage::Main;
                v.ui.preferences_scroll = 260.0;
            })?;
        }

        // 26: Minimum 840×540 Project Dossier Modal edge-case check
        {
            let dossier =
                build_demo_project_dossier_with_rules("daydial-rs", anchor, 30, &snap_light.rules);
            ctx.panel_sized("26-min-840-dossier.png", 840, 540, 96.0, DashboardTab::Today, ThemeMode::Paper, false, &snap_light, |v| {
                v.ui.dossier_open = true;
                v.ui.dossier_project = "daydial-rs".to_string();
                v.ui.dossier_window_days = 30;
                v.ui.dossier_data = Some(dossier);
            })?;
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
                    match_path: vec!["D:\\SteamLibrary\\steamapps\\common".into()],
                    assign_category: Category::MediaMeeting,
                    category_id: Some("media_meeting".into()),
                    mark_distraction: Some(true),
                    ..MatchRule::default()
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
                    match_path: vec!["D:\\Work\\daydial-rs".into()],
                    assign_category: Category::Engineering,
                    category_id: Some("engineering".into()),
                    assign_project: Some("daydial-rs".into()),
                    mark_distraction: Some(false),
                    ..MatchRule::default()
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
            ctx.panel("27-focus-groups-light.png", DashboardTab::Projects, ThemeMode::Paper, false, &snap_fg_light, |v| {
                v.ui.settings_subpage = SettingsSubpage::FocusGroups;
            })?;
            // 28: FocusGroups Studio (Obsidian Dark)
            ctx.panel("28-focus-groups-dark.png", DashboardTab::Projects, ThemeMode::Obsidian, false, &snap_fg_dark, |v| {
                v.ui.settings_subpage = SettingsSubpage::FocusGroups;
                v.ui.selected_focus_group_id = Some("fg-72be9104".into());
            })?;
            // 29: Rules Studio with 84px Folder Drawer Open + Folder Icons (Paper Light)
            ctx.panel("29-rules-folder-drawer-light.png", DashboardTab::Projects, ThemeMode::Paper, false, &snap_fg_light, |v| {
                v.ui.settings_subpage = SettingsSubpage::RulesStudio;
                v.ui.projects_right_mode = ProjectsRightMode::Rules;
                v.ui.rule_editor_open = true;
                v.ui.rule_editor_pattern = "dir:\"D:\\Work\\daydial-rs\" python.exe".into();
                v.ui.rule_editor_project = "daydial-rs".into();
            })?;
            // 30: Rules Studio with 84px Folder Drawer Open + Folder Icons (Obsidian Dark)
            ctx.panel("30-rules-folder-drawer-dark.png", DashboardTab::Projects, ThemeMode::Obsidian, false, &snap_fg_dark, |v| {
                v.ui.settings_subpage = SettingsSubpage::RulesStudio;
                v.ui.projects_right_mode = ProjectsRightMode::Rules;
                v.ui.rule_editor_open = true;
                v.ui.rule_editor_pattern =
                    "dir:C:\\Program Files\\WindowsApps\\Claude_*_pzs8sxrjxfjjc".into();
            })?;
            // 31: Minimum 840×540 FocusGroups Studio responsive check
            ctx.panel_sized("31-min-840-focus-groups.png", 840, 540, 96.0, DashboardTab::Projects, ThemeMode::Paper, false, &snap_fg_light, |v| {
                v.ui.settings_subpage = SettingsSubpage::FocusGroups;
            })?;
            // 32: Privacy Mode (`P`) redaction check on RulesStudio with folder rules
            ctx.panel("32-rules-folder-privacy.png", DashboardTab::Projects, ThemeMode::Paper, true, &snap_fg_light, |v| {
                v.ui.settings_subpage = SettingsSubpage::RulesStudio;
                v.ui.projects_right_mode = ProjectsRightMode::Rules;
            })?;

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
            ctx.panel("33-folders-studio-light.png", DashboardTab::Projects, ThemeMode::Paper, false, &snap_fux_light, |v| {
                v.ui.settings_subpage = SettingsSubpage::RulesStudio;
                v.ui.projects_right_mode = ProjectsRightMode::Folders;
            })?;
            // 34: Zero-Code Folders Studio (Obsidian Dark)
            ctx.panel("34-folders-studio-dark.png", DashboardTab::Projects, ThemeMode::Obsidian, false, &snap_fux_dark, |v| {
                v.ui.settings_subpage = SettingsSubpage::RulesStudio;
                v.ui.projects_right_mode = ProjectsRightMode::Folders;
            })?;
            // 35: Minimum 840×540 Zero-Code Folders Studio responsive layout check
            ctx.panel_sized("35-min-840-folders-studio.png", 840, 540, 96.0, DashboardTab::Projects, ThemeMode::Paper, false, &snap_fux_light, |v| {
                v.ui.settings_subpage = SettingsSubpage::RulesStudio;
                v.ui.projects_right_mode = ProjectsRightMode::Folders;
            })?;
            // 36: Privacy Mode (`P`) Zero-Leak Folders Studio check (`目录 [路径已隐藏]`, discoveries hidden)
            ctx.panel("36-folders-studio-privacy.png", DashboardTab::Projects, ThemeMode::Paper, true, &snap_fux_priv, |v| {
                v.ui.settings_subpage = SettingsSubpage::RulesStudio;
                v.ui.projects_right_mode = ProjectsRightMode::Folders;
            })?;
            // 37: Today In-Place Category Picker Scope Bar (`[仅 VS Code]` vs `[📁 上级 D:\Tools]` & Steam scope)
            ctx.panel("37-today-picker-folder-scope.png", DashboardTab::Today, ThemeMode::Paper, false, &snap_fux_light, |v| {
                v.ui.cat_picker_scope_idx = 1;
                v.ui.cat_picker = Some(CategoryPickerState {
                    target: CategoryPickerTarget::TodayApp {
                        app_exe: "Blender.exe".into(),
                        domain: None,
                        display_name: "Blender".into(),
                    },
                    anchor: rect_f(720.0, 290.0, 68.0, 22.0),
                    current_cat_id: "design_writing".into(),
                });
            })?;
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
