//! Ultra-lean resident daemon host (`daydial.exe` default mode).
//!
//! STRICT MEMORY INVARIANT:
//!   NEVER imports or calls `daydial_ui::d2d`, `daydial_ui::widgets`, or `daydial_ui::panel`.
//!   Zero `d2d1.dll`, `dwrite.dll`, `d3d10warp.dll`, `windowscodecs.dll` loaded -> 4–5 MB RAM.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDate};
use daydial_collector::{CollectorHandle, CollectorOptions};
use daydial_core::demo::{build_demo_snapshot, default_demo_date};
use daydial_core::model::{
    AppConfig, CapsuleConfig, CapsuleStatus, DaemonRuntimeState, DashboardTab, DockAnchor,
    FocusSessionRecord, FocusTimerPhase, LiveCapsuleState, ReportScope, ReportVerbosity,
};
use daydial_core::privacy::Redactor;
use daydial_core::report::generate_markdown_report;
use daydial_core::storage::{purge_before_days, DataDir, DataStore};
use daydial_ui::capsule::{
    CapsuleAction, CapsuleDragTracker, CapsuleRenderer, ContextMenuState, DragReleaseOutcome,
    PILL_H_MINI_DIP, PILL_H_STD_DIP, PILL_W_MAX_DIP, PILL_W_MIN_DIP, SHADOW_PAD_DIP,
    TOOLTIP_H_DIP, TOOLTIP_W_DIP,
};
use daydial_ui::platform::{
    clamp_pos_to_monitor_work, compact_heap_and_trim_working_set, compute_dock_pos,
    compute_top_peek_pos, copy_text_to_clipboard, dpi_for_point, enable_dpi_awareness,
    get_monitors, is_autostart_enabled, is_os_ui_english, is_packaged_msix, is_pill_top_docked,
    monitor_index_and_desc_for_point, monitor_index_and_desc_for_point_in_list,
    monitor_work_center, open_external_url, open_folder_in_explorer,
    reclamp_capsule_to_monitor_with_shadow, refresh_windows_text_scale_pct, register_global_hotkey,
    register_taskbar_created_msg, set_autostart_enabled, to_wide_null, unregister_global_hotkey,
    windows_text_scale_pct, MonitorDesc, TrayIcon, GITHUB_REPO_URL, HOTKEY_ID_PRIVACY,
    HOTKEY_ID_QUICK_FOCUS, WINDOWS_STARTUP_APPS_URI,
};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowLongW,
    GetWindowRect, IsWindowVisible, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassExW,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CS_HREDRAW,
    CS_VREDRAW, GWL_EXSTYLE, GWL_STYLE, HICON, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, MSG,
    SM_CXSMICON, SM_CYSMICON, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE,
    WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION,
    WM_HOTKEY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_QUERYENDSESSION, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::cli::AppOptions;
use crate::ipc::{
    acquire_daemon_guard, activate_existing_daemon, broadcast_config_sync, load_res_icon,
    notify_panel_data_updated, open_or_focus_panel, open_or_focus_panel_offline_log, toggle_panel,
    FocusTimerIpcCmd, PanelSpawnArgs, CLASS_CAPSULE, RES_ICON_ACTIVE, RES_ICON_IDLE,
    RES_ICON_PRIVACY, WM_APP_ACTIVATE_INSTANCE, WM_APP_COLLECTOR_EVENT, WM_APP_DATA_PURGED,
    WM_APP_DATA_UPDATED, WM_APP_FLUSH_LIVE, WM_APP_FOCUS_TIMER, WM_APP_PANEL_STATE,
    WM_APP_SHUTDOWN, WM_APP_SYNC_CONFIG, WM_APP_SYNC_RULES, WM_APP_TOGGLE_PAUSE, WM_APP_TRAY,
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const ENDSESSION_CLOSEAPP: u32 = 0x0000_0001;
const RESTART_MAX_CMD_LINE: usize = 1024;
/// `dwFlags = 0` enables automatic relaunch on Store / Windows Update silent updates
/// (omitting `RESTART_NO_PATCH`), OS reboots, and post-60s crash/hang recovery.
const RESTART_FLAGS_ALLOW_ALL: u32 = 0;
const TIMER_CAPSULE_TICK: usize = 1;
const TIMER_HOVER_TOOLTIP: usize = 2;
const TIMER_TOP_AUTO_HIDE: usize = 3;
const TIMER_FOCUS_TICK: usize = 4;
const TIMER_STARTUP_TRIM: usize = 5;
const STARTUP_TRIM_FALLBACK_MS: u32 = 2_500;
const TOP_AUTO_HIDE_EXPANDED_POLL_MS: u32 = 80;
const TOP_AUTO_HIDE_COLLAPSED_POLL_MS: u32 = 120;
const TOP_AUTO_HIDE_COLLAPSE_GRACE: Duration = Duration::from_millis(320);
const PANEL_LIVE_NOTIFY_MIN_GAP: Duration = Duration::from_millis(1500);
const NUDGE_SNOOZE_DURATION: Duration = Duration::from_secs(20 * 60);
const FOCUS_DONE_AUTO_DISMISS_SECS: u64 = 30;
const ABORTED_FOCUS_MIN_SECS: u32 = 60;

#[link(name = "user32")]
extern "system" {
    fn MessageBeep(utype: u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    /// `HRESULT WINAPI RegisterApplicationRestart(PCWSTR pwzCommandline, DWORD dwFlags);`
    fn RegisterApplicationRestart(pwz_commandline: *const u16, dw_flags: u32) -> i32;
    /// `HRESULT WINAPI UnregisterApplicationRestart(void);`
    fn UnregisterApplicationRestart() -> i32;
}

/// Appends `arg` formatted per Windows `CommandLineToArgvW` quoting rules.
fn push_windows_cli_arg(out: &mut String, arg: &str) {
    let needs_quotes = arg.is_empty() || arg.chars().any(|c| matches!(c, ' ' | '\t' | '"'));
    if !needs_quotes {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
}

/// Builds the relaunch argument string (WITHOUT the executable path, per Win32
/// `RegisterApplicationRestart` contract) for a resident tray daemon, or `None` for
/// ephemeral/demo/test runs (`--demo`, `--no-ui`, `--allow-multiple`).
fn build_restart_command_line(opts: &AppOptions) -> Option<String> {
    if opts.demo || opts.no_ui || opts.allow_multiple {
        return None;
    }
    let mut args = String::from("--silent");
    if opts.portable {
        args.push_str(" --portable");
    }
    if let Some(dir) = &opts.data_dir {
        let raw = dir.to_string_lossy();
        if !raw.is_empty() && !raw.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
            args.push_str(" --data-dir ");
            push_windows_cli_arg(&mut args, &raw);
        }
    }
    if args.encode_utf16().count() + 1 > RESTART_MAX_CMD_LINE {
        return Some(if opts.portable {
            "--silent --portable".to_string()
        } else {
            "--silent".to_string()
        });
    }
    Some(args)
}

/// Returns `true` when `WM_QUERYENDSESSION` / `WM_ENDSESSION`'s `lParam` carries
/// `ENDSESSION_CLOSEAPP` (Restart Manager / Microsoft Store silent update).
fn is_restart_manager_closeapp(lparam: LPARAM) -> bool {
    (lparam.0 as u32 & ENDSESSION_CLOSEAPP) != 0
}

/// Decides whether `WM_DESTROY` should clear the OS restart registration:
/// - `true` on user-initiated quit (`WM_CLOSE` / `WM_APP_SHUTDOWN`), so intentional exit clears it;
/// - `false` during OS shutdown or Store silent update (`WM_ENDSESSION` with `wParam != 0`), so
///   Windows Restart Manager preserves the registration and auto-relaunches `daydial.exe --silent`.
fn should_unregister_restart_on_destroy(has_restart_registration: bool, session_ending: bool) -> bool {
    has_restart_registration && !session_ending
}

/// Registers the resident daemon with Win32 Restart Manager / WER so Microsoft Store silent
/// updates and Windows Update reboots relaunch it silently in the system tray.
fn register_daemon_restart(cmd_line: &str) -> Result<(), i32> {
    let mut wide = to_wide_null(cmd_line);
    if wide.len() > RESTART_MAX_CMD_LINE {
        wide = to_wide_null("--silent");
    }
    // SAFETY:
    // Operation: FFI call to `kernel32!RegisterApplicationRestart(pwz_commandline, dw_flags)`.
    // Contract (Win32 `RegisterApplicationRestart` in `winbase.h`): `pwz_commandline` must be
    // null or a valid pointer to a NUL-terminated UTF-16 string of at most
    // `RESTART_MAX_CMD_LINE` (1024) `WCHAR`s, readable for the duration of the synchronous call;
    // `dw_flags` must be a valid bitmask of `RESTART_NO_*` flags (`0` enables update/reboot/crash
    // restarts).
    // Premises:
    // - `to_wide_null` always appends a trailing `0u16`, so `wide` is non-empty and NUL-terminated.
    // - The runtime guard above enforces `wide.len() <= RESTART_MAX_CMD_LINE` (the fallback
    //   `"--silent"` is 9 UTF-16 units including NUL).
    // - `wide` is an owned local `Vec<u16>`, immutably alive across the synchronous call.
    // - `RESTART_FLAGS_ALLOW_ALL` is `0u32`.
    // Still holds: no code mutates, reallocates, or drops `wide` between the guard and call.
    // Postcondition: Windows copies the command line internally before returning an `HRESULT`
    // (`>= 0` indicates success); `wide` may be dropped immediately afterwards.
    let hr = unsafe { RegisterApplicationRestart(wide.as_ptr(), RESTART_FLAGS_ALLOW_ALL) };
    if hr >= 0 {
        Ok(())
    } else {
        Err(hr)
    }
}

/// Clears any prior `RegisterApplicationRestart` registration on intentional user quit.
fn unregister_daemon_restart() -> Result<(), i32> {
    // SAFETY:
    // Operation: FFI call to `kernel32!UnregisterApplicationRestart()`.
    // Contract (Win32 `UnregisterApplicationRestart` in `winbase.h`): takes zero parameters and
    // has no pointer or lifetime preconditions; safe even if no registration is currently active.
    // Premises: zero pointer arguments; ABI matches `HRESULT WINAPI (void)`.
    // Still holds: unconditionally valid throughout process lifetime.
    // Postcondition: clears process-wide Restart Manager registration if present; returns `HRESULT`.
    let hr = unsafe { UnregisterApplicationRestart() };
    if hr >= 0 {
        Ok(())
    } else {
        Err(hr)
    }
}

fn play_gentle_chime() {
    // MB_ICONASTERISK (0x40): soft native Windows notification chime, zero extra DLLs.
    unsafe {
        let _ = MessageBeep(0x0000_0040);
    }
}

/// Zero-allocation stack ASCII decoder for Win32 window class names (all excluded shell
/// and DayDial classes are pure ASCII; non-ASCII units map to `'?'`).
fn decode_ascii_class_name<'a>(utf16: &[u16], out: &'a mut [u8; 128]) -> &'a str {
    let n = utf16.len().min(out.len());
    for i in 0..n {
        let u = utf16[i];
        out[i] = if u < 0x80 { u as u8 } else { b'?' };
    }
    std::str::from_utf8(&out[..n]).unwrap_or("")
}

/// Allocation-free equivalent of `daydial_core::report::format_duration` writing into `buf`.
fn write_duration_into(buf: &mut String, secs: u32) {
    if secs == 0 {
        buf.push_str("0m");
        return;
    }
    if secs < 60 {
        buf.push_str("<1m");
        return;
    }
    let total_mins = (secs + 30) / 60;
    let h = total_mins / 60;
    let m = total_mins % 60;
    if h > 0 {
        let _ = write!(buf, "{h}h {m:02}m");
    } else {
        let _ = write!(buf, "{m}m");
    }
}

#[inline]
const fn tr(is_en: bool, zh: &'static str, en: &'static str) -> &'static str {
    if is_en {
        en
    } else {
        zh
    }
}

