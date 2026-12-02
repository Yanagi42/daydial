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

use cli::{parse_args, RunMode};

fn main() {
    let opts = parse_args();
    let code = match opts.mode {
        RunMode::Help | RunMode::Version | RunMode::Cli(_) => cli::run_cli(&opts),
        RunMode::Capture => capture::run_capture(&opts),
        RunMode::SelfTest | RunMode::SelfTestPanel => self_test::run_self_test(&opts),
        RunMode::Panel => panel_host::run_panel(&opts),
        RunMode::Daemon => daemon_host::run_daemon(&opts),
    };
    if code != 0 {
        std::process::exit(code);
    }
}
