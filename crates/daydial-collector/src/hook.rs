//! Dual narrow `SetWinEventHook` (`EVENT_SYSTEM_FOREGROUND` + `EVENT_OBJECT_NAMECHANGE`)
//! and hidden top-level `WS_POPUP` WTS/Power message-pump thread (`daydial-hook-pump`).
//!
//! Hard real-time contract:
//! - `win_event_proc` executes in `< 2 µs` with zero heap allocations, zero locks, zero I/O.
//! - Uses thread-local state on `daydial-hook-pump` (safe across `--allow-multiple` / tests).
//! - Hidden top-level `WS_POPUP` (NOT `HWND_MESSAGE`) so `WM_WTSSESSION_CHANGE` and
//!   `WM_POWERBROADCAST` broadcasts are delivered reliably.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{s, w};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetAncestor,
    GetForegroundWindow, GetMessageW, PostMessageW, PostQuitMessage, PostThreadMessageW,
    SetWindowLongPtrW, TranslateMessage, CHILDID_SELF, EVENT_OBJECT_NAMECHANGE,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, GA_ROOT, GWLP_WNDPROC, MSG, OBJID_WINDOW,
    PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_CLOSE, WM_DESTROY, WM_ENDSESSION,
    WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_QUIT, WM_WTSSESSION_CHANGE, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
    WS_POPUP, WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT,
    WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK, WTS_SESSION_LOGOFF, WTS_SESSION_UNLOCK,
};

use crate::traits::CollectorEvent;

/// Lock-free burst overflow tracker shared between `daydial-hook-pump` and `daydial-collector`.
#[derive(Debug, Default)]
pub struct OverflowTracker {
    flag: AtomicBool,
    latest_hwnd: AtomicIsize,
}

impl OverflowTracker {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn record_overflow(&self, hwnd: isize) {
        self.latest_hwnd.store(hwnd, Ordering::Relaxed);
        self.flag.store(true, Ordering::Release);
    }

    #[inline]
    pub fn take_overflow(&self) -> Option<isize> {
        if self.flag.swap(false, Ordering::AcqRel) {
            Some(self.latest_hwnd.load(Ordering::Relaxed))
        } else {
            None
        }
    }
}

struct PumpTls {
    tx: SyncSender<CollectorEvent>,
    epoch: Instant,
    overflow: Arc<OverflowTracker>,
}

thread_local! {
    static PUMP_TLS: RefCell<Option<PumpTls>> = const { RefCell::new(None) };
}

/// RAII guard for a `SetWinEventHook` handle (unhooks on the owning pump thread).
struct WinEventHookGuard(HWINEVENTHOOK);

impl Drop for WinEventHookGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = UnhookWinEvent(self.0);
            }
        }
    }
}

/// RAII guard for `WTSRegisterSessionNotification`.
struct WtsNotificationGuard(HWND);

impl Drop for WtsNotificationGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = WTSUnRegisterSessionNotification(self.0);
            }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct GuidRaw {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct PowerBroadcastSettingPrefix {
    power_setting: GuidRaw,
    data_length: u32,
}

// {6FE69556-704A-47A0-8F24-C28D936FDA47} = GUID_CONSOLE_DISPLAY_STATE
const GUID_CONSOLE_DISPLAY_STATE_RAW: GuidRaw = GuidRaw {
    data1: 0x6FE6_9556,
    data2: 0x704A,
    data3: 0x47A0,
    data4: [0x8F, 0x24, 0xC2, 0x8D, 0x93, 0x6F, 0xDA, 0x47],
};

// {2B84C20E-AD23-4DDF-93DB-05FFBD7EFCA5} = GUID_SESSION_DISPLAY_STATUS
const GUID_SESSION_DISPLAY_STATUS_RAW: GuidRaw = GuidRaw {
    data1: 0x2B84_C20E,
    data2: 0xAD23,
    data3: 0x4DDF,
    data4: [0x93, 0xDB, 0x05, 0xFF, 0xBD, 0x7E, 0xFC, 0xA5],
};

/// Dynamic `RegisterPowerSettingNotification` guard (zero extra `windows` crate features,
/// identical to `gauge`'s proven `ConsoleDisplayPowerGuard`, extended with `GUID_SESSION_DISPLAY_STATUS`).
struct DisplayPowerGuard {
    handles: [*mut c_void; 2],
}

impl DisplayPowerGuard {
    fn register(hwnd: HWND) -> Self {
        let mut handles = [ptr::null_mut(); 2];
        if hwnd.0.is_null() {
            return Self { handles };
        }
        unsafe {
            let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
                return Self { handles };
            };
            let Some(func) = GetProcAddress(user32, s!("RegisterPowerSettingNotification")) else {
                return Self { handles };
            };
            let register_fn: unsafe extern "system" fn(
                HANDLE,
                *const GuidRaw,
                u32,
            ) -> *mut c_void = std::mem::transmute(func);
            // DEVICE_NOTIFY_WINDOW_HANDLE = 0
            handles[0] = register_fn(HANDLE(hwnd.0), &GUID_CONSOLE_DISPLAY_STATE_RAW, 0);
            handles[1] = register_fn(HANDLE(hwnd.0), &GUID_SESSION_DISPLAY_STATUS_RAW, 0);
        }
        Self { handles }
    }
}

