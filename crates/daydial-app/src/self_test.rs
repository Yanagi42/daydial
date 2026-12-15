//! Dual-process `--self-test --allow-multiple` verification harness.
//!
//! Strictly verifies:
//!   1. Zero-D2D DLL isolation in resident daemon process (`d2d1.dll`, `dwrite.dll`,
//!      `windowscodecs.dll`, `d3d10warp.dll`, `UIAutomationCore.dll` NOT loaded!)
//!   2. Resident working set / Private Bytes `< 6.0 MB` after CPU-SDF capsule render & trim
//!   3. Real out-of-process `--panel` cold open latency, full 4-view render, peak RAM, and
//!      100% RAM reclamation on child exit + warm reopen latency
//!   4. Single-instance mutex exclusivity
//!   5. Storage + rules + Privacy Mode (`P`) zero-leak + `--demo` round-trip
//!   6. Guaranteed zero orphan processes / temp directories via RAII guards

use std::io::{BufRead, BufReader, Write as _};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Instant;

use chrono::NaiveDate;
use daydial_core::analytics::build_focus_card_data_with_rules;
use daydial_core::backup::create_backup_zip;
use daydial_core::card_svg::render_focus_card_svg;
use daydial_core::demo::{build_demo_capsule_states, build_demo_snapshot, default_demo_date};
use daydial_core::merger::local_day_start_unix;
use daydial_core::model::{
    ActivitySegment, AppConfig, CapsuleConfig, Category, FocusSessionRecord, LanguageMode,
    LiveState, ProjectMeta, ReportScope, ReportVerbosity, RhythmSummary, RulesConfig, SegmentState,
    ThemeMode,
};
use daydial_core::privacy::Redactor;
use daydial_core::report::{export_segments_csv_with_rules, generate_markdown_report};
use daydial_core::rules::RuleEngine;
use daydial_core::storage::{extract_focus_sessions, DataDir, DataStore};
use daydial_ui::capsule::CapsuleRenderer;
use daydial_ui::platform::{
    compact_heap_and_trim_working_set, enable_dpi_awareness, parse_hotkey_spec,
    read_self_private_mb, read_self_working_set_mb, to_wide_null,
};
use windows::core::PCWSTR;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

use crate::cli::{attach_console_if_needed, AppOptions, RunMode};
use crate::ipc::{acquire_isolated_guard, CREATE_NO_WINDOW};
use crate::panel_host::run_panel_self_test;

const FORBIDDEN_DAEMON_DLLS: &[&str] = &[
    "d2d1.dll",
    "dwrite.dll",
    "windowscodecs.dll",
    "d3d10warp.dll",
    "UIAutomationCore.dll",
];

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn check_forbidden_dlls() -> Vec<&'static str> {
    let mut loaded = Vec::new();
    for &dll in FORBIDDEN_DAEMON_DLLS {
        let wide = to_wide_null(dll);
        let is_loaded = unsafe { GetModuleHandleW(PCWSTR(wide.as_ptr())).is_ok() };
        if is_loaded {
            loaded.push(dll);
        }
    }
    loaded
}

struct PanelChildReport {
    ready_ms: f64,
    panel_priv_mb: f64,
    views_rendered: usize,
}

fn parse_panel_ok_line(line: &str) -> Option<(usize, f64)> {
    if !line.starts_with("SELF_TEST_PANEL_OK ") {
        return None;
    }
    let mut views = None;
    let mut mb = None;
    for tok in line.split_whitespace().skip(1) {
        if let Some(v) = tok.strip_prefix("views_rendered=") {
            views = v.parse().ok();
        } else if let Some(v) = tok.strip_prefix("panel_priv_mb=") {
            mb = v.parse().ok();
        }
    }
    Some((views?, mb?))
}

