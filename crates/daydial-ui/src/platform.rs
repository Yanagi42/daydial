//! Zero-D2D Win32 platform utilities: PerMonitorV2 DPI, multi-monitor work-area geometry,
//! dock snapping, `SingleInstanceGuard`, `TrayIcon`, Win11 DWM frame, clipboard, RAM metrics & trim,
//! save file dialog, Explorer folder open, fullscreen detection, and opt-in HKCU Run autostart.
//!
//! Strictly ZERO Direct2D / DirectWrite / WIC / WARP imports so the 4–5 MB resident daemon stays lean.

use std::ffi::{c_void, OsString};
use std::io::Read as _;
use std::mem::{size_of, transmute, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::OnceLock;

use daydial_core::model::DockAnchor;
use daydial_core::rules::{
    is_local_drive_win_path, normalize_win_path_display, normalize_win_path_key,
};
use windows::core::{s, w, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows::Win32::Foundation::{
    BOOL, CloseHandle, FreeLibrary, GetLastError, GlobalFree, ERROR_ALREADY_EXISTS,
    ERROR_FILE_NOT_FOUND, ERROR_HOTKEY_ALREADY_REGISTERED, ERROR_MORE_DATA, HANDLE, HWND, LPARAM,
    POINT, RECT,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HDC, HMONITOR,
    MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Memory::{
    GetProcessHeap, GlobalAlloc, GlobalLock, GlobalUnlock, HeapCompact, GMEM_MOVEABLE, HEAP_FLAGS,
};
use windows::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
    RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows::Win32::UI::Controls::Dialogs::{
    OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow,
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHQueryUserNotificationState, ShellExecuteW,
    Shell_NotifyIconGetRect, Shell_NotifyIconW, FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM,
    FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP,
    NIIF_INFO, NIIF_NOSOUND, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, RegisterWindowMessageW, HICON, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE,
};

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const STARTUP_APPROVED_RUN_SUBKEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const AUTOSTART_NAME: PCWSTR = w!("DayDial");

/// Public open-source repository URL (opened exclusively via Win32 `ShellExecuteW`, zero network DLLs).
pub const GITHUB_REPO_URL: &str = "https://github.com/Yanagi42/daydial";
/// Public issue tracker URL (opened exclusively via Win32 `ShellExecuteW`, zero network DLLs).
pub const GITHUB_ISSUES_URL: &str = "https://github.com/Yanagi42/daydial/issues";
/// Official Windows Settings URI for managing MSIX `windows.startupTask` autostart entries.
pub const WINDOWS_STARTUP_APPS_URI: &str = "ms-settings:startupapps";

const ERROR_SUCCESS_I32: i32 = 0;
const ERROR_INSUFFICIENT_BUFFER_I32: i32 = 122;

type GetCurrentPackageFullNameFn = unsafe extern "system" fn(*mut u32, *mut u16) -> i32;
type GetUserDefaultUILanguageFn = unsafe extern "system" fn() -> u16;

pub(crate) const fn is_msix_package_error_code(code: i32) -> bool {
    matches!(code, ERROR_SUCCESS_I32 | ERROR_INSUFFICIENT_BUFFER_I32)
}

/// Pure classifier mapping a Win32 `LANGID` (`GetUserDefaultUILanguage`) to whether English UI
/// should be selected under `LanguageMode::Auto`.
///
/// Per Win32 `winnt.h`, `PRIMARYLANGID(lgid)` is `lgid & 0x03ff` and `LANG_CHINESE` is `0x04`
/// (covering `zh-CN` `0x0804`, `zh-TW` `0x0404`, `zh-HK` `0x0c04`, `zh-SG` `0x1004`, `zh-MO` `0x1404`).
/// Any non-zero non-Chinese OS UI language defaults to English (`true`).
#[inline]
pub const fn is_win32_lang_id_non_chinese(lang_id: u16) -> bool {
    lang_id != 0 && (lang_id & 0x03ff) != 0x04
}

/// Detects whether the current Windows user's display language is non-Chinese so interactive
/// `LanguageMode::Auto` hosts automatically present the English UI on international systems.
///
/// Dynamically resolves `GetUserDefaultUILanguage` from `kernel32.dll` (`LOAD_LIBRARY_SEARCH_SYSTEM32`)
/// and caches the result for process lifetime with zero new static IAT imports.
pub fn is_os_ui_english() -> bool {
    static OS_IS_EN: OnceLock<bool> = OnceLock::new();
    *OS_IS_EN.get_or_init(|| {
        // SAFETY:
        // Operation: `LoadLibraryExW` (`kernel32.dll`), `GetProcAddress` (`GetUserDefaultUILanguage`),
        // `transmute` to `GetUserDefaultUILanguageFn`, zero-argument invocation, and `FreeLibrary`.
        // Contract (Win32 `winnls.h` `GetUserDefaultUILanguage`):
        //   `LANGID WINAPI GetUserDefaultUILanguage(void)` takes no parameters, dereferences no caller
        //   pointers, is thread-safe, and returns the current user's UI `LANGID` (`u16`).
        // Premises: `w!("kernel32.dll")` and `s!("GetUserDefaultUILanguage")` are `'static`
        // NUL-terminated literals; `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts lookup to System32;
        // `proc_fn` is checked non-null via `Option::Some` before transmuting; `FreeLibrary` runs
        // only after `func()` returns so `hmod` stays live across the call.
        // Still holds: `hmod` is local and unaliased across the call.
        // Postcondition: returns `true` iff Windows reports a non-zero non-Chinese user UI `LANGID`,
        // and releases the `LoadLibraryExW` refcount cleanly.
        unsafe {
            let Ok(hmod) = LoadLibraryExW(w!("kernel32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            else {
                return false;
            };
            let is_en = match GetProcAddress(hmod, s!("GetUserDefaultUILanguage")) {
                Some(proc_fn) => {
                    let func: GetUserDefaultUILanguageFn =
                        transmute::<usize, GetUserDefaultUILanguageFn>(proc_fn as usize);
                    is_win32_lang_id_non_chinese(func())
                }
                None => false,
            };
            let _ = FreeLibrary(hmod);
            is_en
        }
    })
}

/// Detects whether the current process is running with MSIX / Microsoft Store package identity.
///
/// Resolves `GetCurrentPackageFullName` dynamically from `kernel32.dll` (`LOAD_LIBRARY_SEARCH_SYSTEM32`)
/// and caches the result for process lifetime so standalone `.exe` builds stay free of extra static
/// AppModel IAT imports while Store MSIX builds accurately route autostart to Windows Startup Apps.
pub fn is_packaged_msix() -> bool {
    static IS_PACKAGED: OnceLock<bool> = OnceLock::new();
    *IS_PACKAGED.get_or_init(|| {
        // SAFETY:
        // Operation: `LoadLibraryExW` (`kernel32.dll`), `GetProcAddress` (`GetCurrentPackageFullName`),
        // `transmute` to `GetCurrentPackageFullNameFn`, invocation with `(&mut len, null_mut())`,
        // and `FreeLibrary`.
        // Contract (Win32 `appmodel.h` `GetCurrentPackageFullName`):
        //   `LONG WINAPI GetCurrentPackageFullName(UINT32 *packageFullNameLength, PWSTR packageFullName)`
        //   Passing `*packageFullNameLength = 0` and `packageFullName = NULL` queries package identity
        //   presence without dereferencing `packageFullName`, returning `ERROR_INSUFFICIENT_BUFFER` (122)
        //   or `ERROR_SUCCESS` (0) when packaged, or `APPMODEL_ERROR_NO_PACKAGE` (15700) when unpackaged.
        // Premises: `w!("kernel32.dll")` and `s!("GetCurrentPackageFullName")` are `'static` NUL-terminated
        // literals; `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts lookup to System32; `proc` is checked non-null
        // before transmuting; `len` is a valid initialized local `u32`; `FreeLibrary` runs only after
        // `func` returns so `hmod` stays live across the call.
        // Still holds: no aliasing or concurrent mutation of `len` or `hmod`.
        // Postcondition: returns `true` iff Windows reports an active MSIX/AppX package identity, and
        // releases the `LoadLibraryExW` refcount without leaking handles.
        unsafe {
            let Ok(hmod) = LoadLibraryExW(w!("kernel32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            else {
                return false;
            };
            let packaged = match GetProcAddress(hmod, s!("GetCurrentPackageFullName")) {
                Some(proc_fn) => {
                    let func: GetCurrentPackageFullNameFn =
                        transmute::<usize, GetCurrentPackageFullNameFn>(proc_fn as usize);
                    let mut len: u32 = 0;
                    is_msix_package_error_code(func(&mut len, ptr::null_mut()))
                }
                None => false,
            };
            let _ = FreeLibrary(hmod);
            packaged
        }
    })
}

/// Validates that an external URI uses an explicitly allowlisted scheme (`https://` or `ms-settings:`)
/// and contains no whitespace or control characters.
pub fn is_allowed_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    trimmed.starts_with("https://") || trimmed.starts_with("ms-settings:")
}

/// Opens an allowlisted external `https://` URL or `ms-settings:` Windows Settings page via Win32
/// `ShellExecuteW` without linking or loading any network DLLs (`winhttp`/`wininet`/`ws2_32`).
pub fn open_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    if !is_allowed_external_url(trimmed) {
        return false;
    }
    let target = to_wide_null(trimmed);
    // SAFETY:
    // Operation: Win32 `ShellExecuteW(NULL, "open", target, NULL, NULL, SW_SHOWNORMAL)`.
    // Contract (Win32 `ShellExecuteW`): `lpOperation` and `lpFile` must be valid NUL-terminated UTF-16
    // strings remaining live across the synchronous call; return value cast to `isize > 32` indicates
    // the shell successfully launched the handler.
    // Premises: `w!("open")` is a `'static` UTF-16 literal; `target` is a live NUL-terminated `Vec<u16>`
    // validated by `is_allowed_external_url` to start with `https://` or `ms-settings:`.
    // Still holds: `target` is not mutated or dropped before `ShellExecuteW` returns.
    // Postcondition: delegates opening to the OS shell (default browser or Windows Settings) with zero
    // network calls inside DayDial.
    unsafe {
        let res = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        (res.0 as isize) > 32
    }
}

pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_pcwstr(buf: &[u16]) -> PCWSTR {
    PCWSTR(buf.as_ptr())
}

pub fn enable_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn register_taskbar_created_msg() -> u32 {
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}

// ============================================================================
// Cross-Process Focus Timer Command & Global Hotkeys (`user32.dll`)
// ============================================================================

/// Cross-process focus/break countdown commands posted over `WM_APP_FOCUS_TIMER`.
/// Defined in `daydial-ui::platform` (and re-exported by `daydial-app::ipc`) so panel UI
/// actions and daemon IPC share one exact ABI without circular crate dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusTimerIpcCmd {
    /// Start a focus sprint (`lparam = 0`, `wparam = mins` in `1..=180`).
    StartFocus(u32),
    /// Start a break countdown (`lparam = 1`, `wparam = mins` in `1..=60`).
    StartBreak(u32),
    /// Pause a running sprint or resume a paused sprint (`lparam = 2`, `wparam = 0`).
    TogglePause,
    /// Extend the current/paused focus sprint (`lparam = 3`, `wparam = mins` in `1..=60`).
    ExtendFocus(u32),
    /// Stop the countdown (`lparam = 4`, `wparam = 0`; decoder also accepts legacy `wparam == 0 && lparam <= 1`).
    Stop,
}

impl FocusTimerIpcCmd {
    pub const fn encode(self) -> (usize, isize) {
        match self {
            Self::StartFocus(mins) => {
                let clamped = if mins < 1 {
                    1
                } else if mins > 180 {
                    180
                } else {
                    mins
                };
                (clamped as usize, 0)
            }
            Self::StartBreak(mins) => {
                let clamped = if mins < 1 {
                    1
                } else if mins > 60 {
                    60
                } else {
                    mins
                };
                (clamped as usize, 1)
            }
            Self::TogglePause => (0, 2),
            Self::ExtendFocus(mins) => {
                let clamped = if mins < 1 {
                    1
                } else if mins > 60 {
                    60
                } else {
                    mins
                };
                (clamped as usize, 3)
            }
            Self::Stop => (0, 4),
        }
    }

    pub const fn decode(wparam: usize, lparam: isize) -> Option<Self> {
        match (wparam, lparam) {
            (_, 4) | (0, 0) | (0, 1) => Some(Self::Stop),
            (mins, 0) if mins > 0 => {
                let clamped = if mins > 180 { 180 } else { mins as u32 };
                Some(Self::StartFocus(clamped))
            }
            (mins, 1) if mins > 0 => {
                let clamped = if mins > 60 { 60 } else { mins as u32 };
                Some(Self::StartBreak(clamped))
            }
            (_, 2) => Some(Self::TogglePause),
            (mins, 3) if mins > 0 => {
                let clamped = if mins > 60 { 60 } else { mins as u32 };
                Some(Self::ExtendFocus(clamped))
            }
            _ => None,
        }
    }
}

pub const HOTKEY_ID_PRIVACY: i32 = 1;
pub const HOTKEY_ID_QUICK_FOCUS: i32 = 2;

/// Parses a human-readable hotkey specification such as `"Ctrl+Alt+P"` or `"Ctrl+Shift+F9"`.
/// Requires at least one modifier key (`Ctrl`, `Alt`, `Shift`, `Win`) and exactly one primary key.
/// Returns `Some((fs_modifiers | MOD_NOREPEAT, vk))`.
pub fn parse_hotkey_spec(spec: &str) -> Option<(u32, u32)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut mods: u32 = 0;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            return None;
        }
        let lower = part.to_ascii_lowercase();
        let mod_bit = match lower.as_str() {
            "ctrl" | "control" => Some(MOD_CONTROL.0),
            "alt" => Some(MOD_ALT.0),
            "shift" => Some(MOD_SHIFT.0),
            "win" | "super" | "meta" => Some(MOD_WIN.0),
            _ => None,
        };
        if let Some(bit) = mod_bit {
            if (mods & bit) != 0 {
                return None;
            }
            mods |= bit;
            continue;
        }
        if vk.is_some() {
            return None;
        }
        vk = parse_hotkey_vk(&lower);
        vk?;
    }

    if mods == 0 {
        return None;
    }
    Some((mods | MOD_NOREPEAT.0, vk?))
}

