#![cfg_attr(not(test), windows_subsystem = "windows")]

//! `daydial.exe` — Single portable binary host for DayDial:
//! - Default: Resident collector daemon + zero-D2D Focus Capsule + System Tray (~4–5 MB RAM)
//! - `--panel`: On-demand Direct2D/DirectWrite 4-view Dashboard (exits to return 100% RAM)
//! - `today | summary | report | status | export`: Fast synchronous CLI (`< 40 ms`, zero GUI)
//! - `--self-test` / `--capture <dir>`: Headless memory, latency, and visual QA harnesses

mod capture;
mod cli;
mod daemon_host;
mod ipc;
mod panel_host;
mod self_test;

use std::backtrace::Backtrace;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::panic::PanicHookInfo;
use std::path::Path;
use std::sync::Mutex;

use chrono::Local;
use daydial_core::storage::DataDir;
use daydial_ui::platform::{is_os_ui_english, to_wide_null};
use windows::core::PCWSTR;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

use cli::{parse_args, AppOptions, RunMode};

const CRASH_LOG_MAX_BYTES: u64 = 64 * 1024;
static CRASH_LOG_LOCK: Mutex<()> = Mutex::new(());

/// Appends a formatted crash entry to `<dir>/crash.log` with simple single-generation
/// rotation (`crash.log` -> `crash.log.1` when exceeding 64 KiB), serialized by
/// `CRASH_LOG_LOCK` so concurrent panics across threads never interleave or corrupt rotation.
fn append_rolling_crash_log(dir: &Path, entry: &str) -> std::io::Result<std::path::PathBuf> {
    let _guard = CRASH_LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    fs::create_dir_all(dir)?;
    let log_path = dir.join("crash.log");
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() >= CRASH_LOG_MAX_BYTES {
            let rotated = dir.join("crash.log.1");
            let _ = fs::remove_file(&rotated);
            let _ = fs::rename(&log_path, &rotated);
        }
    }
    let mut f = OpenOptions::new().create(true).append(true).open(&log_path)?;
    f.write_all(entry.as_bytes())?;
    f.flush()?;
    Ok(log_path)
}

fn format_panic_entry(info: &PanicHookInfo<'_>, backtrace: &Backtrace) -> String {
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
    let pid = std::process::id();
    let thread_name = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_string();
    let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    };
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "unknown".to_string());
    format!(
        "=== DayDial v{} crash @ {} (pid={}, thread={}) ===\nlocation: {}\nmessage:  {}\nbacktrace:\n{}\n\n",
        env!("CARGO_PKG_VERSION"),
        ts,
        pid,
        thread_name,
        location,
        payload,
        backtrace
    )
}

/// Returns `true` only for interactive GUI sessions that should surface a crash `MessageBoxW`.
/// Headless `--no-ui`, `--self-test`, `--capture`, and CLI invocations stay strictly non-blocking.
fn should_show_crash_dialog(opts: &AppOptions) -> bool {
    matches!(opts.mode, RunMode::Daemon | RunMode::Panel) && !opts.no_ui
}

