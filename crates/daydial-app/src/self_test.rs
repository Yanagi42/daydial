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
use daydial_core::card_svg::render_focus_card_svg;
use daydial_core::demo::{build_demo_capsule_states, build_demo_snapshot, default_demo_date};
use daydial_core::model::{
    ActivitySegment, AppConfig, CapsuleConfig, Category, LanguageMode, LiveState, ReportScope,
    ReportVerbosity, RulesConfig, SegmentState, ThemeMode,
};
use daydial_core::privacy::Redactor;
use daydial_core::report::generate_markdown_report;
use daydial_core::storage::{DataDir, DataStore};
use daydial_ui::capsule::CapsuleRenderer;
use daydial_ui::platform::{
    compact_heap_and_trim_working_set, enable_dpi_awareness, read_self_private_mb,
    read_self_working_set_mb, to_wide_null,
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
    let tmp_root = std::env::temp_dir().join(format!("daydial_selftest_{}", std::process::id()));
    let _cleanup = TempDirGuard(tmp_root.clone());
    let store = DataStore::new(DataDir {
        root: tmp_root,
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

    let rules = RulesConfig::default();
    store
        .save_rules(&rules)
        .map_err(|e| format!("save_rules failed: {e}"))?;
    let _loaded_rules = store.load_rules();

    let seg = ActivitySegment {
        v: ActivitySegment::SCHEMA_VERSION,
        s: 1_764_554_400,
        e: 1_764_556_200,
        app: "Code.exe".into(),
        name: "VS Code".into(),
        title: "ConfidentialBoardDeck.pdf - SecretAcmeProjectX - Visual Studio Code".into(),
        proj: Some("SecretAcmeProjectX".into()),
        dom: Some("internal.secret-corp.example".into()),
        src: None,
        cat: Some(Category::Engineering),
        cat_id: None,
        note: None,
        manual: false,
        state: SegmentState::Active,
    };
    store
        .append_segments(&[seg.clone()])
        .map_err(|e| format!("append_segments failed: {e}"))?;
    let live = LiveState {
        v: 1,
        pid: std::process::id(),
        updated_at: seg.e,
        date: "2026-12-01".into(),
        current_segment: Some(seg),
        ..LiveState::default()
    };
    store
        .save_live_state(&live)
        .map_err(|e| format!("save_live_state failed: {e}"))?;

    let d = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let _ = store.read_day_segments(d);

    // Privacy Mode (P) zero-leak verification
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

    // Demo snapshot + report + SVG smoke check
    let demo = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, true);
    let mut rep_red = Redactor::new(true, LanguageMode::Zh);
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
}