fn parse_hotkey_vk(lower: &str) -> Option<u32> {
    let bytes = lower.as_bytes();
    if bytes.len() == 1 {
        let b = bytes[0];
        if b.is_ascii_alphabetic() {
            return Some(b.to_ascii_uppercase() as u32);
        }
        if b.is_ascii_digit() {
            return Some(b as u32);
        }
        return match b {
            b'-' => Some(0xBD), // VK_OEM_MINUS
            b'=' => Some(0xBB), // VK_OEM_PLUS
            b'[' => Some(0xDB), // VK_OEM_4
            b']' => Some(0xDD), // VK_OEM_6
            b';' => Some(0xBA), // VK_OEM_1
            b'\'' => Some(0xDE), // VK_OEM_7
            b',' => Some(0xBC), // VK_OEM_COMMA
            b'.' => Some(0xBE), // VK_OEM_PERIOD
            b'/' => Some(0xBF), // VK_OEM_2
            b'`' => Some(0xC0), // VK_OEM_3
            b'\\' => Some(0xDC), // VK_OEM_5
            _ => None,
        };
    }

    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(num) = rest.parse::<u32>() {
            if (1..=24).contains(&num) {
                return Some(0x70 + (num - 1)); // VK_F1..=VK_F24
            }
        }
    }

    match lower {
        "space" => Some(0x20),
        "tab" => Some(0x09),
        "enter" | "return" => Some(0x0D),
        "esc" | "escape" => Some(0x1B),
        "backspace" | "back" => Some(0x08),
        "delete" | "del" => Some(0x2E),
        "insert" | "ins" => Some(0x2D),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "pgup" => Some(0x21),
        "pagedown" | "pgdn" => Some(0x22),
        "up" => Some(0x26),
        "down" => Some(0x28),
        "left" => Some(0x25),
        "right" => Some(0x27),
        "pause" => Some(0x13),
        "minus" => Some(0xBD),
        "equal" | "equals" => Some(0xBB),
        "backtick" | "grave" => Some(0xC0),
        _ => None,
    }
}

/// Registers a system-wide hotkey on `hwnd` via `user32.dll`'s `RegisterHotKey`.
/// Never panics or aborts on conflicts; returns an actionable error string instead.
pub fn register_global_hotkey(hwnd: HWND, id: i32, spec: &str) -> Result<(), String> {
    let trimmed = spec.trim();
    if hwnd.0.is_null() {
        return Err("invalid hotkey window handle".into());
    }
    let Some((mods, vk)) = parse_hotkey_spec(trimmed) else {
        return Err(format!("无效快捷键格式：{trimmed}"));
    };
    // SAFETY:
    // Operation: Win32 `RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(mods), vk)` from statically
    // linked `user32.dll` (zero new DLL imports).
    // Contract (Win32 `winuser.h` `RegisterHotKey`): takes only scalar/handle values (`HWND`,
    // `i32`, `HOT_KEY_MODIFIERS`, `u32`); OS validates window ownership and hotkey uniqueness and
    // returns an error `HRESULT` on invalid handle or conflict without dereferencing caller memory.
    // Premises: `hwnd` was runtime-checked non-null above; `(mods, vk)` was validated by
    // `parse_hotkey_spec` to carry at least one modifier bit plus `MOD_NOREPEAT` and a valid VK.
    // Still holds: all arguments are local `Copy` scalars with no intervening mutation.
    // Postcondition: on `Ok(())`, `hwnd` receives `WM_HOTKEY` (`wParam == id`) until
    // `unregister_global_hotkey(hwnd, id)` or window destruction; on `Err`, no registration is held.
    match unsafe { RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(mods), vk) } {
        Ok(()) => Ok(()),
        Err(e) => {
            if e.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() {
                Err(format!("快捷键 {trimmed} 已被其他应用占用"))
            } else {
                Err(format!("注册快捷键 {trimmed} 失败 ({})", e.code()))
            }
        }
    }
}

/// Unregisters a previously registered system-wide hotkey on `hwnd` via `user32.dll`'s
/// `UnregisterHotKey`. Safe to call even if `id` is not currently registered.
pub fn unregister_global_hotkey(hwnd: HWND, id: i32) {
    if hwnd.0.is_null() {
        return;
    }
    // SAFETY:
    // Operation: Win32 `UnregisterHotKey(hwnd, id)` from statically linked `user32.dll`.
    // Contract (Win32 `winuser.h` `UnregisterHotKey`): takes only handle/integer values (`HWND`,
    // `i32`) and never dereferences caller memory; returns `ERROR_HOTKEY_NOT_REGISTERED` harmlessly
    // if `id` is not registered for `hwnd`.
    // Premises: `hwnd` was runtime-checked non-null above; `id` is a local `i32`.
    // Still holds: both arguments are `Copy` values with no intervening state change.
    // Postcondition: if `id` was registered on `hwnd`, the OS releases the hotkey registration.
    let _ = unsafe { UnregisterHotKey(hwnd, id) };
}

// ============================================================================
// Single Instance Guard & Process Memory Helpers
// ============================================================================

pub struct SingleInstanceGuard {
    handle: Option<HANDLE>,
}