impl Drop for DisplayPowerGuard {
    fn drop(&mut self) {
        unsafe {
            if let Ok(user32) = GetModuleHandleW(w!("user32.dll")) {
                if let Some(func) = GetProcAddress(user32, s!("UnregisterPowerSettingNotification")) {
                    let unregister_fn: unsafe extern "system" fn(*mut c_void) -> i32 =
                        std::mem::transmute(func);
                    for h in &mut self.handles {
                        if !h.is_null() {
                            let _ = unregister_fn(*h);
                            *h = ptr::null_mut();
                        }
                    }
                }
            }
        }
    }
}

/// Pure parser for `GUID_CONSOLE_DISPLAY_STATE` / `GUID_SESSION_DISPLAY_STATUS` payload.
/// Returns `Some(0)` (OFF), `Some(1)` (ON), `Some(2)` (DIMMED), or `None` for other GUIDs.
pub fn parse_display_power_setting_raw(
    guid_d1: u32,
    guid_d2: u16,
    guid_d3: u16,
    guid_d4: [u8; 8],
    data_length: u32,
    data: [u8; 4],
) -> Option<u32> {
    let g = GuidRaw {
        data1: guid_d1,
        data2: guid_d2,
        data3: guid_d3,
        data4: guid_d4,
    };
    if (g == GUID_CONSOLE_DISPLAY_STATE_RAW || g == GUID_SESSION_DISPLAY_STATUS_RAW)
        && data_length >= 4
    {
        Some(u32::from_le_bytes(data))
    } else {
        None
    }
}

fn parse_display_power_lparam(lparam: LPARAM) -> Option<u32> {
    if lparam.0 == 0 {
        return None;
    }
    let base = lparam.0 as *const u8;
    // SAFETY: Windows delivers a valid `POWERBROADCAST_SETTING` pointer for
    // `WM_POWERBROADCAST(PBT_POWERSETTINGCHANGE)` whose fixed prefix is 20 bytes
    // (`GUID` + `DWORD DataLength`), followed by `DataLength` variable-length bytes.
    // We read ONLY the 20-byte prefix first and verify `data_length >= 4` before reading
    // any payload bytes at offset 20, eliminating any OOB read on short broadcasts (`DataLength < 4`).
    unsafe {
        let prefix = ptr::read_unaligned(base.cast::<PowerBroadcastSettingPrefix>());
        let guid_match = prefix.power_setting == GUID_CONSOLE_DISPLAY_STATE_RAW
            || prefix.power_setting == GUID_SESSION_DISPLAY_STATUS_RAW;
        if !guid_match || prefix.data_length < 4 {
            return None;
        }
        let data = ptr::read_unaligned(
            base.add(core::mem::size_of::<PowerBroadcastSettingPrefix>())
                .cast::<[u8; 4]>(),
        );
        parse_display_power_setting_raw(
            prefix.power_setting.data1,
            prefix.power_setting.data2,
            prefix.power_setting.data3,
            prefix.power_setting.data4,
            prefix.data_length,
            data,
        )
    }
}

/// Pure classifier for `WM_WTSSESSION_CHANGE` `wParam` codes.
pub fn classify_wts_event(code: u32, at_mono: Duration) -> Option<CollectorEvent> {
    match code {
        WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT | WTS_SESSION_LOGOFF => {
            Some(CollectorEvent::SessionLocked { at_mono })
        }
        WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
            Some(CollectorEvent::SessionUnlocked { at_mono })
        }
        _ => None,
    }
}

