//! Single-instance named mutexes, Win32 `WM_APP_*` peer signaling, icon resource loading,
//! and daemon -> `--panel` subprocess spawning (zero sockets, zero named pipes).

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command};

use chrono::NaiveDate;
use daydial_core::model::{DashboardTab, LanguageMode, ThemeMode};
pub use daydial_ui::platform::{FocusTimerIpcCmd, MUTEX_DAEMON, MUTEX_PANEL};
use daydial_ui::platform::{to_wide_null, SingleInstanceGuard};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, IsWindowVisible, LoadImageW, PostMessageW, SetForegroundWindow,
    ShowWindow, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, SW_RESTORE, WM_APP, WM_CLOSE,
};

pub const CLASS_CAPSULE: PCWSTR = w!("DayDialCapsuleClass");
pub const CLASS_PANEL: PCWSTR = w!("DayDialPanelClass");

pub const RES_ICON_ACTIVE: u16 = 1;
pub const RES_ICON_PRIVACY: u16 = 2;
pub const RES_ICON_IDLE: u16 = 3;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const WM_APP_TRAY: u32 = WM_APP + 1;
pub const WM_APP_SYNC_CONFIG: u32 = WM_APP + 2;
pub const WM_APP_SYNC_RULES: u32 = WM_APP + 3;
pub const WM_APP_PANEL_STATE: u32 = WM_APP + 4;
pub const WM_APP_FLUSH_LIVE: u32 = WM_APP + 5;
pub const WM_APP_DATA_UPDATED: u32 = WM_APP + 6;
pub const WM_APP_ACTIVATE_INSTANCE: u32 = WM_APP + 7;
pub const WM_APP_TOGGLE_PAUSE: u32 = WM_APP + 8;
pub const WM_APP_COLLECTOR_EVENT: u32 = WM_APP + 9;
pub const WM_APP_SHUTDOWN: u32 = WM_APP + 10;
pub const WM_APP_FOCUS_TIMER: u32 = WM_APP + 11;
pub const WM_APP_OPEN_OFFLINE_LOG: u32 = WM_APP + 12;
pub const WM_APP_DATA_PURGED: u32 = WM_APP + 13;

/// Arguments forwarded from daemon when spawning the on-demand `--panel` subprocess.
#[derive(Debug, Clone, Default)]
pub struct PanelSpawnArgs {
    pub tab: DashboardTab,
    pub popover: bool,
    pub date: Option<NaiveDate>,
    pub demo: bool,
    pub theme: Option<ThemeMode>,
    pub privacy: Option<bool>,
    pub lang: Option<LanguageMode>,
    pub portable: bool,
    pub data_dir: Option<PathBuf>,
    pub allow_multiple: bool,
    pub offline_log: bool,
    pub offline_span: Option<(i64, i64)>,
}

/// Acquires the daemon single-instance mutex.
/// Returns `Ok(Some(guard))` on normal acquire, `Ok(None)` when `allow_multiple` is set,
/// and `Err(())` if another daemon instance is already running.
pub fn acquire_daemon_guard(allow_multiple: bool) -> Result<Option<SingleInstanceGuard>, ()> {
    if allow_multiple {
        return Ok(None);
    }
    SingleInstanceGuard::acquire_daemon().map(Some).ok_or(())
}

/// Acquires the panel single-instance mutex.
pub fn acquire_panel_guard(allow_multiple: bool) -> Result<Option<SingleInstanceGuard>, ()> {
    if allow_multiple {
        return Ok(None);
    }
    SingleInstanceGuard::acquire_panel().map(Some).ok_or(())
}

/// Non-blocking check whether a resident DayDial daemon holds `Local\DayDialDaemonV1`.
pub fn is_daemon_running() -> bool {
    is_mutex_held(MUTEX_DAEMON)
}

/// Non-blocking check whether a `--panel` instance holds `Local\DayDialPanelV1`.
pub fn is_panel_running() -> bool {
    is_mutex_held(MUTEX_PANEL)
}

fn is_mutex_held(name: PCWSTR) -> bool {
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name) {
            Ok(h) if !h.is_invalid() => {
                let _ = CloseHandle(h);
                true
            }
            _ => false,
        }
    }
}

/// Acquires an isolated named mutex (used in `--self-test` verification).
pub fn acquire_isolated_guard(suffix: &str) -> Option<SingleInstanceGuard> {
    let wide = to_wide_null(&format!("Local\\DayDialIsolated_{suffix}"));
    SingleInstanceGuard::acquire_named(PCWSTR(wide.as_ptr()))
}

fn find_window(class_name: PCWSTR) -> Option<HWND> {
    unsafe {
        FindWindowW(class_name, None)
            .ok()
            .filter(|hwnd| !hwnd.0.is_null())
    }
}

fn focus_and_post(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
        let _ = PostMessageW(hwnd, msg, WPARAM(wparam), LPARAM(lparam));
    }
}