impl SingleInstanceGuard {
    pub fn acquire_named(name: PCWSTR) -> Option<Self> {
        unsafe {
            let handle = CreateMutexW(None, false, name).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self {
                handle: Some(handle),
            })
        }
    }

    pub fn acquire_daemon() -> Option<Self> {
        Self::acquire_named(w!("Local\\DayDialDaemonV1"))
    }

    pub fn acquire_panel() -> Option<Self> {
        Self::acquire_named(w!("Local\\DayDialPanelV1"))
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

pub fn read_self_private_mb() -> f32 {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
        pmc.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            pmc.cb,
        )
        .as_bool()
        {
            pmc.PrivateUsage as f32 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

pub fn read_self_working_set_mb() -> f32 {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
        pmc.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            pmc.cb,
        )
        .as_bool()
        {
            pmc.WorkingSetSize as f32 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

pub fn compact_heap_and_trim_working_set() {
    // SAFETY: `GetProcessHeap()` returns the default process heap handle valid for the lifetime
    // of the process; `HeapCompact(heap, 0)` coalesces and decommits free blocks; `K32EmptyWorkingSet`
    // trims working-set pages for the current process pseudo-handle.
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            let _ = HeapCompact(heap, HEAP_FLAGS(0));
        }
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

// ============================================================================
// Win11 DWM Frame & DPI Helpers
// ============================================================================

type DwmSetWindowAttributeFn =
    unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> HRESULT;

static DWM_SET_ATTR_FN: OnceLock<Option<usize>> = OnceLock::new();

fn resolve_dwm_set_window_attribute() -> Option<DwmSetWindowAttributeFn> {
    let addr = *DWM_SET_ATTR_FN.get_or_init(|| {
        // SAFETY:
        // Operation: `LoadLibraryExW(w!("dwmapi.dll"), HANDLE::default(), LOAD_LIBRARY_SEARCH_SYSTEM32)`,
        // `GetProcAddress(module, s!("DwmSetWindowAttribute"))`, and `FreeLibrary(module)` on lookup miss.
        // Contract (Win32 `LoadLibraryExW` / `GetProcAddress` / `FreeLibrary`): NUL-terminated static
        // literals and null reserved `hFile`; `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts resolution strictly
        // to `%SystemRoot%\System32` to prevent DLL search-order hijacking.
        // Premises: `w!("dwmapi.dll")` and `s!("DwmSetWindowAttribute")` are `'static` literals;
        // `module` is valid when `LoadLibraryExW` returns `Ok`.
        // Still holds: no unload happens before `GetProcAddress`; `FreeLibrary` is called only if lookup fails.
        // Postcondition: on `Some(addr)`, `addr != 0` and `dwmapi.dll` remains pinned for process lifetime
        // so the cached function pointer stays valid.
        unsafe {
            let module = LoadLibraryExW(
                w!("dwmapi.dll"),
                HANDLE::default(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .ok()?;
            let Some(proc) = GetProcAddress(module, s!("DwmSetWindowAttribute")) else {
                let _ = FreeLibrary(module);
                return None;
            };
            Some(proc as usize)
        }
    });
    // SAFETY:
    // Operation: `transmute::<usize, DwmSetWindowAttributeFn>(p)`.
    // Contract: `p` must be a non-null code pointer matching `DwmSetWindowAttributeFn`'s ABI.
    // Premises: `DWM_SET_ATTR_FN` stores only a non-null `FARPROC` from system `dwmapi.dll`'s
    // `DwmSetWindowAttribute` (`HRESULT WINAPI (HWND, DWORD, LPCVOID, DWORD)`), and the module is never freed.
    // Still holds: `OnceLock` value is immutable and `dwmapi.dll` remains loaded for process lifetime.
    // Postcondition: returns a valid callable function pointer.
    addr.map(|p| unsafe { transmute::<usize, DwmSetWindowAttributeFn>(p) })
}

pub fn apply_win11_frame(hwnd: HWND, dark: bool, caption_colorref: u32) {
    if hwnd.0.is_null() {
        return;
    }
    let Some(set_attr) = resolve_dwm_set_window_attribute() else {
        return;
    };
    // SAFETY: `hwnd` is non-null; each attribute pointer points to a valid stack `i32`/`u32`
    // whose exact byte length is passed as `cbAttribute`.
    unsafe {
        let dark_val: i32 = if dark { 1 } else { 0 };
        let _ = set_attr(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE.0 as u32,
            (&dark_val as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        let round: i32 = DWMWCP_ROUND.0;
        let _ = set_attr(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE.0 as u32,
            (&round as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        let _ = set_attr(
            hwnd,
            DWMWA_CAPTION_COLOR.0 as u32,
            (&caption_colorref as *const u32).cast(),
            size_of::<u32>() as u32,
        );
        let no_anim: i32 = 1;
        let _ = set_attr(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED.0 as u32,
            (&no_anim as *const i32).cast(),
            size_of::<i32>() as u32,
        );
    }
}

/// Applies Win11 rounded corners, immersive dark mode, and crisp subtle hairline border to a
/// borderless `WS_POPUP` tray popover window (preserving native Win11 DWM drop shadow).
pub fn apply_win11_popover_frame(hwnd: HWND, dark: bool) {
    const DWMWA_BORDER_COLOR: u32 = 34;
    if hwnd.0.is_null() {
        return;
    }
    let Some(set_attr) = resolve_dwm_set_window_attribute() else {
        return;
    };
    // SAFETY: `hwnd` is non-null; each attribute pointer points to a valid stack `i32`/`u32`
    // whose exact byte length is passed as `cbAttribute`.
    unsafe {
        let dark_val: i32 = if dark { 1 } else { 0 };
        let _ = set_attr(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE.0 as u32,
            (&dark_val as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        let round: i32 = DWMWCP_ROUND.0;
        let _ = set_attr(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE.0 as u32,
            (&round as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        // Subtle theme-matched border COLORREF (0x00BBGGRR): #D7D4CC (Paper) / #2A2C34 (Obsidian)
        let border_col: u32 = if dark { 0x0034_2C2A } else { 0x00CC_D4D7 };
        let _ = set_attr(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border_col as *const u32).cast(),
            size_of::<u32>() as u32,
        );
        let no_anim: i32 = 1;
        let _ = set_attr(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED.0 as u32,
            (&no_anim as *const i32).cast(),
            size_of::<i32>() as u32,
        );
    }
}

/// Converts desired client pixel dimensions `(client_w_px, client_h_px)` into exact outer window
/// dimensions accounting for the Win32 titlebar and frame borders at `window_dpi`.
pub fn outer_window_size_for_client_px(
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    window_dpi: f32,
    client_w_px: i32,
    client_h_px: i32,
) -> (i32, i32) {
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: client_w_px.max(1),
        bottom: client_h_px.max(1),
    };
    let dpi_u32 = window_dpi.round().max(96.0) as u32;
    // SAFETY: `rc` is a valid initialized stack `RECT`; `AdjustWindowRectExForDpi` adjusts it in
    // place for the given style/ex_style/DPI without holding any pointers past the call.
    unsafe {
        if AdjustWindowRectExForDpi(&mut rc, style, false, ex_style, dpi_u32).is_ok() {
            return (
                (rc.right - rc.left).max(client_w_px),
                (rc.bottom - rc.top).max(client_h_px),
            );
        }
    }
    (client_w_px, client_h_px)
}

/// Computes the exact screen pixel rect `(x, y, w, h)` for the tray-anchored popover.
/// Anchors near the taskbar tray edge (aligned horizontally to `cursor` when invoked from the
/// tray corner, otherwise cleanly docked bottom-right of `work` with `12 DIP` margin).
pub fn popover_rect_near_tray(
    cursor: Option<(i32, i32)>,
    work: RECT,
    monitor: RECT,
    dpi: f32,
    w_dip: f32,
    h_dip: f32,
) -> (i32, i32, i32, i32) {
    let scale = (dpi / 96.0).max(0.75);
    let margin = (12.0 * scale).round() as i32;
    let avail_w = (work.right - work.left - margin * 2).max(320);
    let avail_h = (work.bottom - work.top - margin * 2).max(360);
    let ww = ((w_dip * scale).round() as i32).min(avail_w);
    let wh = ((h_dip * scale).round() as i32).min(avail_h);

    let taskbar_top = work.top > monitor.top;
    let wy = if taskbar_top {
        work.top + margin
    } else {
        work.bottom - wh - margin
    };

    let wx = if let Some((cx, cy)) = cursor {
        let near_taskbar = if taskbar_top {
            cy <= work.top + (64.0 * scale).round() as i32
        } else {
            cy >= work.bottom - (64.0 * scale).round() as i32
        };
        if near_taskbar && cx >= monitor.left && cx <= monitor.right {
            (cx - ww / 2).clamp(work.left + margin, work.right - ww - margin)
        } else {
            work.right - ww - margin
        }
    } else {
        work.right - ww - margin
    };

    (wx, wy, ww, wh)
}

/// Returns `(monitor_rect, work_rect)` for the display nearest `(x, y)`.
pub fn monitor_and_work_for_point(x: i32, y: i32) -> (RECT, RECT) {
    // SAFETY: `MonitorFromPoint` returns a valid `HMONITOR` with `MONITOR_DEFAULTTONEAREST`
    // and `info.cbSize` is initialized before `GetMonitorInfoW`.
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return (info.rcMonitor, info.rcWork);
        }
    }
    let d = default_monitor_desc();
    (d.monitor, d.work)
}

pub fn window_dpi(hwnd: HWND) -> f32 {
    unsafe {
        let d = if !hwnd.0.is_null() {
            GetDpiForWindow(hwnd)
        } else {
            GetDpiForSystem()
        };
        if d == 0 {
            96.0
        } else {
            d as f32
        }
    }
}

pub fn window_dpi_scale(hwnd: HWND) -> f32 {
    (window_dpi(hwnd) / 96.0).max(0.75)
}

pub fn dpi_for_point(x: i32, y: i32) -> f32 {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut dx = 96u32;
        let mut dy = 96u32;
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
            return dx as f32;
        }
        let sys = GetDpiForSystem();
        if sys > 0 { sys as f32 } else { 96.0 }
    }
}

pub fn get_cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

// ============================================================================
// Multi-Monitor Work-Area & Magnetic Edge Snapping
// ============================================================================

#[derive(Debug, Clone, Copy)]
pub struct MonitorDesc {
    pub monitor: RECT,
    pub work: RECT,
}

unsafe extern "system" fn enum_monitor_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let out = &mut *(lparam.0 as *mut Vec<MonitorDesc>);
    let mut info: MONITORINFO = zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmon, &mut info).as_bool() {
        out.push(MonitorDesc {
            monitor: info.rcMonitor,
            work: info.rcWork,
        });
    }
    BOOL(1)
}

pub fn get_monitors() -> Vec<MonitorDesc> {
    let mut list = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_monitor_cb),
            LPARAM((&mut list as *mut Vec<MonitorDesc>) as isize),
        );
    }
    if list.is_empty() {
        list.push(MonitorDesc {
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
        });
    }
    list
}

pub fn get_work_area(monitor_index: usize) -> RECT {
    let mons = get_monitors();
    mons.get(monitor_index)
        .or_else(|| mons.first())
        .map(|m| m.work)
        .unwrap_or(RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        })
}

pub fn monitor_work_center(work: RECT) -> (i32, i32) {
    ((work.left + work.right) / 2, (work.top + work.bottom) / 2)
}

/// Fast allocation-free work-area query for a screen point via `MonitorFromPoint` + `GetMonitorInfoW`.
pub fn work_area_for_point(x: i32, y: i32) -> RECT {
    // SAFETY: `MonitorFromPoint` always returns a valid `HMONITOR` with `MONITOR_DEFAULTTONEAREST`
    // when at least one display exists; `info.cbSize` is initialized before `GetMonitorInfoW`.
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return info.rcWork;
        }
    }
    default_monitor_desc().work
}

fn default_monitor_desc() -> MonitorDesc {
    MonitorDesc {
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
    }
}

pub fn monitor_index_for_point(x: i32, y: i32) -> Option<usize> {
    let mons = get_monitors();
    mons.iter().position(|m| {
        x >= m.monitor.left && x < m.monitor.right && y >= m.monitor.top && y < m.monitor.bottom
    })
}

/// Pure multi-monitor resolver supporting negative and vertically staggered screen coordinates.
/// Matches an exact monitor containing `(x, y)` first, then falls back to the nearest monitor
/// (by Euclidean distance to `m.monitor`), never blindly snapping staggered dead zones to Monitor 0.
pub fn monitor_index_and_desc_for_point_in_list(
    monitors: &[MonitorDesc],
    x: i32,
    y: i32,
) -> (usize, MonitorDesc) {
    if let Some((idx, m)) = monitors.iter().enumerate().find(|(_, m)| {
        x >= m.monitor.left && x < m.monitor.right && y >= m.monitor.top && y < m.monitor.bottom
    }) {
        return (idx, *m);
    }
    if let Some((idx, m)) = monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| dist_sq_to_rect(x, y, m.monitor))
    {
        return (idx, *m);
    }
    (0, default_monitor_desc())
}

pub fn monitor_index_and_desc_for_point(x: i32, y: i32) -> (usize, MonitorDesc) {
    let mons = get_monitors();
    monitor_index_and_desc_for_point_in_list(&mons, x, y)
}

pub fn monitor_index_for_hwnd(hwnd: HWND) -> usize {
    let mons = get_monitors();
    if hwnd.0.is_null() {
        return 0;
    }
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let rc = info.rcMonitor;
            if let Some(idx) = mons.iter().position(|m| {
                m.monitor.left == rc.left
                    && m.monitor.top == rc.top
                    && m.monitor.right == rc.right
                    && m.monitor.bottom == rc.bottom
            }) {
                return idx;
            }
            let (cx, cy) = monitor_work_center(info.rcWork);
            return monitor_index_and_desc_for_point_in_list(&mons, cx, cy).0;
        }
    }
    0
}

pub fn clamp_pos_to_monitor_work(
    work: RECT,
    x: i32,
    y: i32,
    px_w: i32,
    px_h: i32,
    shadow_px: i32,
) -> (i32, i32) {
    let vis_w = (px_w - shadow_px * 2).max(1);
    let vis_h = (px_h - shadow_px * 2).max(1);
    let min_vx = work.left + 2;
    let max_vx = (work.right - 2 - vis_w).max(min_vx);
    let min_vy = work.top + 2;
    let max_vy = (work.bottom - 2 - vis_h).max(min_vy);
    let vx = (x + shadow_px).clamp(min_vx, max_vx);
    let vy = (y + shadow_px).clamp(min_vy, max_vy);
    (vx - shadow_px, vy - shadow_px)
}

pub fn clamp_pos_to_work_area(
    x: i32,
    y: i32,
    px_w: i32,
    px_h: i32,
    shadow_px: i32,
) -> (i32, i32) {
    let cx = x + px_w / 2;
    let cy = y + px_h / 2;
    let (_, desc) = monitor_index_and_desc_for_point(cx, cy);
    clamp_pos_to_monitor_work(desc.work, x, y, px_w, px_h, shadow_px)
}

/// Computes layered window `(win_x, win_y)` for a named `DockAnchor` on a given monitor work area.
/// `TopRight` reserves 152 DIP clearance so it never covers standard Windows titlebar buttons (`— □ ×`).
pub fn compute_dock_pos(
    work: RECT,
    anchor: DockAnchor,
    px_w: i32,
    px_h: i32,
    shadow_px: i32,
    scale: f32,
) -> (i32, i32) {
    let vis_w = (px_w - shadow_px * 2).max(1);
    let vis_h = (px_h - shadow_px * 2).max(1);
    let edge_margin = (12.0 * scale).round() as i32;
    let top_margin = (4.0 * scale).round() as i32;
    let titlebar_right_clearance = (152.0 * scale).round() as i32;
    let work_w = (work.right - work.left).max(1);

    let (raw_vx, raw_vy) = match anchor {
        DockAnchor::TopCenter => (work.left + (work_w - vis_w) / 2, work.top + top_margin),
        DockAnchor::TopRight => (work.right - titlebar_right_clearance - vis_w, work.top + top_margin),
        DockAnchor::TopLeft => (work.left + edge_margin, work.top + top_margin),
        DockAnchor::BottomRight => (work.right - edge_margin - vis_w, work.bottom - edge_margin - vis_h),
        DockAnchor::BottomLeft => (work.left + edge_margin, work.bottom - edge_margin - vis_h),
    };

    let min_x = work.left + 2;
    let max_x = (work.right - 2 - vis_w).max(min_x);
    let min_y = work.top + 2;
    let max_y = (work.bottom - 2 - vis_h).max(min_y);
    (raw_vx.clamp(min_x, max_x) - shadow_px, raw_vy.clamp(min_y, max_y) - shadow_px)
}