/// Installs a zero-steady-state-overhead panic hook writing rolling `<data_dir>/crash.log`
/// and showing a `user32.dll` `MessageBoxW` only for interactive GUI modes (never in
/// `--no-ui`, `--self-test`, `--capture`, or CLI invocations).
fn install_panic_hook(opts: &AppOptions) {
    let crash_dir = DataDir::resolve(opts.data_dir.clone(), opts.portable).root;
    let show_dialog = should_show_crash_dialog(opts);
    let is_en = opts
        .lang
        .unwrap_or_default()
        .resolve(is_os_ui_english())
        .is_en();
    std::panic::set_hook(Box::new(move |info| {
        let bt = Backtrace::force_capture();
        let entry = format_panic_entry(info, &bt);
        let log_path = append_rolling_crash_log(&crash_dir, &entry)
            .unwrap_or_else(|_| crash_dir.join("crash.log"));
        if show_dialog {
            let title = to_wide_null(if is_en {
                "DayDial Encountered an Unexpected Error"
            } else {
                "DayDial 遇到意外错误"
            });
            let body = to_wide_null(&if is_en {
                format!(
                    "DayDial hit an unexpected error and needs to exit.\n\nCrash diagnostics were saved to:\n{}\n\nYour recorded local activity logs are safe — simply relaunch DayDial to continue.",
                    log_path.display()
                )
            } else {
                format!(
                    "DayDial 发生未预期的异常并即将退出。\n\n崩溃诊断已保存到: \n{}\n\n已记录的本地活动日志不会丢失，重新启动即可恢复。",
                    log_path.display()
                )
            });
            // SAFETY: Both `title` and `body` are valid NUL-terminated UTF-16 buffers that
            // outlive the synchronous `MessageBoxW` call; `None` owner HWND is permitted by Win32.
            unsafe {
                let _ = MessageBoxW(
                    None,
                    PCWSTR(body.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONERROR,
                );
            }
        } else {
            let _ = std::io::stderr().write_all(entry.as_bytes());
        }
    }));
}

#[inline(never)]
fn dispatch_cli(opts: &AppOptions) -> i32 {
    cli::run_cli(opts)
}

#[cold]
#[inline(never)]
fn dispatch_capture(opts: &AppOptions) -> i32 {
    capture::run_capture(opts)
}

#[cold]
#[inline(never)]
fn dispatch_self_test(opts: &AppOptions) -> i32 {
    self_test::run_self_test(opts)
}

#[inline(never)]
fn dispatch_panel(opts: &AppOptions) -> i32 {
    panel_host::run_panel(opts)
}

#[inline(never)]
fn dispatch_daemon(opts: &AppOptions) -> i32 {
    daemon_host::run_daemon(opts)
}

fn main() {
    let opts = parse_args();
    install_panic_hook(&opts);
    let code = match opts.mode {
        RunMode::Help | RunMode::Version | RunMode::Cli(_) => dispatch_cli(&opts),
        RunMode::Capture => dispatch_capture(&opts),
        RunMode::SelfTest | RunMode::SelfTestPanel => dispatch_self_test(&opts),
        RunMode::Panel => dispatch_panel(&opts),
        RunMode::Daemon => dispatch_daemon(&opts),
    };
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_crash_log_writes_and_rotates_past_cap() {
        let tmp = std::env::temp_dir().join(format!("daydial-crashlog-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);

        let p1 = append_rolling_crash_log(&tmp, "first crash entry\n").expect("write #1");
        assert!(p1.exists());
        assert_eq!(fs::read_to_string(&p1).unwrap(), "first crash entry\n");

        // Push past 64 KiB threshold, then verify next write rotates to crash.log.1
        let big = "x".repeat(CRASH_LOG_MAX_BYTES as usize + 128);
        append_rolling_crash_log(&tmp, &big).expect("write #2");
        append_rolling_crash_log(&tmp, "after rotation\n").expect("write #3");

        assert!(tmp.join("crash.log.1").exists());
        assert_eq!(fs::read_to_string(&p1).unwrap(), "after rotation\n");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn crash_dialog_suppressed_for_no_ui_and_non_gui_modes() {
        let mut opts = AppOptions::default();
        opts.mode = RunMode::Daemon;
        assert!(should_show_crash_dialog(&opts));

        opts.no_ui = true;
        assert!(!should_show_crash_dialog(&opts));

        opts.mode = RunMode::Panel;
        assert!(!should_show_crash_dialog(&opts));

        opts.no_ui = false;
        assert!(should_show_crash_dialog(&opts));

        opts.mode = RunMode::SelfTest;
        assert!(!should_show_crash_dialog(&opts));

        opts.mode = RunMode::Capture;
        assert!(!should_show_crash_dialog(&opts));

        opts.mode = RunMode::Help;
        assert!(!should_show_crash_dialog(&opts));
    }

    #[test]
    fn rolling_crash_log_serializes_concurrent_writes_cleanly() {
        let tmp = std::env::temp_dir().join(format!("daydial-crashlog-mt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);

        let handles: Vec<_> = (0..4)
            .map(|i| {
                let dir = tmp.clone();
                std::thread::spawn(move || {
                    for j in 0..8 {
                        let line = format!("thread-{i}-entry-{j}\n");
                        append_rolling_crash_log(&dir, &line).expect("concurrent crash write");
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("join writer thread");
        }

        let content = fs::read_to_string(tmp.join("crash.log")).expect("read crash.log");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 32);
        for i in 0..4 {
            for j in 0..8 {
                let expected = format!("thread-{i}-entry-{j}");
                assert!(lines.contains(&expected.as_str()), "missing {expected}");
            }
        }

        let _ = fs::remove_dir_all(&tmp);
    }
}