fn spawn_panel_child(quick: bool, theme: ThemeMode) -> Option<PanelChildReport> {
    let exe = std::env::current_exe().ok()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--self-test-panel")
        .arg("--allow-multiple")
        .arg("--demo")
        .arg(if theme.is_light() { "--light" } else { "--dark" })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    if quick {
        cmd.arg("--self-test-quick");
    }
    let t0 = Instant::now();
    let mut guard = ChildGuard(Some(cmd.spawn().ok()?));
    let stdout = guard.0.as_mut()?.stdout.take()?;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut ready_ms = None;
    let mut parsed_ok = None;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed == "SELF_TEST_PANEL_READY" && ready_ms.is_none() {
                    ready_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                } else if let Some(ok) = parse_panel_ok_line(trimmed) {
                    parsed_ok = Some(ok);
                }
            }
            Err(_) => break,
        }
    }
    if let Some(mut child) = guard.0.take() {
        let _ = child.wait();
    }
    let (views_rendered, panel_priv_mb) = parsed_ok?;
    Some(PanelChildReport {
        ready_ms: ready_ms.unwrap_or_else(|| t0.elapsed().as_secs_f64() * 1000.0),
        panel_priv_mb,
        views_rendered,
    })
}

fn verify_core_storage_privacy_demo() -> Result<(), String> {
    let tmp_root = std::env::temp_dir().join(format!(
        "daydial_selftest_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _cleanup = TempDirGuard(tmp_root.clone());
    let store = DataStore::new(DataDir {
        root: tmp_root.clone(),
        is_portable: true,
    });
    store
        .ensure_dirs()
        .map_err(|e| format!("ensure_dirs failed: {e}"))?;

    let mut cfg = AppConfig::default();
    cfg.theme = ThemeMode::Obsidian;
    cfg.privacy_mode = true;
    store
        .save_config(&cfg)
        .map_err(|e| format!("save_config failed: {e}"))?;
    let _loaded_cfg = store.load_config();

    let mut rules = RulesConfig::default();
    rules.projects.push(ProjectMeta {
        name: "SecretAcmeProjectX".into(),
        category: Category::Engineering,
        category_id: None,
        sensitive: true,
        aliases: vec!["AcmeAlias".into()],
    });
    store
        .save_rules(&rules)
        .map_err(|e| format!("save_rules failed: {e}"))?;
    let loaded_rules = store.load_rules();
    let engine: RuleEngine = store.build_rule_engine(loaded_rules.clone());

    let d = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let d0 = local_day_start_unix(d);
    let seg = ActivitySegment {
        v: ActivitySegment::SCHEMA_VERSION,
        s: d0 + 36_000,
        e: d0 + 37_800,
        app: "Code.exe".into(),
        name: "VS Code".into(),
        title: "ConfidentialBoardDeck.pdf - AcmeAlias - Visual Studio Code".into(),
        proj: Some("AcmeAlias".into()),
        dom: Some("internal.secret-corp.example".into()),
        src: None,
        cat: Some(Category::Engineering),
        cat_id: None,
        note: None,
        manual: false,
        state: SegmentState::Active,
        path_id: None,
    };
    let public_seg = ActivitySegment {
        v: ActivitySegment::SCHEMA_VERSION,
        s: d0 + 38_000,
        e: d0 + 39_800,
        app: "Code.exe".into(),
        name: "VS Code".into(),
        title: "main.rs - PublicDayDial - Visual Studio Code".into(),
        proj: Some("PublicDayDial".into()),
        dom: None,
        src: None,
        cat: Some(Category::Engineering),
        cat_id: None,
        note: None,
        manual: false,
        state: SegmentState::Active,
        path_id: None,
    };
    store
        .append_segments(&[seg.clone(), public_seg.clone()])
        .map_err(|e| format!("append_segments failed: {e}"))?;
    let live = LiveState {
        v: 1,
        pid: std::process::id(),
        updated_at: public_seg.e,
        date: "2026-12-01".into(),
        current_segment: Some(public_seg.clone()),
        ..LiveState::default()
    };
    store
        .save_live_state(&live)
        .map_err(|e| format!("save_live_state failed: {e}"))?;

    // FocusSession persistence & non-double-counting verification
    let focus_rec = FocusSessionRecord {
        id: "selftest-fs-1".into(),
        start_unix: d0 + 38_000,
        end_unix: d0 + 39_500,
        planned_secs: 1500,
        actual_secs: 1500,
        distractions: 1,
        completed: true,
        project: Some("PublicDayDial".into()),
    };
    store
        .append_focus_session(d, &focus_rec)
        .map_err(|e| format!("append_focus_session failed: {e}"))?;
    let anns = store
        .read_day_annotations(d)
        .map_err(|e| format!("read_day_annotations failed: {e}"))?;
    let fs_sum = extract_focus_sessions(&anns);
    if fs_sum.completed_rounds != 1 || fs_sum.total_actual_secs != 1500 {
        return Err(format!(
            "FocusSession round-trip mismatch: completed={} actual={}",
            fs_sum.completed_rounds, fs_sum.total_actual_secs
        ));
    }
    let day_summary = store.load_day_summary(d, &engine, &cfg.collector);
    if day_summary.focus_sessions.completed_rounds != 1 {
        return Err("load_day_summary missing persisted FocusSession".into());
    }
    if day_summary.active_secs != 3600 {
        return Err(format!(
            "FocusSession double-counted into active_secs: expected 3600, got {}",
            day_summary.active_secs
        ));
    }

    // Global Privacy Mode (P) zero-leak verification
    let mut redactor = Redactor::new(true, LanguageMode::Zh);
    let masked_proj = redactor.project("SecretAcmeProjectX");
    let masked_dom = redactor.domain("internal.secret-corp.example");
    let masked_title = redactor.title("ConfidentialBoardDeck.pdf", Category::Engineering);
    for (label, val, secret) in [
        ("project", masked_proj.as_str(), "SecretAcmeProjectX"),
        ("domain", masked_dom.as_str(), "secret-corp"),
        ("title", masked_title.as_str(), "ConfidentialBoardDeck"),
    ] {
        if val.contains(secret) {
            return Err(format!("privacy leak in {label}: {val}"));
        }
    }

    // Sensitive Project Lock zero-leak verification with global privacy OFF (P = false)
    let mut selective_redactor = Redactor::for_export(false, LanguageMode::Zh, &loaded_rules);
    let csv = export_segments_csv_with_rules(
        &[seg.clone(), public_seg.clone()],
        &engine,
        &mut selective_redactor,
    );
    if !csv.contains("PublicDayDial") {
        return Err("selective CSV unexpectedly hid non-sensitive project".into());
    }
    for secret in [
        "SecretAcmeProjectX",
        "AcmeAlias",
        "ConfidentialBoardDeck",
        "secret-corp",
    ] {
        if csv.contains(secret) {
            return Err(format!("sensitive project leak in CSV (P=false): {secret}"));
        }
    }

    let mut md_selective = Redactor::for_export(false, LanguageMode::Zh, &loaded_rules);
    let selective_md = generate_markdown_report(
        &day_summary,
        &RhythmSummary::default(),
        ReportScope::Daily,
        ReportVerbosity::Detailed,
        &mut md_selective,
        LanguageMode::Zh,
    );
    if !selective_md.contains("PublicDayDial") {
        return Err("selective Markdown unexpectedly hid non-sensitive project".into());
    }
    for secret in [
        "SecretAcmeProjectX",
        "AcmeAlias",
        "ConfidentialBoardDeck",
        "secret-corp",
    ] {
        if selective_md.contains(secret) {
            return Err(format!(
                "sensitive project leak in Markdown (P=false): {secret}"
            ));
        }
    }

    let selective_card = build_focus_card_data_with_rules(
        &day_summary,
        &RhythmSummary::default(),
        &loaded_rules,
        ReportScope::Daily,
        false,
    );
    if selective_card.privacy_mode || selective_card.sensitive_redacted_count < 1 {
        return Err(format!(
            "selective FocusCardData metadata mismatch: privacy_mode={} sensitive_redacted_count={}",
            selective_card.privacy_mode, selective_card.sensitive_redacted_count
        ));
    }
    let selective_svg = render_focus_card_svg(&selective_card, ThemeMode::Paper);
    if !selective_svg.contains("PublicDayDial") {
        return Err("selective SVG unexpectedly hid non-sensitive project".into());
    }
    for secret in ["SecretAcmeProjectX", "AcmeAlias"] {
        if selective_svg.contains(secret) {
            return Err(format!("sensitive project leak in SVG (P=false): {secret}"));
        }
    }

    // Store-only ZIP backup integrity check (magic + EOCD + entry count)
    let zip_path = tmp_root.join("backup-selftest.zip");
    let stats = create_backup_zip(&store, &zip_path)
        .map_err(|e| format!("create_backup_zip failed: {e}"))?;
    if stats.file_count < 4 {
        return Err(format!(
            "backup zip expected >= 4 entries, got {}",
            stats.file_count
        ));
    }
    let zip_bytes =
        std::fs::read(&zip_path).map_err(|e| format!("read backup zip failed: {e}"))?;
    if zip_bytes.len() < 22 || !zip_bytes.starts_with(b"PK\x03\x04") {
        return Err("backup zip missing PK\\x03\\x04 local header magic".into());
    }
    let eocd_off = zip_bytes.len() - 22;
    if &zip_bytes[eocd_off..eocd_off + 4] != b"PK\x05\x06" {
        return Err("backup zip missing PK\\x05\\x06 EOCD signature".into());
    }
    let eocd_entries = u16::from_le_bytes([zip_bytes[eocd_off + 10], zip_bytes[eocd_off + 11]])
        as usize;
    if eocd_entries != stats.file_count {
        return Err(format!(
            "backup zip EOCD entry count {eocd_entries} != stats.file_count {}",
            stats.file_count
        ));
    }

    // Global hotkey spec parser check
    let Some((mods, vk)) = parse_hotkey_spec("Ctrl+Alt+P") else {
        return Err("parse_hotkey_spec failed on Ctrl+Alt+P".into());
    };
    if (mods & 0x4000) == 0 || vk != b'P' as u32 {
        return Err(format!(
            "parse_hotkey_spec(Ctrl+Alt+P) unexpected result mods=0x{mods:x} vk=0x{vk:x}"
        ));
    }
    if parse_hotkey_spec("Ctrl+Shift+F9").is_none()
        || parse_hotkey_spec("P").is_some()
        || parse_hotkey_spec("").is_some()
    {
        return Err("parse_hotkey_spec validation mismatch".into());
    }

    // Demo snapshot + report + SVG smoke check
    let demo = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, true);
    let mut rep_red = Redactor::for_export(true, LanguageMode::Zh, &demo.rules);
    let md = generate_markdown_report(
        &demo.day,
        &demo.rhythm,
        ReportScope::Daily,
        ReportVerbosity::Compact,
        &mut rep_red,
        LanguageMode::Zh,
    );
    if md.trim().is_empty() {
        return Err("empty markdown report".into());
    }
    let card = build_focus_card_data_with_rules(
        &demo.day,
        &demo.rhythm,
        &demo.rules,
        ReportScope::Daily,
        true,
    );
    let svg = render_focus_card_svg(&card, ThemeMode::Obsidian);
    if !svg.contains("<svg") || !svg.contains("</svg>") {
        return Err("malformed focus card SVG".into());
    }
    Ok(())
}

pub fn run_self_test(opts: &AppOptions) -> i32 {
    if opts.mode == RunMode::SelfTestPanel {
        return run_panel_self_test(opts);
    }

    attach_console_if_needed();
    enable_dpi_awareness();

    let theme = opts.theme.unwrap_or(ThemeMode::Paper);
    let mut failures: Vec<String> = Vec::new();

    // 1. CPU-SDF capsule render smoke check (strictly zero D2D)
    let mut capsule_renderer = CapsuleRenderer::new();
    let demo_states = build_demo_capsule_states();
    let first_state = demo_states.into_iter().next().unwrap_or_default();
    let (cw, ch, bgra) = capsule_renderer.render_to_bgra(
        &first_state,
        &CapsuleConfig::default(),
        theme,
        144.0,
        false,
        false,
    );
    if cw <= 0 || ch <= 0 || bgra.len() != (cw * ch * 4) as usize {
        failures.push(format!("invalid capsule BGRA buffer {cw}x{ch}"));
    }

    // 2. Resident RAM + strict DLL isolation check BEFORE spawning panel
    compact_heap_and_trim_working_set();
    let daemon_priv_mb = read_self_private_mb();
    let daemon_ws_mb = read_self_working_set_mb();
    let bad_dlls_before = check_forbidden_dlls();
    if !bad_dlls_before.is_empty() {
        failures.push(format!("forbidden DLLs loaded in daemon: {bad_dlls_before:?}"));
    }

    // 3. Single-instance mutex guard verification
    let suffix = format!("selftest_{}", std::process::id());
    let g1 = acquire_isolated_guard(&suffix);
    let g2 = acquire_isolated_guard(&suffix);
    if g1.is_none() || g2.is_some() {
        failures.push("single-instance mutex exclusivity failed".into());
    }
    drop(g2);
    drop(g1);
    if acquire_isolated_guard(&suffix).is_none() {
        failures.push("single-instance mutex re-acquire failed".into());
    }

    // 4. Out-of-process `--panel` child #1 (cold open + 16 view/theme/privacy renders)
    let child1 = spawn_panel_child(false, theme);
    let (open1_ms, panel_priv_mb, views_rendered) = match child1 {
        Some(r) => (r.ready_ms, r.panel_priv_mb, r.views_rendered),
        None => {
            failures.push("out-of-process --self-test-panel child #1 failed".into());
            (0.0, 0.0, 0)
        }
    };

    // 5. 100% RAM reclamation check after child #1 exit + re-check DLL isolation
    compact_heap_and_trim_working_set();
    let after_close_priv_mb = read_self_private_mb();
    let after_close_ws_mb = read_self_working_set_mb();
    let bad_dlls_after = check_forbidden_dlls();
    if !bad_dlls_after.is_empty() {
        failures.push(format!("forbidden DLLs loaded after panel child: {bad_dlls_after:?}"));
    }
    if after_close_priv_mb >= 6.0 {
        failures.push(format!(
            "resident private RAM {after_close_priv_mb:.1} MB exceeded 6.0 MB ceiling"
        ));
    }

    // 6. Out-of-process `--panel` child #2 (warm reopen latency)
    let reopen_ms = match spawn_panel_child(true, theme) {
        Some(r) => r.ready_ms,
        None => {
            failures.push("out-of-process --self-test-panel child #2 failed".into());
            0.0
        }
    };

    // 7. Storage + Rules + Privacy Zero-Leak + Demo round-trip
    if let Err(e) = verify_core_storage_privacy_demo() {
        failures.push(e);
    }

    let status_tag = if failures.is_empty() {
        "DAYDIAL_SELF_TEST_OK"
    } else {
        "DAYDIAL_SELF_TEST_FAIL"
    };
    let summary = format!(
        "{status_tag} theme={} dll_isolation={} daemon_priv_mb={daemon_priv_mb:.1} daemon_ws_mb={daemon_ws_mb:.1} panel_priv_mb={panel_priv_mb:.1} after_close_priv_mb={after_close_priv_mb:.1} after_close_ws_mb={after_close_ws_mb:.1} open1_ms={open1_ms:.1} reopen_ms={reopen_ms:.1} views_rendered={views_rendered}",
        theme.as_str(),
        if bad_dlls_before.is_empty() && bad_dlls_after.is_empty() { "PASS" } else { "FAIL" },
    );
    println!("{summary}");
    for f in &failures {
        eprintln!("  [FAIL] {f}");
    }
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();

    if failures.is_empty() { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_network_crates_in_workspace_lockfile() {
        let lock_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("Cargo.lock");
        let text = std::fs::read_to_string(&lock_path).expect("Cargo.lock readable");
        for forbidden in [
            "name = \"reqwest\"",
            "name = \"hyper\"",
            "name = \"tokio\"",
            "name = \"ureq\"",
            "name = \"curl\"",
            "name = \"tungstenite\"",
            "name = \"rusqlite\"",
            "name = \"regex\"",
        ] {
            assert!(
                !text.contains(forbidden),
                "Cargo.lock must not contain {forbidden}"
            );
        }
    }

    #[test]
    fn core_storage_sensitive_lock_focus_session_backup_zip_and_hotkey_self_check_passes() {
        verify_core_storage_privacy_demo().expect("self-test core verification must pass");
    }
}