fn dist_sq_to_rect(px: i32, py: i32, r: RECT) -> i64 {
    let dx: i64 = if px < r.left {
        (r.left - px) as i64
    } else if px > r.right {
        (px - r.right) as i64
    } else {
        0
    };
    let dy: i64 = if py < r.top {
        (r.top - py) as i64
    } else if py > r.bottom {
        (py - r.bottom) as i64
    } else {
        0
    };
    dx * dx + dy * dy
}

/// Pure multi-monitor re-clamp helper supporting an explicit layered-window `shadow_px` margin
/// so top-docked custom positions (whose outer window top is `work.top + margin - shadow_px`)
/// are not pushed downward on `WM_DISPLAYCHANGE` or capsule toggle.
pub fn reclamp_capsule_in_monitors_with_shadow(
    monitors: &[MonitorDesc],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dock: Option<DockAnchor>,
    scale: f32,
    shadow_px: i32,
) -> ((i32, i32), usize) {
    let w = w.max(1);
    let h = h.max(1);
    let cx = x.saturating_add(w / 2);
    let cy = y.saturating_add(h / 2);
    let (idx, desc) = monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| dist_sq_to_rect(cx, cy, m.work))
        .map(|(i, m)| (i, *m))
        .unwrap_or_else(|| (0, default_monitor_desc()));
    let work = desc.work;

    let pos = if let Some(anchor) = dock {
        compute_dock_pos(work, anchor, w, h, shadow_px, scale.max(0.75))
    } else if shadow_px > 0 {
        clamp_pos_to_monitor_work(work, x, y, w, h, shadow_px)
    } else {
        let min_x = work.left;
        let max_x = (work.right - w).max(min_x);
        let min_y = work.top;
        let max_y = (work.bottom - h).max(min_y);
        (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
    };
    (pos, idx)
}

/// Pure multi-monitor re-clamp helper returning BOTH the rescued `(x, y)` AND target monitor index.
/// - When `dock` is `Some(anchor)`, re-docks cleanly inside that monitor's work area.
/// - When `dock` is `None` (custom position), clamps `(x, y)` strictly inside that work area.
pub fn reclamp_capsule_in_monitors_with_index(
    monitors: &[MonitorDesc],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dock: Option<DockAnchor>,
    scale: f32,
) -> ((i32, i32), usize) {
    reclamp_capsule_in_monitors_with_shadow(monitors, x, y, w, h, dock, scale, 0)
}

/// Pure multi-monitor re-clamp helper (testable without changing live OS displays).
pub fn reclamp_capsule_in_monitors(
    monitors: &[MonitorDesc],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dock: Option<DockAnchor>,
    scale: f32,
) -> (i32, i32) {
    reclamp_capsule_in_monitors_with_index(monitors, x, y, w, h, dock, scale).0
}

/// Re-clamps or re-docks the floating Focus Capsule safely inside the nearest active monitor's
/// work area after `WM_DISPLAYCHANGE`, honoring layered `shadow_dip` padding.
pub fn reclamp_capsule_to_monitor_with_shadow(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dock: Option<DockAnchor>,
    shadow_dip: f32,
    ui_scale: f32,
) -> ((i32, i32), usize, f32) {
    let mons = get_monitors();
    let cx = x.saturating_add(w.max(1) / 2);
    let cy = y.saturating_add(h.max(1) / 2);
    let target_work = mons
        .iter()
        .min_by_key(|m| dist_sq_to_rect(cx, cy, m.work))
        .map(|m| m.work)
        .unwrap_or_else(|| default_monitor_desc().work);
    let (wcx, wcy) = monitor_work_center(target_work);
    let dpi = (dpi_for_point(wcx, wcy).max(96.0) * ui_scale.clamp(0.75, 2.5)).max(72.0);
    let scale = (dpi / 96.0).max(0.75);
    let shadow_px = (shadow_dip * scale).round().max(0.0) as i32;
    let (pos, idx) =
        reclamp_capsule_in_monitors_with_shadow(&mons, x, y, w, h, dock, scale, shadow_px);
    (pos, idx, dpi)
}

/// Re-clamps or re-docks the floating Focus Capsule safely inside the nearest active monitor's
/// work area after `WM_DISPLAYCHANGE`, returning `(rescued_pos, monitor_index, monitor_dpi)`.
pub fn reclamp_capsule_to_monitor_with_index(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dock: Option<DockAnchor>,
) -> ((i32, i32), usize, f32) {
    reclamp_capsule_to_monitor_with_shadow(x, y, w, h, dock, 0.0, 1.0)
}

/// Re-clamps or re-docks the floating Focus Capsule safely inside the nearest active monitor's
/// work area after `WM_DISPLAYCHANGE` (external monitor dock/undock or resolution scaling).
pub fn reclamp_capsule_to_monitor(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dock: Option<DockAnchor>,
) -> (i32, i32) {
    reclamp_capsule_to_monitor_with_index(x, y, w, h, dock).0
}

pub fn is_pill_top_docked(
    work: RECT,
    anchor: DockAnchor,
    custom_pos: Option<(i32, i32)>,
    shadow_px: i32,
    scale: f32,
) -> bool {
    match custom_pos {
        None => anchor.is_top(),
        Some((_, cy)) => cy + shadow_px <= work.top + (16.0 * scale).round() as i32,
    }
}

pub fn compute_top_peek_pos(
    work: RECT,
    expanded_pos: (i32, i32),
    expanded_px_w: i32,
    peek_px_w: i32,
    shadow_px: i32,
) -> (i32, i32) {
    let exp_vis_w = (expanded_px_w - shadow_px * 2).max(1);
    let exp_vis_cx = expanded_pos.0 + shadow_px + exp_vis_w / 2;
    let min_x = work.left + 2;
    let max_x = (work.right - 2 - peek_px_w).max(min_x);
    ((exp_vis_cx - peek_px_w / 2).clamp(min_x, max_x), work.top)
}

/// Magnetic edge snapping (`18–24 DIP` snap band) for dragged Focus Capsule positions.
pub fn snap_dragged_pill_pos(
    work: RECT,
    settled_pos: (i32, i32),
    px_w: i32,
    px_h: i32,
    shadow_px: i32,
    scale: f32,
) -> (Option<DockAnchor>, Option<(i32, i32)>) {
    let vis_w = (px_w - shadow_px * 2).max(1);
    let vis_h = (px_h - shadow_px * 2).max(1);
    let vis_l = settled_pos.0 + shadow_px;
    let vis_t = settled_pos.1 + shadow_px;
    let vis_r = vis_l + vis_w;
    let vis_b = vis_t + vis_h;
    let vis_cx = (vis_l + vis_r) / 2;
    let work_cx = (work.left + work.right) / 2;

    let snap_edge = (22.0 * scale).round() as i32;
    let snap_corner_x = (48.0 * scale).round() as i32;
    let snap_center = (60.0 * scale).round() as i32;
    let top_margin = (4.0 * scale).round() as i32;
    let titlebar_right_clearance = (152.0 * scale).round() as i32;

    if vis_t <= work.top + snap_edge {
        if (vis_cx - work_cx).abs() <= snap_center {
            return (Some(DockAnchor::TopCenter), None);
        }
        if vis_l <= work.left + snap_corner_x {
            return (Some(DockAnchor::TopLeft), None);
        }
        if vis_r >= work.right - titlebar_right_clearance - snap_corner_x {
            return (Some(DockAnchor::TopRight), None);
        }
        let aligned_y = work.top + top_margin - shadow_px;
        return (None, Some((settled_pos.0, aligned_y)));
    }

    if vis_b >= work.bottom - snap_edge {
        if vis_r >= work.right - snap_corner_x {
            return (Some(DockAnchor::BottomRight), None);
        }
        if vis_l <= work.left + snap_corner_x {
            return (Some(DockAnchor::BottomLeft), None);
        }
    }

    (None, Some(settled_pos))
}

pub fn is_cursor_in_top_auto_hide_zone(
    cursor: (i32, i32),
    work_top: i32,
    pill_pos: (i32, i32),
    px_w: i32,
    px_h: i32,
    shadow_px: i32,
    scale: f32,
) -> bool {
    let (cx, cy) = cursor;
    let pad = (8.0 * scale).round() as i32;
    let vl = pill_pos.0 + shadow_px;
    let vr = pill_pos.0 + px_w - shadow_px;
    let vb = pill_pos.1 + px_h - shadow_px;
    cx >= vl - pad && cx <= vr + pad && cy >= work_top - 2 && cy <= vb + pad
}

// ============================================================================
// Clipboard, File Dialog, Explorer, Fullscreen & Autostart
// ============================================================================

pub fn copy_text_to_clipboard_hwnd(hwnd: HWND, text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let wide = to_wide_null(text);
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return false;
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hmem);
        let ok = SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_ok();
        if !ok {
            let _ = GlobalFree(hmem);
        }
        let _ = CloseClipboard();
        ok
    }
}

pub fn copy_text_to_clipboard(text: &str) -> bool {
    copy_text_to_clipboard_hwnd(HWND::default(), text)
}

type GetSaveFileNameWFn = unsafe extern "system" fn(*mut OPENFILENAMEW) -> BOOL;

static GET_SAVE_FILE_NAME_FN: OnceLock<Option<usize>> = OnceLock::new();

fn resolve_get_save_file_name_w() -> Option<GetSaveFileNameWFn> {
    let addr = *GET_SAVE_FILE_NAME_FN.get_or_init(|| {
        // SAFETY:
        // Operation: `LoadLibraryExW(w!("comdlg32.dll"), HANDLE::default(), LOAD_LIBRARY_SEARCH_SYSTEM32)`,
        // `GetProcAddress(module, s!("GetSaveFileNameW"))`, and `FreeLibrary(module)` on lookup miss.
        // Contract (Win32 `LoadLibraryExW` / `GetProcAddress` / `FreeLibrary`): NUL-terminated static
        // literals and null reserved `hFile`; `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts lookup strictly
        // to `%SystemRoot%\System32` (preventing DLL hijacking) while keeping `comdlg32.dll` out of static IAT.
        // Premises: `w!("comdlg32.dll")` and `s!("GetSaveFileNameW")` are `'static` literals;
        // `module` is valid when `LoadLibraryExW` returns `Ok`.
        // Still holds: no unload occurs before `GetProcAddress`; `FreeLibrary` is called only on lookup miss.
        // Postcondition: on `Some(addr)`, `addr != 0` and `comdlg32.dll` stays pinned for process lifetime.
        unsafe {
            let module = LoadLibraryExW(
                w!("comdlg32.dll"),
                HANDLE::default(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .ok()?;
            let Some(proc) = GetProcAddress(module, s!("GetSaveFileNameW")) else {
                let _ = FreeLibrary(module);
                return None;
            };
            Some(proc as usize)
        }
    });
    // SAFETY:
    // Operation: `transmute::<usize, GetSaveFileNameWFn>(p)`.
    // Contract: `p` must be a non-null code pointer matching `BOOL WINAPI GetSaveFileNameW(LPOPENFILENAMEW)`.
    // Premises: `GET_SAVE_FILE_NAME_FN` stores only a non-null `FARPROC` from system `comdlg32.dll`,
    // and the module remains pinned for process lifetime.
    // Still holds: `OnceLock` is immutable and `comdlg32.dll` is never unloaded.
    // Postcondition: returns a valid callable function pointer.
    addr.map(|p| unsafe { transmute::<usize, GetSaveFileNameWFn>(p) })
}

pub fn prompt_save_file(
    owner: HWND,
    default_name: &str,
    filter_label: &str,
    ext: &str,
) -> Option<PathBuf> {
    let get_save_file_name = resolve_get_save_file_name_w()?;
    let clean_ext = ext.trim_start_matches('.');
    let pattern = format!("*.{clean_ext}");

    let mut file_buf = vec![0u16; 1024];
    for (i, u) in default_name
        .encode_utf16()
        .take(file_buf.len() - 1)
        .enumerate()
    {
        file_buf[i] = u;
    }
    let mut filter_wide: Vec<u16> = Vec::new();
    filter_wide.extend(filter_label.encode_utf16());
    filter_wide.push(0);
    filter_wide.extend(pattern.encode_utf16());
    filter_wide.push(0);
    filter_wide.extend("All Files (*.*)".encode_utf16());
    filter_wide.push(0);
    filter_wide.extend("*.*".encode_utf16());
    filter_wide.push(0);
    filter_wide.push(0);

    let ext_wide = to_wide_null(clean_ext);
    // SAFETY: `ofn.lStructSize` matches `size_of::<OPENFILENAMEW>()`; `filter_wide`, `file_buf`,
    // and `ext_wide` stay alive and properly NUL-terminated for the entire synchronous modal call.
    unsafe {
        let mut ofn: OPENFILENAMEW = zeroed();
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner;
        ofn.lpstrFilter = PCWSTR(filter_wide.as_ptr());
        ofn.lpstrFile = PWSTR(file_buf.as_mut_ptr());
        ofn.nMaxFile = file_buf.len() as u32;
        ofn.lpstrDefExt = PCWSTR(ext_wide.as_ptr());
        ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        if get_save_file_name(&mut ofn).as_bool() {
            let len = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
            if len > 0 {
                return Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..len])));
            }
        }
    }
    None
}