/// Pure classifier for `WM_POWERBROADCAST` `wParam` codes (excluding `PBT_POWERSETTINGCHANGE`).
pub fn classify_power_event(code: u32, at_mono: Duration) -> Option<CollectorEvent> {
    match code {
        PBT_APMSUSPEND => Some(CollectorEvent::SystemSuspend { at_mono }),
        PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
            Some(CollectorEvent::SystemResume { at_mono })
        }
        _ => None,
    }
}

#[inline]
fn emit_from_tls(ev: CollectorEvent, overflow_hwnd: isize) {
    let _ = PUMP_TLS.try_with(|cell| {
        if let Ok(borrow) = cell.try_borrow() {
            if let Some(tls) = borrow.as_ref() {
                if let Err(TrySendError::Full(_)) = tls.tx.try_send(ev) {
                    tls.overflow.record_overflow(overflow_hwnd);
                }
            }
        }
    });
}

#[inline]
fn tls_elapsed() -> Duration {
    PUMP_TLS
        .try_with(|cell| {
            cell.try_borrow()
                .ok()
                .and_then(|b| b.as_ref().map(|t| t.epoch.elapsed()))
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

/// Hard real-time `WINEVENTPROC` (`< 2 µs`, zero allocations, zero locks, never blocks).
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time_ms: u32,
) {
    if hwnd.0.is_null() {
        return;
    }

    let (kind_is_fg, effective_hwnd) = match event {
        EVENT_SYSTEM_FOREGROUND => (true, hwnd),
        EVENT_SYSTEM_MINIMIZEEND => {
            // Un-minimizing a UWP app (Settings / Calculator) from the taskbar may emit
            // `EVENT_SYSTEM_MINIMIZEEND` cleanly; prefer current foreground HWND if available.
            let fg = GetForegroundWindow();
            let target = if !fg.0.is_null() { fg } else { hwnd };
            (true, target)
        }
        EVENT_OBJECT_NAMECHANGE => {
            if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
                return;
            }
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return;
            }
            if hwnd != fg && GetAncestor(hwnd, GA_ROOT) != fg {
                return;
            }
            (false, hwnd)
        }
        _ => return,
    };

    let hwnd_raw = effective_hwnd.0 as isize;
    let at_mono = tls_elapsed();
    let ev = if kind_is_fg {
        CollectorEvent::ForegroundChanged {
            hwnd: hwnd_raw,
            at_mono,
        }
    } else {
        CollectorEvent::TitleChanged {
            hwnd: hwnd_raw,
            at_mono,
        }
    };
    emit_from_tls(ev, hwnd_raw);
}

