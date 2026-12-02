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

use cli::{parse_args, AppOptions, RunMode};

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