pub fn open_folder_in_explorer(path: &Path) {
    let target = to_wide_null(&path.to_string_lossy());
    unsafe {
        let _ = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

struct ComStaGuard {
    must_uninit: bool,
}

impl ComStaGuard {
    fn enter() -> Option<Self> {
        // SAFETY:
        // Operation: `CoInitializeEx(None, COINIT_APARTMENTTHREADED)`.
        // Contract (Win32 `CoInitializeEx`): `pvReserved` must be `None` (NULL); every successful
        // `S_OK` (`0`) or `S_FALSE` (`1`) return increments the calling thread's COM init count
        // and must be paired with exactly one `CoUninitialize()` on the same thread, whereas error
        // codes (including `RPC_E_CHANGED_MODE`) must NOT call `CoUninitialize()`.
        // Premises: `IFileOpenDialog` requires an STA thread; `panel_host` initializes STA at
        // thread startup (`S_FALSE` here), and any uninitialized caller gets a balanced `S_OK`.
        // Still holds: `ComStaGuard` is stack-local and dropped before returning on the same thread.
        // Postcondition: returns `Some(guard)` iff the current thread is in a valid STA apartment.
        let hr: HRESULT = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Some(Self { must_uninit: true })
        } else {
            None
        }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.must_uninit {
            // SAFETY:
            // Operation: `CoUninitialize()` balancing a successful `CoInitializeEx` in `ComStaGuard::enter`.
            // Contract: must run on the exact OS thread where `CoInitializeEx` returned `S_OK`/`S_FALSE`,
            // after all COM interface pointers created inside this scope have been dropped.
            // Premises: `self.must_uninit` is `true` only when `CoInitializeEx` succeeded, and callers
            // bind `ComStaGuard` before `IFileOpenDialog`/`IShellItem` locals (reverse drop order).
            // Still holds: stack locals drop in reverse declaration order on the same thread.
            // Postcondition: thread COM initialization reference count is restored without leak.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct CoTaskMemPwstrGuard(PWSTR);

impl Drop for CoTaskMemPwstrGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY:
            // Operation: `CoTaskMemFree(Some(self.0.0.cast()))`.
            // Contract (Win32 `CoTaskMemFree` / `IShellItem::GetDisplayName`): buffer returned by
            // `GetDisplayName` is allocated with the COM task allocator (`CoTaskMemAlloc`) and
            // transfers ownership to the caller, who must free it once via `CoTaskMemFree`.
            // Premises: `CoTaskMemPwstrGuard` wraps exclusively the `PWSTR` returned on `Ok` from
            // `IShellItem::GetDisplayName`, and `Drop` runs at most once.
            // Still holds: no code aliases or frees `self.0` elsewhere before `Drop`.
            // Postcondition: COM task heap allocation is freed on every return/early-exit path.
            unsafe {
                CoTaskMemFree(Some(self.0 .0.cast::<c_void>()));
            }
        }
    }
}

/// Opens the native Windows folder picker (`IFileOpenDialog` with `FOS_PICKFOLDERS`) via `ole32.dll`
/// COM activation (adding zero `comdlg32.dll` / `propsys.dll` static IAT imports and zero MRU noise).
///
/// Callers MUST invoke this outside any `RefCell` UI state borrow because `IFileOpenDialog::Show`
/// runs a nested modal Win32 message loop on `owner`.
pub fn prompt_pick_folder(owner: HWND) -> Option<PathBuf> {
    let _sta = ComStaGuard::enter()?;

    // SAFETY:
    // Operation: `CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)` + COM vtable calls
    // `GetOptions`, `SetOptions`, `Show(owner)`, `GetResult()`, and `GetDisplayName(SIGDN_FILESYSPATH)`.
    // Contract (Win32 Shell `IFileOpenDialog` / `IShellItem`):
    // 1. Current thread must be initialized as STA (`_sta` active above and dropped last).
    // 2. Caller must not hold re-entrant `wndproc` `RefCell` borrows while `Show(owner)` pumps messages.
    // 3. `PWSTR` returned by `GetDisplayName(SIGDN_FILESYSPATH)` is a valid NUL-terminated UTF-16
    //    allocation from `CoTaskMemAlloc` that must be copied before `CoTaskMemFree`.
    // Premises: `_sta` guarantees STA lifetime outlives `dialog` and `item`; `raw_pwstr` is wrapped
    // immediately in `CoTaskMemPwstrGuard` before any slice construction or validation.
    // Still holds: `raw_guard` remains alive across the bounded NUL scan and `from_raw_parts` copy,
    // then frees the COM buffer on scope exit before `item`, `dialog`, and `_sta` drop.
    // Postcondition: returns `Some(PathBuf)` for a user-confirmed filesystem directory, or `None` on cancel/error.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let base_opts = dialog.GetOptions().unwrap_or_default();
        dialog
            .SetOptions(
                base_opts
                    | FOS_PICKFOLDERS
                    | FOS_FORCEFILESYSTEM
                    | FOS_PATHMUSTEXIST
                    | FOS_NOCHANGEDIR
                    | FOS_DONTADDTORECENT,
            )
            .ok()?;
        if dialog.Show(owner).is_err() {
            return None;
        }
        let item: IShellItem = dialog.GetResult().ok()?;
        let raw_pwstr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let raw_guard = CoTaskMemPwstrGuard(raw_pwstr);
        if raw_guard.0.is_null() {
            return None;
        }
        let ptr = raw_guard.0 .0 as *const u16;
        let mut len = 0usize;
        // Win32 extended-length paths cap below 32,768 UTF-16 code units; bound scan defensively.
        while len < 32_768 && *ptr.add(len) != 0 {
            len += 1;
        }
        if len == 0 {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let os = OsString::from_wide(slice);
        Some(PathBuf::from(os))
    }
}

pub fn is_other_app_fullscreen() -> bool {
    unsafe {
        match SHQueryUserNotificationState() {
            Ok(state) => matches!(
                state,
                QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE
            ),
            Err(_) => false,
        }
    }
}

/// Parses the Windows Task Manager `StartupApproved\Run` binary value.
/// Windows stores an even first byte (`0x02`, `0x06`, ...) for enabled entries and an odd
/// first byte (`0x03`, `0x07`, ...) for user-disabled entries. Empty buffers default to enabled.
pub fn is_startup_approved_enabled(bytes: &[u8]) -> bool {
    bytes.first().is_none_or(|&b| (b & 0x01) == 0)
}

fn clear_startup_approved_override() {
    // SAFETY:
    // Operation: `RegOpenKeyExW`, `RegDeleteValueW`, and `RegCloseKey` on
    // `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run`.
    // Contract (Win32 Registry API): static NUL-terminated subkey/value literals, valid writable
    // `&mut hkey` out-slot, and `RegCloseKey` called only on an opened handle.
    // Premises: `STARTUP_APPROVED_RUN_SUBKEY` and `AUTOSTART_NAME` are `'static` `PCWSTR` literals;
    // `hkey` is closed before returning whenever `RegOpenKeyExW` returns `Ok`.
    // Still holds: `hkey` is local and not aliased or closed early.
    // Postcondition: removes any stale Task Manager disable override for `DayDial` if present;
    // closes `hkey` without leaking handles.
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            STARTUP_APPROVED_RUN_SUBKEY,
            0,
            KEY_WRITE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, AUTOSTART_NAME);
            let _ = RegCloseKey(hkey);
        }
    }
}

const STARTUP_APPROVED_STACK_CAP: usize = 64;
const STARTUP_APPROVED_MAX_BYTES: usize = 4096;

/// Reads a bounded `StartupApproved\Run` binary value into a 64-byte stack buffer,
/// retrying once with a heap buffer (capped at 4 KiB) when the underlying query reports
/// `ERROR_MORE_DATA` with a required byte length.
fn read_startup_approved_with<F>(mut read_into: F) -> bool
where
    F: FnMut(&mut [u8]) -> Result<usize, Option<usize>>,
{
    let mut stack_buf = [0u8; STARTUP_APPROVED_STACK_CAP];
    match read_into(&mut stack_buf) {
        Ok(n) if n > 0 => is_startup_approved_enabled(&stack_buf[..n.min(stack_buf.len())]),
        Err(Some(needed)) if needed > 0 => {
            let cap = needed.min(STARTUP_APPROVED_MAX_BYTES);
            let mut heap_buf = vec![0u8; cap];
            match read_into(&mut heap_buf) {
                Ok(n) if n > 0 => is_startup_approved_enabled(&heap_buf[..n.min(heap_buf.len())]),
                _ => true,
            }
        }
        _ => true,
    }
}

const ACCESSIBILITY_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Accessibility");
const TEXT_SCALE_VALUE: PCWSTR = w!("TextScaleFactor");
static CACHED_TEXT_SCALE_PCT: AtomicU16 = AtomicU16::new(0);

/// Pure validator for Windows Accessibility `TextScaleFactor` (`100..=225`, default `100`).
#[inline]
pub fn parse_windows_text_scale_dword(raw: u32) -> u16 {
    if (100..=225).contains(&raw) {
        raw as u16
    } else {
        100
    }
}

/// Reads Windows "Settings -> Accessibility -> Text size" (`HKCU\Software\Microsoft\Accessibility\TextScaleFactor`).
/// Returns `100` when unset, unreadable, or outside Windows' valid `100..=225` range.
pub fn read_windows_text_scale_pct() -> u16 {
    let mut raw: u32 = 100;
    let mut sz: u32 = size_of::<u32>() as u32;
    // SAFETY:
    // Operation: `RegGetValueW` 4-byte `REG_DWORD` read on
    // `HKCU\Software\Microsoft\Accessibility\TextScaleFactor`.
    // Contract (Win32 `RegGetValueW`): static NUL-terminated subkey/value names; `pvData` points
    // to a writable buffer of at least `*pcbData` (`4`) bytes; `RRF_RT_REG_DWORD` restricts the
    // write to a single 32-bit integer.
    // Premises: `ACCESSIBILITY_SUBKEY` and `TEXT_SCALE_VALUE` are `'static` UTF-16 literals;
    // `raw` is a live initialized local `u32` exclusively borrowed for the synchronous call with
    // `sz == size_of::<u32>() as u32`.
    // Still holds: no aliasing or concurrent access to `raw` or `sz` during the Win32 call.
    // Postcondition: on `Ok`, `raw` holds a valid `u32` passed through `parse_windows_text_scale_dword`.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            ACCESSIBILITY_SUBKEY,
            TEXT_SCALE_VALUE,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut raw as *mut u32).cast()),
            Some(&mut sz),
        )
        .is_ok()
    };
    if ok {
        parse_windows_text_scale_dword(raw)
    } else {
        100
    }
}