fn format_tray_tip_into(
    buf: &mut String,
    capsule: &LiveCapsuleState,
    focus_timer: &FocusTimerState,
    privacy_mode: bool,
    now: Instant,
) {
    let is_en = capsule.language.is_en();
    buf.clear();
    buf.push_str("DayDial · ");
    match focus_timer.phase {
        FocusTimerPhase::Focusing => {
            let rem = focus_timer.remaining_secs(now);
            if is_en {
                let _ = write!(buf, "Focus {:02}:{:02} left", rem / 60, rem % 60);
            } else {
                let _ = write!(buf, "专注剩余 {:02}:{:02}", rem / 60, rem % 60);
            }
        }
        FocusTimerPhase::Paused => {
            let rem = focus_timer.remaining_secs(now);
            if is_en {
                let _ = write!(buf, "Focus paused {:02}:{:02}", rem / 60, rem % 60);
            } else {
                let _ = write!(buf, "专注已暂停 {:02}:{:02}", rem / 60, rem % 60);
            }
        }
        FocusTimerPhase::FocusDone => {
            buf.push_str(tr(is_en, "本轮专注已达成", "Focus sprint complete"));
        }
        FocusTimerPhase::Breaking => {
            let rem = focus_timer.remaining_secs(now);
            if is_en {
                let _ = write!(buf, "Break {:02}:{:02} left", rem / 60, rem % 60);
            } else {
                let _ = write!(buf, "休息剩余 {:02}:{:02}", rem / 60, rem % 60);
            }
        }
        FocusTimerPhase::Idle => {
            if privacy_mode {
                buf.push_str(tr(is_en, "隐私脱敏已开启", "Redaction active"));
            } else if capsule.tracking_paused {
                buf.push_str(tr(is_en, "已暂停记录", "Tracking paused"));
            } else if capsule.label.is_empty() {
                buf.push_str(tr(is_en, "后台记录中", "Tracking in background"));
            } else {
                buf.push_str(&capsule.label);
            }
        }
    }
    buf.push_str(tr(is_en, " · 今日 ", " · Today "));
    write_duration_into(buf, capsule.today_active_secs);
    buf.push_str(tr(is_en, " (深度 ", " (Deep "));
    write_duration_into(buf, capsule.today_deep_secs);
    buf.push(')');
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrayIconKind {
    Active,
    Privacy,
    Idle,
}

/// Pure fullscreen classifier excluding Windows Desktop, Taskbar, DayDial's own windows,
/// and ordinary maximized windows so the capsule never vanishes falsely.
fn is_true_fullscreen_rect(
    class_name: &str,
    win: RECT,
    mon: RECT,
    work: RECT,
    has_caption: bool,
) -> bool {
    if matches!(
        class_name,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "DayDialCapsuleClass"
            | "DayDialPanelClass"
            | "TraceCapsuleClass"
            | "TracePanelClass"
    ) {
        return false;
    }
    let covers_monitor =
        win.left <= mon.left && win.top <= mon.top && win.right >= mon.right && win.bottom >= mon.bottom;
    if !covers_monitor {
        return false;
    }
    let taskbar_autohidden = mon.left == work.left
        && mon.top == work.top
        && mon.right == work.right
        && mon.bottom == work.bottom;
    if taskbar_autohidden {
        !has_caption
    } else {
        // Non-autohide taskbar: an ordinary maximized window stops at `work.bottom`,
        // so covering full `mon` indicates true borderless/F11/D3D fullscreen.
        !has_caption || win.bottom >= mon.bottom
    }
}

fn is_fullscreen_on_same_monitor(
    same_monitor: bool,
    class_name: &str,
    win: RECT,
    mon: RECT,
    work: RECT,
    has_caption: bool,
) -> bool {
    if !same_monitor {
        return false;
    }
    is_true_fullscreen_rect(class_name, win, mon, work, has_caption)
}

fn is_true_fullscreen_app_active(capsule_hwnd: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == capsule_hwnd {
            return false;
        }
        let hmon_fg = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let hmon_cap = MonitorFromWindow(capsule_hwnd, MONITOR_DEFAULTTONEAREST);
        let same_monitor = hmon_fg == hmon_cap;
        if !same_monitor {
            return false;
        }
        let mut cls_buf = [0u16; 128];
        let len = GetClassNameW(fg, &mut cls_buf) as usize;
        let mut cls_ascii = [0u8; 128];
        let class_name = decode_ascii_class_name(&cls_buf[..len.min(cls_buf.len())], &mut cls_ascii);
        let mut win_rc = RECT::default();
        if GetWindowRect(fg, &mut win_rc).is_err() {
            return false;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if !GetMonitorInfoW(hmon_fg, &mut mi).as_bool() {
            return false;
        }
        let style = GetWindowLongW(fg, GWL_STYLE) as u32;
        let has_caption = (style & WS_CAPTION.0) == WS_CAPTION.0;
        is_fullscreen_on_same_monitor(
            same_monitor,
            &class_name,
            win_rc,
            mi.rcMonitor,
            mi.rcWork,
            has_caption,
        )
    }
}

/// Computes hover tooltip position clamped strictly inside the capsule's live monitor work area.
fn compute_tooltip_pos_for_work(
    work: RECT,
    capsule_pos: (i32, i32),
    capsule_px_size: (i32, i32),
    tip_w: i32,
    tip_h: i32,
    shadow_px: i32,
    scale: f32,
) -> (i32, i32) {
    let gap = (8.0 * scale).round() as i32;
    let (pw, ph) = capsule_px_size;
    let cap_vis_top = capsule_pos.1 + shadow_px;
    let cap_vis_bot = capsule_pos.1 + ph - shadow_px;
    let cap_vis_cx = capsule_pos.0 + pw / 2;

    let raw_x = cap_vis_cx - tip_w / 2;
    let raw_y = if cap_vis_bot + gap + (tip_h - shadow_px * 2) <= work.bottom {
        cap_vis_bot + gap - shadow_px
    } else {
        cap_vis_top - gap - (tip_h - shadow_px)
    };
    clamp_pos_to_monitor_work(work, raw_x, raw_y, tip_w, tip_h, shadow_px)
}

/// Flicker-free hysteresis state machine for top-edge auto-hide (`top_auto_hide`).
///
/// Key invariants:
/// - Caches the full expanded screen rect (`expanded_rect`) and pixel size (`expanded_px_size`)
///   so expanding/collapsing never jumps sideways or miscalculates geometry from the 96×9 peek bar.
/// - While collapsed, a lightweight 120 ms screen-coordinate poll wakes the capsule whenever the
///   pointer enters `[expanded_rect.left - 16, expanded_rect.right + 16] × [mon.top, mon.top + 8]`,
///   so transparent pixels or overlapping windows can NEVER leave the capsule permanently stuck.
/// - `WM_MOUSELEAVE` NEVER collapses the capsule; instead an 80 ms screen-coordinate poll checks
///   an inflated keep-open rect extending past `mon.top` and enforces a 320 ms leave grace.
/// - Never collapses while dragging or showing a context menu (while the pointer genuinely hovers
///   the pill to view the click-through tooltip, `keep_open_rect` already keeps it open; not freezing
///   on `hovered && tooltip_visible` ensures a missed `WM_MOUSELEAVE` can never freeze auto-hide).
#[derive(Debug, Default, Clone)]
struct TopAutoHideState {
    expanded: bool,
    expanded_px_size: (i32, i32),
    expanded_rect: Option<RECT>,
    leave_since: Option<Instant>,
}

impl TopAutoHideState {
    fn reset(&mut self) {
        self.expanded = false;
        self.leave_since = None;
    }

    fn expand(&mut self) -> bool {
        self.leave_since = None;
        if !self.expanded {
            self.expanded = true;
            true
        } else {
            false
        }
    }

    fn expand_trigger_rect(expanded_rect: RECT, monitor_top: i32, scale: f32) -> RECT {
        let pad_x = (16.0 * scale).round() as i32;
        let strip_h = (8.0 * scale).round() as i32;
        RECT {
            left: expanded_rect.left - pad_x,
            top: monitor_top - 2,
            right: expanded_rect.right + pad_x,
            bottom: monitor_top + strip_h,
        }
    }

    fn is_cursor_in_expand_trigger_zone(
        cursor: (i32, i32),
        expanded_rect: RECT,
        monitor_top: i32,
        scale: f32,
    ) -> bool {
        let r = Self::expand_trigger_rect(expanded_rect, monitor_top, scale);
        cursor.0 >= r.left && cursor.0 <= r.right && cursor.1 >= r.top && cursor.1 <= r.bottom
    }

    fn poll_should_expand(&self, cursor: (i32, i32), monitor_top: i32, scale: f32) -> bool {
        if self.expanded {
            return false;
        }
        let Some(exp_rect) = self.expanded_rect else {
            return false;
        };
        Self::is_cursor_in_expand_trigger_zone(cursor, exp_rect, monitor_top, scale)
    }

    fn keep_open_rect(expanded_rect: RECT, work_top: i32, scale: f32) -> RECT {
        let pad_x = (14.0 * scale).round() as i32;
        let pad_bot = (16.0 * scale).round() as i32;
        let top_over = (4.0 * scale).round() as i32;
        RECT {
            left: expanded_rect.left - pad_x,
            top: work_top.min(expanded_rect.top) - top_over,
            right: expanded_rect.right + pad_x,
            bottom: expanded_rect.bottom + pad_bot,
        }
    }

    fn is_cursor_in_keep_open_zone(
        cursor: (i32, i32),
        expanded_rect: RECT,
        work_top: i32,
        scale: f32,
    ) -> bool {
        let r = Self::keep_open_rect(expanded_rect, work_top, scale);
        cursor.0 >= r.left && cursor.0 <= r.right && cursor.1 >= r.top && cursor.1 <= r.bottom
    }

    fn poll_should_collapse(
        &mut self,
        cursor: (i32, i32),
        work_top: i32,
        scale: f32,
        now: Instant,
        frozen: bool,
    ) -> bool {
        if !self.expanded {
            self.leave_since = None;
            return false;
        }
        if frozen {
            self.leave_since = None;
            return false;
        }
        let Some(exp_rect) = self.expanded_rect else {
            return false;
        };
        if Self::is_cursor_in_keep_open_zone(cursor, exp_rect, work_top, scale) {
            self.leave_since = None;
            return false;
        }
        let since = *self.leave_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= TOP_AUTO_HIDE_COLLAPSE_GRACE {
            self.expanded = false;
            self.leave_since = None;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerTickOutcome {
    None,
    FocusCompleted,
    FocusDoneDismissed,
    BreakCompleted,
}

/// Pure, headless-testable focus & break countdown state machine owned by the resident daemon.
#[derive(Debug, Default, Clone)]
struct FocusTimerState {
    phase: FocusTimerPhase,
    total_secs: u32,
    segment_planned_secs: u32,
    ends_at: Option<Instant>,
    paused_remaining_secs: u32,
    done_auto_dismiss_at: Option<Instant>,
    started_unix: Option<i64>,
    started_mono: Option<Instant>,
    paused_since_mono: Option<Instant>,
    accumulated_paused_secs: u32,
    distraction_switches: u32,
    in_distraction: bool,
    session_recorded: bool,
    anchor_project: Option<String>,
}

impl FocusTimerState {
    #[cfg(test)]
    fn start_focus(&mut self, mins: u32, now: Instant) {
        self.start_focus_at(mins, now, Local::now().timestamp(), None);
    }

    fn start_focus_at(
        &mut self,
        mins: u32,
        now: Instant,
        now_unix: i64,
        project: Option<String>,
    ) {
        let secs = mins.clamp(1, 180).saturating_mul(60);
        self.phase = FocusTimerPhase::Focusing;
        self.total_secs = secs;
        self.segment_planned_secs = secs;
        self.ends_at = Some(now + Duration::from_secs(u64::from(secs)));
        self.paused_remaining_secs = 0;
        self.done_auto_dismiss_at = None;
        self.started_unix = Some(now_unix);
        self.started_mono = Some(now);
        self.paused_since_mono = None;
        self.accumulated_paused_secs = 0;
        self.distraction_switches = 0;
        self.in_distraction = false;
        self.session_recorded = false;
        self.anchor_project = project.and_then(|p| {
            let t = p.trim();
            if t.is_empty() { None } else { Some(t.to_string()) }
        });
    }

    fn start_break(&mut self, mins: u32, now: Instant) {
        let secs = mins.clamp(1, 60).saturating_mul(60);
        self.phase = FocusTimerPhase::Breaking;
        self.total_secs = secs;
        self.segment_planned_secs = secs;
        self.ends_at = Some(now + Duration::from_secs(u64::from(secs)));
        self.paused_remaining_secs = 0;
        self.done_auto_dismiss_at = None;
        self.started_unix = None;
        self.started_mono = None;
        self.paused_since_mono = None;
        self.accumulated_paused_secs = 0;
        self.in_distraction = false;
        self.session_recorded = true;
    }

    fn toggle_pause(&mut self, now: Instant) -> bool {
        match self.phase {
            FocusTimerPhase::Focusing => {
                let rem = self.remaining_secs(now).max(1);
                self.paused_remaining_secs = rem;
                self.ends_at = None;
                self.paused_since_mono = Some(now);
                self.in_distraction = false;
                self.phase = FocusTimerPhase::Paused;
                true
            }
            FocusTimerPhase::Paused => {
                if let Some(ps) = self.paused_since_mono.take() {
                    let paused_delta = now
                        .saturating_duration_since(ps)
                        .as_secs()
                        .min(u32::MAX as u64) as u32;
                    self.accumulated_paused_secs =
                        self.accumulated_paused_secs.saturating_add(paused_delta);
                }
                let rem = self.paused_remaining_secs.max(1);
                self.ends_at = Some(now + Duration::from_secs(u64::from(rem)));
                self.paused_remaining_secs = 0;
                self.phase = FocusTimerPhase::Focusing;
                true
            }
            _ => false,
        }
    }

    #[cfg(test)]
    fn extend_minutes(&mut self, mins: u32, now: Instant) {
        self.extend_minutes_at(mins, now, Local::now().timestamp(), None);
    }

    fn extend_minutes_at(
        &mut self,
        mins: u32,
        now: Instant,
        now_unix: i64,
        project: Option<String>,
    ) {
        let add_secs = mins.clamp(1, 60).saturating_mul(60);
        match self.phase {
            FocusTimerPhase::Focusing => {
                let rem = self.remaining_secs(now);
                let next_rem = rem.saturating_add(add_secs);
                self.total_secs = self.total_secs.saturating_add(add_secs);
                self.segment_planned_secs = self.segment_planned_secs.saturating_add(add_secs);
                self.ends_at = Some(now + Duration::from_secs(u64::from(next_rem)));
            }
            FocusTimerPhase::Paused => {
                self.total_secs = self.total_secs.saturating_add(add_secs);
                self.segment_planned_secs = self.segment_planned_secs.saturating_add(add_secs);
                self.paused_remaining_secs = self.paused_remaining_secs.saturating_add(add_secs);
            }
            FocusTimerPhase::FocusDone => {
                self.phase = FocusTimerPhase::Focusing;
                self.total_secs = self.total_secs.saturating_add(add_secs);
                self.segment_planned_secs = add_secs;
                self.ends_at = Some(now + Duration::from_secs(u64::from(add_secs)));
                self.done_auto_dismiss_at = None;
                self.started_unix = Some(now_unix);
                self.started_mono = Some(now);
                self.paused_since_mono = None;
                self.accumulated_paused_secs = 0;
                self.distraction_switches = 0;
                self.in_distraction = false;
                self.session_recorded = false;
                if self.anchor_project.is_none() {
                    self.anchor_project = project.and_then(|p| {
                        let t = p.trim();
                        if t.is_empty() { None } else { Some(t.to_string()) }
                    });
                }
            }
            FocusTimerPhase::Breaking => {
                let rem = self.remaining_secs(now);
                let next_rem = rem.saturating_add(add_secs);
                self.total_secs = self.total_secs.saturating_add(add_secs);
                self.ends_at = Some(now + Duration::from_secs(u64::from(next_rem)));
            }
            FocusTimerPhase::Idle => {
                self.start_focus_at(mins, now, now_unix, project);
            }
        }
    }

    fn actual_focused_secs(&self, now: Instant) -> u32 {
        let Some(start) = self.started_mono else {
            return 0;
        };
        let wall = now
            .saturating_duration_since(start)
            .as_secs()
            .min(u32::MAX as u64) as u32;
        let current_pause = self.paused_since_mono.map_or(0, |ps| {
            now.saturating_duration_since(ps)
                .as_secs()
                .min(u32::MAX as u64) as u32
        });
        wall.saturating_sub(self.accumulated_paused_secs.saturating_add(current_pause))
    }

    fn take_session_record(
        &mut self,
        now: Instant,
        now_unix: i64,
        completed: bool,
    ) -> Option<FocusSessionRecord> {
        if self.session_recorded {
            return None;
        }
        let start_unix = self.started_unix?;
        let actual = self.actual_focused_secs(now);
        let effective_actual = if completed {
            actual.max(self.segment_planned_secs.min(self.total_secs)).max(1)
        } else {
            if actual < ABORTED_FOCUS_MIN_SECS {
                return None;
            }
            actual
        };
        self.session_recorded = true;
        let end_unix = now_unix.max(start_unix + 1);
        Some(FocusSessionRecord {
            id: format!("fs-{start_unix}-{end_unix}"),
            start_unix,
            end_unix,
            planned_secs: self.segment_planned_secs.max(60),
            actual_secs: effective_actual,
            distractions: self.distraction_switches,
            completed,
            project: self.anchor_project.clone(),
        })
    }

    fn stop_and_take_aborted_record(
        &mut self,
        now: Instant,
        now_unix: i64,
    ) -> Option<FocusSessionRecord> {
        let rec = if matches!(self.phase, FocusTimerPhase::Focusing | FocusTimerPhase::Paused) {
            self.take_session_record(now, now_unix, false)
        } else {
            None
        };
        self.stop();
        rec
    }

    fn stop(&mut self) {
        self.phase = FocusTimerPhase::Idle;
        self.total_secs = 0;
        self.segment_planned_secs = 0;
        self.ends_at = None;
        self.paused_remaining_secs = 0;
        self.done_auto_dismiss_at = None;
        self.started_unix = None;
        self.started_mono = None;
        self.paused_since_mono = None;
        self.accumulated_paused_secs = 0;
        self.distraction_switches = 0;
        self.in_distraction = false;
        self.session_recorded = false;
        self.anchor_project = None;
    }

    fn needs_second_tick(&self) -> bool {
        matches!(
            self.phase,
            FocusTimerPhase::Focusing | FocusTimerPhase::FocusDone | FocusTimerPhase::Breaking
        )
    }

    fn remaining_secs(&self, now: Instant) -> u32 {
        match self.phase {
            FocusTimerPhase::Focusing | FocusTimerPhase::Breaking => self
                .ends_at
                .map(|end| {
                    let rem = end.saturating_duration_since(now);
                    if rem.is_zero() {
                        0
                    } else {
                        ((rem.as_millis() + 999) / 1000).min(u32::MAX as u128) as u32
                    }
                })
                .unwrap_or(0),
            FocusTimerPhase::Paused => self.paused_remaining_secs,
            FocusTimerPhase::FocusDone => self
                .done_auto_dismiss_at
                .map(|end| {
                    let rem = end.saturating_duration_since(now);
                    if rem.is_zero() {
                        0
                    } else {
                        ((rem.as_millis() + 999) / 1000).min(u32::MAX as u128) as u32
                    }
                })
                .unwrap_or(0),
            FocusTimerPhase::Idle => 0,
        }
    }

    fn ends_at_unix(&self, now: Instant, now_unix: i64) -> Option<i64> {
        match self.phase {
            FocusTimerPhase::Focusing | FocusTimerPhase::Breaking => {
                Some(now_unix.saturating_add(i64::from(self.remaining_secs(now))))
            }
            FocusTimerPhase::Paused | FocusTimerPhase::FocusDone | FocusTimerPhase::Idle => None,
        }
    }

    fn to_runtime_state(
        &self,
        now: Instant,
        now_unix: i64,
        hotkey_warning: Option<&str>,
    ) -> DaemonRuntimeState {
        DaemonRuntimeState {
            pid: std::process::id(),
            updated_at: now_unix,
            timer_phase: self.phase,
            timer_ends_at_unix: self.ends_at_unix(now, now_unix),
            timer_remaining_secs: self.remaining_secs(now),
            timer_total_secs: self.total_secs,
            timer_distractions: self.distraction_switches,
            hotkey_warning: hotkey_warning.map(str::to_string),
        }
    }

    /// Returns `true` iff `distraction_switches` incremented (for transition-only persistence).
    fn observe_distraction(&mut self, is_distracting: bool) -> bool {
        if self.phase != FocusTimerPhase::Focusing {
            self.in_distraction = false;
            return false;
        }
        let mut incremented = false;
        if is_distracting && !self.in_distraction {
            self.distraction_switches = self.distraction_switches.saturating_add(1);
            incremented = true;
        }
        self.in_distraction = is_distracting;
        incremented
    }

    #[cfg(test)]
    fn tick(&mut self, now: Instant) -> TimerTickOutcome {
        self.tick_with_hover(now, false)
    }

    fn tick_with_hover(&mut self, now: Instant, hovered_or_menu: bool) -> TimerTickOutcome {
        match self.phase {
            FocusTimerPhase::Focusing => {
                let Some(end) = self.ends_at else {
                    return TimerTickOutcome::None;
                };
                if now < end {
                    return TimerTickOutcome::None;
                }
                self.phase = FocusTimerPhase::FocusDone;
                self.ends_at = None;
                self.done_auto_dismiss_at =
                    Some(now + Duration::from_secs(FOCUS_DONE_AUTO_DISMISS_SECS));
                self.in_distraction = false;
                TimerTickOutcome::FocusCompleted
            }
            FocusTimerPhase::FocusDone => {
                if hovered_or_menu {
                    // Hover/menu protection: keep FocusDone visible while user interacts
                    self.done_auto_dismiss_at =
                        Some(now + Duration::from_secs(FOCUS_DONE_AUTO_DISMISS_SECS));
                    return TimerTickOutcome::None;
                }
                if self.done_auto_dismiss_at.is_some_and(|end| now >= end) {
                    self.stop();
                    return TimerTickOutcome::FocusDoneDismissed;
                }
                TimerTickOutcome::None
            }
            FocusTimerPhase::Breaking => {
                let Some(end) = self.ends_at else {
                    return TimerTickOutcome::None;
                };
                if now < end {
                    return TimerTickOutcome::None;
                }
                self.stop();
                TimerTickOutcome::BreakCompleted
            }
            FocusTimerPhase::Paused | FocusTimerPhase::Idle => TimerTickOutcome::None,
        }
    }
}

/// Runs automatic retention cleanup at most once per calendar day when `retention_days > 0`
/// and not in `--demo` mode.
fn maybe_run_retention_purge(
    demo: bool,
    store: &DataStore,
    retention_days: u32,
    today: NaiveDate,
    last_retention_date: &mut Option<NaiveDate>,
) -> usize {
    if demo || retention_days == 0 || *last_retention_date == Some(today) {
        return 0;
    }
    *last_retention_date = Some(today);
    purge_before_days(store, retention_days).unwrap_or(0)
}

/// Builds today's Markdown report for the tray "Copy Today's Markdown" action, strictly isolating
/// `--demo` from the user's real `DataStore` and enforcing `Redactor::for_export` (sensitive lock).
fn build_tray_daily_markdown(
    demo: bool,
    store: &DataStore,
    config: &AppConfig,
    today: NaiveDate,
) -> String {
    let snap = if demo {
        build_demo_snapshot(default_demo_date(), config.theme, config.privacy_mode)
    } else {
        store.load_dashboard_snapshot(today, false)
    };
    let mut redactor = Redactor::for_export(config.privacy_mode, config.language, &snap.rules);
    generate_markdown_report(
        &snap.day,
        &snap.rhythm,
        ReportScope::Daily,
        ReportVerbosity::Compact,
        &mut redactor,
        config.language,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoSurfaceReason {
    Pinned,
    FocusTimer,
    DistractionAlert,
    StretchAlert,
    TempState,
}

impl AutoSurfaceReason {
    const fn is_nudge(self) -> bool {
        matches!(self, Self::DistractionAlert | Self::StretchAlert)
    }
}

#[derive(Debug, Default, Clone)]
struct NudgeSnoozeState {
    distraction_until: Option<Instant>,
    stretch_until: Option<Instant>,
}

impl NudgeSnoozeState {
    fn clear_if_recovered(&mut self, distraction_secs: u32, continuous_secs: u32) {
        if distraction_secs == 0 {
            self.distraction_until = None;
        }
        if continuous_secs == 0 {
            self.stretch_until = None;
        }
    }

    fn snooze(&mut self, reason: AutoSurfaceReason, now: Instant) {
        let until = now + NUDGE_SNOOZE_DURATION;
        match reason {
            AutoSurfaceReason::DistractionAlert => self.distraction_until = Some(until),
            AutoSurfaceReason::StretchAlert => self.stretch_until = Some(until),
            _ => {}
        }
    }

    fn is_distraction_snoozed(&self, now: Instant) -> bool {
        self.distraction_until.is_some_and(|u| now < u)
    }

    fn is_stretch_snoozed(&self, now: Instant) -> bool {
        self.stretch_until.is_some_and(|u| now < u)
    }
}

/// Pure decision function for smart on-demand capsule visibility.
fn resolve_surface_reason(
    cfg: &CapsuleConfig,
    capsule: &LiveCapsuleState,
    timer_phase: FocusTimerPhase,
    privacy_mode: bool,
    snooze: &NudgeSnoozeState,
    no_ui: bool,
    now: Instant,
) -> Option<AutoSurfaceReason> {
    if no_ui || cfg.tray_hover_mode {
        return None;
    }
    if timer_phase.is_active() {
        return Some(AutoSurfaceReason::FocusTimer);
    }
    if !capsule.tracking_paused {
        if cfg.auto_surface_distraction_mins > 0
            && capsule.distraction_streak_secs
                >= cfg.auto_surface_distraction_mins.saturating_mul(60)
            && !snooze.is_distraction_snoozed(now)
        {
            return Some(AutoSurfaceReason::DistractionAlert);
        }
        if cfg.auto_surface_stretch_mins > 0
            && capsule.continuous_screen_secs >= cfg.auto_surface_stretch_mins.saturating_mul(60)
            && !snooze.is_stretch_snoozed(now)
        {
            return Some(AutoSurfaceReason::StretchAlert);
        }
    }
    if cfg.visible {
        return Some(AutoSurfaceReason::Pinned);
    }
    if cfg.auto_surface_temp_states && (capsule.tracking_paused || privacy_mode) {
        return Some(AutoSurfaceReason::TempState);
    }
    None
}

/// Pure policy deciding whether top-edge auto-hide should be active.
///
/// - When the capsule is explicitly pinned (`cfg.visible == true`) with `top_auto_hide == true`,
///   top-edge auto-hide ALWAYS remains respected — including when soft stretch/distraction nudges
///   or focus timers are active (the 9px peek strip already color-codes every state, and hovering
///   the top edge expands full details).
/// - In tray-only mode (`cfg.visible == false`), transient auto-surfaces stay fully expanded for
///   legibility even if `top_auto_hide` was previously left enabled in config.
fn should_enable_top_auto_hide(
    cfg: &CapsuleConfig,
    reason: Option<AutoSurfaceReason>,
    fullscreen_hidden: bool,
) -> bool {
    cfg.top_auto_hide
        && cfg.visible
        && !cfg.tray_hover_mode
        && !fullscreen_hidden
        && reason.is_some()
}

struct DaemonState {
    hwnd: HWND,
    tooltip_hwnd: HWND,
    tooltip_visible: bool,
    store: DataStore,
    config: AppConfig,
    collector: Option<CollectorHandle>,
    renderer: CapsuleRenderer,
    capsule: LiveCapsuleState,
    focus_timer: FocusTimerState,
    nudge_snooze: NudgeSnoozeState,
    capsule_shown: bool,
    tray: Option<TrayIcon>,
    icon_px: (i32, i32),
    icon_active: HICON,
    icon_privacy: HICON,
    icon_idle: HICON,
    last_tray_tip: String,
    config_save_failed: bool,
    tray_tip_scratch: String,
    monitors: Vec<MonitorDesc>,
    startup_trimmed: bool,
    taskbar_created_msg: u32,
    allow_multiple: bool,
    portable: bool,
    demo: bool,
    no_ui: bool,
    restart_args: Option<String>,
    session_ending: bool,
    pos: (i32, i32),
    hovered: bool,
    tracking_mouse: bool,
    menu_open: bool,
    drag: CapsuleDragTracker,
    top_auto_hide: TopAutoHideState,
    top_auto_hide_timer_ms: Option<u32>,
    last_rendered_peek: Option<bool>,
    last_panel_notify: Option<Instant>,
    fullscreen_hidden: bool,
    dpi: f32,
    hotkey_warning: Option<String>,
    last_retention_date: Option<NaiveDate>,
}

impl Drop for DaemonState {
    fn drop(&mut self) {
        if let Some(mut t) = self.tray.take() {
            t.remove();
        }
        if let Some(c) = self.collector.take() {
            c.shutdown();
        }
        unsafe {
            for ic in [self.icon_active, self.icon_privacy, self.icon_idle] {
                if !ic.0.is_null() {
                    let _ = DestroyIcon(ic);
                }
            }
        }
    }
}

thread_local! {
    static DAEMON: RefCell<Option<DaemonState>> = const { RefCell::new(None) };
}

fn with_daemon<R>(f: impl FnOnce(&mut DaemonState) -> R) -> Option<R> {
    DAEMON.with(|cell| {
        let mut borrow = cell.try_borrow_mut().ok()?;
        borrow.as_mut().map(f)
    })
}

/// Finishes an active left-button press/drag on the floating capsule and releases Win32 mouse
/// capture strictly AFTER `finish_drag` has cleared `drag.active`.
///
/// Win32 `ReleaseCapture()` synchronously dispatches `WM_CAPTURECHANGED` before returning; calling
/// it before `finish_drag` would re-enter `WM_CAPTURECHANGED` and cancel the click/drag early.
fn complete_capsule_left_button_up<T>(
    finish_drag: impl FnOnce() -> (bool, Option<T>),
    release_capture: impl FnOnce(),
) -> Option<T> {
    let (was_active, outcome) = finish_drag();
    if was_active {
        release_capture();
    }
    outcome
}

/// Persists `config` to disk ONLY when `demo == false` (reconciling `config.autostart`
/// against OS startup state first). Returns `true` iff disk persistence ran.
fn persist_daemon_config_if_allowed(
    demo: bool,
    store: &DataStore,
    config: &mut AppConfig,
    read_autostart: impl FnOnce() -> bool,
) -> bool {
    if demo {
        return false;
    }
    config.autostart = read_autostart();
    store.save_config(config).is_ok()
}

/// Toggles autostart state: in `--demo` mode updates only in-memory preview state with zero
/// HKCU registry or `config.json` writes; in normal mode writes the OS Run entry first.
/// Returns `true` iff OS autostart was modified and config should be saved/broadcast.
fn toggle_daemon_autostart_if_allowed(
    demo: bool,
    config: &mut AppConfig,
    read_autostart: impl FnOnce() -> bool,
    write_autostart: impl FnOnce(bool) -> bool,
) -> bool {
    if demo {
        config.autostart = !config.autostart;
        return false;
    }
    let next = !read_autostart();
    if write_autostart(next) {
        config.autostart = next;
        true
    } else {
        false
    }
}

/// Outcome of handling `CapsuleAction::ToggleAutostart` across demo, MSIX, and unpackaged builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DaemonAutostartOutcome {
    DemoPreview,
    OpenedStoreStartupSettings,
    RegistryUpdated,
    Unchanged,
}

/// Routes daemon autostart toggle:
/// - `--demo`: flips in-memory preview flag only (zero OS/disk writes)
/// - MSIX Store package: opens `ms-settings:startupapps` (zero `HKCU\...\Run` writes)
/// - Standalone unpackaged build: toggles `HKCU\...\Run` and signals config broadcast
fn handle_daemon_autostart_toggle(
    demo: bool,
    packaged_msix: bool,
    config: &mut AppConfig,
    read_autostart: impl FnOnce() -> bool,
    write_autostart: impl FnOnce(bool) -> bool,
    open_startup_settings: impl FnOnce(&str) -> bool,
) -> DaemonAutostartOutcome {
    if demo {
        config.autostart = !config.autostart;
        return DaemonAutostartOutcome::DemoPreview;
    }
    if packaged_msix {
        let _ = open_startup_settings(WINDOWS_STARTUP_APPS_URI);
        return DaemonAutostartOutcome::OpenedStoreStartupSettings;
    }
    if toggle_daemon_autostart_if_allowed(false, config, read_autostart, write_autostart) {
        DaemonAutostartOutcome::RegistryUpdated
    } else {
        DaemonAutostartOutcome::Unchanged
    }
}

/// Runs the native context menu strictly OUTSIDE the `DAEMON` `RefCell` borrow so
/// re-entrant Win32 messages (`WM_TIMER`, `WM_APP_COLLECTOR_EVENT`, `WM_MOUSEMOVE`)
/// arriving inside `TrackPopupMenu`'s modal loop can never panic across FFI.
fn show_context_menu_outside_borrow() {
    let menu_params = with_daemon(|d| {
        d.hide_tooltip();
        d.menu_open = true;
        d.top_auto_hide.leave_since = None;
        let now = Instant::now();
        let pause_rem = d
            .collector
            .as_ref()
            .and_then(|c| c.pause_remaining_secs());
        let active_nudge = d
            .active_surface_reason(now)
            .is_some_and(AutoSurfaceReason::is_nudge);
        (
            d.hwnd,
            d.config.capsule.clone(),
            ContextMenuState {
                theme_mode: d.config.theme,
                privacy_mode: d.config.privacy_mode,
                language: d.config.language,
                autostart: if d.demo {
                    d.config.autostart
                } else {
                    is_autostart_enabled()
                },
                is_packaged_msix: !d.demo && is_packaged_msix(),
                paused: d.capsule.tracking_paused,
                pause_remaining_secs: pause_rem,
                timer_phase: d.focus_timer.phase,
                timer_remaining_secs: d.focus_timer.remaining_secs(now),
                active_nudge,
                recent_away_span: d.capsule.recent_away_span,
            },
        )
    });
    let Some((hwnd, cap_cfg, menu_state)) = menu_params else {
        return;
    };
    let action = CapsuleRenderer::show_context_menu_full(hwnd, &cap_cfg, menu_state);
    with_daemon(|d| {
        d.menu_open = false;
        d.top_auto_hide.leave_since = None;
        if let Some(act) = action {
            d.handle_menu_action(act);
        }
    });
}

impl DaemonState {
    fn spawn_args(&self, tab: DashboardTab) -> PanelSpawnArgs {
        self.spawn_args_mode(tab, false)
    }

    fn spawn_args_mode(&self, tab: DashboardTab, popover: bool) -> PanelSpawnArgs {
        PanelSpawnArgs {
            tab,
            popover,
            date: None,
            demo: self.demo,
            theme: Some(self.config.theme),
            privacy: Some(self.config.privacy_mode),
            lang: if self.demo { Some(self.config.language) } else { None },
            portable: self.portable,
            data_dir: Some(self.store.dir().root.clone()),
            allow_multiple: self.allow_multiple,
            offline_log: false,
            offline_span: None,
        }
    }

    fn active_surface_reason(&self, now: Instant) -> Option<AutoSurfaceReason> {
        resolve_surface_reason(
            &self.config.capsule,
            &self.capsule,
            self.focus_timer.phase,
            self.config.privacy_mode,
            &self.nudge_snooze,
            self.no_ui,
            now,
        )
    }

    fn should_show_capsule(&self, now: Instant) -> bool {
        self.active_surface_reason(now).is_some()
    }

    fn rendered_capsule(&self, now: Instant) -> LiveCapsuleState {
        let mut st = self.capsule.clone();
        st.privacy_mode = self.config.privacy_mode;
        st.language = self.config.language;
        if st.today_deep_goal_secs == 0 {
            st.today_deep_goal_secs = self.config.collector.daily_deep_goal_secs;
        }
        if st.deep_focus_min_secs == 0 {
            st.deep_focus_min_secs = self.config.collector.deep_focus_min_secs;
        }
        st.timer_phase = self.focus_timer.phase;
        st.timer_remaining_secs = self.focus_timer.remaining_secs(now);
        st.timer_total_secs = self.focus_timer.total_secs;
        st.timer_distractions = self.focus_timer.distraction_switches;
        match self.active_surface_reason(now) {
            Some(AutoSurfaceReason::FocusTimer) => {
                st.status = match self.focus_timer.phase {
                    FocusTimerPhase::Focusing | FocusTimerPhase::Paused => {
                        CapsuleStatus::FocusTimer
                    }
                    FocusTimerPhase::FocusDone | FocusTimerPhase::Breaking => {
                        CapsuleStatus::FocusBreak
                    }
                    FocusTimerPhase::Idle => st.status,
                };
            }
            Some(AutoSurfaceReason::DistractionAlert) => {
                st.status = CapsuleStatus::DistractionAlert;
            }
            Some(AutoSurfaceReason::StretchAlert) => {
                st.status = CapsuleStatus::StretchAlert;
            }
            _ => {}
        }
        if st.privacy_mode {
            let mut redactor = Redactor::new(true, self.config.language);
            st = redactor.redact_capsule_state(&st);
        }
        st
    }

    fn current_focus_project_hint(&self) -> Option<String> {
        if !self.demo {
            if let Some(proj) = self
                .store
                .load_live_state()
                .and_then(|l| l.current_segment)
                .and_then(|s| s.proj)
                .filter(|p| !p.trim().is_empty())
            {
                return Some(proj);
            }
        }
        if !self.capsule.privacy_mode
            && !self.capsule.label.is_empty()
            && self.capsule.label != self.capsule.app_name
        {
            Some(self.capsule.label.clone())
        } else {
            None
        }
    }

    fn persist_daemon_runtime(&self, now: Instant) {
        if self.demo {
            return;
        }
        let state = self.focus_timer.to_runtime_state(
            now,
            Local::now().timestamp(),
            self.hotkey_warning.as_deref(),
        );
        let _ = self.store.save_daemon_runtime(&state);
    }

    fn persist_focus_session_record(&self, rec: &FocusSessionRecord) {
        if self.demo {
            return;
        }
        let today = Local::now().date_naive();
        let _ = self.store.append_focus_session(today, rec);
    }

    fn sync_global_hotkeys(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unregister_global_hotkey(self.hwnd, HOTKEY_ID_PRIVACY);
        unregister_global_hotkey(self.hwnd, HOTKEY_ID_QUICK_FOCUS);

        let prev_warning = self.hotkey_warning.clone();
        if self.no_ui || !self.config.hotkeys.enabled {
            self.hotkey_warning = None;
        } else {
            let mut warnings = Vec::new();
            let priv_spec = self.config.hotkeys.toggle_privacy.trim();
            if !priv_spec.is_empty() {
                if let Err(e) = register_global_hotkey(self.hwnd, HOTKEY_ID_PRIVACY, priv_spec) {
                    warnings.push(e);
                }
            }
            let focus_spec = self.config.hotkeys.quick_focus.trim();
            if !focus_spec.is_empty() {
                if let Err(e) =
                    register_global_hotkey(self.hwnd, HOTKEY_ID_QUICK_FOCUS, focus_spec)
                {
                    warnings.push(e);
                }
            }
            self.hotkey_warning = if warnings.is_empty() {
                None
            } else {
                Some(warnings.join("；"))
            };
        }

        if self.hotkey_warning != prev_warning {
            self.persist_daemon_runtime(Instant::now());
            let _ = notify_panel_data_updated();
        }
    }

    fn check_retention_if_needed(&mut self) {
        let today = Local::now().date_naive();
        let removed = maybe_run_retention_purge(
            self.demo,
            &self.store,
            self.config.collector.retention_days,
            today,
            &mut self.last_retention_date,
        );
        if removed > 0 {
            if let Some(c) = &self.collector {
                c.sync_after_purge();
            }
            let _ = notify_panel_data_updated();
        }
    }

    fn sync_focus_timer_tick(&self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            if self.focus_timer.needs_second_tick() {
                let _ = SetTimer(self.hwnd, TIMER_FOCUS_TICK, 1_000, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_FOCUS_TICK);
            }
        }
    }

    fn start_focus_timer(&mut self, mins: u32) {
        let now = Instant::now();
        let now_unix = Local::now().timestamp();
        if let Some(aborted) = self.focus_timer.stop_and_take_aborted_record(now, now_unix) {
            self.persist_focus_session_record(&aborted);
        }
        let proj = self.current_focus_project_hint();
        self.focus_timer.start_focus_at(mins, now, now_unix, proj);
        self.sync_focus_timer_tick();
        self.persist_daemon_runtime(now);
        self.sync_tray_icon_and_tip();
        self.sync_visibility_and_topmost();
        let _ = notify_panel_data_updated();
    }

    fn start_break_timer(&mut self, mins: u32) {
        let now = Instant::now();
        let now_unix = Local::now().timestamp();
        if let Some(aborted) = self.focus_timer.stop_and_take_aborted_record(now, now_unix) {
            self.persist_focus_session_record(&aborted);
        }
        self.focus_timer.start_break(mins, now);
        self.sync_focus_timer_tick();
        self.persist_daemon_runtime(now);
        self.sync_tray_icon_and_tip();
        self.sync_visibility_and_topmost();
        let _ = notify_panel_data_updated();
    }

    fn toggle_pause_focus_timer(&mut self) {
        let now = Instant::now();
        if self.focus_timer.toggle_pause(now) {
            self.sync_focus_timer_tick();
            self.persist_daemon_runtime(now);
            self.sync_tray_icon_and_tip();
            self.sync_visibility_and_topmost();
            let _ = notify_panel_data_updated();
        }
    }

    fn extend_focus_timer(&mut self, mins: u32) {
        let now = Instant::now();
        let now_unix = Local::now().timestamp();
        let proj = self.current_focus_project_hint();
        self.focus_timer.extend_minutes_at(mins, now, now_unix, proj);
        self.sync_focus_timer_tick();
        self.persist_daemon_runtime(now);
        self.sync_tray_icon_and_tip();
        self.sync_visibility_and_topmost();
        let _ = notify_panel_data_updated();
    }

    fn stop_focus_timer(&mut self) {
        let now = Instant::now();
        let now_unix = Local::now().timestamp();
        if let Some(aborted) = self.focus_timer.stop_and_take_aborted_record(now, now_unix) {
            self.persist_focus_session_record(&aborted);
        }
        self.sync_focus_timer_tick();
        self.persist_daemon_runtime(now);
        self.sync_tray_icon_and_tip();
        self.sync_visibility_and_topmost();
        let _ = notify_panel_data_updated();
    }

    fn apply_focus_timer_cmd(&mut self, cmd: FocusTimerIpcCmd) {
        match cmd {
            FocusTimerIpcCmd::StartFocus(mins) => self.start_focus_timer(mins),
            FocusTimerIpcCmd::StartBreak(mins) => self.start_break_timer(mins),
            FocusTimerIpcCmd::TogglePause => self.toggle_pause_focus_timer(),
            FocusTimerIpcCmd::ExtendFocus(mins) => self.extend_focus_timer(mins),
            FocusTimerIpcCmd::Stop => self.stop_focus_timer(),
        }
    }

    fn is_top_auto_hide_active(&self) -> bool {
        let now = Instant::now();
        if !should_enable_top_auto_hide(
            &self.config.capsule,
            self.active_surface_reason(now),
            self.fullscreen_hidden,
        ) {
            return false;
        }
        let (_, mon) = self.resolve_live_monitor();
        let scale = (self.dpi / 96.0).max(0.75);
        let shadow_px = (SHADOW_PAD_DIP * scale).round() as i32;
        is_pill_top_docked(
            mon.work,
            self.config.capsule.dock_anchor,
            self.config.capsule.custom_pos,
            shadow_px,
            scale,
        )
    }

    fn is_top_peek_collapsed(&self) -> bool {
        self.is_top_auto_hide_active() && !self.top_auto_hide.expanded && !self.drag.dragging
    }

    fn ensure_icon(&mut self, kind: TrayIconKind) -> HICON {
        if self.no_ui {
            return HICON::default();
        }
        let (slot, res_id) = match kind {
            TrayIconKind::Active => (&mut self.icon_active, RES_ICON_ACTIVE),
            TrayIconKind::Privacy => (&mut self.icon_privacy, RES_ICON_PRIVACY),
            TrayIconKind::Idle => (&mut self.icon_idle, RES_ICON_IDLE),
        };
        if slot.0.is_null() {
            let (w, h) = self.icon_px;
            *slot = load_res_icon(res_id, w.max(16), h.max(16));
        }
        *slot
    }

    fn set_layered_style(&self, layered: bool) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let cur = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let bit = WS_EX_LAYERED.0 as isize;
            let next = if layered { cur | bit } else { cur & !bit };
            if next != cur {
                let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, next);
            }
        }
    }

    fn ensure_tooltip_hwnd(&mut self) -> HWND {
        if !self.tooltip_hwnd.0.is_null() || self.no_ui {
            return self.tooltip_hwnd;
        }
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return HWND::default();
            };
            self.tooltip_hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOPMOST
                    | WS_EX_TRANSPARENT,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                hinst,
                None,
            )
            .unwrap_or_default();
        }
        self.tooltip_hwnd
    }

    fn destroy_tooltip_hwnd(&mut self) {
        self.hide_tooltip();
        if !self.tooltip_hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.tooltip_hwnd);
            }
            self.tooltip_hwnd = HWND::default();
        }
    }

    /// Releases GDI DIB surfaces, layered redirection backing store, lazy tooltip HWND,
    /// cached monitor list, and trims resident heap/working set when the capsule is hidden.
    fn release_hidden_capsule_resources(&mut self) {
        self.destroy_tooltip_hwnd();
        self.renderer.release_surfaces();
        self.set_layered_style(false);
        self.monitors = Vec::new();
        self.last_rendered_peek = None;
        compact_heap_and_trim_working_set();
    }

    fn effective_dpi_for_monitor(&self, raw_dpi: f32) -> f32 {
        (raw_dpi.max(96.0)
            * self
                .config
                .effective_capsule_scale(windows_text_scale_pct()))
        .max(72.0)
    }

    fn refresh_monitors_and_dpi(&mut self) {
        self.monitors = get_monitors();
        let (idx, mon) = if let Some((cx, cy)) = self.config.capsule.custom_pos {
            monitor_index_and_desc_for_point_in_list(&self.monitors, cx + 100, cy + 20)
        } else if let Some(m) = self.monitors.get(self.config.capsule.monitor_index) {
            (self.config.capsule.monitor_index, *m)
        } else {
            monitor_index_and_desc_for_point_in_list(&self.monitors, 0, 0)
        };
        self.config.capsule.monitor_index = idx;
        let (wcx, wcy) = monitor_work_center(mon.work);
        self.dpi = self.effective_dpi_for_monitor(dpi_for_point(wcx, wcy));
    }

    fn resolve_live_monitor_from(&self, mons: &[MonitorDesc]) -> (usize, MonitorDesc) {
        let (ew, eh) = self.resolved_expanded_px_size();
        if self.drag.dragging {
            let (pw, ph) = self.renderer.last_px_size();
            let w = if pw > 0 { pw } else { ew };
            let h = if ph > 0 { ph } else { eh };
            return monitor_index_and_desc_for_point_in_list(
                mons,
                self.pos.0 + w / 2,
                self.pos.1 + h / 2,
            );
        }
        if let Some((cx, cy)) = self.config.capsule.custom_pos {
            return monitor_index_and_desc_for_point_in_list(mons, cx + ew / 2, cy + eh / 2);
        }
        if let Some(m) = mons.get(self.config.capsule.monitor_index) {
            return (self.config.capsule.monitor_index, *m);
        }
        (
            0,
            mons.first().copied().unwrap_or(MonitorDesc {
                monitor: RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
                work: RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1040,
                },
            }),
        )
    }

    /// Resolves the capsule's live `(monitor_index, MonitorDesc)` from its actual screen coordinates
    /// (when custom-positioned or actively dragged), falling back to `config.capsule.monitor_index`.
    fn resolve_live_monitor(&self) -> (usize, MonitorDesc) {
        if !self.monitors.is_empty() {
            return self.resolve_live_monitor_from(&self.monitors);
        }
        let mons = get_monitors();
        self.resolve_live_monitor_from(&mons)
    }

    fn active_monitor_top(&self) -> i32 {
        let (_, mon) = self.resolve_live_monitor();
        mon.work.top
    }

    fn assert_capsule_zorder(&self, ensure_shown: bool) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let z = if self.config.capsule.topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            let _ = SetWindowPos(self.hwnd, z, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            if ensure_shown {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    fn stop_top_auto_hide_timer(&mut self) {
        self.top_auto_hide_timer_ms = None;
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_TOP_AUTO_HIDE);
            }
        }
    }

    fn sync_top_auto_hide_timer(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let desired_ms = if self.is_top_auto_hide_active() {
            Some(if self.top_auto_hide.expanded {
                TOP_AUTO_HIDE_EXPANDED_POLL_MS
            } else {
                TOP_AUTO_HIDE_COLLAPSED_POLL_MS
            })
        } else {
            None
        };
        if desired_ms == self.top_auto_hide_timer_ms {
            return;
        }
        match desired_ms {
            Some(interval) => {
                unsafe {
                    let _ = SetTimer(self.hwnd, TIMER_TOP_AUTO_HIDE, interval, None);
                }
                self.top_auto_hide_timer_ms = Some(interval);
            }
            None => self.stop_top_auto_hide_timer(),
        }
    }

    fn expand_top_auto_hide(&mut self) {
        if !self.is_top_auto_hide_active() {
            return;
        }
        let newly_expanded = self.top_auto_hide.expand();
        self.sync_top_auto_hide_timer();
        if newly_expanded {
            self.assert_capsule_zorder(true);
            self.redraw_capsule();
        }
    }

    fn resolved_expanded_px_size(&self) -> (i32, i32) {
        if self.top_auto_hide.expanded_px_size.0 > 0 && self.top_auto_hide.expanded_px_size.1 > 0 {
            return self.top_auto_hide.expanded_px_size;
        }
        let scale = (self.dpi / 96.0).max(0.75);
        let w_dip = if self.config.capsule.compact {
            PILL_W_MIN_DIP
        } else {
            PILL_W_MAX_DIP
        };
        let h_dip = if self.config.capsule.compact {
            PILL_H_MINI_DIP
        } else {
            PILL_H_STD_DIP
        };
        (
            ((w_dip + SHADOW_PAD_DIP * 2.0) * scale).round() as i32,
            ((h_dip + SHADOW_PAD_DIP * 2.0) * scale).round() as i32,
        )
    }

    fn compute_dock_position(
        &mut self,
        px_w: i32,
        px_h: i32,
        collapsed_peek: bool,
    ) -> (i32, i32) {
        let (_, mon) = self.resolve_live_monitor();
        let work = mon.work;
        let scale = (self.dpi / 96.0).max(0.75);
        let shadow_px = (SHADOW_PAD_DIP * scale).round() as i32;
        let (exp_w, exp_h) = if !collapsed_peek && px_w > 0 && px_h > 0 {
            (px_w, px_h)
        } else {
            self.resolved_expanded_px_size()
        };
        let expanded_pos = if let Some((cx, cy)) = self.config.capsule.custom_pos {
            clamp_pos_to_monitor_work(work, cx, cy, exp_w, exp_h, shadow_px)
        } else {
            compute_dock_pos(
                work,
                self.config.capsule.dock_anchor,
                exp_w,
                exp_h,
                shadow_px,
                scale,
            )
        };
        self.top_auto_hide.expanded_rect = Some(RECT {
            left: expanded_pos.0 + shadow_px,
            top: expanded_pos.1 + shadow_px,
            right: expanded_pos.0 + exp_w - shadow_px,
            bottom: expanded_pos.1 + exp_h - shadow_px,
        });
        if collapsed_peek {
            let peek_w = (daydial_ui::capsule::PEEK_W_DIP * scale).round() as i32;
            let (px, py) = compute_top_peek_pos(work, expanded_pos, exp_w, peek_w, shadow_px);
            return (px, py);
        }
        expanded_pos
    }

    fn redraw_capsule(&mut self) {
        let now = Instant::now();
        if self.hwnd.0.is_null() || !self.should_show_capsule(now) || self.fullscreen_hidden {
            return;
        }
        if self.monitors.is_empty() {
            self.monitors = get_monitors();
        }
        self.set_layered_style(true);
        let render_state = self.rendered_capsule(now);
        let peek = self.is_top_peek_collapsed();
        let (w, h) = if peek {
            self.resolved_expanded_px_size()
        } else {
            let (lw, lh) = self.renderer.last_px_size();
            if lw > 0 && lh > 0 && self.last_rendered_peek == Some(false) {
                (lw, lh)
            } else {
                self.resolved_expanded_px_size()
            }
        };
        if !self.drag.dragging {
            self.pos = self.compute_dock_position(w, h, peek);
        }
        if let Ok((nw, nh)) = self.renderer.present_to_hwnd(
            self.hwnd,
            self.pos,
            &render_state,
            &self.config.capsule,
            self.config.theme,
            self.dpi,
            self.hovered,
            peek,
        ) {
            self.last_rendered_peek = Some(peek);
            if !peek {
                self.top_auto_hide.expanded_px_size = (nw, nh);
                if (nw != w || nh != h) && !self.drag.dragging {
                    self.pos = self.compute_dock_position(nw, nh, false);
                    let _ = self.renderer.present_to_hwnd(
                        self.hwnd,
                        self.pos,
                        &render_state,
                        &self.config.capsule,
                        self.config.theme,
                        self.dpi,
                        self.hovered,
                        false,
                    );
                } else {
                    let scale = (self.dpi / 96.0).max(0.75);
                    let shadow_px = (SHADOW_PAD_DIP * scale).round() as i32;
                    self.top_auto_hide.expanded_rect = Some(RECT {
                        left: self.pos.0 + shadow_px,
                        top: self.pos.1 + shadow_px,
                        right: self.pos.0 + nw - shadow_px,
                        bottom: self.pos.1 + nh - shadow_px,
                    });
                }
            }
        }
    }

    fn sync_tray_icon_and_tip(&mut self) {
        if self.tray.is_none() {
            return;
        }
        let now = Instant::now();
        let recording_failed = !self.demo
            && self.collector.as_ref().is_none_or(CollectorHandle::recording_failed);
        let desired_kind = if recording_failed || self.config_save_failed {
            TrayIconKind::Idle
        } else if self.config.privacy_mode {
            TrayIconKind::Privacy
        } else if self.capsule.tracking_paused
            || matches!(self.capsule.status, CapsuleStatus::Idle | CapsuleStatus::Paused)
        {
            TrayIconKind::Idle
        } else {
            TrayIconKind::Active
        };
        let desired_icon = self.ensure_icon(desired_kind);
        self.capsule.language = self.config.language;
        let is_en = self.config.language.is_en();
        format_tray_tip_into(
            &mut self.tray_tip_scratch,
            &self.capsule,
            &self.focus_timer,
            self.config.privacy_mode,
            now,
        );
        if recording_failed {
            self.tray_tip_scratch.clear();
            self.tray_tip_scratch.push_str(tr(
                is_en,
                "DayDial · 采集或写入异常，记录可能不完整。请检查数据目录并重启。",
                "DayDial · Recording/write error. Check data folder permissions and restart.",
            ));
        } else if self.config_save_failed {
            self.tray_tip_scratch.clear();
            self.tray_tip_scratch.push_str(tr(
                is_en,
                "DayDial · 设置未保存。请检查数据目录权限和可用空间。",
                "DayDial · Settings not saved. Check data folder permissions and disk space.",
            ));
        }
        let tip_changed = self.tray_tip_scratch != self.last_tray_tip;
        if let Some(tray) = &mut self.tray {
            if !desired_icon.0.is_null() {
                tray.update_icon(desired_icon);
            }
            if tip_changed {
                tray.update_tooltip(&self.tray_tip_scratch);
            }
        }
        if tip_changed {
            self.last_tray_tip.clear();
            self.last_tray_tip.push_str(&self.tray_tip_scratch);
        }
    }

    fn sync_visibility_and_topmost(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let now = Instant::now();
        let want_show = self.should_show_capsule(now);
        let was_shown = self.capsule_shown;
        unsafe {
            if want_show {
                let fs = self.config.capsule.hide_on_fullscreen
                    && is_true_fullscreen_app_active(self.hwnd);
                self.fullscreen_hidden = fs;
                self.capsule_shown = true;
                if fs {
                    self.hovered = false;
                    self.top_auto_hide.reset();
                    self.stop_top_auto_hide_timer();
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                    self.release_hidden_capsule_resources();
                } else {
                    if !was_shown || self.monitors.is_empty() {
                        self.refresh_monitors_and_dpi();
                    }
                    self.set_layered_style(true);
                    self.redraw_capsule();
                    self.assert_capsule_zorder(true);
                    self.sync_top_auto_hide_timer();
                }
                let _ = SetTimer(self.hwnd, TIMER_CAPSULE_TICK, 5_000, None);
            } else {
                self.capsule_shown = false;
                self.fullscreen_hidden = false;
                self.hovered = false;
                self.hide_tooltip();
                let _ = KillTimer(self.hwnd, TIMER_CAPSULE_TICK);
                self.stop_top_auto_hide_timer();
                self.top_auto_hide.reset();
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                if was_shown {
                    self.release_hidden_capsule_resources();
                }
            }
        }
    }

    fn save_config_and_broadcast(&mut self) {
        if persist_daemon_config_if_allowed(
            self.demo,
            &self.store,
            &mut self.config,
            is_autostart_enabled,
        ) {
            self.config_save_failed = false;
            broadcast_config_sync(self.hwnd);
        } else if !self.demo {
            self.config_save_failed = true;
        }
        self.sync_tray_icon_and_tip();
    }

    fn handle_menu_action(&mut self, action: CapsuleAction) {
        match action {
            CapsuleAction::OpenDashboard => {
                let args = self.spawn_args(DashboardTab::Today);
                let _ = open_or_focus_panel(&args);
            }
            CapsuleAction::OpenOfflineLog(span) => {
                let mut args = self.spawn_args(DashboardTab::Today);
                args.offline_log = true;
                args.offline_span = span;
                let _ = open_or_focus_panel_offline_log(&args);
            }
            CapsuleAction::CopyDailyMarkdown => {
                let copied = {
                    let today = Local::now().date_naive();
                    let md = build_tray_daily_markdown(self.demo, &self.store, &self.config, today);
                    copy_text_to_clipboard(&md)
                };
                if let Some(tray) = &self.tray {
                    let is_en = self.config.language.is_en();
                    if copied {
                        let body = if self.demo {
                            tr(
                                is_en,
                                "已复制演示数据今日 Markdown 日报到剪贴板",
                                "Copied demo daily Markdown report to clipboard",
                            )
                        } else if self.config.privacy_mode {
                            tr(
                                is_en,
                                "已复制脱敏版今日 Markdown 日报到剪贴板",
                                "Copied redacted daily Markdown report to clipboard",
                            )
                        } else {
                            tr(
                                is_en,
                                "已复制今日 Markdown 日报到剪贴板（敏感项目已自动匿名）",
                                "Copied today's Markdown report to clipboard (sensitive projects redacted)",
                            )
                        };
                        tray.show_balloon(
                            tr(is_en, "DayDial · 已复制日报", "DayDial · Report Copied"),
                            body,
                        );
                    } else {
                        tray.show_balloon(
                            "DayDial",
                            tr(
                                is_en,
                                "复制到剪贴板失败，请稍后重试",
                                "Failed to copy to clipboard. Please try again.",
                            ),
                        );
                    }
                }
                compact_heap_and_trim_working_set();
            }
            CapsuleAction::TogglePrivacy => {
                self.config.privacy_mode = !self.config.privacy_mode;
                self.capsule.privacy_mode = self.config.privacy_mode;
                self.save_config_and_broadcast();
                self.sync_tray_icon_and_tip();
                self.sync_visibility_and_topmost();
            }
            CapsuleAction::SetDisplayMode(mode) => {
                self.config.capsule.display_mode = mode;
                self.top_auto_hide.expanded_px_size = (0, 0);
                self.save_config_and_broadcast();
                self.redraw_capsule();
            }
            CapsuleAction::SetDock(anchor) => {
                let (live_idx, live_mon) = self.resolve_live_monitor();
                let (wcx, wcy) = monitor_work_center(live_mon.work);
                self.config.capsule.monitor_index = live_idx;
                self.dpi = self.effective_dpi_for_monitor(dpi_for_point(wcx, wcy));
                self.config.capsule.dock_anchor = anchor;
                self.config.capsule.custom_pos = None;
                self.config.capsule.tray_hover_mode = false;
                self.fullscreen_hidden = false;
                self.top_auto_hide.reset();
                self.top_auto_hide.expanded_px_size = (0, 0);
                self.stop_top_auto_hide_timer();
                self.save_config_and_broadcast();
                self.sync_visibility_and_topmost();
            }
            CapsuleAction::ToggleTopAutoHide => {
                self.config.capsule.top_auto_hide = !self.config.capsule.top_auto_hide;
                let (live_idx, live_mon) = self.resolve_live_monitor();
                let (wcx, wcy) = monitor_work_center(live_mon.work);
                self.config.capsule.monitor_index = live_idx;
                self.dpi = self.effective_dpi_for_monitor(dpi_for_point(wcx, wcy));
                if self.config.capsule.top_auto_hide {
                    let scale = (self.dpi / 96.0).max(0.75);
                    let shadow_px = (SHADOW_PAD_DIP * scale).round() as i32;
                    let top_margin = (4.0 * scale).round() as i32;
                    if !is_pill_top_docked(
                        live_mon.work,
                        self.config.capsule.dock_anchor,
                        self.config.capsule.custom_pos,
                        shadow_px,
                        scale,
                    ) {
                        if let Some((cx, _)) = self.config.capsule.custom_pos {
                            self.config.capsule.custom_pos =
                                Some((cx, live_mon.work.top + top_margin - shadow_px));
                        } else {
                            self.config.capsule.dock_anchor = match self.config.capsule.dock_anchor {
                                DockAnchor::BottomLeft => DockAnchor::TopLeft,
                                DockAnchor::BottomRight => DockAnchor::TopRight,
                                other => {
                                    if other.is_top() {
                                        other
                                    } else {
                                        DockAnchor::TopCenter
                                    }
                                }
                            };
                        }
                    }
                }
                self.hovered = false;
                self.hide_tooltip();
                self.top_auto_hide.reset();
                self.save_config_and_broadcast();
                if self.should_show_capsule(Instant::now()) && !self.fullscreen_hidden {
                    self.redraw_capsule();
                    self.assert_capsule_zorder(true);
                    self.sync_top_auto_hide_timer();
                } else {
                    self.stop_top_auto_hide_timer();
                }
            }
            CapsuleAction::ToggleCompact => {
                self.config.capsule.compact = !self.config.capsule.compact;
                self.top_auto_hide.expanded_px_size = (0, 0);
                self.save_config_and_broadcast();
                self.redraw_capsule();
            }
            CapsuleAction::ToggleHideFullscreen => {
                self.config.capsule.hide_on_fullscreen = !self.config.capsule.hide_on_fullscreen;
                if !self.config.capsule.hide_on_fullscreen && self.fullscreen_hidden {
                    self.fullscreen_hidden = false;
                    self.sync_visibility_and_topmost();
                }
                self.save_config_and_broadcast();
            }
            CapsuleAction::ToggleTheme => {
                self.config.theme = self.config.theme.toggle();
                self.save_config_and_broadcast();
                self.redraw_capsule();
            }
            CapsuleAction::ToggleCapsuleVisible => {
                self.config.capsule.visible = !self.config.capsule.visible;
                if self.config.capsule.visible {
                    self.config.capsule.tray_hover_mode = false;
                    self.fullscreen_hidden = false;
                    self.top_auto_hide.reset();
                    if let Some((cx, cy)) = self.config.capsule.custom_pos {
                        let (pw, ph) = self.resolved_expanded_px_size();
                        let (clamped, mon_idx, mon_dpi) = reclamp_capsule_to_monitor_with_shadow(
                            cx,
                            cy,
                            pw,
                            ph,
                            None,
                            SHADOW_PAD_DIP,
                            self.config.effective_capsule_scale(windows_text_scale_pct()),
                        );
                        self.config.capsule.custom_pos = Some(clamped);
                        self.config.capsule.monitor_index = mon_idx;
                        self.dpi = mon_dpi;
                    }
                }
                self.save_config_and_broadcast();
                self.sync_visibility_and_topmost();
            }
            CapsuleAction::ToggleAutostart => {
                if handle_daemon_autostart_toggle(
                    self.demo,
                    is_packaged_msix(),
                    &mut self.config,
                    is_autostart_enabled,
                    set_autostart_enabled,
                    open_external_url,
                ) == DaemonAutostartOutcome::RegistryUpdated
                {
                    self.save_config_and_broadcast();
                }
            }
            CapsuleAction::PauseForMinutes(mins) => {
                self.capsule.tracking_paused = true;
                self.capsule.status = CapsuleStatus::Paused;
                self.capsule.streak_secs = mins.saturating_mul(60);
                if let Some(c) = &self.collector {
                    c.pause_for(Some(Duration::from_secs(u64::from(mins) * 60)));
                }
                self.sync_tray_icon_and_tip();
                self.sync_visibility_and_topmost();
            }
            CapsuleAction::PauseIndefinite => {
                self.capsule.tracking_paused = true;
                self.capsule.status = CapsuleStatus::Paused;
                self.capsule.streak_secs = 0;
                if let Some(c) = &self.collector {
                    c.pause_for(None);
                }
                self.sync_tray_icon_and_tip();
                self.sync_visibility_and_topmost();
            }
            CapsuleAction::ResumeTracking => {
                self.capsule.tracking_paused = false;
                if let Some(c) = &self.collector {
                    c.resume();
                }
                self.sync_tray_icon_and_tip();
                self.sync_visibility_and_topmost();
            }
            CapsuleAction::TogglePause => {
                if self.capsule.tracking_paused {
                    self.capsule.tracking_paused = false;
                    if let Some(c) = &self.collector {
                        c.resume();
                    }
                } else {
                    self.capsule.tracking_paused = true;
                    self.capsule.status = CapsuleStatus::Paused;
                    self.capsule.streak_secs = 0;
                    if let Some(c) = &self.collector {
                        c.pause_for(None);
                    }
                }
                self.sync_tray_icon_and_tip();
                self.sync_visibility_and_topmost();
            }
            CapsuleAction::StartFocusTimer(mins) => {
                self.start_focus_timer(mins);
            }
            CapsuleAction::StartBreakTimer(mins) => {
                self.start_break_timer(mins);
            }
            CapsuleAction::TogglePauseFocusTimer => {
                self.toggle_pause_focus_timer();
            }
            CapsuleAction::ExtendFocusTimer(mins) => {
                self.extend_focus_timer(mins);
            }
            CapsuleAction::StopFocusTimer => {
                self.stop_focus_timer();
            }
            CapsuleAction::SnoozeNudge => {
                let now = Instant::now();
                if let Some(reason) = self.active_surface_reason(now) {
                    if reason.is_nudge() {
                        self.nudge_snooze.snooze(reason, now);
                        self.sync_visibility_and_topmost();
                    }
                }
            }
            CapsuleAction::OpenDataDir => {
                if !self.demo {
                    let _ = self.store.ensure_dirs();
                }
                open_folder_in_explorer(&self.store.dir().root);
            }
            CapsuleAction::OpenGithubRepo => {
                let _ = open_external_url(GITHUB_REPO_URL);
            }
            CapsuleAction::Quit => unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    self.hwnd,
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            },
        }
    }

    fn hide_tooltip(&mut self) {
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = KillTimer(self.hwnd, TIMER_HOVER_TOOLTIP);
            }
            if self.tooltip_visible && !self.tooltip_hwnd.0.is_null() {
                let _ = ShowWindow(self.tooltip_hwnd, SW_HIDE);
            }
        }
        self.tooltip_visible = false;
        self.renderer.release_tooltip_surface();
    }

    fn show_tooltip_now(&mut self) {
        if self.no_ui
            || !self.hovered
            || self.drag.dragging
            || self.capsule.panel_open
            || self.is_top_peek_collapsed()
        {
            return;
        }
        let tip_hwnd = self.ensure_tooltip_hwnd();
        if tip_hwnd.0.is_null() {
            return;
        }
        let (_, mon) = self.resolve_live_monitor();
        let scale = (self.dpi / 96.0).max(0.75);
        let shadow_px = (SHADOW_PAD_DIP * scale).round() as i32;
        let tip_w = ((TOOLTIP_W_DIP + SHADOW_PAD_DIP * 2.0) * scale).round() as i32;
        let tip_h = ((TOOLTIP_H_DIP + SHADOW_PAD_DIP * 2.0) * scale).round() as i32;
        let cap_px_size = self.renderer.last_px_size();
        let pos = compute_tooltip_pos_for_work(
            mon.work,
            self.pos,
            cap_px_size,
            tip_w,
            tip_h,
            shadow_px,
            scale,
        );
        let render_state = self.rendered_capsule(Instant::now());
        if self
            .renderer
            .present_tooltip_to_hwnd(
                tip_hwnd,
                pos,
                &render_state,
                self.config.theme,
                self.dpi,
            )
            .is_ok()
        {
            unsafe {
                let _ = ShowWindow(tip_hwnd, SW_SHOWNOACTIVATE);
            }
            self.tooltip_visible = true;
        }
    }
}