pub fn post_to_class(class_name: PCWSTR, msg: u32, wparam: usize, lparam: isize) -> bool {
    let Some(hwnd) = find_window(class_name) else {
        return false;
    };
    unsafe { PostMessageW(hwnd, msg, WPARAM(wparam), LPARAM(lparam)).is_ok() }
}

pub fn broadcast_config_sync(exclude: HWND) {
    for cls in [CLASS_CAPSULE, CLASS_PANEL] {
        if let Some(target) = find_window(cls) {
            if target != exclude {
                unsafe {
                    let _ = PostMessageW(target, WM_APP_SYNC_CONFIG, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

pub fn notify_daemon_rules_changed() -> bool {
    post_to_class(CLASS_CAPSULE, WM_APP_SYNC_RULES, 0, 0)
}

pub fn notify_daemon_data_purged() -> bool {
    post_to_class(CLASS_CAPSULE, WM_APP_DATA_PURGED, 0, 0)
}

pub fn notify_daemon_panel_state(open: bool) -> bool {
    post_to_class(CLASS_CAPSULE, WM_APP_PANEL_STATE, usize::from(open), 0)
}

pub fn request_daemon_flush_live() -> bool {
    post_to_class(CLASS_CAPSULE, WM_APP_FLUSH_LIVE, 0, 0)
}

/// Sends a structured focus/break countdown command (`StartFocus`, `StartBreak`, `TogglePause`,
/// `ExtendFocus`, `Stop`) to the resident daemon over `WM_APP_FOCUS_TIMER`.
pub fn send_daemon_focus_timer_cmd(cmd: FocusTimerIpcCmd) -> bool {
    let (wparam, lparam) = cmd.encode();
    post_to_class(CLASS_CAPSULE, WM_APP_FOCUS_TIMER, wparam, lparam)
}

pub fn notify_panel_data_updated() -> bool {
    post_to_class(CLASS_PANEL, WM_APP_DATA_UPDATED, 0, 0)
}

pub fn activate_existing_daemon(tab: DashboardTab) -> bool {
    post_to_class(CLASS_CAPSULE, WM_APP_ACTIVATE_INSTANCE, tab as usize, 0)
}

pub fn activate_existing_panel_mode(tab: DashboardTab, force_expanded: bool) -> bool {
    let Some(hwnd) = find_window(CLASS_PANEL) else {
        return false;
    };
    focus_and_post(
        hwnd,
        WM_APP_ACTIVATE_INSTANCE,
        tab as usize,
        isize::from(force_expanded),
    );
    true
}

pub fn activate_existing_panel(tab: DashboardTab) -> bool {
    activate_existing_panel_mode(tab, false)
}

/// Spawns `daydial.exe --panel` as a detached GUI child process so closing it frees 100% RAM.
pub fn spawn_panel_process(args: &PanelSpawnArgs) -> std::io::Result<Child> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--panel").creation_flags(CREATE_NO_WINDOW);
    if args.popover {
        cmd.arg("--popover");
    }
    let tab_str = match args.tab {
        DashboardTab::Today => "today",
        DashboardTab::Rhythm => "rhythm",
        DashboardTab::Projects => "projects",
        DashboardTab::Share => "share",
    };
    cmd.arg("--tab").arg(tab_str);
    if let Some(d) = args.date {
        cmd.arg("--date").arg(d.format("%Y-%m-%d").to_string());
    }
    if args.demo {
        cmd.arg("--demo");
    }
    if let Some(t) = args.theme {
        cmd.arg(if t.is_light() { "--light" } else { "--dark" });
    }
    if let Some(p) = args.privacy {
        cmd.arg(if p { "--privacy" } else { "--no-privacy" });
    }
    if let Some(l) = args.lang {
        let ls = match l {
            LanguageMode::En => "en",
            LanguageMode::Zh => "zh",
            LanguageMode::Auto => "auto",
        };
        cmd.arg(format!("--lang={ls}"));
    }
    if args.portable {
        cmd.arg("--portable");
    }
    if let Some(dir) = &args.data_dir {
        cmd.arg("--data-dir").arg(dir);
    }
    if args.allow_multiple {
        cmd.arg("--allow-multiple");
    }
    if args.offline_log {
        cmd.arg("--offline-log");
        if let Some((s, e)) = args.offline_span {
            cmd.arg("--offline-from").arg(s.to_string());
            cmd.arg("--offline-to").arg(e.to_string());
        }
    }
    cmd.spawn()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TogglePanelAction {
    SpawnNew,
    CloseExisting,
    RestoreExisting,
}

fn decide_toggle_panel_action(
    allow_multiple: bool,
    has_existing: bool,
    visible_open: bool,
) -> TogglePanelAction {
    if allow_multiple || !has_existing {
        TogglePanelAction::SpawnNew
    } else if visible_open {
        TogglePanelAction::CloseExisting
    } else {
        TogglePanelAction::RestoreExisting
    }
}

/// Opens `--panel` directly to the Offline Activity Sheet (or activates & opens it on an existing panel).
pub fn open_or_focus_panel_offline_log(args: &PanelSpawnArgs) -> bool {
    if !args.allow_multiple {
        if let Some(hwnd) = find_window(CLASS_PANEL) {
            let (w, l) = match args.offline_span {
                Some((s, e)) if e > s => (s as usize, e as isize),
                _ => (0usize, 0isize),
            };
            focus_and_post(hwnd, WM_APP_OPEN_OFFLINE_LOG, w, l);
            return true;
        }
    }
    spawn_panel_process(args).is_ok()
}

/// Opens `--panel` or focuses it if already open.
pub fn open_or_focus_panel(args: &PanelSpawnArgs) -> bool {
    if !args.allow_multiple && activate_existing_panel_mode(args.tab, !args.popover) {
        return true;
    }
    spawn_panel_process(args).is_ok()
}

/// Toggles `--panel`: closes it if visible & not minimized (freeing 100% RAM), otherwise opens/restores.
pub fn toggle_panel(args: &PanelSpawnArgs) -> bool {
    let existing = if args.allow_multiple {
        None
    } else {
        find_window(CLASS_PANEL)
    };
    let visible_open = existing.is_some_and(|hwnd| unsafe {
        IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
    });
    match decide_toggle_panel_action(args.allow_multiple, existing.is_some(), visible_open) {
        TogglePanelAction::CloseExisting => {
            if let Some(hwnd) = existing {
                unsafe {
                    let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            false
        }
        TogglePanelAction::RestoreExisting => {
            if let Some(hwnd) = existing {
                focus_and_post(hwnd, WM_APP_ACTIVATE_INSTANCE, args.tab as usize, 0);
            }
            true
        }
        TogglePanelAction::SpawnNew => spawn_panel_process(args).is_ok(),
    }
}

/// Loads an embedded multi-resolution `.ico` resource from `daydial.exe` at exact pixel size.
pub fn load_res_icon(id: u16, cx: i32, cy: i32) -> HICON {
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return HICON::default();
        };
        let res = PCWSTR(id as usize as *const u16);
        LoadImageW(hinst, res, IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_single_instance_mutex_exclusivity() {
        let suffix = format!("ipc_unit_{}", std::process::id());
        let g1 = acquire_isolated_guard(&suffix).expect("first acquire succeeds");
        assert!(
            acquire_isolated_guard(&suffix).is_none(),
            "second acquire must fail while held"
        );
        drop(g1);
        let g2 = acquire_isolated_guard(&suffix).expect("re-acquire succeeds after drop");
        drop(g2);
        let _ = is_panel_running();
    }

    #[test]
    fn focus_timer_ipc_cmd_wire_protocol_matches_contract() {
        assert_eq!(FocusTimerIpcCmd::StartFocus(45).encode(), (45, 0));
        assert_eq!(FocusTimerIpcCmd::StartBreak(10).encode(), (10, 1));
        assert_eq!(FocusTimerIpcCmd::TogglePause.encode(), (0, 2));
        assert_eq!(FocusTimerIpcCmd::ExtendFocus(5).encode(), (5, 3));
        assert_eq!(FocusTimerIpcCmd::Stop.encode(), (0, 4));

        assert_eq!(FocusTimerIpcCmd::decode(25, 0), Some(FocusTimerIpcCmd::StartFocus(25)));
        assert_eq!(FocusTimerIpcCmd::decode(5, 1), Some(FocusTimerIpcCmd::StartBreak(5)));
        assert_eq!(FocusTimerIpcCmd::decode(0, 2), Some(FocusTimerIpcCmd::TogglePause));
        assert_eq!(FocusTimerIpcCmd::decode(5, 3), Some(FocusTimerIpcCmd::ExtendFocus(5)));
        assert_eq!(FocusTimerIpcCmd::decode(0, 4), Some(FocusTimerIpcCmd::Stop));
        assert_eq!(FocusTimerIpcCmd::decode(0, 0), Some(FocusTimerIpcCmd::Stop));
        assert_eq!(FocusTimerIpcCmd::decode(0, 1), Some(FocusTimerIpcCmd::Stop));
    }

    #[test]
    fn toggle_panel_respects_allow_multiple_and_visibility_states() {
        assert_eq!(
            decide_toggle_panel_action(true, true, true),
            TogglePanelAction::SpawnNew,
            "allow_multiple must never close or reuse an existing panel instance"
        );
        assert_eq!(
            decide_toggle_panel_action(true, true, false),
            TogglePanelAction::SpawnNew
        );
        assert_eq!(
            decide_toggle_panel_action(false, false, false),
            TogglePanelAction::SpawnNew
        );
        assert_eq!(
            decide_toggle_panel_action(false, true, true),
            TogglePanelAction::CloseExisting
        );
        assert_eq!(
            decide_toggle_panel_action(false, true, false),
            TogglePanelAction::RestoreExisting
        );
    }
}