/// Re-reads Windows Accessibility `TextScaleFactor` from the registry and updates the process cache.
/// Call on startup, `WM_SETTINGCHANGE`, and `WM_DPICHANGED`.
pub fn refresh_windows_text_scale_pct() -> u16 {
    let pct = read_windows_text_scale_pct();
    CACHED_TEXT_SCALE_PCT.store(pct, Ordering::Relaxed);
    pct
}

/// Returns the cached Windows Accessibility `TextScaleFactor` percentage (`100..=225`), reading
/// once lazily on first call so 60 Hz paint paths perform zero registry syscalls.
#[inline]
pub fn windows_text_scale_pct() -> u16 {
    let cached = CACHED_TEXT_SCALE_PCT.load(Ordering::Relaxed);
    if cached != 0 {
        cached
    } else {
        refresh_windows_text_scale_pct()
    }
}

pub fn is_autostart_enabled() -> bool {
    if is_packaged_msix() {
        return false;
    }
    // SAFETY:
    // Operation: `RegGetValueW` size query on `HKCU\...\Run\DayDial`.
    // Contract (Win32 `RegGetValueW`): static NUL-terminated subkey/value names; `pvData = None`
    // queries byte length into valid writable `&mut sz`.
    // Premises: `RUN_SUBKEY` and `AUTOSTART_NAME` are `'static` UTF-16 literals; `sz` is a live
    // local `u32` exclusively borrowed for this synchronous call.
    // Still holds: no intervening mutation before the call.
    // Postcondition: `run_present` is true iff `Run\DayDial` holds a non-empty `REG_SZ`.
    let run_present = unsafe {
        let mut sz: u32 = 0;
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            AUTOSTART_NAME,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut sz),
        )
        .is_ok()
            && sz > 2
    };
    if !run_present {
        return false;
    }

    read_startup_approved_with(|dst| {
        let mut approved_sz = dst.len() as u32;
        // SAFETY:
        // Operation: `RegGetValueW` bounded read on `HKCU\...\Explorer\StartupApproved\Run\DayDial`.
        // Contract (Win32 `RegGetValueW`): static NUL-terminated subkey/value names; when `pvData`
        // is `Some(ptr)`, `pcbData` must specify the writable byte capacity of `ptr`.
        // Premises: `STARTUP_APPROVED_RUN_SUBKEY` and `AUTOSTART_NAME` are `'static` UTF-16
        // literals; `dst` is an exclusively borrowed initialized `&mut [u8]` whose length is
        // bounded by `STARTUP_APPROVED_MAX_BYTES` (`4096 <= u32::MAX`) and passed in `approved_sz`.
        // Still holds: `dst` remains live and unaliased across the synchronous Win32 call.
        // Postcondition: on `Ok`, the caller reads only `..approved_sz.min(dst.len())`; on
        // `ERROR_MORE_DATA`, `approved_sz` holds the required byte count for one bounded retry.
        let res = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                STARTUP_APPROVED_RUN_SUBKEY,
                AUTOSTART_NAME,
                RRF_RT_REG_BINARY,
                None,
                Some(dst.as_mut_ptr().cast()),
                Some(&mut approved_sz),
            )
        };
        if res.is_ok() {
            Ok((approved_sz as usize).min(dst.len()))
        } else if res == ERROR_MORE_DATA {
            Err(Some(approved_sz as usize))
        } else {
            Err(None)
        }
    })
}

pub fn set_autostart_enabled(enabled: bool) -> bool {
    if is_packaged_msix() {
        return false;
    }
    // SAFETY:
    // Operation: `RegOpenKeyExW`, `RegSetValueExW` / `RegDeleteValueW`, `slice::from_raw_parts`,
    // and `RegCloseKey` on `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
    // Contract (Win32 Registry API & `std::slice::from_raw_parts`): `wide` is an initialized
    // NUL-terminated `Vec<u16>` whose byte length `wide.len() * 2` fits in `isize`, aligned for `u8`,
    // and valid for reads across `RegSetValueExW`; `hkey` is closed exactly once before returning.
    // Premises: `RUN_SUBKEY` and `AUTOSTART_NAME` are `'static` UTF-16 literals; `wide` stays live
    // across `RegSetValueExW` with no mutation; `RegCloseKey` runs on all paths after `RegOpenKeyExW` succeeds.
    // Still holds: no intervening mutation or aliasing of `wide` or `hkey`.
    // Postcondition: updates `HKCU\...\Run\DayDial` (treating `ERROR_FILE_NOT_FOUND` on delete as
    // idempotent success), clears any stale `StartupApproved\Run\DayDial` override, and closes `hkey`.
    let ok = unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            0,
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let ok = if enabled {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\" --silent", exe.display());
                let wide = to_wide_null(&cmd);
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(hkey, AUTOSTART_NAME, 0, REG_SZ, Some(bytes)).is_ok()
            } else {
                false
            }
        } else {
            let err = RegDeleteValueW(hkey, AUTOSTART_NAME);
            err.is_ok() || err == ERROR_FILE_NOT_FOUND
        };
        let _ = RegCloseKey(hkey);
        ok
    };
    if ok {
        clear_startup_approved_override();
    }
    ok
}

// ============================================================================
// System Tray Icon (`Shell_NotifyIconW`)
// ============================================================================

fn copy_utf16_fixed(dst: &mut [u16], src: &str) {
    dst.fill(0);
    if dst.is_empty() {
        return;
    }
    let max_units = dst.len() - 1;
    for (i, u) in src.encode_utf16().take(max_units).enumerate() {
        dst[i] = u;
    }
}

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    callback_msg: u32,
    active: bool,
}

impl TrayIcon {
    pub fn new(hwnd: HWND, icon: HICON, tip: &str, callback_msg: u32) -> Self {
        let mut t = Self {
            hwnd,
            icon,
            callback_msg,
            active: false,
        };
        t.add(tip);
        t
    }

    pub fn add(&mut self, tip: &str) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = self.callback_msg;
            nid.hIcon = self.icon;
            copy_utf16_fixed(&mut nid.szTip, tip);
            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                self.active = true;
            }
        }
    }

    pub fn update_tooltip(&self, tip: &str) {
        if !self.active || self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_TIP;
            copy_utf16_fixed(&mut nid.szTip, tip);
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// Displays a silent native Windows tray balloon notification (`NIF_INFO | NIIF_NOSOUND`).
    pub fn show_balloon(&self, title: &str, body: &str) {
        if !self.active || self.hwnd.0.is_null() {
            return;
        }
        // SAFETY:
        // Operation: `std::mem::zeroed::<NOTIFYICONDATAW>()` and `Shell_NotifyIconW(NIM_MODIFY, &nid)`.
        // Contract (Win32 `Shell_NotifyIconW`): `nid.cbSize` must equal `size_of::<NOTIFYICONDATAW>()`;
        // `szInfoTitle` (64 WCHARs) and `szInfo` (256 WCHARs) must be NUL-terminated UTF-16 buffers.
        // Premises: `self.hwnd` is runtime-checked non-null; `NOTIFYICONDATAW` is a C POD struct
        // valid when zero-initialized; `copy_utf16_fixed` always zero-fills and leaves a trailing NUL.
        // Still holds: `nid` is a live local stack struct unaliased across the synchronous call.
        // Postcondition: queues a non-blocking balloon toast on the existing tray icon `uID = 1`.
        unsafe {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_INFO;
            nid.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
            copy_utf16_fixed(&mut nid.szInfoTitle, title);
            copy_utf16_fixed(&mut nid.szInfo, body);
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn update_icon(&mut self, icon: HICON) {
        if icon.0.is_null() || self.icon == icon {
            return;
        }
        self.icon = icon;
        if !self.active || self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_ICON;
            nid.hIcon = self.icon;
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn get_rect(&self) -> Option<RECT> {
        if !self.active || self.hwnd.0.is_null() {
            return None;
        }
        unsafe {
            let mut id: NOTIFYICONIDENTIFIER = zeroed();
            id.cbSize = size_of::<NOTIFYICONIDENTIFIER>() as u32;
            id.hWnd = self.hwnd;
            id.uID = 1;
            Shell_NotifyIconGetRect(&id)
                .ok()
                .filter(|r| r.right > r.left && r.bottom > r.top)
        }
    }

    pub fn remove(&mut self) {
        if !self.active || self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = 1;
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        self.active = false;
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
    }
}

// ============================================================================
// Panel-Only `< 1 ms` Zero-New-DLL Local Software/Game Library Discovery
// ============================================================================

const STEAM_SUBKEY: PCWSTR = w!("Software\\Valve\\Steam");
const STEAM_PATH_VALUE: PCWSTR = w!("SteamPath");
/// Win32 `DRIVE_FIXED` (`3` in `WinBase.h`): local SSD/HDD volume (excludes `DRIVE_REMOTE` SMB shares).
const WIN32_DRIVE_FIXED: u32 = 3;

/// Pure parser extracting library root directories from Steam's `steamapps/libraryfolders.vdf`
/// KeyValues text (`"path"   "D:\\SteamLibrary"`). Unescapes `\\` to `\`.
pub fn parse_steam_libraryfolders_vdf(vdf_text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in vdf_text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('"') {
            continue;
        }
        // Parse `"key" ... "value"` tokens on a single KeyValues line
        let rest_after_q1 = &trimmed[1..];
        let Some(k_end) = rest_after_q1.find('"') else {
            continue;
        };
        let key = &rest_after_q1[..k_end];
        if !key.eq_ignore_ascii_case("path") {
            continue;
        }
        let after_key = rest_after_q1[k_end + 1..].trim_start();
        if !after_key.starts_with('"') {
            continue;
        }
        let val_slice = &after_key[1..];
        let mut unescaped = String::with_capacity(val_slice.len());
        let mut chars = val_slice.chars();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('\\') => unescaped.push('\\'),
                    Some('"') => unescaped.push('"'),
                    Some(other) => {
                        unescaped.push('\\');
                        unescaped.push(other);
                    }
                    None => break,
                }
            } else if ch == '"' {
                closed = true;
                break;
            } else {
                unescaped.push(ch);
            }
        }
        if closed {
            let norm = normalize_win_path_display(&unescaped);
            if !norm.is_empty() && !out.iter().any(|p: &String| p.eq_ignore_ascii_case(&norm)) {
                out.push(norm);
            }
        }
    }
    out
}

fn read_hkcu_steam_path() -> Option<String> {
    let mut buf = [0u16; 520];
    let mut byte_len = (buf.len() * size_of::<u16>()) as u32;
    // SAFETY:
    // Operation: `RegGetValueW` bounded `REG_SZ` read on `HKCU\Software\Valve\Steam\SteamPath`.
    // Contract (Win32 `winreg.h` `RegGetValueW`): `lpSubKey` and `lpValue` must be valid
    // NUL-terminated UTF-16 strings; when `pvData` is `Some(ptr)`, `*pcbData` specifies the
    // writable byte capacity of `ptr`, and `RRF_RT_REG_SZ` guarantees NUL-terminated UTF-16 output
    // within `*pcbData` bytes when returning `ERROR_SUCCESS`.
    // Premises: `STEAM_SUBKEY` and `STEAM_PATH_VALUE` are `'static` NUL-terminated UTF-16 literals;
    // `buf` is an exclusively owned zero-initialized `[u16; 520]` stack buffer (`1040` bytes ==
    // initial `byte_len`), properly aligned for `u16` and `u8`.
    // Still holds: `buf` and `byte_len` remain live and unaliased across the synchronous call.
    // Postcondition: on `Ok(())`, reads at most `(byte_len as usize / 2).min(buf.len())` initialized
    // `u16` elements up to the first NUL code unit.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            STEAM_SUBKEY,
            STEAM_PATH_VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut byte_len),
        )
        .is_ok()
    };
    if !ok || byte_len < 2 {
        return None;
    }
    let max_u16 = (byte_len as usize / size_of::<u16>()).min(buf.len());
    let slice = &buf[..max_u16];
    let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    if nul_pos == 0 {
        return None;
    }
    let norm = normalize_win_path_display(&String::from_utf16_lossy(&slice[..nul_pos]));
    (!norm.is_empty()).then_some(norm)
}