unsafe extern "system" fn capsule_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_msg = with_daemon(|d| d.taskbar_created_msg).unwrap_or(0);
    if taskbar_msg != 0 && msg == taskbar_msg {
        with_daemon(|d| {
            if d.no_ui {
                return;
            }
            let kind = if d.config.privacy_mode {
                TrayIconKind::Privacy
            } else {
                TrayIconKind::Active
            };
            let icon = d.ensure_icon(kind);
            d.last_tray_tip.clear();
            d.tray = Some(TrayIcon::new(hwnd, icon, "DayDial", WM_APP_TRAY));
            d.sync_tray_icon_and_tip();
        });
        return LRESULT(0);
    }

    match msg {
        WM_APP_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            match ev {
                WM_LBUTTONUP => {
                    let args = with_daemon(|d| {
                        // Also self-heal capsule visibility/z-order if stuck behind desktop/overlays
                        if d.should_show_capsule(Instant::now()) && !d.fullscreen_hidden {
                            d.redraw_capsule();
                            d.assert_capsule_zorder(true);
                            d.sync_top_auto_hide_timer();
                        }
                        d.spawn_args_mode(DashboardTab::Today, true)
                    });
                    if let Some(a) = args {
                        let _ = toggle_panel(&a);
                    }
                }
                WM_RBUTTONUP => {
                    show_context_menu_outside_borrow();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_COLLECTOR_EVENT => {
            let should_notify_panel = with_daemon(|d| {
                let now = Instant::now();
                if let Some(c) = &d.collector {
                    let prev_open = d.capsule.panel_open;
                    d.capsule = c.latest_capsule();
                    d.capsule.panel_open = prev_open;
                    d.capsule.privacy_mode = d.config.privacy_mode;
                    d.capsule.language = d.config.language;
                }
                d.nudge_snooze.clear_if_recovered(
                    d.capsule.distraction_streak_secs,
                    d.capsule.continuous_screen_secs,
                );
                if d.focus_timer
                    .observe_distraction(d.capsule.is_distracting)
                {
                    d.persist_daemon_runtime(now);
                }
                d.check_retention_if_needed();
                d.sync_tray_icon_and_tip();
                let want_show = d.should_show_capsule(now);
                if want_show != d.capsule_shown {
                    d.sync_visibility_and_topmost();
                } else if want_show {
                    d.redraw_capsule();
                    d.sync_top_auto_hide_timer();
                    if d.tooltip_visible {
                        d.show_tooltip_now();
                    }
                }
                if !d.startup_trimmed {
                    d.startup_trimmed = true;
                    unsafe {
                        let _ = KillTimer(hwnd, TIMER_STARTUP_TRIM);
                    }
                    if !d.capsule_shown {
                        compact_heap_and_trim_working_set();
                    }
                }
                if d.capsule.panel_open {
                    let due = d
                        .last_panel_notify
                        .is_none_or(|t| now.saturating_duration_since(t) >= PANEL_LIVE_NOTIFY_MIN_GAP);
                    if due {
                        d.last_panel_notify = Some(now);
                        return true;
                    }
                }
                false
            })
            .unwrap_or(false);
            if should_notify_panel {
                let _ = notify_panel_data_updated();
            }
            LRESULT(0)
        }
        WM_APP_SYNC_CONFIG => {
            with_daemon(|d| {
                if d.demo {
                    return;
                }
                let prev_scale = d.config.effective_capsule_scale(windows_text_scale_pct());
                d.config = d.store.load_config_synced(is_autostart_enabled());
                d.config.language = d.config.language.resolve(is_os_ui_english());
                if let Some(c) = &d.collector {
                    c.reload_config(d.config.clone());
                }
                d.top_auto_hide.expanded_px_size = (0, 0);
                let scale_changed =
                    (d.config.effective_capsule_scale(windows_text_scale_pct()) - prev_scale).abs()
                        >= 0.001;
                if scale_changed {
                    d.refresh_monitors_and_dpi();
                }
                if !d.is_top_auto_hide_active() {
                    d.top_auto_hide.reset();
                    d.stop_top_auto_hide_timer();
                }
                d.capsule.privacy_mode = d.config.privacy_mode;
                d.capsule.language = d.config.language;
                d.sync_global_hotkeys();
                d.check_retention_if_needed();
                d.sync_tray_icon_and_tip();
                d.sync_visibility_and_topmost();
                if scale_changed && d.tooltip_visible {
                    d.show_tooltip_now();
                }
            });
            LRESULT(0)
        }
        WM_APP_SYNC_RULES => {
            with_daemon(|d| {
                let rules = d.store.load_rules();
                if let Some(c) = &d.collector {
                    c.reload_rules(rules);
                }
                d.sync_tray_icon_and_tip();
                d.redraw_capsule();
            });
            LRESULT(0)
        }
        WM_APP_DATA_PURGED => {
            with_daemon(|d| {
                if let Some(c) = &d.collector {
                    c.sync_after_purge();
                }
                d.sync_tray_icon_and_tip();
                d.redraw_capsule();
            });
            let _ = notify_panel_data_updated();
            LRESULT(0)
        }
        WM_APP_PANEL_STATE => {
            let open = wparam.0 != 0;
            with_daemon(|d| {
                d.capsule.panel_open = open;
                if open {
                    d.hide_tooltip();
                }
                d.redraw_capsule();
            });
            LRESULT(0)
        }
        WM_APP_FLUSH_LIVE => {
            with_daemon(|d| {
                if let Some(c) = &d.collector {
                    c.flush_now();
                }
            });
            let _ = notify_panel_data_updated();
            LRESULT(0)
        }
        WM_APP_TOGGLE_PAUSE => {
            with_daemon(|d| d.handle_menu_action(CapsuleAction::TogglePause));
            LRESULT(0)
        }
        WM_APP_FOCUS_TIMER => {
            if let Some(cmd) = FocusTimerIpcCmd::decode(wparam.0, lparam.0) {
                with_daemon(|d| d.apply_focus_timer_cmd(cmd));
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            let hotkey_id = wparam.0 as i32;
            with_daemon(|d| {
                if !d.config.hotkeys.enabled {
                    return;
                }
                if hotkey_id == HOTKEY_ID_PRIVACY {
                    d.handle_menu_action(CapsuleAction::TogglePrivacy);
                } else if hotkey_id == HOTKEY_ID_QUICK_FOCUS {
                    match d.focus_timer.phase {
                        FocusTimerPhase::Focusing | FocusTimerPhase::Paused => {
                            d.toggle_pause_focus_timer();
                        }
                        FocusTimerPhase::Idle
                        | FocusTimerPhase::FocusDone
                        | FocusTimerPhase::Breaking => {
                            let mins = d.config.hotkeys.effective_quick_focus_mins();
                            d.start_focus_timer(mins);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_ACTIVATE_INSTANCE => {
            let tab = DashboardTab::from_u8(wparam.0 as u8);
            let args = with_daemon(|d| d.spawn_args_mode(tab, tab == DashboardTab::Today));
            if let Some(a) = args {
                let _ = open_or_focus_panel(&a);
            }
            LRESULT(0)
        }
        WM_APP_SHUTDOWN => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_STARTUP_TRIM => {
            let _ = KillTimer(hwnd, TIMER_STARTUP_TRIM);
            with_daemon(|d| {
                if !d.startup_trimmed {
                    d.startup_trimmed = true;
                    if !d.capsule_shown {
                        compact_heap_and_trim_working_set();
                    }
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_HOVER_TOOLTIP => {
            let _ = KillTimer(hwnd, TIMER_HOVER_TOOLTIP);
            with_daemon(|d| d.show_tooltip_now());
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_TOP_AUTO_HIDE => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            with_daemon(|d| {
                if !d.is_top_auto_hide_active() {
                    d.top_auto_hide.reset();
                    d.stop_top_auto_hide_timer();
                    return;
                }
                let mon_top = d.active_monitor_top();
                let scale = (d.dpi / 96.0).max(0.75);
                if !d.top_auto_hide.expanded {
                    if d.top_auto_hide.poll_should_expand((pt.x, pt.y), mon_top, scale) {
                        d.expand_top_auto_hide();
                    }
                    return;
                }
                let frozen = d.drag.active || d.menu_open;
                if d.top_auto_hide.poll_should_collapse(
                    (pt.x, pt.y),
                    mon_top,
                    scale,
                    Instant::now(),
                    frozen,
                ) {
                    d.hovered = false;
                    d.hide_tooltip();
                    d.assert_capsule_zorder(true);
                    d.redraw_capsule();
                    d.sync_top_auto_hide_timer();
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_FOCUS_TICK => {
            let (chime, notify_panel) = with_daemon(|d| {
                let now = Instant::now();
                let outcome = d
                    .focus_timer
                    .tick_with_hover(now, d.hovered || d.menu_open);
                d.sync_focus_timer_tick();
                d.sync_tray_icon_and_tip();
                match outcome {
                    TimerTickOutcome::FocusCompleted => {
                        let now_unix = Local::now().timestamp();
                        if let Some(rec) = d.focus_timer.take_session_record(now, now_unix, true) {
                            d.persist_focus_session_record(&rec);
                        }
                        d.persist_daemon_runtime(now);
                        d.sync_visibility_and_topmost();
                        (true, true)
                    }
                    TimerTickOutcome::FocusDoneDismissed => {
                        d.persist_daemon_runtime(now);
                        d.sync_visibility_and_topmost();
                        (false, true)
                    }
                    TimerTickOutcome::BreakCompleted => {
                        d.persist_daemon_runtime(now);
                        d.sync_visibility_and_topmost();
                        (true, true)
                    }
                    TimerTickOutcome::None => {
                        if d.should_show_capsule(now) {
                            d.redraw_capsule();
                            if d.tooltip_visible {
                                d.show_tooltip_now();
                            }
                        }
                        (false, false)
                    }
                }
            })
            .unwrap_or((false, false));
            if notify_panel {
                let _ = notify_panel_data_updated();
            }
            if chime {
                play_gentle_chime();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_CAPSULE_TICK => {
            with_daemon(|d| {
                let now = Instant::now();
                if let Some(c) = &d.collector {
                    let prev_open = d.capsule.panel_open;
                    d.capsule = c.latest_capsule();
                    d.capsule.panel_open = prev_open;
                    d.capsule.privacy_mode = d.config.privacy_mode;
                    d.capsule.language = d.config.language;
                }
                d.nudge_snooze.clear_if_recovered(
                    d.capsule.distraction_streak_secs,
                    d.capsule.continuous_screen_secs,
                );
                d.check_retention_if_needed();
                let want_show = d.should_show_capsule(now);
                if !want_show {
                    d.sync_visibility_and_topmost();
                    return;
                }
                if d.config.capsule.hide_on_fullscreen {
                    let fs = is_true_fullscreen_app_active(hwnd);
                    if fs != d.fullscreen_hidden {
                        d.fullscreen_hidden = fs;
                        if fs {
                            d.hovered = false;
                            d.top_auto_hide.reset();
                            d.stop_top_auto_hide_timer();
                            unsafe {
                                let _ = ShowWindow(hwnd, SW_HIDE);
                            }
                            d.release_hidden_capsule_resources();
                        } else {
                            d.refresh_monitors_and_dpi();
                            d.set_layered_style(true);
                            d.sync_top_auto_hide_timer();
                        }
                    }
                } else if d.fullscreen_hidden {
                    d.fullscreen_hidden = false;
                    d.refresh_monitors_and_dpi();
                    d.set_layered_style(true);
                    d.sync_top_auto_hide_timer();
                }
                // Self-heal Win+D / unlock / z-order burial while visible and not fullscreen-hidden
                if !d.fullscreen_hidden {
                    d.redraw_capsule();
                    d.sync_top_auto_hide_timer();
                    let vis = unsafe { IsWindowVisible(hwnd).as_bool() };
                    if !vis || d.config.capsule.topmost {
                        d.assert_capsule_zorder(!vis);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            with_daemon(|d| {
                if !d.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    d.tracking_mouse = true;
                }
                if d.is_top_auto_hide_active() {
                    if !d.top_auto_hide.expanded {
                        d.expand_top_auto_hide();
                    } else {
                        d.top_auto_hide.leave_since = None;
                    }
                }
                if let Some(new_pos) = d.drag.update((pt.x, pt.y)) {
                    let (_, drag_mon) = monitor_index_and_desc_for_point(pt.x, pt.y);
                    let new_dpi = d.effective_dpi_for_monitor(dpi_for_point(pt.x, pt.y));
                    if (new_dpi - d.dpi).abs() > 0.5 {
                        d.dpi = new_dpi;
                        d.top_auto_hide.expanded_px_size = (0, 0);
                    }
                    let scale = (d.dpi / 96.0).max(0.75);
                    let shadow_px = (SHADOW_PAD_DIP * scale).round() as i32;
                    let (pw, ph) = d.renderer.last_px_size();
                    d.pos = clamp_pos_to_monitor_work(
                        drag_mon.work,
                        new_pos.0,
                        new_pos.1,
                        pw,
                        ph,
                        shadow_px,
                    );
                    d.redraw_capsule();
                    return;
                }
                if !d.hovered {
                    d.hovered = true;
                    d.redraw_capsule();
                    if !d.capsule.panel_open {
                        let _ = SetTimer(hwnd, TIMER_HOVER_TOOLTIP, 450, None);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_daemon(|d| {
                d.tracking_mouse = false;
                d.hide_tooltip();
                // NEVER collapse top-auto-hide on WM_MOUSELEAVE (resizing peek -> expanded or
                // resting the pointer on the top monitor edge fires synthetic WM_MOUSELEAVE).
                // Collapse is handled exclusively by TIMER_TOP_AUTO_HIDE with screen-coordinate
                // hysteresis and a 320 ms leave grace.
                if d.hovered {
                    d.hovered = false;
                    d.redraw_capsule();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let began = with_daemon(|d| {
                d.hide_tooltip();
                d.monitors = get_monitors();
                d.drag.begin((pt.x, pt.y), d.pos);
                true
            })
            .unwrap_or(false);
            if began {
                // SAFETY: `hwnd` is the live window handle passed into `capsule_wndproc` by
                // Win32; called outside any `DAEMON` `RefCell` borrow so any synchronous
                // `WM_CAPTURECHANGED` sent to a prior capture owner cannot conflict with `DAEMON`.
                let _ = SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let clicked = complete_capsule_left_button_up(
                || {
                    with_daemon(|d| {
                        if !d.drag.active {
                            return (false, None);
                        }
                        let (pw, ph) = d.renderer.last_px_size();
                        let cx = d.pos.0 + pw / 2;
                        let cy = d.pos.1 + ph / 2;
                        let (drop_idx, drop_mon) = monitor_index_and_desc_for_point(cx, cy);
                        let drop_dpi = d.effective_dpi_for_monitor(dpi_for_point(cx, cy));
                        if (drop_dpi - d.dpi).abs() > 0.5 {
                            d.dpi = drop_dpi;
                            d.top_auto_hide.expanded_px_size = (0, 0);
                        }
                        let scale = (d.dpi / 96.0).max(0.75);
                        let shadow_px = (SHADOW_PAD_DIP * scale).round() as i32;
                        let clicked = match d.drag.finish(
                            drop_mon.work,
                            d.pos,
                            pw,
                            ph,
                            shadow_px,
                            scale,
                        ) {
                            DragReleaseOutcome::Clicked => Some(d.spawn_args(DashboardTab::Today)),
                            DragReleaseOutcome::Moved {
                                snapped_anchor,
                                custom_pos,
                            } => {
                                d.config.capsule.monitor_index = drop_idx;
                                if let Some(anchor) = snapped_anchor {
                                    d.config.capsule.dock_anchor = anchor;
                                    d.config.capsule.custom_pos = None;
                                } else {
                                    d.config.capsule.custom_pos = custom_pos;
                                }
                                if !d.is_top_auto_hide_active() {
                                    d.top_auto_hide.reset();
                                    d.stop_top_auto_hide_timer();
                                } else {
                                    d.top_auto_hide.expand();
                                    d.sync_top_auto_hide_timer();
                                }
                                d.save_config_and_broadcast();
                                d.redraw_capsule();
                                None
                            }
                            DragReleaseOutcome::None => None,
                        };
                        (true, clicked)
                    })
                    .unwrap_or((false, None))
                },
                || {
                    // SAFETY: `ReleaseCapture` takes no pointer arguments and runs strictly after
                    // `with_daemon` released its `RefCell` borrow and `d.drag.finish` cleared
                    // `d.drag.active`, so synchronous `WM_CAPTURECHANGED` re-entry is safe and
                    // observes `!d.drag.active`.
                    let _ = ReleaseCapture();
                },
            );
            if let Some(args) = clicked {
                let _ = toggle_panel(&args);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            with_daemon(|d| {
                if d.drag.active {
                    d.drag.cancel();
                    d.redraw_capsule();
                    d.sync_top_auto_hide_timer();
                }
            });
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_context_menu_outside_borrow();
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            with_daemon(|d| {
                let want_show = d.should_show_capsule(Instant::now()) && !d.fullscreen_hidden;
                if !want_show {
                    d.monitors = Vec::new();
                    d.top_auto_hide.expanded_px_size = (0, 0);
                    return;
                }
                d.monitors = get_monitors();
                let (pw, ph) = d.resolved_expanded_px_size();
                let ui_scale = d.config.effective_capsule_scale(windows_text_scale_pct());
                if let Some((cx, cy)) = d.config.capsule.custom_pos {
                    let (clamped, rescued_idx, rescued_dpi) =
                        reclamp_capsule_to_monitor_with_shadow(
                            cx,
                            cy,
                            pw,
                            ph,
                            None,
                            SHADOW_PAD_DIP,
                            ui_scale,
                        );
                    d.config.capsule.custom_pos = Some(clamped);
                    d.config.capsule.monitor_index = rescued_idx;
                    d.dpi = rescued_dpi;
                    d.pos = clamped;
                } else {
                    let (rescued_pos, rescued_idx, rescued_dpi) =
                        reclamp_capsule_to_monitor_with_shadow(
                            d.pos.0,
                            d.pos.1,
                            pw,
                            ph,
                            Some(d.config.capsule.dock_anchor),
                            SHADOW_PAD_DIP,
                            ui_scale,
                        );
                    d.config.capsule.monitor_index = rescued_idx;
                    d.dpi = rescued_dpi;
                    d.pos = rescued_pos;
                }
                d.top_auto_hide.expanded_px_size = (0, 0);
                d.set_layered_style(true);
                d.redraw_capsule();
                d.assert_capsule_zorder(true);
                d.sync_top_auto_hide_timer();
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let _ = refresh_windows_text_scale_pct();
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            with_daemon(|d| {
                d.monitors = get_monitors();
                d.dpi = d.effective_dpi_for_monitor(new_dpi);
                d.top_auto_hide.expanded_px_size = (0, 0);
                d.redraw_capsule();
                d.sync_top_auto_hide_timer();
                if d.tooltip_visible {
                    d.show_tooltip_now();
                }
            });
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            let prev_text_pct = windows_text_scale_pct();
            let next_text_pct = refresh_windows_text_scale_pct();
            if next_text_pct != prev_text_pct {
                with_daemon(|d| {
                    let prev_scale = d.config.effective_capsule_scale(prev_text_pct);
                    let next_scale = d.config.effective_capsule_scale(next_text_pct);
                    if (next_scale - prev_scale).abs() >= 0.001 {
                        d.top_auto_hide.expanded_px_size = (0, 0);
                        d.refresh_monitors_and_dpi();
                        if d.tooltip_visible {
                            d.show_tooltip_now();
                        }
                    }
                });
            }
            LRESULT(0)
        }
        WM_QUERYENDSESSION => {
            // Prepare safe state without blocking OS shutdown or Microsoft Store silent updates:
            // trigger a non-blocking collector flush and refresh `RegisterApplicationRestart`
            // (Windows' final synchronous window when `lParam` carries `ENDSESSION_CLOSEAPP`).
            let _is_closeapp = is_restart_manager_closeapp(lparam);
            let restart_args = with_daemon(|d| {
                if let Some(c) = &d.collector {
                    c.flush_now();
                }
                d.restart_args.clone()
            })
            .flatten();
            if let Some(args) = restart_args {
                let _ = register_daemon_restart(&args);
            }
            // Return TRUE (1) so Windows Update / Store silent updates and logoff proceed cleanly.
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                // Session or Store-update shutdown is confirmed: extract cleanup handles inside
                // `with_daemon`, then flush/shut down the collector and destroy the window OUTSIDE
                // the `DAEMON` `RefCell` borrow so synchronous `WM_DESTROY` never conflicts and
                // active segments + `live_state.json` are committed before process exit.
                // Keep `session_ending = true` so `WM_DESTROY` preserves `RegisterApplicationRestart`.
                let collector = with_daemon(|d| {
                    d.session_ending = true;
                    d.destroy_tooltip_hwnd();
                    d.renderer.release_surfaces();
                    if let Some(mut t) = d.tray.take() {
                        t.remove();
                    }
                    d.collector.take()
                })
                .flatten();
                if let Some(c) = collector {
                    c.shutdown();
                }
                // SAFETY:
                // Operation: Win32 `DestroyWindow(hwnd)` inside `WM_ENDSESSION`.
                // Contract (Win32 `DestroyWindow`): `hwnd` must be a live window created on the
                // calling thread; `DestroyWindow` synchronously dispatches `WM_DESTROY` to
                // `capsule_wndproc` on this same thread.
                // Premises: `hwnd` is the live daemon window passed into `capsule_wndproc` by
                // Win32; all `DAEMON` `RefCell` borrows were released before this call.
                // Still holds: no code re-borrowed `DAEMON` or destroyed `hwnd` before this call.
                // Postcondition: destroys `hwnd`, runs `WM_DESTROY` (which stops all timers and
                // posts `WM_QUIT` while keeping restart registration intact), and lets `run_daemon`
                // exit cleanly with code 0 instead of being force-terminated mid-write.
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            unregister_global_hotkey(hwnd, HOTKEY_ID_PRIVACY);
            unregister_global_hotkey(hwnd, HOTKEY_ID_QUICK_FOCUS);
            let _ = KillTimer(hwnd, TIMER_CAPSULE_TICK);
            let _ = KillTimer(hwnd, TIMER_HOVER_TOOLTIP);
            let _ = KillTimer(hwnd, TIMER_TOP_AUTO_HIDE);
            let _ = KillTimer(hwnd, TIMER_FOCUS_TICK);
            let _ = KillTimer(hwnd, TIMER_STARTUP_TRIM);
            let (collector, should_unreg) = with_daemon(|d| {
                let now = Instant::now();
                let now_unix = Local::now().timestamp();
                if let Some(aborted) = d.focus_timer.stop_and_take_aborted_record(now, now_unix) {
                    d.persist_focus_session_record(&aborted);
                }
                d.hotkey_warning = None;
                d.persist_daemon_runtime(now);
                d.destroy_tooltip_hwnd();
                d.renderer.release_surfaces();
                if let Some(mut t) = d.tray.take() {
                    t.remove();
                }
                let collector = d.collector.take();
                let should_unreg =
                    should_unregister_restart_on_destroy(d.restart_args.is_some(), d.session_ending);
                (collector, should_unreg)
            })
            .unwrap_or((None, false));
            if let Some(c) = collector {
                c.shutdown();
            }
            if should_unreg {
                let _ = unregister_daemon_restart();
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[inline(never)]
pub fn run_daemon(opts: &AppOptions) -> i32 {
    enable_dpi_awareness();

    let _guard = match acquire_daemon_guard(opts.allow_multiple) {
        Ok(g) => g,
        Err(()) => {
            // Already running: activate/open panel instead of spawning a second daemon!
            let _ = activate_existing_daemon(opts.tab);
            return 0;
        }
    };

    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store = DataStore::new(dir);
    if !opts.demo {
        let _ = store.ensure_dirs();
    }

    let mut config = if opts.demo {
        store.load_config()
    } else {
        store.load_config_synced(is_autostart_enabled())
    };
    if let Some(t) = opts.theme {
        config.theme = t;
    }
    if let Some(p) = opts.privacy {
        config.privacy_mode = p;
    }
    if let Some(d) = opts.dock {
        config.capsule.dock_anchor = d;
        config.capsule.custom_pos = None;
        config.capsule.tray_hover_mode = false;
    }
    if let Some(v) = opts.top_auto_hide {
        config.capsule.top_auto_hide = v;
    }
    if let Some(v) = opts.tray_hover {
        config.capsule.tray_hover_mode = v;
    }
    if let Some(v) = opts.compact_capsule {
        config.capsule.compact = v;
    }
    if let Some(v) = opts.show_capsule {
        config.capsule.visible = v;
    }
    if opts.no_ui {
        config.capsule.visible = false;
    }
    config.language = opts
        .lang
        .unwrap_or(config.language)
        .resolve(is_os_ui_english());
    let init_lang = config.language;
    let open_panel_on_launch =
        opts.popover || opts.demo || (!opts.silent && !opts.no_ui && !opts.allow_multiple);
    let rules = store.load_rules();

    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return 1;
        };
        // Lazy-load icons: skip all icon/cursor resources in `--no-ui`, and in normal
        // tray mode load ONLY the initial icon needed at startup (privacy vs active);
        // the other two icon states are loaded lazily on first transition.
        let (sys_dpi, icon_px, icon_active, icon_privacy, icon_idle, arrow) = if opts.no_ui {
            (
                96u32,
                (16, 16),
                HICON::default(),
                HICON::default(),
                HICON::default(),
                Default::default(),
            )
        } else {
            let sys_dpi = GetDpiForSystem().max(96);
            let sm_w = GetSystemMetricsForDpi(SM_CXSMICON, sys_dpi).max(16);
            let sm_h = GetSystemMetricsForDpi(SM_CYSMICON, sys_dpi).max(16);
            let (ia, ip) = if config.privacy_mode {
                (HICON::default(), load_res_icon(RES_ICON_PRIVACY, sm_w, sm_h))
            } else {
                (load_res_icon(RES_ICON_ACTIVE, sm_w, sm_h), HICON::default())
            };
            let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            (sys_dpi, (sm_w, sm_h), ia, ip, HICON::default(), arrow)
        };
        let init_icon = if config.privacy_mode {
            icon_privacy
        } else {
            icon_active
        };

        let cls = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(capsule_wndproc),
            hInstance: hinst.into(),
            hIcon: init_icon,
            hIconSm: init_icon,
            hCursor: arrow,
            lpszClassName: CLASS_CAPSULE,
            ..Default::default()
        };
        RegisterClassExW(&cls);

        // Omit `WS_EX_LAYERED` at startup so hidden tray-only daemons allocate zero
        // Win32k/DWM layered redirection backing surfaces until the capsule actually shows.
        let ex = WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE
            | if config.capsule.topmost {
                WS_EX_TOPMOST
            } else {
                Default::default()
            };
        let Ok(hwnd) = CreateWindowExW(
            ex,
            CLASS_CAPSULE,
            w!("DayDial Focus Capsule"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            hinst,
            None,
        ) else {
            return 1;
        };

        let taskbar_created_msg = if opts.no_ui {
            0
        } else {
            register_taskbar_created_msg()
        };
        let tray = if !opts.no_ui {
            Some(TrayIcon::new(hwnd, init_icon, "DayDial", WM_APP_TRAY))
        } else {
            None
        };

        let collector = if opts.demo {
            None
        } else {
            CollectorHandle::start(CollectorOptions {
                data_dir: store.dir().clone(),
                config: config.clone(),
                rules,
                notify_hwnd: Some(hwnd.0 as isize),
                notify_msg: WM_APP_COLLECTOR_EVENT,
                panel_data_msg: WM_APP_DATA_UPDATED,
            })
            .map_err(|e| eprintln!("DayDial: failed to start collector: {e}"))
            .ok()
        };
        if opts.no_ui && !opts.demo && collector.is_none() {
            let _ = DestroyWindow(hwnd);
            return 1;
        }

        let restart_args = build_restart_command_line(opts);
        if let Some(args) = &restart_args {
            let _ = register_daemon_restart(args);
        }

        let init_text_pct = refresh_windows_text_scale_pct();
        let init_ui_scale = config.effective_capsule_scale(init_text_pct);
        let state = DaemonState {
            hwnd,
            tooltip_hwnd: HWND::default(),
            tooltip_visible: false,
            store,
            config,
            collector,
            renderer: CapsuleRenderer::new(),
            capsule: LiveCapsuleState {
                language: init_lang,
                ..LiveCapsuleState::default()
            },
            focus_timer: FocusTimerState::default(),
            nudge_snooze: NudgeSnoozeState::default(),
            capsule_shown: false,
            tray,
            icon_px,
            icon_active,
            icon_privacy,
            icon_idle,
            last_tray_tip: String::new(),
            config_save_failed: false,
            tray_tip_scratch: String::new(),
            monitors: Vec::new(),
            startup_trimmed: false,
            taskbar_created_msg,
            allow_multiple: opts.allow_multiple,
            portable: opts.portable,
            demo: opts.demo,
            no_ui: opts.no_ui,
            restart_args,
            session_ending: false,
            pos: (0, 0),
            hovered: false,
            tracking_mouse: false,
            menu_open: false,
            drag: CapsuleDragTracker::default(),
            top_auto_hide: TopAutoHideState::default(),
            top_auto_hide_timer_ms: None,
            last_rendered_peek: None,
            last_panel_notify: None,
            fullscreen_hidden: false,
            dpi: (sys_dpi as f32 * init_ui_scale).max(72.0),
            hotkey_warning: None,
            last_retention_date: None,
        };

        DAEMON.with(|cell| *cell.borrow_mut() = Some(state));
        let launch_panel_args = with_daemon(|d| {
            d.check_retention_if_needed();
            d.sync_global_hotkeys();
            d.persist_daemon_runtime(Instant::now());
            d.sync_tray_icon_and_tip();
            d.sync_visibility_and_topmost();
            if open_panel_on_launch {
                Some(d.spawn_args_mode(opts.tab, opts.tab == DashboardTab::Today))
            } else {
                None
            }
        })
        .flatten();
        let _ = SetTimer(hwnd, TIMER_STARTUP_TRIM, STARTUP_TRIM_FALLBACK_MS, None);
        compact_heap_and_trim_working_set();
        if let Some(args) = launch_panel_args {
            let _ = open_or_focus_panel(&args);
        }

        let mut msg = MSG::default();
        // `GetMessageW` returns > 0 for normal messages, 0 for WM_QUIT, and -1 on error.
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        DAEMON.with(|cell| *cell.borrow_mut() = None);
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_expanded_rect() -> RECT {
        RECT {
            left: 840,
            top: 4,
            right: 1084,
            bottom: 36,
        }
    }

    #[test]
    fn top_auto_hide_stays_rock_solid_when_pointer_rests_on_top_edge() {
        let mut st = TopAutoHideState {
            expanded: false,
            expanded_px_size: (264, 52),
            expanded_rect: Some(sample_expanded_rect()),
            leave_since: None,
        };
        let t0 = Instant::now();
        assert!(st.expand());
        // Pointer resting at very top edge (y = 0, above expanded pill's top = 4) must NEVER collapse.
        for ms in [0u64, 80, 160, 400, 1000] {
            let collapsed = st.poll_should_collapse(
                (960, 0),
                0,
                1.0,
                t0 + Duration::from_millis(ms),
                false,
            );
            assert!(!collapsed, "must stay expanded while pointer rests at y=0 (ms={ms})");
            assert!(st.expanded);
            assert!(st.leave_since.is_none());
        }
    }

    #[test]
    fn top_auto_hide_enforces_320ms_collapse_grace_and_resets_on_reentry() {
        let mut st = TopAutoHideState {
            expanded: true,
            expanded_px_size: (264, 52),
            expanded_rect: Some(sample_expanded_rect()),
            leave_since: None,
        };
        let t0 = Instant::now();
        // Cursor leaves keep-open rect -> grace timer starts, must NOT collapse immediately.
        assert!(!st.poll_should_collapse((960, 120), 0, 1.0, t0, false));
        assert!(!st.poll_should_collapse((960, 120), 0, 1.0, t0 + Duration::from_millis(240), false));
        assert!(st.expanded);

        // Cursor re-enters keep-open zone -> grace timer resets cleanly.
        assert!(!st.poll_should_collapse((960, 20), 0, 1.0, t0 + Duration::from_millis(280), false));
        assert!(st.leave_since.is_none());

        // Cursor leaves again and stays outside >= 320 ms -> collapses cleanly.
        let t1 = t0 + Duration::from_millis(300);
        assert!(!st.poll_should_collapse((960, 120), 0, 1.0, t1, false));
        assert!(!st.poll_should_collapse((960, 120), 0, 1.0, t1 + Duration::from_millis(319), false));
        assert!(st.poll_should_collapse((960, 120), 0, 1.0, t1 + Duration::from_millis(320), false));
        assert!(!st.expanded);
    }

    #[test]
    fn top_auto_hide_never_collapses_while_frozen_for_menu_drag_or_tooltip() {
        let mut st = TopAutoHideState {
            expanded: true,
            expanded_px_size: (264, 52),
            expanded_rect: Some(sample_expanded_rect()),
            leave_since: None,
        };
        let t0 = Instant::now();
        // Cursor far away (e.g. clicking a context menu item) while frozen=true -> never collapses.
        assert!(!st.poll_should_collapse((400, 500), 0, 1.0, t0, true));
        assert!(!st.poll_should_collapse((400, 500), 0, 1.0, t0 + Duration::from_secs(2), true));
        assert!(st.expanded);
        assert!(st.leave_since.is_none());
    }

    #[test]
    fn top_auto_hide_collapsed_cursor_zone_wakes_reliably_even_above_transparent_pixels() {
        let st = TopAutoHideState {
            expanded: false,
            expanded_px_size: (264, 52),
            expanded_rect: Some(sample_expanded_rect()),
            leave_since: None,
        };
        // Exact top edge anywhere across [840 - 16, 1084 + 16] x [-2, 8] wakes collapsed capsule
        assert!(st.poll_should_expand((960, 0), 0, 1.0));
        assert!(st.poll_should_expand((824, 4), 0, 1.0));
        assert!(st.poll_should_expand((1100, 8), 0, 1.0));
        // Below top strip or outside horizontal band does NOT spuriously expand
        assert!(!st.poll_should_expand((960, 18), 0, 1.0));
        assert!(!st.poll_should_expand((700, 0), 0, 1.0));
        assert!(!st.poll_should_expand((1200, 0), 0, 1.0));
    }

    #[test]
    fn fullscreen_classifier_excludes_desktop_shell_own_and_maximized_windows() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let full = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let max_win = RECT { left: -8, top: -8, right: 1928, bottom: 1048 };

        // Desktop, Taskbar, DayDial own windows -> NEVER hide capsule
        assert!(!is_true_fullscreen_rect("Progman", full, mon, work, false));
        assert!(!is_true_fullscreen_rect("WorkerW", full, mon, work, false));
        assert!(!is_true_fullscreen_rect("Shell_TrayWnd", full, mon, work, false));
        assert!(!is_true_fullscreen_rect("DayDialPanelClass", full, mon, work, false));
        assert!(!is_true_fullscreen_rect("TracePanelClass", full, mon, work, false));
        // Ordinary maximized window stops at work area -> NEVER hide
        assert!(!is_true_fullscreen_rect("Chrome_WidgetWin_1", max_win, mon, work, true));
        // Maximized window with taskbar auto-hidden still has caption -> NEVER hide
        assert!(!is_true_fullscreen_rect("Chrome_WidgetWin_1", full, mon, mon, true));
        // True borderless/F11/D3D fullscreen game or video -> hides capsule cleanly on SAME monitor
        assert!(is_fullscreen_on_same_monitor(
            true,
            "Chrome_WidgetWin_1",
            full,
            mon,
            work,
            false
        ));
        assert!(is_fullscreen_on_same_monitor(
            true,
            "UnrealWindow",
            full,
            mon,
            mon,
            false
        ));
        // Fullscreen app on a DIFFERENT monitor must NEVER hide the capsule!
        assert!(!is_fullscreen_on_same_monitor(
            false,
            "UnrealWindow",
            full,
            mon,
            mon,
            false
        ));
    }

    #[test]
    fn vertically_staggered_monitor2_top_auto_hide_wakeup_and_tooltip_flip() {
        // Monitor 2 staggered above primary: x=1920..3840, work y=-300..740
        let mon2_work = RECT {
            left: 1920,
            top: -300,
            right: 3840,
            bottom: 740,
        };
        let mut st = TopAutoHideState::default();
        let exp = RECT {
            left: 2770,
            top: -296,
            right: 2990,
            bottom: -260,
        };
        st.expanded_rect = Some(exp);

        // Pointer enters Monitor 2 top wakeup strip at y = -298 (negative Y!) -> expands
        assert!(st.poll_should_expand((2880, -298), mon2_work.top, 1.0));
        // Pointer on Monitor 0 top edge (y = 2) -> does NOT trigger Monitor 2 capsule
        assert!(!st.poll_should_expand((960, 2), mon2_work.top, 1.0));

        // Expand and verify resting on Monitor 2's top edge stays open
        assert!(st.expand());
        let t0 = Instant::now();
        assert!(!st.poll_should_collapse((2880, -300), mon2_work.top, 1.0, t0, false));

        // Hover tooltip for top-docked capsule on Monitor 2 appears BELOW capsule inside mon2_work
        let tip_below = compute_tooltip_pos_for_work(
            mon2_work,
            (2760, -306),
            (240, 56),
            288,
            96,
            10,
            1.0,
        );
        assert!(tip_below.0 >= mon2_work.left - 10 && tip_below.0 + 288 <= mon2_work.right + 10);
        // Visible top (`tip_below.1 + shadow_px`) sits 8px below capsule visible bottom (-260)
        assert!(tip_below.1 + 10 > -260 && tip_below.1 + 96 - 10 <= mon2_work.bottom);

        // Hover tooltip for bottom-docked capsule on Monitor 2 flips ABOVE capsule using mon2_work.bottom (740)
        let tip_above = compute_tooltip_pos_for_work(
            mon2_work,
            (2760, 740 - 46),
            (240, 56),
            288,
            96,
            10,
            1.0,
        );
        assert!(tip_above.1 < 740 - 46, "tooltip should flip above bottom-docked capsule on Monitor 2");
        assert!(tip_above.1 >= mon2_work.top - 10);
    }

    #[test]
    fn focus_timer_tracks_countdown_distractions_extension_and_break_lifecycle() {
        let t0 = Instant::now();
        let mut timer = FocusTimerState::default();
        assert_eq!(timer.phase, FocusTimerPhase::Idle);
        assert!(!timer.needs_second_tick());

        timer.start_focus(25, t0);
        assert_eq!(timer.phase, FocusTimerPhase::Focusing);
        assert_eq!(timer.total_secs, 1500);
        assert_eq!(timer.remaining_secs(t0), 1500);
        assert!(timer.needs_second_tick());

        // Edge-triggered distraction counter during focus sprint
        timer.observe_distraction(true);
        timer.observe_distraction(true);
        assert_eq!(timer.distraction_switches, 1);
        timer.observe_distraction(false);
        timer.observe_distraction(true);
        assert_eq!(timer.distraction_switches, 2);

        // Midway tick does not complete
        assert_eq!(
            timer.tick(t0 + Duration::from_secs(600)),
            TimerTickOutcome::None
        );
        assert_eq!(timer.remaining_secs(t0 + Duration::from_secs(600)), 900);

        // Reaching deadline transitions to FocusDone (30s auto-dismiss countdown needs second tick)
        assert_eq!(
            timer.tick(t0 + Duration::from_secs(1500)),
            TimerTickOutcome::FocusCompleted
        );
        assert_eq!(timer.phase, FocusTimerPhase::FocusDone);
        assert!(timer.needs_second_tick());
        assert_eq!(timer.remaining_secs(t0 + Duration::from_secs(1500)), 30);

        // Extend by 10m from FocusDone resumes Focusing
        let t_done = t0 + Duration::from_secs(1505);
        timer.extend_minutes(10, t_done);
        assert_eq!(timer.phase, FocusTimerPhase::Focusing);
        assert_eq!(timer.remaining_secs(t_done), 600);
        assert_eq!(timer.total_secs, 2100);

        // Switch to 5m break and finish -> auto-stops to Idle
        timer.start_break(5, t_done);
        assert_eq!(timer.phase, FocusTimerPhase::Breaking);
        assert_eq!(
            timer.tick(t_done + Duration::from_secs(300)),
            TimerTickOutcome::BreakCompleted
        );
        assert_eq!(timer.phase, FocusTimerPhase::Idle);
        assert!(!timer.needs_second_tick());
    }

    #[test]
    fn focus_timer_pause_resume_hover_protected_auto_dismiss_and_session_records() {
        let t0 = Instant::now();
        let unix0 = 1_765_500_000i64;
        let mut timer = FocusTimerState::default();

        // 1. Start 25m focus, pause after 5m for 2m, resume, complete -> actual excludes paused 2m
        timer.start_focus_at(25, t0, unix0, Some("daydial".into()));
        assert!(timer.toggle_pause(t0 + Duration::from_secs(300)));
        assert_eq!(timer.phase, FocusTimerPhase::Paused);
        assert!(!timer.needs_second_tick());
        assert_eq!(timer.remaining_secs(t0 + Duration::from_secs(360)), 1200);

        // Resume at t0 + 420s (paused 120s)
        assert!(timer.toggle_pause(t0 + Duration::from_secs(420)));
        assert_eq!(timer.phase, FocusTimerPhase::Focusing);
        assert_eq!(timer.remaining_secs(t0 + Duration::from_secs(420)), 1200);

        // Complete at t0 + 1620s
        let t_end = t0 + Duration::from_secs(1620);
        assert_eq!(timer.tick_with_hover(t_end, false), TimerTickOutcome::FocusCompleted);
        let rec = timer
            .take_session_record(t_end, unix0 + 1620, true)
            .expect("completed session record");
        assert!(rec.completed);
        assert_eq!(rec.planned_secs, 1500);
        assert_eq!(rec.actual_secs, 1500);
        assert_eq!(rec.project.as_deref(), Some("daydial"));
        // Second call must not duplicate the recorded session
        assert!(timer.take_session_record(t_end, unix0 + 1620, true).is_none());

        // Hovering during FocusDone protects against premature auto-dismiss
        assert_eq!(
            timer.tick_with_hover(t_end + Duration::from_secs(29), true),
            TimerTickOutcome::None
        );
        assert_eq!(timer.phase, FocusTimerPhase::FocusDone);
        // Moving pointer away lets it auto-dismiss cleanly 30s later back to Idle!
        assert_eq!(
            timer.tick_with_hover(t_end + Duration::from_secs(59), false),
            TimerTickOutcome::FocusDoneDismissed
        );
        assert_eq!(timer.phase, FocusTimerPhase::Idle);

        // 2. Manual stop after <60s produces no record; >=60s produces completed=false record
        timer.start_focus_at(25, t_end, unix0 + 2000, None);
        assert!(timer
            .stop_and_take_aborted_record(t_end + Duration::from_secs(40), unix0 + 2040)
            .is_none());
        timer.start_focus_at(25, t_end, unix0 + 3000, Some("daydial".into()));
        let aborted = timer
            .stop_and_take_aborted_record(t_end + Duration::from_secs(180), unix0 + 3180)
            .expect(">=60s aborted focus session must persist");
        assert!(!aborted.completed);
        assert_eq!(aborted.actual_secs, 180);
        assert_eq!(aborted.planned_secs, 1500);
    }

    #[test]
    fn tray_markdown_respects_demo_isolation_and_sensitive_project_lock() {
        let tmp = std::env::temp_dir().join(format!(
            "daydial-daemon-tray-md-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let store = DataStore::new(DataDir::resolve(Some(tmp.clone()), false));
        store.ensure_dirs().unwrap();
        let cfg = AppConfig::default(); // privacy_mode == false

        // 1. Demo mode must read demo snapshot (NOT empty real store) and mask demo sensitive project
        let demo_md = build_tray_daily_markdown(true, &store, &cfg, Local::now().date_naive());
        assert!(demo_md.contains("daydial-rs"), "non-sensitive demo project stays visible");
        assert!(
            !demo_md.contains("Q4-架构设计"),
            "sensitive demo project must be auto-redacted even when global P=false"
        );

        // 2. Auto-retention purge skips demo mode and runs at most once per day when enabled
        let mut last_date = None;
        assert_eq!(
            maybe_run_retention_purge(true, &store, 90, Local::now().date_naive(), &mut last_date),
            0
        );
        assert!(last_date.is_none());
        let today = Local::now().date_naive();
        assert_eq!(maybe_run_retention_purge(false, &store, 90, today, &mut last_date), 0);
        assert_eq!(last_date, Some(today));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn smart_auto_surface_defaults_to_tray_only_and_surfaces_on_timer_nudges_and_temp_states() {
        let now = Instant::now();
        let cfg = CapsuleConfig::default();
        assert!(!cfg.visible, "default config must be tray-only");

        let mut st = LiveCapsuleState::default();
        let mut snooze = NudgeSnoozeState::default();

        // 1) Normal coding -> stays hidden in tray
        assert_eq!(
            resolve_surface_reason(&cfg, &st, FocusTimerPhase::Idle, false, &snooze, false, now),
            None
        );

        // 2) Active focus timer -> surfaces immediately
        assert_eq!(
            resolve_surface_reason(&cfg, &st, FocusTimerPhase::Focusing, false, &snooze, false, now),
            Some(AutoSurfaceReason::FocusTimer)
        );

        // 3) Distraction crosses 15m -> soft nudge surfaces; snooze hides for 20m; recovery resets
        st.distraction_streak_secs = 15 * 60;
        assert_eq!(
            resolve_surface_reason(&cfg, &st, FocusTimerPhase::Idle, false, &snooze, false, now),
            Some(AutoSurfaceReason::DistractionAlert)
        );
        snooze.snooze(AutoSurfaceReason::DistractionAlert, now);
        assert_eq!(
            resolve_surface_reason(&cfg, &st, FocusTimerPhase::Idle, false, &snooze, false, now + Duration::from_secs(60)),
            None
        );
        st.distraction_streak_secs = 0;
        snooze.clear_if_recovered(0, 0);

        // 4) Continuous screen crosses 60m -> stretch nudge surfaces
        st.continuous_screen_secs = 60 * 60;
        assert_eq!(
            resolve_surface_reason(&cfg, &st, FocusTimerPhase::Idle, false, &snooze, false, now),
            Some(AutoSurfaceReason::StretchAlert)
        );
        st.continuous_screen_secs = 0;

        // 5) Privacy lock or paused -> temp state surfaces when auto_surface_temp_states is ON
        assert_eq!(
            resolve_surface_reason(&cfg, &st, FocusTimerPhase::Idle, true, &snooze, false, now),
            Some(AutoSurfaceReason::TempState)
        );
        st.tracking_paused = true;
        assert_eq!(
            resolve_surface_reason(&cfg, &st, FocusTimerPhase::Idle, false, &snooze, false, now),
            Some(AutoSurfaceReason::TempState)
        );
    }

    #[test]
    fn top_auto_hide_stays_active_during_nudges_and_timer_when_pinned_but_not_in_tray_only_mode() {
        let now = Instant::now();
        let snooze = NudgeSnoozeState::default();

        // Pinned + top_auto_hide ON (reproduces single-monitor user session after >60m continuous work)
        let mut pinned_cfg = CapsuleConfig::default();
        pinned_cfg.visible = true;
        pinned_cfg.top_auto_hide = true;
        pinned_cfg.dock_anchor = DockAnchor::TopRight;

        // 1) Passive pinned state -> top auto-hide active
        let mut st = LiveCapsuleState::default();
        let r_pinned = resolve_surface_reason(
            &pinned_cfg,
            &st,
            FocusTimerPhase::Idle,
            false,
            &snooze,
            false,
            now,
        );
        assert_eq!(r_pinned, Some(AutoSurfaceReason::Pinned));
        assert!(should_enable_top_auto_hide(&pinned_cfg, r_pinned, false));

        // 2) Continuous screen crosses 60m (e.g. 83m) -> StretchAlert MUST NOT disable top auto-hide
        st.continuous_screen_secs = 83 * 60;
        let r_stretch = resolve_surface_reason(
            &pinned_cfg,
            &st,
            FocusTimerPhase::Idle,
            false,
            &snooze,
            false,
            now,
        );
        assert_eq!(r_stretch, Some(AutoSurfaceReason::StretchAlert));
        assert!(
            should_enable_top_auto_hide(&pinned_cfg, r_stretch, false),
            "pinned top_auto_hide must remain active during StretchAlert"
        );

        // 3) Distraction crosses 15m -> DistractionAlert MUST NOT disable top auto-hide
        st.distraction_streak_secs = 18 * 60;
        let r_distract = resolve_surface_reason(
            &pinned_cfg,
            &st,
            FocusTimerPhase::Idle,
            false,
            &snooze,
            false,
            now,
        );
        assert_eq!(r_distract, Some(AutoSurfaceReason::DistractionAlert));
        assert!(
            should_enable_top_auto_hide(&pinned_cfg, r_distract, false),
            "pinned top_auto_hide must remain active during DistractionAlert"
        );

        // 4) Active focus timer while pinned + top_auto_hide ON -> still respects top auto-hide
        let r_timer = resolve_surface_reason(
            &pinned_cfg,
            &st,
            FocusTimerPhase::Focusing,
            false,
            &snooze,
            false,
            now,
        );
        assert_eq!(r_timer, Some(AutoSurfaceReason::FocusTimer));
        assert!(should_enable_top_auto_hide(&pinned_cfg, r_timer, false));

        // 5) Fullscreen hidden or toggle OFF -> inactive
        assert!(!should_enable_top_auto_hide(&pinned_cfg, r_stretch, true));
        let mut off_cfg = pinned_cfg.clone();
        off_cfg.top_auto_hide = false;
        assert!(!should_enable_top_auto_hide(&off_cfg, r_pinned, false));

        // 6) Tray-only mode (`visible = false`, even if `top_auto_hide` lingered `true`):
        //    temporary auto-surfaces stay expanded for legibility.
        let mut tray_cfg = pinned_cfg.clone();
        tray_cfg.visible = false;
        assert!(!should_enable_top_auto_hide(&tray_cfg, r_stretch, false));
        assert!(!should_enable_top_auto_hide(&tray_cfg, r_distract, false));
        assert!(!should_enable_top_auto_hide(&tray_cfg, r_timer, false));
        assert!(!should_enable_top_auto_hide(
            &tray_cfg,
            Some(AutoSurfaceReason::TempState),
            false
        ));
    }

    #[test]
    fn single_monitor_top_right_auto_hide_expand_and_collapse_cycle() {
        // Single-monitor 150% DPI work area (2160x1278 with bottom taskbar)
        let work = RECT {
            left: 0,
            top: 0,
            right: 2160,
            bottom: 1278,
        };
        let scale = 1.5_f32;
        let shadow_px = (SHADOW_PAD_DIP * scale).round() as i32;
        let exp_w = ((PILL_W_MAX_DIP + SHADOW_PAD_DIP * 2.0) * scale).round() as i32;
        let exp_h = ((PILL_H_STD_DIP + SHADOW_PAD_DIP * 2.0) * scale).round() as i32;

        assert!(is_pill_top_docked(
            work,
            DockAnchor::TopRight,
            None,
            shadow_px,
            scale
        ));

        let exp_pos = compute_dock_pos(work, DockAnchor::TopRight, exp_w, exp_h, shadow_px, scale);
        let exp_rect = RECT {
            left: exp_pos.0 + shadow_px,
            top: exp_pos.1 + shadow_px,
            right: exp_pos.0 + exp_w - shadow_px,
            bottom: exp_pos.1 + exp_h - shadow_px,
        };
        let peek_w = (daydial_ui::capsule::PEEK_W_DIP * scale).round() as i32;
        let peek_pos = compute_top_peek_pos(work, exp_pos, exp_w, peek_w, shadow_px);
        assert_eq!(peek_pos.1, work.top);
        assert!(peek_pos.0 >= exp_rect.left && peek_pos.0 + peek_w <= exp_rect.right);

        let mut st = TopAutoHideState {
            expanded: false,
            expanded_px_size: (exp_w, exp_h),
            expanded_rect: Some(exp_rect),
            leave_since: None,
        };

        // Cursor entering top-right trigger strip wakes collapsed capsule
        let cx = (exp_rect.left + exp_rect.right) / 2;
        assert!(st.poll_should_expand((cx, 0), work.top, scale));
        assert!(st.expand());

        // Resting on top edge keeps capsule open
        let t0 = Instant::now();
        assert!(!st.poll_should_collapse((cx, 0), work.top, scale, t0, false));
        assert!(!st.poll_should_collapse(
            (cx, 0),
            work.top,
            scale,
            t0 + Duration::from_secs(1),
            false
        ));

        // Moving away below keep-open zone collapses cleanly after 320 ms grace
        let t1 = t0 + Duration::from_secs(2);
        assert!(!st.poll_should_collapse((cx, 240), work.top, scale, t1, false));
        assert!(st.poll_should_collapse(
            (cx, 240),
            work.top,
            scale,
            t1 + TOP_AUTO_HIDE_COLLAPSE_GRACE,
            false
        ));
        assert!(!st.expanded);
    }

    #[test]
    fn ascii_class_name_decoder_handles_known_classes_non_ascii_and_truncation() {
        let mut out = [0u8; 128];
        let known: Vec<u16> = "DayDialPanelClass".encode_utf16().collect();
        assert_eq!(decode_ascii_class_name(&known, &mut out), "DayDialPanelClass");

        let mixed: Vec<u16> = "窗口Test".encode_utf16().collect();
        assert_eq!(decode_ascii_class_name(&mixed, &mut out), "??Test");

        let long: Vec<u16> = vec![b'A' as u16; 200];
        let decoded = decode_ascii_class_name(&long, &mut out);
        assert_eq!(decoded.len(), 128);
        assert!(decoded.bytes().all(|b| b == b'A'));
    }

    #[test]
    fn zero_alloc_duration_and_tray_tip_match_fmt_duration() {
        use crate::cli::fmt_duration;

        let mut buf = String::new();
        for secs in [0u32, 1, 30, 59, 60, 89, 90, 3569, 3570, 3600, 3660, 6810, 21900] {
            buf.clear();
            write_duration_into(&mut buf, secs);
            assert_eq!(buf, fmt_duration(secs), "mismatch for secs={secs}");
        }

        let now = Instant::now();
        let mut cap = LiveCapsuleState::default();
        cap.label = "daydial".into();
        cap.today_active_secs = 6810;
        cap.today_deep_secs = 3660;
        let mut timer = FocusTimerState::default();

        format_tray_tip_into(&mut buf, &cap, &timer, false, now);
        assert_eq!(buf, "DayDial · daydial · 今日 1h 54m (深度 1h 01m)");

        format_tray_tip_into(&mut buf, &cap, &timer, true, now);
        assert_eq!(buf, "DayDial · 隐私脱敏已开启 · 今日 1h 54m (深度 1h 01m)");

        timer.start_focus(25, now);
        format_tray_tip_into(&mut buf, &cap, &timer, false, now);
        assert_eq!(buf, "DayDial · 专注剩余 25:00 · 今日 1h 54m (深度 1h 01m)");

        // English (`LanguageMode::En`) tray tooltip formatting
        cap.language = daydial_core::model::LanguageMode::En;
        let mut timer_en = FocusTimerState::default();
        format_tray_tip_into(&mut buf, &cap, &timer_en, false, now);
        assert_eq!(buf, "DayDial · daydial · Today 1h 54m (Deep 1h 01m)");

        format_tray_tip_into(&mut buf, &cap, &timer_en, true, now);
        assert_eq!(buf, "DayDial · Redaction active · Today 1h 54m (Deep 1h 01m)");

        cap.tracking_paused = true;
        format_tray_tip_into(&mut buf, &cap, &timer_en, false, now);
        assert_eq!(buf, "DayDial · Tracking paused · Today 1h 54m (Deep 1h 01m)");
        cap.tracking_paused = false;

        timer_en.start_focus(25, now);
        format_tray_tip_into(&mut buf, &cap, &timer_en, false, now);
        assert_eq!(buf, "DayDial · Focus 25:00 left · Today 1h 54m (Deep 1h 01m)");
    }

    #[test]
    fn win32_lbuttonup_click_and_drag_survive_synchronous_wm_capturechanged() {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, UnregisterClassW};

        #[derive(Default)]
        struct Harness {
            drag: CapsuleDragTracker,
            pos: (i32, i32),
            last_outcome: Option<DragReleaseOutcome>,
            capture_changed_count: u32,
            canceled_count: u32,
        }

        thread_local! {
            static HARNESS: RefCell<Harness> = RefCell::new(Harness::default());
        }

        const TEST_WORK: RECT = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };

        // SAFETY: Registered solely on this test thread as a `WNDPROC` for our temporary test
        // window; all mutable access goes through `HARNESS.try_borrow_mut()` and is released before
        // invoking Win32 APIs (`SetCapture` / `ReleaseCapture`) that can synchronously re-enter.
        unsafe extern "system" fn test_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            match msg {
                WM_LBUTTONDOWN => {
                    let began = HARNESS.with(|cell| {
                        let Ok(mut h) = cell.try_borrow_mut() else {
                            return false;
                        };
                        h.last_outcome = None;
                        let pos = h.pos;
                        h.drag.begin((500, 500), pos);
                        true
                    });
                    if began {
                        // SAFETY: `hwnd` is the live test window handle passed into `test_wndproc`
                        // by Win32; `HARNESS`'s `RefCell` borrow has already been released so any
                        // synchronous `WM_CAPTURECHANGED` cannot conflict.
                        let _ = SetCapture(hwnd);
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let outcome = complete_capsule_left_button_up(
                        || {
                            HARNESS.with(|cell| {
                                let Ok(mut h) = cell.try_borrow_mut() else {
                                    return (false, None);
                                };
                                if !h.drag.active {
                                    return (false, None);
                                }
                                let pos = h.pos;
                                let out = h.drag.finish(TEST_WORK, pos, 260, 52, 10, 1.0);
                                (true, Some(out))
                            })
                        },
                        || {
                            // SAFETY: `ReleaseCapture` takes no pointer arguments and runs strictly
                            // after `HARNESS`'s `RefCell` borrow is released and `drag.finish`
                            // cleared `drag.active`, so synchronous `WM_CAPTURECHANGED` re-entry is
                            // safe and observes `!h.drag.active`.
                            let _ = ReleaseCapture();
                        },
                    );
                    HARNESS.with(|cell| {
                        if let Ok(mut h) = cell.try_borrow_mut() {
                            h.last_outcome = outcome;
                        }
                    });
                    LRESULT(0)
                }
                WM_CAPTURECHANGED => {
                    HARNESS.with(|cell| {
                        if let Ok(mut h) = cell.try_borrow_mut() {
                            h.capture_changed_count += 1;
                            if h.drag.active {
                                h.drag.cancel();
                                h.canceled_count += 1;
                            }
                        }
                    });
                    LRESULT(0)
                }
                // SAFETY: Forwards unhandled messages verbatim with the live `hwnd`, `msg`,
                // `wparam`, and `lparam` passed into `test_wndproc` by Win32.
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }

        struct TestWindowGuard {
            hwnd: HWND,
            hinst: HINSTANCE,
            cls_wide: Vec<u16>,
        }
        impl Drop for TestWindowGuard {
            fn drop(&mut self) {
                // SAFETY: `hwnd` and `cls_wide` were created/registered by this guard on the
                // current thread; `cls_wide` stays NUL-terminated for the duration of the call.
                unsafe {
                    if !self.hwnd.0.is_null() {
                        let _ = DestroyWindow(self.hwnd);
                    }
                    let _ = UnregisterClassW(PCWSTR(self.cls_wide.as_ptr()), self.hinst);
                }
            }
        }

        let cls_name = format!("DayDialCaptureOrderTest_{}", std::process::id());
        let cls_wide: Vec<u16> = cls_name.encode_utf16().chain(Some(0)).collect();

        // SAFETY: Registers a unique window class strictly on this test thread and immediately
        // wraps it in `TestWindowGuard` (with `hwnd: HWND::default()`) so even if `CreateWindowExW`
        // fails or panics below, `Drop` still calls `UnregisterClassW` cleanly.
        let mut guard = unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).expect("module handle").into();
            let cls = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(test_wndproc),
                hInstance: hinst,
                lpszClassName: PCWSTR(cls_wide.as_ptr()),
                ..Default::default()
            };
            assert_ne!(RegisterClassExW(&cls), 0, "RegisterClassExW must succeed");
            TestWindowGuard {
                hwnd: HWND::default(),
                hinst,
                cls_wide,
            }
        };
        // SAFETY: `guard.cls_wide` is registered on this thread and remains live and NUL-terminated
        // inside `guard`; creates an off-screen 1×1 non-activating popup window destroyed on `Drop`.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(guard.cls_wide.as_ptr()),
                w!(""),
                WS_POPUP,
                -32_000,
                -32_000,
                1,
                1,
                None,
                None,
                guard.hinst,
                None,
            )
            .expect("CreateWindowExW must succeed");
            guard.hwnd = hwnd;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        // 1) Pure click: WM_LBUTTONDOWN -> WM_LBUTTONUP must produce Clicked even though Win32
        //    ReleaseCapture() synchronously fires WM_CAPTURECHANGED.
        HARNESS.with(|cell| {
            let mut h = cell.borrow_mut();
            *h = Harness {
                pos: (400, 400),
                ..Default::default()
            };
        });
        // SAFETY: `guard.hwnd` is a live window created on this thread.
        unsafe {
            let _ = SendMessageW(guard.hwnd, WM_LBUTTONDOWN, WPARAM(0), LPARAM(0));
            assert_eq!(GetCapture(), guard.hwnd, "SetCapture must own capture on down");
            let _ = SendMessageW(guard.hwnd, WM_LBUTTONUP, WPARAM(0), LPARAM(0));
            assert_ne!(GetCapture(), guard.hwnd, "ReleaseCapture must release capture on up");
        }
        HARNESS.with(|cell| {
            let h = cell.borrow();
            assert_eq!(h.last_outcome, Some(DragReleaseOutcome::Clicked));
            assert_eq!(
                h.capture_changed_count, 1,
                "ReleaseCapture must synchronously deliver WM_CAPTURECHANGED"
            );
            assert_eq!(h.canceled_count, 0, "normal click release must not be canceled");
            assert!(!h.drag.active);
        });

        // 2) Drag release: moving beyond 4px then releasing must still produce Moved (snap to TopCenter).
        HARNESS.with(|cell| {
            let mut h = cell.borrow_mut();
            h.pos = (400, 400);
            h.last_outcome = None;
        });
        // SAFETY: `guard.hwnd` is a live window created on this thread.
        unsafe {
            let _ = SendMessageW(guard.hwnd, WM_LBUTTONDOWN, WPARAM(0), LPARAM(0));
        }
        HARNESS.with(|cell| {
            let mut h = cell.borrow_mut();
            assert!(h.drag.update((960, 10)).is_some());
            h.pos = (830, -4);
        });
        // SAFETY: `guard.hwnd` is a live window created on this thread.
        unsafe {
            let _ = SendMessageW(guard.hwnd, WM_LBUTTONUP, WPARAM(0), LPARAM(0));
            assert_ne!(GetCapture(), guard.hwnd);
        }
        HARNESS.with(|cell| {
            let h = cell.borrow();
            assert_eq!(
                h.last_outcome,
                Some(DragReleaseOutcome::Moved {
                    snapped_anchor: Some(DockAnchor::TopCenter),
                    custom_pos: None,
                })
            );
            assert_eq!(h.capture_changed_count, 2);
            assert_eq!(h.canceled_count, 0, "normal drag release must not be canceled");
            assert!(!h.drag.active);
        });

        // 3) External capture interruption (e.g. Alt+Tab / modal dialog stealing capture before up):
        //    WM_CAPTURECHANGED must cancel drag and any stray WM_LBUTTONUP afterwards is a no-op.
        // SAFETY: `guard.hwnd` is a live window created on this thread.
        unsafe {
            let _ = SendMessageW(guard.hwnd, WM_LBUTTONDOWN, WPARAM(0), LPARAM(0));
            assert_eq!(GetCapture(), guard.hwnd);
            let _ = ReleaseCapture();
        }
        HARNESS.with(|cell| {
            let h = cell.borrow();
            assert_eq!(h.capture_changed_count, 3);
            assert_eq!(h.canceled_count, 1, "external capture loss must cancel drag");
            assert!(!h.drag.active);
        });
        // SAFETY: `guard.hwnd` is a live window created on this thread.
        unsafe {
            let _ = SendMessageW(guard.hwnd, WM_LBUTTONUP, WPARAM(0), LPARAM(0));
        }
        HARNESS.with(|cell| {
            let h = cell.borrow();
            assert_eq!(h.last_outcome, None, "stray WM_LBUTTONUP after cancel must be ignored");
            assert_eq!(h.capture_changed_count, 3);
        });

        drop(guard);
    }

    #[test]
    fn config_write_failure_does_not_signal_success() {
        let file = std::env::temp_dir().join(format!("daydial-config-blocked-{}", std::process::id()));
        std::fs::write(&file, b"test").unwrap();
        let store = DataStore::new(DataDir::resolve(Some(file.clone()), false));
        assert!(!persist_daemon_config_if_allowed(false, &store, &mut AppConfig::default(), || false));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn demo_mode_guards_daemon_config_and_autostart_writes() {
        let tmp = std::env::temp_dir().join(format!("daydial-daemon-demo-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let store = DataStore::new(DataDir::resolve(Some(tmp.clone()), false));

        // 1. Demo mode: never writes config.json and never writes OS autostart registry
        let mut cfg = AppConfig::default();
        cfg.privacy_mode = true;
        assert!(!persist_daemon_config_if_allowed(true, &store, &mut cfg, || {
            panic!("demo mode must not query OS autostart when saving")
        }));
        assert!(!store.dir().config_path().exists());

        assert!(!cfg.autostart);
        let toggled = toggle_daemon_autostart_if_allowed(
            true,
            &mut cfg,
            || panic!("demo mode must not read OS autostart"),
            |_| panic!("demo mode must not write OS autostart"),
        );
        assert!(!toggled);
        assert!(cfg.autostart, "demo mode still toggles in-memory preview flag");
        assert!(!store.dir().config_path().exists());

        // 2. Non-demo mode: writes OS autostart and persists config.json
        let mut reg_written: Option<bool> = None;
        let toggled_live = toggle_daemon_autostart_if_allowed(
            false,
            &mut cfg,
            || false,
            |next| {
                reg_written = Some(next);
                true
            },
        );
        assert!(toggled_live);
        assert_eq!(reg_written, Some(true));
        assert!(cfg.autostart);

        assert!(persist_daemon_config_if_allowed(false, &store, &mut cfg, || true));
        assert!(store.dir().config_path().exists());
        let saved = store.load_config();
        assert!(saved.privacy_mode);
        assert!(saved.autostart);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn restart_command_line_builder_handles_silent_portable_spaces_overflow_and_ephemeral_modes() {
        use std::path::PathBuf;
        use crate::cli::{parse_args_from, RunMode};

        // 1. Default resident daemon -> `--silent` and round-trips through CLI parser
        let base = AppOptions::default();
        let cmd = build_restart_command_line(&base).expect("resident daemon registers restart");
        assert_eq!(cmd, "--silent");
        let parsed = parse_args_from(cmd.split_whitespace());
        assert_eq!(parsed.mode, RunMode::Daemon);
        assert!(parsed.silent);
        assert!(!parsed.portable);
        assert!(parsed.data_dir.is_none());

        // 2. Portable resident daemon -> preserves `--portable`
        let mut portable = AppOptions::default();
        portable.portable = true;
        let cmd_p = build_restart_command_line(&portable).expect("portable daemon registers");
        assert_eq!(cmd_p, "--silent --portable");
        let parsed_p = parse_args_from(cmd_p.split_whitespace());
        assert!(parsed_p.silent);
        assert!(parsed_p.portable);

        // 3. Explicit `--data-dir` with spaces & trailing backslash gets CommandLineToArgvW quoting
        let mut with_dir = AppOptions::default();
        with_dir.data_dir = Some(PathBuf::from(r"C:\Users\Alice\My Data\DayDial\"));
        let cmd_d = build_restart_command_line(&with_dir).expect("data-dir daemon registers");
        assert_eq!(cmd_d, r#"--silent --data-dir "C:\Users\Alice\My Data\DayDial\\""#);

        // 4. Oversized `--data-dir` exceeding RESTART_MAX_CMD_LINE falls back cleanly to `--silent`
        let mut oversized = AppOptions::default();
        oversized.data_dir = Some(PathBuf::from("a".repeat(RESTART_MAX_CMD_LINE + 64)));
        assert_eq!(build_restart_command_line(&oversized).as_deref(), Some("--silent"));
        oversized.portable = true;
        assert_eq!(
            build_restart_command_line(&oversized).as_deref(),
            Some("--silent --portable")
        );

        // 5. Ephemeral / demo / headless / multi-instance runs never register OS restart
        for mut ephem in [AppOptions::default(), AppOptions::default(), AppOptions::default()] {
            ephem.demo = true;
            assert!(build_restart_command_line(&ephem).is_none());
        }
        let mut no_ui = AppOptions::default();
        no_ui.no_ui = true;
        assert!(build_restart_command_line(&no_ui).is_none());
        let mut multi = AppOptions::default();
        multi.allow_multiple = true;
        assert!(build_restart_command_line(&multi).is_none());
    }

    #[test]
    fn register_and_unregister_application_restart_succeeds_via_kernel32() {
        register_daemon_restart("--silent").expect("RegisterApplicationRestart must succeed");
        unregister_daemon_restart().expect("UnregisterApplicationRestart must succeed");
    }

    #[test]
    fn session_end_policy_and_win32_query_endsession_lifecycle() {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, UnregisterClassW};

        assert!(should_unregister_restart_on_destroy(true, false));
        assert!(!should_unregister_restart_on_destroy(true, true));
        assert!(!should_unregister_restart_on_destroy(false, false));
        assert!(!should_unregister_restart_on_destroy(false, true));
        assert!(is_restart_manager_closeapp(LPARAM(ENDSESSION_CLOSEAPP as isize)));
        assert!(!is_restart_manager_closeapp(LPARAM(0)));

        #[derive(Default)]
        struct SessionHarness {
            has_restart: bool,
            session_ending: bool,
            flush_calls: u32,
            restart_refresh_calls: u32,
            tray_removed: u32,
            collector_shutdown_calls: u32,
            destroyed: bool,
            unregistered_restart: bool,
            has_tray: bool,
            has_collector: bool,
        }

        thread_local! {
            static SESSION_HARNESS: RefCell<SessionHarness> =
                RefCell::new(SessionHarness::default());
        }

        // SAFETY: Registered solely on this test thread as a `WNDPROC` for our temporary
        // off-screen window; all `SESSION_HARNESS` borrows are released before invoking
        // `DestroyWindow` so synchronous `WM_DESTROY` re-entry cannot conflict.
        unsafe extern "system" fn session_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            match msg {
                WM_QUERYENDSESSION => {
                    let should_refresh = SESSION_HARNESS.with(|cell| {
                        let Ok(mut h) = cell.try_borrow_mut() else {
                            return false;
                        };
                        if h.has_collector {
                            h.flush_calls += 1;
                        }
                        h.has_restart
                    });
                    if should_refresh {
                        SESSION_HARNESS.with(|cell| {
                            if let Ok(mut h) = cell.try_borrow_mut() {
                                h.restart_refresh_calls += 1;
                            }
                        });
                    }
                    LRESULT(1)
                }
                WM_ENDSESSION => {
                    if wparam.0 != 0 {
                        let take_collector = SESSION_HARNESS.with(|cell| {
                            let Ok(mut h) = cell.try_borrow_mut() else {
                                return false;
                            };
                            h.session_ending = true;
                            if h.has_tray {
                                h.has_tray = false;
                                h.tray_removed += 1;
                            }
                            let c = h.has_collector;
                            h.has_collector = false;
                            c
                        });
                        if take_collector {
                            SESSION_HARNESS.with(|cell| {
                                if let Ok(mut h) = cell.try_borrow_mut() {
                                    h.collector_shutdown_calls += 1;
                                }
                            });
                        }
                        // SAFETY: `hwnd` is our live off-screen test window on this thread and
                        // `SESSION_HARNESS` is not borrowed.
                        let _ = DestroyWindow(hwnd);
                    }
                    LRESULT(0)
                }
                WM_DESTROY => {
                    SESSION_HARNESS.with(|cell| {
                        if let Ok(mut h) = cell.try_borrow_mut() {
                            h.destroyed = true;
                            if h.has_tray {
                                h.has_tray = false;
                                h.tray_removed += 1;
                            }
                            if h.has_collector {
                                h.has_collector = false;
                                h.collector_shutdown_calls += 1;
                            }
                            if should_unregister_restart_on_destroy(
                                h.has_restart,
                                h.session_ending,
                            ) {
                                h.unregistered_restart = true;
                            }
                        }
                    });
                    LRESULT(0)
                }
                // SAFETY: Forwards unhandled messages verbatim with the live Win32 arguments.
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }

        struct Guard {
            hwnd: HWND,
            hinst: HINSTANCE,
            cls_wide: Vec<u16>,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                // SAFETY: Destroys our test window (if still alive) and unregisters its class
                // on this same thread while `cls_wide` remains NUL-terminated.
                unsafe {
                    if !self.hwnd.0.is_null() {
                        let _ = DestroyWindow(self.hwnd);
                    }
                    let _ = UnregisterClassW(PCWSTR(self.cls_wide.as_ptr()), self.hinst);
                }
            }
        }

        SESSION_HARNESS.with(|cell| {
            *cell.borrow_mut() = SessionHarness {
                has_restart: true,
                has_tray: true,
                has_collector: true,
                ..Default::default()
            };
        });

        let cls_name = format!("DayDialSessionEndTest_{}", std::process::id());
        let cls_wide: Vec<u16> = cls_name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: Registers a unique off-screen test class and guards cleanup via RAII `Drop`.
        let mut guard = unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).expect("module handle").into();
            let cls = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(session_wndproc),
                hInstance: hinst,
                lpszClassName: PCWSTR(cls_wide.as_ptr()),
                ..Default::default()
            };
            assert_ne!(RegisterClassExW(&cls), 0, "RegisterClassExW must succeed");
            Guard {
                hwnd: HWND::default(),
                hinst,
                cls_wide,
            }
        };
        // SAFETY: Creates a 1×1 off-screen non-activating window owned by `guard`.
        unsafe {
            guard.hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(guard.cls_wide.as_ptr()),
                w!(""),
                WS_POPUP,
                -32_000,
                -32_000,
                1,
                1,
                None,
                None,
                guard.hinst,
                None,
            )
            .expect("CreateWindowExW must succeed");
        }

        // 1) WM_QUERYENDSESSION (Store silent update) -> returns TRUE (1), flushes, refreshes restart
        // SAFETY: `guard.hwnd` is live on this thread.
        let query_res = unsafe {
            SendMessageW(
                guard.hwnd,
                WM_QUERYENDSESSION,
                WPARAM(0),
                LPARAM(ENDSESSION_CLOSEAPP as isize),
            )
        };
        assert_eq!(query_res, LRESULT(1));
        SESSION_HARNESS.with(|cell| {
            let h = cell.borrow();
            assert_eq!(h.flush_calls, 1);
            assert_eq!(h.restart_refresh_calls, 1);
            assert!(!h.destroyed);
            assert!(h.has_collector);
        });

        // 2) Cancelled WM_ENDSESSION(FALSE) -> keeps daemon alive untouched
        // SAFETY: `guard.hwnd` is live on this thread.
        let cancel_res = unsafe { SendMessageW(guard.hwnd, WM_ENDSESSION, WPARAM(0), LPARAM(0)) };
        assert_eq!(cancel_res, LRESULT(0));
        SESSION_HARNESS.with(|cell| {
            let h = cell.borrow();
            assert!(!h.destroyed);
            assert_eq!(h.collector_shutdown_calls, 0);
            assert_eq!(h.tray_removed, 0);
        });

        // 3) Confirmed WM_ENDSESSION(TRUE, ENDSESSION_CLOSEAPP) -> shuts down once, removes tray,
        //    destroys window cleanly, and preserves RegisterApplicationRestart for Store relaunch!
        // SAFETY: `guard.hwnd` is live on this thread.
        let end_res = unsafe {
            SendMessageW(
                guard.hwnd,
                WM_ENDSESSION,
                WPARAM(1),
                LPARAM(ENDSESSION_CLOSEAPP as isize),
            )
        };
        assert_eq!(end_res, LRESULT(0));
        guard.hwnd = HWND::default();
        SESSION_HARNESS.with(|cell| {
            let h = cell.borrow();
            assert!(h.destroyed);
            assert_eq!(h.collector_shutdown_calls, 1);
            assert_eq!(h.tray_removed, 1);
            assert!(h.session_ending);
            assert!(
                !h.unregistered_restart,
                "Store update / OS shutdown must preserve RegisterApplicationRestart"
            );
        });
    }

    #[test]
    fn msix_daemon_autostart_opens_windows_startup_settings_without_touching_registry() {
        let mut cfg = AppConfig::default();
        let mut reg_read = false;
        let mut reg_written = false;
        let mut opened_uri: Option<String> = None;

        let outcome = handle_daemon_autostart_toggle(
            false,
            true,
            &mut cfg,
            || {
                reg_read = true;
                false
            },
            |_| {
                reg_written = true;
                true
            },
            |uri| {
                opened_uri = Some(uri.to_string());
                true
            },
        );
        assert_eq!(outcome, DaemonAutostartOutcome::OpenedStoreStartupSettings);
        assert!(!reg_read && !reg_written, "MSIX must never touch HKCU Run");
        assert_eq!(opened_uri.as_deref(), Some(WINDOWS_STARTUP_APPS_URI));

        // Unpackaged build still updates HKCU Run normally
        let mut reg_written_unpackaged = false;
        let outcome_unpackaged = handle_daemon_autostart_toggle(
            false,
            false,
            &mut cfg,
            || false,
            |next| {
                reg_written_unpackaged = next;
                true
            },
            |_| unreachable!("unpackaged build should not open ms-settings"),
        );
        assert_eq!(outcome_unpackaged, DaemonAutostartOutcome::RegistryUpdated);
        assert!(reg_written_unpackaged);
        assert!(cfg.autostart);
    }
}