unsafe extern "system" fn pump_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_WTSSESSION_CHANGE => {
            let at_mono = tls_elapsed();
            if let Some(ev) = classify_wts_event(wparam.0 as u32, at_mono) {
                emit_from_tls(ev, 0);
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            let code = wparam.0 as u32;
            let at_mono = tls_elapsed();
            if code == PBT_POWERSETTINGCHANGE {
                if let Some(state) = parse_display_power_lparam(lparam) {
                    match state {
                        0 => emit_from_tls(CollectorEvent::DisplayOff { at_mono }, 0),
                        1 => emit_from_tls(CollectorEvent::DisplayOn { at_mono }, 0),
                        _ => {} // 2 = dimmed -> let Signal B/C govern
                    }
                }
            } else if let Some(ev) = classify_power_event(code, at_mono) {
                emit_from_tls(ev, 0);
            }
            LRESULT(1)
        }
        WM_QUERYENDSESSION => {
            // Always permit OS shutdown / Store silent update promptly; the main daemon window
            // coordinates collector flush and restart registration.
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                // Non-blocking fallback shutdown signal in case the pump window receives
                // `WM_ENDSESSION` before the daemon window calls `CollectorHandle::shutdown`.
                emit_from_tls(CollectorEvent::Shutdown, 0);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// RAII handle to the running 64 KiB `daydial-hook-pump` thread.
pub struct HookPumpHandle {
    pump_hwnd: isize,
    thread_id: u32,
    overflow: Arc<OverflowTracker>,
    join: Option<JoinHandle<()>>,
}

impl HookPumpHandle {
    pub fn start(tx: SyncSender<CollectorEvent>) -> Result<Self, String> {
        Self::start_with_epoch(tx, Instant::now(), Arc::new(OverflowTracker::new()))
    }

    pub fn start_with_epoch(
        tx: SyncSender<CollectorEvent>,
        epoch: Instant,
        overflow: Arc<OverflowTracker>,
    ) -> Result<Self, String> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(isize, u32), String>>(1);
        let overflow_bg = Arc::clone(&overflow);

        let join = thread::Builder::new()
            .name("daydial-hook-pump".into())
            .stack_size(64 * 1024)
            .spawn(move || run_pump_thread(tx, epoch, overflow_bg, ready_tx))
            .map_err(|e| format!("failed to spawn daydial-hook-pump: {e}"))?;

        let (pump_hwnd, thread_id) = match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(ids)) => ids,
            Ok(Err(err)) => {
                let _ = join.join();
                return Err(err);
            }
            Err(_) => {
                return Err("timed out waiting for daydial-hook-pump startup".into());
            }
        };

        Ok(Self {
            pump_hwnd,
            thread_id,
            overflow,
            join: Some(join),
        })
    }

    pub fn overflow_tracker(&self) -> Arc<OverflowTracker> {
        Arc::clone(&self.overflow)
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if self.pump_hwnd != 0 {
            unsafe {
                let posted = PostMessageW(
                    HWND(self.pump_hwnd as *mut c_void),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
                if posted.is_err() && self.thread_id != 0 {
                    let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
            self.pump_hwnd = 0;
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for HookPumpHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn run_pump_thread(
    tx: SyncSender<CollectorEvent>,
    epoch: Instant,
    overflow: Arc<OverflowTracker>,
    ready_tx: SyncSender<Result<(isize, u32), String>>,
) {
    let tid = unsafe { GetCurrentThreadId() };

    let hwnd = match create_hidden_pump_window() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    PUMP_TLS.with(|cell| {
        *cell.borrow_mut() = Some(PumpTls {
            tx,
            epoch,
            overflow,
        });
    });

    // Narrow single-event hooks: NEVER a wide range [FOREGROUND..NAMECHANGE] (avoids LOCATIONCHANGE flood!)
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    let _hook_fg = WinEventHookGuard(unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            HMODULE::default(),
            Some(win_event_proc),
            0,
            0,
            flags,
        )
    });
    let _hook_unmin = WinEventHookGuard(unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_MINIMIZEEND,
            EVENT_SYSTEM_MINIMIZEEND,
            HMODULE::default(),
            Some(win_event_proc),
            0,
            0,
            flags,
        )
    });
    let _hook_name = WinEventHookGuard(unsafe {
        SetWinEventHook(
            EVENT_OBJECT_NAMECHANGE,
            EVENT_OBJECT_NAMECHANGE,
            HMODULE::default(),
            Some(win_event_proc),
            0,
            0,
            flags,
        )
    });

    let _wts_guard = unsafe {
        if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_ok() {
            Some(WtsNotificationGuard(hwnd))
        } else {
            None
        }
    };
    let _power_guard = DisplayPowerGuard::register(hwnd);

    // Bootstrap currently focused window immediately so tracking starts at second 0
    let fg = unsafe { GetForegroundWindow() };
    if !fg.0.is_null() {
        let fg_raw = fg.0 as isize;
        emit_from_tls(
            CollectorEvent::ForegroundChanged {
                hwnd: fg_raw,
                at_mono: tls_elapsed(),
            },
            fg_raw,
        );
    }

    let _ = ready_tx.send(Ok((hwnd.0 as isize, tid)));

    let mut msg: MSG = unsafe { zeroed() };
    // `GetMessageW` returns > 0 for normal messages, 0 for WM_QUIT, and -1 on error.
    while unsafe { GetMessageW(&mut msg, None, 0, 0).0 > 0 } {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Drop guards cleanly on the pump thread before clearing TLS
    drop(_power_guard);
    drop(_wts_guard);
    drop(_hook_name);
    drop(_hook_unmin);
    drop(_hook_fg);
    PUMP_TLS.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

fn create_hidden_pump_window() -> Result<HWND, String> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)
            .map(HINSTANCE::from)
            .unwrap_or_default();

        // Hidden top-level WS_POPUP using the built-in "STATIC" class (zero GDI feature needed,
        // NOT HWND_MESSAGE!) so broadcast WTS/Power messages arrive reliably.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("DayDialCollectorPump"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        )
        .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

        if hwnd.0.is_null() {
            return Err("CreateWindowExW returned null HWND".into());
        }
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, pump_wnd_proc as *const () as isize);
        Ok(hwnd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_console_and_session_display_power_guids() {
        assert_eq!(
            parse_display_power_setting_raw(
                GUID_CONSOLE_DISPLAY_STATE_RAW.data1,
                GUID_CONSOLE_DISPLAY_STATE_RAW.data2,
                GUID_CONSOLE_DISPLAY_STATE_RAW.data3,
                GUID_CONSOLE_DISPLAY_STATE_RAW.data4,
                4,
                0u32.to_le_bytes()
            ),
            Some(0)
        );
        assert_eq!(
            parse_display_power_setting_raw(
                GUID_SESSION_DISPLAY_STATUS_RAW.data1,
                GUID_SESSION_DISPLAY_STATUS_RAW.data2,
                GUID_SESSION_DISPLAY_STATUS_RAW.data3,
                GUID_SESSION_DISPLAY_STATUS_RAW.data4,
                4,
                1u32.to_le_bytes()
            ),
            Some(1)
        );
        // Truncated data_length rejected
        assert_eq!(
            parse_display_power_setting_raw(
                GUID_CONSOLE_DISPLAY_STATE_RAW.data1,
                GUID_CONSOLE_DISPLAY_STATE_RAW.data2,
                GUID_CONSOLE_DISPLAY_STATE_RAW.data3,
                GUID_CONSOLE_DISPLAY_STATE_RAW.data4,
                2,
                0u32.to_le_bytes()
            ),
            None
        );
        // Unrelated GUID ignored
        assert_eq!(
            parse_display_power_setting_raw(1, 2, 3, [0; 8], 4, 0u32.to_le_bytes()),
            None
        );

        // Live LPARAM check: 21-byte short payload (`DataLength == 1`) MUST NOT read past offset 20
        #[repr(C)]
        struct ShortSetting {
            prefix: PowerBroadcastSettingPrefix,
            byte: u8,
        }
        let short = ShortSetting {
            prefix: PowerBroadcastSettingPrefix {
                power_setting: GUID_CONSOLE_DISPLAY_STATE_RAW,
                data_length: 1,
            },
            byte: 0,
        };
        assert_eq!(
            parse_display_power_lparam(LPARAM((&short as *const ShortSetting) as isize)),
            None
        );

        // Live LPARAM check: valid 24-byte `GUID_CONSOLE_DISPLAY_STATE` payload (state = 0 OFF)
        #[repr(C)]
        struct FullSetting {
            prefix: PowerBroadcastSettingPrefix,
            val: [u8; 4],
        }
        let full = FullSetting {
            prefix: PowerBroadcastSettingPrefix {
                power_setting: GUID_CONSOLE_DISPLAY_STATE_RAW,
                data_length: 4,
            },
            val: 0u32.to_le_bytes(),
        };
        assert_eq!(
            parse_display_power_lparam(LPARAM((&full as *const FullSetting) as isize)),
            Some(0)
        );
    }

    #[test]
    fn classifies_wts_and_power_events() {
        let t = Duration::from_secs(10);
        assert!(matches!(
            classify_wts_event(WTS_SESSION_LOCK, t),
            Some(CollectorEvent::SessionLocked { .. })
        ));
        assert!(matches!(
            classify_wts_event(WTS_CONSOLE_DISCONNECT, t),
            Some(CollectorEvent::SessionLocked { .. })
        ));
        assert!(matches!(
            classify_wts_event(WTS_SESSION_UNLOCK, t),
            Some(CollectorEvent::SessionUnlocked { .. })
        ));
        assert!(matches!(
            classify_power_event(PBT_APMSUSPEND, t),
            Some(CollectorEvent::SystemSuspend { .. })
        ));
        assert!(matches!(
            classify_power_event(PBT_APMRESUMEAUTOMATIC, t),
            Some(CollectorEvent::SystemResume { .. })
        ));
    }

    #[test]
    fn overflow_tracker_coalesces_without_blocking() {
        let tracker = OverflowTracker::new();
        assert_eq!(tracker.take_overflow(), None);
        tracker.record_overflow(101);
        tracker.record_overflow(202);
        assert_eq!(tracker.take_overflow(), Some(202));
        assert_eq!(tracker.take_overflow(), None);
    }

    #[test]
    fn hook_pump_starts_and_stops_cleanly_headless() {
        let (tx, _rx) = mpsc::sync_channel::<CollectorEvent>(32);
        let handle = HookPumpHandle::start(tx).expect("hook pump should start cleanly");
        handle.stop();
    }
}