fn fixed_local_drive_mask() -> u32 {
    // SAFETY:
    // Operation: `GetLogicalDrives()` and `GetDriveTypeW(PCWSTR(root.as_ptr()))` (`kernel32.dll`).
    // Contract (Win32 `fileapi.h`): `GetLogicalDrives` takes no arguments and returns a bitmask of
    // logical drives (`bit 0 = A:` .. `bit 25 = Z:`); `GetDriveTypeW` requires a valid
    // NUL-terminated UTF-16 root path (`"X:\\\0"`) remaining live across the synchronous call.
    // Premises: for each `i` in `0..26`, `root` is a stack-local `[u16; 4]` initialized to
    // `[b'A' + i, b':', b'\\', 0]`, strictly NUL-terminated at index `3`.
    // Still holds: `root` is unaliased and outlives each `GetDriveTypeW` call.
    // Postcondition: returns a 26-bit mask of strictly `DRIVE_FIXED` (`3`) local drives, excluding
    // `DRIVE_REMOTE` network shares and removable/optical drives so directory probes never stall.
    unsafe {
        let logical = GetLogicalDrives();
        let mut fixed = 0u32;
        for i in 0..26u32 {
            if (logical & (1u32 << i)) == 0 {
                continue;
            }
            let root: [u16; 4] = [
                (b'A' as u16) + (i as u16),
                b':' as u16,
                b'\\' as u16,
                0,
            ];
            if GetDriveTypeW(PCWSTR(root.as_ptr())) == WIN32_DRIVE_FIXED {
                fixed |= 1u32 << i;
            }
        }
        fixed
    }
}

#[inline]
fn is_path_on_fixed_drive(norm_path: &str, fixed_mask: u32) -> bool {
    if !is_local_drive_win_path(norm_path) {
        return false;
    }
    let letter = norm_path.as_bytes()[0].to_ascii_uppercase();
    if !letter.is_ascii_uppercase() {
        return false;
    }
    let idx = (letter - b'A') as u32;
    (fixed_mask & (1u32 << idx)) != 0
}

/// Panel-only (`--panel`, NEVER called in resident daemon, skipped in `--demo` and `privacy_mode`)
/// `< 1 ms` read-only discovery of installed software & game library folders on fixed local drives.
pub fn probe_local_library_folders() -> Vec<String> {
    let fixed_mask = fixed_local_drive_mask();
    if fixed_mask == 0 {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen_keys: Vec<String> = Vec::new();

    let mut push_if_fixed_dir = |candidate: &str| {
        let norm = normalize_win_path_display(candidate);
        if norm.is_empty() || !is_path_on_fixed_drive(&norm, fixed_mask) {
            return;
        }
        let key = normalize_win_path_key(&norm);
        if key.is_empty() || seen_keys.contains(&key) {
            return;
        }
        if Path::new(&norm).is_dir() {
            seen_keys.push(key);
            out.push(norm);
        }
    };

    // 1. Steam registry install root + `steamapps/libraryfolders.vdf` multi-drive libraries
    if let Some(steam_root) = read_hkcu_steam_path() {
        if is_path_on_fixed_drive(&steam_root, fixed_mask) {
            push_if_fixed_dir(&format!("{steam_root}\\steamapps\\common"));
            let vdf_path = format!("{steam_root}\\steamapps\\libraryfolders.vdf");
            if let Ok(file) = std::fs::File::open(&vdf_path) {
                let mut vdf_text = String::new();
                if file.take(65_536).read_to_string(&mut vdf_text).is_ok() {
                    for lib_root in parse_steam_libraryfolders_vdf(&vdf_text) {
                        push_if_fixed_dir(&format!("{lib_root}\\steamapps\\common"));
                    }
                }
            }
        }
    }

    // 2. Per-user Scoop & JetBrains Toolbox roots
    if let Some(scoop_env) = std::env::var_os("SCOOP") {
        push_if_fixed_dir(&format!("{}\\apps", scoop_env.to_string_lossy()));
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        push_if_fixed_dir(&format!("{}\\scoop\\apps", home.to_string_lossy()));
    }
    if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
        push_if_fixed_dir(&format!(
            "{}\\JetBrains\\Toolbox\\apps",
            local_appdata.to_string_lossy()
        ));
    }

    // 3. Fixed local drives `A:..Z:` well-known library roots
    const DRIVE_CANDIDATES: &[&str] = &[
        "SteamLibrary\\steamapps\\common",
        "Steam\\steamapps\\common",
        "Program Files (x86)\\Steam\\steamapps\\common",
        "Program Files\\Epic Games",
        "Epic Games",
        "XboxGames",
        "GOG Games",
        "Program Files (x86)\\GOG Galaxy\\Games",
        "WeGameApps",
        "Program Files (x86)\\Ubisoft\\Ubisoft Game Launcher\\games",
        "Program Files\\EA Games",
        "EA Games",
        "Games",
        "Game",
        "游戏",
        "Program Files\\JetBrains",
        "Program Files\\Adobe",
        "scoop\\apps",
    ];
    for i in 0..26u8 {
        if (fixed_mask & (1u32 << i)) == 0 {
            continue;
        }
        let drive_letter = (b'A' + i) as char;
        for rel in DRIVE_CANDIDATES {
            push_if_fixed_dir(&format!("{drive_letter}:\\{rel}"));
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_mon(left: i32, top: i32, right: i32, bottom: i32) -> MonitorDesc {
        MonitorDesc {
            monitor: RECT {
                left,
                top,
                right,
                bottom,
            },
            work: RECT {
                left,
                top,
                right,
                bottom: bottom - 40,
            },
        }
    }

    #[test]
    fn reclamp_capsule_recovers_after_external_monitor_undock_and_rescaling() {
        let primary = mk_mon(0, 0, 1920, 1080);
        let right = mk_mon(1920, 0, 3840, 1080);

        // 1. Both monitors attached -> custom capsule on right monitor stays put
        let kept = reclamp_capsule_in_monitors(&[primary, right], 2500, 300, 200, 52, None, 1.0);
        assert_eq!(kept, (2500, 300));

        // 2. Right monitor undocked -> custom capsule clamps safely inside primary work area
        let clamped_custom = reclamp_capsule_in_monitors(&[primary], 2500, 300, 200, 52, None, 1.0);
        assert_eq!(clamped_custom, (1720, 300));

        // 3. Right monitor undocked with TopCenter dock -> cleanly re-centers on primary
        let redocked = reclamp_capsule_in_monitors(
            &[primary],
            2760,
            4,
            200,
            52,
            Some(DockAnchor::TopCenter),
            1.0,
        );
        assert_eq!(redocked, ((1920 - 200) / 2, 4));

        // 4. Negative-coordinate left monitor undocked -> jumps cleanly into primary
        let from_left = reclamp_capsule_in_monitors(&[primary], -900, 180, 200, 52, None, 1.0);
        assert_eq!(from_left, (0, 180));

        // 5. 4K -> 1080p downscale -> bottom-right capsule stays inside new work area
        let downscaled = reclamp_capsule_in_monitors(&[primary], 3600, 2000, 200, 52, None, 1.0);
        assert_eq!(downscaled, (1720, 1040 - 52));

        // 6. Live OS wrapper returns a sane coordinate within some active work area
        let (rx, ry) = reclamp_capsule_to_monitor(99_999, 99_999, 200, 52, None);
        assert!(rx < 99_999 && ry < 99_999);
    }

    #[test]
    fn negative_x_and_staggered_multi_monitor_snap_peek_and_undock_index() {
        let primary = mk_mon(0, 0, 1920, 1080);
        let left_neg = mk_mon(-1920, 0, 0, 1080);
        let right_staggered = mk_mon(1920, -300, 3840, 780);
        let mons = [primary, left_neg, right_staggered];

        // 1. Negative-X left monitor resolution & magnetic snap on all key anchors
        let (idx_left, desc_left) = monitor_index_and_desc_for_point_in_list(&mons, -960, 10);
        assert_eq!(idx_left, 1);
        assert_eq!(desc_left.work.left, -1920);
        assert_eq!(desc_left.work.right, 0);

        let (snap_tc, custom_tc) =
            snap_dragged_pill_pos(desc_left.work, (-1070, -4), 220, 52, 10, 1.0);
        assert_eq!(snap_tc, Some(DockAnchor::TopCenter));
        assert_eq!(custom_tc, None);

        let (snap_tl, _) = snap_dragged_pill_pos(desc_left.work, (-1915, 0), 220, 52, 10, 1.0);
        assert_eq!(snap_tl, Some(DockAnchor::TopLeft));

        let (snap_tr, _) = snap_dragged_pill_pos(desc_left.work, (-390, 0), 220, 52, 10, 1.0);
        assert_eq!(snap_tr, Some(DockAnchor::TopRight));

        let (snap_br, _) =
            snap_dragged_pill_pos(desc_left.work, (-240, 1040 - 46), 220, 52, 10, 1.0);
        assert_eq!(snap_br, Some(DockAnchor::BottomRight));

        // 2. Vertically staggered Monitor 2 (y = -300..780): top-edge free align, top-dock check,
        //    peek bar coordinates, and dead-zone fallback (y = 900 under Monitor 2 picks nearest!)
        let (idx_r, desc_r) = monitor_index_and_desc_for_point_in_list(&mons, 2600, -290);
        assert_eq!(idx_r, 2);
        let (snap_free_top, custom_free_top) =
            snap_dragged_pill_pos(desc_r.work, (2400, -295), 220, 52, 10, 1.0);
        assert_eq!(snap_free_top, None);
        assert_eq!(custom_free_top, Some((2400, -300 + 4 - 10)));
        assert!(is_pill_top_docked(
            desc_r.work,
            DockAnchor::BottomRight,
            custom_free_top,
            10,
            1.0
        ));
        let (peek_x, peek_y) = compute_top_peek_pos(desc_r.work, (2400, -306), 220, 96, 10);
        assert!(peek_x >= 1922 && peek_x + 96 <= 3838);
        assert_eq!(peek_y, -300);

        // Staggered dead-zone right beneath Monitor 2 (x=2500, y=820): nearest is Monitor 2 (dy=40),
        // NOT Monitor 0 (dx=580)!
        let (idx_dead, _) = monitor_index_and_desc_for_point_in_list(&mons, 2500, 820);
        assert_eq!(idx_dead, 2);

        // 3. Undocking secondary monitor updates rescued monitor_index back to 0 cleanly
        let ((rx, ry), rescued_idx) = reclamp_capsule_in_monitors_with_index(
            &[primary],
            -960,
            4,
            220,
            52,
            Some(DockAnchor::TopCenter),
            1.0,
        );
        assert_eq!(rescued_idx, 0);
        assert_eq!((rx, ry), ((1920 - 220) / 2, 4));
    }

    #[test]
    fn popover_rect_anchors_near_tray_and_clamps_to_work_area() {
        let monitor = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        // Cursor clicking right-corner tray icon clamps cleanly to right margin
        let (x, y, w, h) = popover_rect_near_tray(Some((1820, 1055)), work, monitor, 96.0, 416.0, 544.0);
        assert_eq!((w, h), (416, 544));
        assert_eq!(x, 1920 - 416 - 12);
        assert_eq!(y, 1032 - 544 - 12);

        // Top taskbar shifts anchor cleanly to top work edge
        let top_work = RECT {
            left: 0,
            top: 48,
            right: 1920,
            bottom: 1080,
        };
        let (_tx, ty, _, _) = popover_rect_near_tray(Some((1600, 20)), top_work, monitor, 96.0, 416.0, 544.0);
        assert_eq!(ty, 48 + 12);

        // Cursor far from taskbar falls back to bottom-right dock
        let (fx, fy, _, _) = popover_rect_near_tray(Some((300, 300)), work, monitor, 96.0, 416.0, 544.0);
        assert_eq!(fx, 1920 - 416 - 12);
        assert_eq!(fy, 1032 - 544 - 12);
    }

    #[test]
    fn startup_approved_binary_parser_matches_windows_task_manager_flags() {
        // Windows Task Manager enabled states (even leading byte: 0x02 / 0x06)
        assert!(is_startup_approved_enabled(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(is_startup_approved_enabled(&[0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(is_startup_approved_enabled(&[0x00]));
        assert!(is_startup_approved_enabled(&[]));
        // Windows Task Manager user-disabled states (odd leading byte: 0x03 / 0x07 / 0x01)
        assert!(!is_startup_approved_enabled(&[0x03, 0, 0, 0, 0x12, 0x34, 0, 0, 0, 0, 0, 0]));
        assert!(!is_startup_approved_enabled(&[0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!is_startup_approved_enabled(&[0x01]));
    }

    #[test]
    fn startup_approved_reader_handles_large_payloads_and_more_data_retry() {
        // 1. Payload >16 bytes (e.g. 32 bytes) fits directly in the 64-byte stack buffer
        let mut payload_32 = [0u8; 32];
        payload_32[0] = 0x03; // disabled
        let mut calls = 0usize;
        let enabled_32 = read_startup_approved_with(|dst| {
            calls += 1;
            assert!(dst.len() >= payload_32.len());
            dst[..payload_32.len()].copy_from_slice(&payload_32);
            Ok(payload_32.len())
        });
        assert_eq!(calls, 1);
        assert!(!enabled_32);

        // 2. Payload >64 bytes (e.g. 96 bytes) triggers ERROR_MORE_DATA retry and still honors disabled flag
        let mut payload_96 = [0u8; 96];
        payload_96[0] = 0x03; // disabled
        let mut retry_calls = 0usize;
        let enabled_96 = read_startup_approved_with(|dst| {
            retry_calls += 1;
            if dst.len() < payload_96.len() {
                Err(Some(payload_96.len()))
            } else {
                dst[..payload_96.len()].copy_from_slice(&payload_96);
                Ok(payload_96.len())
            }
        });
        assert_eq!(retry_calls, 2);
        assert!(!enabled_96);

        // 3. Oversized enabled payload (0x02) returns true after retry
        payload_96[0] = 0x02;
        let enabled_96_on = read_startup_approved_with(|dst| {
            if dst.len() < payload_96.len() {
                Err(Some(payload_96.len()))
            } else {
                dst[..payload_96.len()].copy_from_slice(&payload_96);
                Ok(payload_96.len())
            }
        });
        assert!(enabled_96_on);
    }

    #[test]
    fn msix_package_code_classifier_and_unpackaged_detection() {
        assert!(is_msix_package_error_code(0)); // ERROR_SUCCESS
        assert!(is_msix_package_error_code(122)); // ERROR_INSUFFICIENT_BUFFER
        assert!(!is_msix_package_error_code(15700)); // APPMODEL_ERROR_NO_PACKAGE
        assert!(!is_msix_package_error_code(87)); // ERROR_INVALID_PARAMETER
        // Cargo unit tests run outside an MSIX package identity.
        assert!(!is_packaged_msix());
    }

    #[test]
    fn win32_ui_lang_id_classifier_maps_chinese_and_non_chinese_locales() {
        // Simplified & Traditional Chinese locales stay Chinese under Auto
        assert!(!is_win32_lang_id_non_chinese(0x0000)); // unknown fallback
        assert!(!is_win32_lang_id_non_chinese(0x0804)); // zh-CN
        assert!(!is_win32_lang_id_non_chinese(0x0404)); // zh-TW
        assert!(!is_win32_lang_id_non_chinese(0x0c04)); // zh-HK
        assert!(!is_win32_lang_id_non_chinese(0x1004)); // zh-SG
        // English & international locales resolve to English under Auto
        assert!(is_win32_lang_id_non_chinese(0x0409)); // en-US
        assert!(is_win32_lang_id_non_chinese(0x0809)); // en-GB
        assert!(is_win32_lang_id_non_chinese(0x0411)); // ja-JP
        assert!(is_win32_lang_id_non_chinese(0x0407)); // de-DE
        let _ = is_os_ui_english();
    }

    #[test]
    fn external_url_allowlist_permits_only_https_and_ms_settings() {
        assert!(is_allowed_external_url(GITHUB_REPO_URL));
        assert!(is_allowed_external_url(GITHUB_ISSUES_URL));
        assert!(is_allowed_external_url(WINDOWS_STARTUP_APPS_URI));
        assert!(!is_allowed_external_url(""));
        assert!(!is_allowed_external_url("   "));
        assert!(!is_allowed_external_url("http://github.com/Yanagi42/daydial"));
        assert!(!is_allowed_external_url("file:///C:/Windows/System32/cmd.exe"));
        assert!(!is_allowed_external_url("cmd.exe"));
        assert!(!is_allowed_external_url("https://github.com/Yanagi42/daydial --evil"));
        assert!(!is_allowed_external_url("ms-settings:startupapps\nwhoami"));
    }

    #[test]
    fn parse_hotkey_spec_validates_modifiers_keys_and_norepeat_flag() {
        assert_eq!(
            parse_hotkey_spec("Ctrl+Alt+P"),
            Some((MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0, b'P' as u32))
        );
        assert_eq!(
            parse_hotkey_spec("  ctrl + shift + f9 "),
            Some((MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0, 0x78))
        );
        assert_eq!(
            parse_hotkey_spec("Control+Alt+F"),
            Some((MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0, b'F' as u32))
        );
        assert_eq!(
            parse_hotkey_spec("Win+Alt+Space"),
            Some((MOD_WIN.0 | MOD_ALT.0 | MOD_NOREPEAT.0, 0x20))
        );
        assert_eq!(
            parse_hotkey_spec("Ctrl+1"),
            Some((MOD_CONTROL.0 | MOD_NOREPEAT.0, b'1' as u32))
        );
        assert_eq!(
            parse_hotkey_spec("Alt+F12"),
            Some((MOD_ALT.0 | MOD_NOREPEAT.0, 0x7B))
        );

        // Must reject missing modifier, empty tokens, duplicate modifiers, multiple keys, unknown keys
        for bad in [
            "",
            "   ",
            "P",
            "F9",
            "Ctrl+",
            "+P",
            "Ctrl++P",
            "Ctrl+Alt",
            "Ctrl+Ctrl+P",
            "Ctrl+A+B",
            "Ctrl+Alt+F25",
            "Ctrl+Alt+F0",
            "Ctrl+Alt+UnknownKey",
        ] {
            assert_eq!(parse_hotkey_spec(bad), None, "spec `{bad}` must be rejected");
        }

        // Null HWND returns clean error without panicking
        assert!(register_global_hotkey(HWND::default(), HOTKEY_ID_PRIVACY, "Ctrl+Alt+P").is_err());
        unregister_global_hotkey(HWND::default(), HOTKEY_ID_PRIVACY);
    }

    #[test]
    fn focus_timer_ipc_cmd_roundtrip_clamping_and_legacy_stop() {
        for cmd in [
            FocusTimerIpcCmd::StartFocus(25),
            FocusTimerIpcCmd::StartFocus(180),
            FocusTimerIpcCmd::StartBreak(5),
            FocusTimerIpcCmd::StartBreak(60),
            FocusTimerIpcCmd::TogglePause,
            FocusTimerIpcCmd::ExtendFocus(5),
            FocusTimerIpcCmd::Stop,
        ] {
            let (w, l) = cmd.encode();
            assert_eq!(FocusTimerIpcCmd::decode(w, l), Some(cmd));
        }

        // Out-of-range durations clamp safely
        assert_eq!(FocusTimerIpcCmd::StartFocus(0).encode(), (1, 0));
        assert_eq!(FocusTimerIpcCmd::StartFocus(999).encode(), (180, 0));
        assert_eq!(FocusTimerIpcCmd::StartBreak(999).encode(), (60, 1));
        assert_eq!(FocusTimerIpcCmd::ExtendFocus(0).encode(), (1, 3));
        assert_eq!(FocusTimerIpcCmd::ExtendFocus(120).encode(), (60, 3));

        // Legacy Stop encoding compatibility (`wparam == 0 && lparam <= 1`)
        assert_eq!(FocusTimerIpcCmd::decode(0, 0), Some(FocusTimerIpcCmd::Stop));
        assert_eq!(FocusTimerIpcCmd::decode(0, 1), Some(FocusTimerIpcCmd::Stop));
        assert_eq!(FocusTimerIpcCmd::decode(0, 4), Some(FocusTimerIpcCmd::Stop));
        // Invalid wire encodings return None
        assert_eq!(FocusTimerIpcCmd::decode(0, 3), None);
        assert_eq!(FocusTimerIpcCmd::decode(10, 99), None);
    }

    #[test]
    fn reclamp_capsule_in_monitors_with_shadow_preserves_negative_top_edge() {
        let primary = MonitorDesc {
            monitor: RECT {
                left: 0,
                top: 0,
                right: 2560,
                bottom: 1440,
            },
            work: RECT {
                left: 0,
                top: 0,
                right: 2560,
                bottom: 1400,
            },
        };
        let shadow_px = 10;
        let top_y = primary.work.top + 4 - shadow_px; // -6 px outer window top
        let (pos, idx) = reclamp_capsule_in_monitors_with_shadow(
            &[primary],
            1200,
            top_y,
            264,
            52,
            None,
            1.0,
            shadow_px,
        );
        assert_eq!(idx, 0);
        assert_eq!(
            pos.1, top_y,
            "shadow-aware reclamp must preserve negative outer window top for top-docked pills"
        );
        // Far off-screen coordinates are still rescued inside work area (with 2px margin minus shadow padding)
        let (rescued, _) = reclamp_capsule_in_monitors_with_shadow(
            &[primary],
            5000,
            -500,
            264,
            52,
            None,
            1.0,
            shadow_px,
        );
        assert!(rescued.0 <= primary.work.right - 264 + shadow_px);
        assert_eq!(rescued.1, primary.work.top + 2 - shadow_px);
    }

    #[test]
    fn windows_text_scale_dword_parser_validates_bounds() {
        assert_eq!(parse_windows_text_scale_dword(0), 100);
        assert_eq!(parse_windows_text_scale_dword(75), 100);
        assert_eq!(parse_windows_text_scale_dword(100), 100);
        assert_eq!(parse_windows_text_scale_dword(115), 115);
        assert_eq!(parse_windows_text_scale_dword(225), 225);
        assert_eq!(parse_windows_text_scale_dword(500), 100);
    }

    #[test]
    fn steam_libraryfolders_vdf_parser_extracts_and_unescapes_multi_drive_paths() {
        let sample_vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"contentid"		"123456"
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
		"totalsize"		"1000202039296"
	}
	"2"
	{
		"path"		"E:/Games/Steam"
	}
}
"#;
        let parsed = parse_steam_libraryfolders_vdf(sample_vdf);
        assert_eq!(
            parsed,
            vec![
                "C:\\Program Files (x86)\\Steam".to_string(),
                "D:\\SteamLibrary".to_string(),
                "E:\\Games\\Steam".to_string(),
            ]
        );
    }
}
