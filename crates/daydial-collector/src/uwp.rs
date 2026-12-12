//! UWP `ApplicationFrameHost.exe` child-window unwrapping, elevated Admin Toolhelp32
//! fallback, `DWMWA_CLOAKED` filtering, deadlock-safe `GetWindowTextW`, and cached
//! `FileDescription` / curated app display-name resolution.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, BOOL, HANDLE, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, GA_ROOT,
};

use crate::traits::{ProcessInspector, ProcessResolution, RawHwnd, WindowInfo, WindowInspector};

const APP_NAME_CACHE_CAP: usize = 512;
const PID_IMAGE_CACHE_CAP: usize = 128;
const PID_IMAGE_CACHE_TTL: Duration = Duration::from_secs(10);
const SNAPSHOT_COOLDOWN: Duration = Duration::from_secs(5);

/// RAII Win32 `HANDLE` guard guaranteeing zero handle leaks across early returns.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Curated friendly display names (highest priority for crisp, consistent naming).
pub fn curated_app_display_name(exe_basename_lower: &str) -> Option<&'static str> {
    match exe_basename_lower {
        // Editors & IDEs
        "code.exe" => Some("VS Code"),
        "code - insiders.exe" => Some("VS Code Insiders"),
        "cursor.exe" => Some("Cursor"),
        "windsurf.exe" => Some("Windsurf"),
        "vscodium.exe" => Some("VSCodium"),
        "trae.exe" => Some("Trae"),
        "zed.exe" => Some("Zed"),
        "devenv.exe" => Some("Visual Studio"),
        "idea64.exe" => Some("IntelliJ IDEA"),
        "rustrover64.exe" => Some("RustRover"),
        "clion64.exe" => Some("CLion"),
        "pycharm64.exe" => Some("PyCharm"),
        "webstorm64.exe" => Some("WebStorm"),
        "goland64.exe" => Some("GoLand"),
        "rider64.exe" => Some("Rider"),
        "datagrip64.exe" => Some("DataGrip"),
        "phpstorm64.exe" => Some("PhpStorm"),
        "rubymine64.exe" => Some("RubyMine"),
        "studio64.exe" => Some("Android Studio"),
        "obsidian.exe" => Some("Obsidian"),
        "notion.exe" => Some("Notion"),
        "sublime_text.exe" => Some("Sublime Text"),
        "notepad++.exe" => Some("Notepad++"),
        "notepad.exe" => Some("Notepad"),

        // Browsers
        "msedge.exe" => Some("Edge"),
        "chrome.exe" => Some("Chrome"),
        "firefox.exe" => Some("Firefox"),
        "brave.exe" => Some("Brave"),
        "arc.exe" => Some("Arc"),
        "vivaldi.exe" => Some("Vivaldi"),
        "opera.exe" => Some("Opera"),
        "zen.exe" => Some("Zen Browser"),
        "waterfox.exe" => Some("Waterfox"),

        // Terminals
        "windowsterminal.exe" => Some("Windows Terminal"),
        "pwsh.exe" | "powershell.exe" => Some("PowerShell"),
        "cmd.exe" => Some("Command Prompt"),
        "alacritty.exe" => Some("Alacritty"),
        "wezterm-gui.exe" => Some("WezTerm"),
        "warp.exe" => Some("Warp"),
        "mintty.exe" => Some("Git Bash"),

        // Communication & Meetings
        "wechat.exe" | "weixin.exe" => Some("WeChat"),
        "feishu.exe" | "lark.exe" => Some("Feishu"),
        "dingtalk.exe" => Some("DingTalk"),
        "wemeetapp.exe" => Some("Tencent Meeting"),
        "zoom.exe" | "cpthost.exe" => Some("Zoom"),
        "ms-teams.exe" | "teams.exe" => Some("Teams"),
        "slack.exe" => Some("Slack"),
        "discord.exe" => Some("Discord"),
        "telegram.exe" => Some("Telegram"),
        "qq.exe" => Some("QQ"),

        // Office, Design, Media, AI Assistants & System
        "figma.exe" => Some("Figma"),
        "winword.exe" => Some("Word"),
        "excel.exe" => Some("Excel"),
        "powerpnt.exe" => Some("PowerPoint"),
        "wps.exe" => Some("WPS Office"),
        "gemini.exe" => Some("Gemini"),
        "claude.exe" => Some("Claude"),
        "chatgpt.exe" => Some("ChatGPT"),
        "daydial.exe" => Some("DayDial"),
        "trace.exe" => Some("Trace"),
        "powertoys.powerlauncher.exe" => Some("PowerToys Run"),
        "flow.launcher.exe" => Some("Flow Launcher"),
        "utools.exe" => Some("uTools"),
        "snipaste.exe" => Some("Snipaste"),
        "explorer.exe" => Some("File Explorer"),
        "systemsettings.exe" => Some("Windows Settings"),
        "calculatorapp.exe" => Some("Calculator"),
        "microsoft.photos.exe" | "photos.exe" => Some("Photos"),
        "winstore.app.exe" => Some("Microsoft Store"),
        "time.exe" => Some("Clock"),
        "snippingtool.exe" => Some("Snipping Tool"),
        "mspaint.exe" => Some("Paint"),
        "microsoft.media.player.exe" => Some("Media Player"),
        "microsoft.msn.weather.exe" => Some("Weather"),
        "hxoutlook.exe" => Some("Mail"),
        "hxcalendarappimm.exe" => Some("Calendar"),
        "soundrec.exe" => Some("Sound Recorder"),
        "windowscamera.exe" => Some("Camera"),
        "microsoft.notes.exe" => Some("Sticky Notes"),
        "xboxpcapp.exe" => Some("Xbox"),
        "taskmgr.exe" => Some("Task Manager"),
        "spotify.exe" => Some("Spotify"),
        "cloudmusic.exe" => Some("NetEase Cloud Music"),
        "qqmusic.exe" => Some("QQ Music"),
        "potplayermini64.exe" | "potplayermini.exe" => Some("PotPlayer"),
        "vlc.exe" => Some("VLC"),
        "mpv.exe" => Some("mpv"),
        _ => None,
    }
}

/// Title-based fallback for well-known Windows 10/11 UWP apps hosted inside
/// `ApplicationFrameHost.exe` when child `CoreWindow` has not attached yet or
/// process image inspection is denied.
pub fn resolve_uwp_by_title(raw_title: &str) -> Option<(&'static str, &'static str)> {
    let t = raw_title.trim();
    if t.is_empty() {
        return None;
    }
    let tl = t.to_ascii_lowercase();
    if t == "设置" || tl == "settings" || t.ends_with(" - 设置") || tl.ends_with(" - settings") {
        return Some(("systemsettings.exe", "Windows Settings"));
    }
    if t == "计算器" || tl == "calculator" {
        return Some(("calculatorapp.exe", "Calculator"));
    }
    if t == "微软商店" || tl == "microsoft store" || tl.contains("microsoft store") {
        return Some(("winstore.app.exe", "Microsoft Store"));
    }
    if t == "照片" || tl == "photos" {
        return Some(("microsoft.photos.exe", "Photos"));
    }
    if t == "时钟" || t == "闹钟和时钟" || tl == "clock" || tl == "alarms & clock" {
        return Some(("time.exe", "Clock"));
    }
    if t == "天气" || tl == "weather" {
        return Some(("microsoft.msn.weather.exe", "Weather"));
    }
    if t == "媒体播放器" || t == "电影和电视" || tl == "media player" || tl == "movies & tv" {
        return Some(("microsoft.media.player.exe", "Media Player"));
    }
    if t == "邮件" || tl == "mail" {
        return Some(("hxoutlook.exe", "Mail"));
    }
    if t == "日历" || tl == "calendar" {
        return Some(("hxcalendarappimm.exe", "Calendar"));
    }
    if t == "录音机" || t == "语音录音机" || tl == "sound recorder" || tl == "voice recorder" {
        return Some(("soundrec.exe", "Sound Recorder"));
    }
    if t == "相机" || tl == "camera" {
        return Some(("windowscamera.exe", "Camera"));
    }
    if t == "记事本" || tl == "notepad" || t.ends_with(" - 记事本") || tl.ends_with(" - notepad") {
        return Some(("notepad.exe", "Notepad"));
    }
    if t == "画图" || tl == "paint" || t.ends_with(" - 画图") || tl.ends_with(" - paint") {
        return Some(("mspaint.exe", "Paint"));
    }
    if t == "终端" || tl == "windows terminal" {
        return Some(("windowsterminal.exe", "Windows Terminal"));
    }
    if t == "截图工具" || tl == "snipping tool" {
        return Some(("snippingtool.exe", "Snipping Tool"));
    }
    if t == "便笺" || tl == "sticky notes" {
        return Some(("microsoft.notes.exe", "Sticky Notes"));
    }
    if tl == "xbox" {
        return Some(("xboxpcapp.exe", "Xbox"));
    }
    None
}

fn synthesize_uwp_exe_from_title(title: &str) -> String {
    let mut slug = String::with_capacity(24);
    for ch in title.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if ch == ' ' || ch == '-' || ch == '_' {
            if !slug.ends_with('_') && !slug.is_empty() {
                slug.push('_');
            }
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let slug = slug.trim_matches('_');
    if slug.is_empty() {
        // Non-ASCII title (e.g. unknown Chinese Store app): deterministic short hash slug
        let h = crate::title::fnv1a_64(title.trim()) & 0xFFFF_FFFF;
        format!("uwp_{h:08x}.exe")
    } else {
        format!("uwp_{slug}.exe")
    }
}

/// Rejects generic or useless PE `FileDescription` values (e.g. `"Electron"`, `"Host Process"`).
pub fn sanitize_file_description(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 80 {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".exe") || lower.ends_with(".dll") {
        return None;
    }
    if matches!(
        lower.as_str(),
        "electron"
            | "nwjs"
            | "host process"
            | "application"
            | "application frame host"
            | "windows shell experience host"
            | "host process for windows services"
            | "microsoft"
            | "unknown"
    ) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Turns an exe basename (`"my-tool_app.exe"`) into a readable title (`"My Tool App"`).
pub fn prettify_exe_basename(exe_basename: &str) -> String {
    let stem = exe_basename
        .trim()
        .strip_suffix(".exe")
        .or_else(|| exe_basename.trim().strip_suffix(".EXE"))
        .unwrap_or(exe_basename.trim());
    if stem.is_empty() {
        return "Unknown App".into();
    }
    let mut words = Vec::new();
    for part in stem.split(['-', '_', '.']).filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            let mut w = String::with_capacity(part.len());
            for up in first.to_uppercase() {
                w.push(up);
            }
            w.push_str(chars.as_str());
            words.push(w);
        }
    }
    if words.is_empty() {
        "Unknown App".into()
    } else {
        words.join(" ")
    }
}

/// Returns `true` for Windows shell chrome, DayDial (and legacy Trace) self-windows, or quick-launcher overlays
/// that should NOT shatter deep focus or pollute switches.
pub fn is_shell_chrome_window(class_name: &str, exe_basename_lower: &str) -> bool {
    if matches!(
        class_name,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Progman"
            | "WorkerW"
            | "TaskSwitcherWnd"
            | "MultitaskingViewFrame"
            | "XamlExplorerHostIslandWindow"
            | "NotifyIconOverflowWindow"
            | "TaskListThumbnailWnd"
            | "TopLevelWindowForOverflowXamlIsland"
            | "DayDialPanelClass"
            | "DayDialCapsuleClass"
            | "DayDialTooltipClass"
            | "DayDialPanelWnd"
            | "DayDialCapsuleWnd"
            | "DayDialTooltipWnd"
            | "TracePanelClass"
            | "TraceCapsuleClass"
            | "TraceTooltipClass"
            | "TracePanelWnd"
            | "TraceCapsuleWnd"
            | "TraceTooltipWnd"
    ) {
        return true;
    }
    matches!(
        exe_basename_lower,
        "daydial.exe"
        | "trace.exe"
            | "searchhost.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "lockapp.exe"
            | "screenclippinghost.exe"
            | "powertoys.powerlauncher.exe"
            | "flow.launcher.exe"
            | "utools.exe"
    )
}

/// Title-aware shell chrome filter extending `is_shell_chrome_window` for transient overlays
/// and empty-title desktop clicks (`explorer.exe` / `snipaste.exe` with empty title).
pub fn is_shell_chrome_with_title(
    class_name: &str,
    exe_basename_lower: &str,
    title: &str,
) -> bool {
    if is_shell_chrome_window(class_name, exe_basename_lower) {
        return true;
    }
    if title.trim().is_empty() && matches!(exe_basename_lower, "explorer.exe" | "snipaste.exe") {
        return true;
    }
    false
}

/// Bounded per-exe display name cache (`max 512` entries) avoiding repeated `version.dll` I/O.
#[derive(Debug, Default)]
pub struct AppNameCache {
    entries: HashMap<String, String>,
}

impl AppNameCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn resolve<P: ProcessInspector>(
        &mut self,
        exe_basename_lower: &str,
        full_path: Option<&Path>,
        inspector: &mut P,
    ) -> String {
        if let Some(curated) = curated_app_display_name(exe_basename_lower) {
            return curated.to_string();
        }
        let cache_key = full_path
            .map(|p| p.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_else(|| exe_basename_lower.to_string());
        if let Some(cached) = self.entries.get(&cache_key) {
            return cached.clone();
        }
        let resolved = full_path
            .and_then(|p| inspector.file_description(p))
            .and_then(|desc| sanitize_file_description(&desc))
            .unwrap_or_else(|| prettify_exe_basename(exe_basename_lower));

        if self.entries.len() >= APP_NAME_CACHE_CAP {
            self.entries.clear();
        }
        self.entries.insert(cache_key, resolved.clone());
        resolved
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// High-level `WindowInspector` implementing UWP unwrapping, elevated Toolhelp32 fallback,
/// `DWMWA_CLOAKED` detection, and cached friendly app display names.
pub struct Win32WindowInspector<P: ProcessInspector> {
    inner: P,
    name_cache: AppNameCache,
    fg_provider: Box<dyn Fn() -> Option<RawHwnd> + Send>,
}

impl<P: ProcessInspector> Win32WindowInspector<P> {
    pub fn new(inner: P) -> Self {
        Self {
            inner,
            name_cache: AppNameCache::new(),
            fg_provider: Box::new(os_foreground_hwnd),
        }
    }

    /// Creates an inspector with a custom foreground HWND provider (for headless unit tests).
    pub fn with_foreground_provider<F>(inner: P, fg_provider: F) -> Self
    where
        F: Fn() -> Option<RawHwnd> + Send + 'static,
    {
        Self {
            inner,
            name_cache: AppNameCache::new(),
            fg_provider: Box::new(fg_provider),
        }
    }

    pub fn inner(&self) -> &P {
        &self.inner
    }

    pub fn inner_mut(&mut self) -> &mut P {
        &mut self.inner
    }

    fn resolve_pid(&mut self, pid: u32) -> (String, ProcessResolution) {
        match self.inner.query_process_image(pid) {
            Ok(path) => {
                let base = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if base.is_empty() {
                    (String::new(), ProcessResolution::UnknownFallback)
                } else {
                    (base, ProcessResolution::FullPath(path))
                }
            }
            Err(_) => {
                if let Some(base_raw) = self.inner.snapshot_pid_basename(pid) {
                    let base = base_raw.trim().to_ascii_lowercase();
                    if !base.is_empty() {
                        return (base.clone(), ProcessResolution::ElevatedBasename(base));
                    }
                }
                (String::new(), ProcessResolution::UnknownFallback)
            }
        }
    }

    fn unwrap_uwp_child_pid(&self, root_hwnd: RawHwnd, host_pid: u32) -> Option<u32> {
        let mut fallback_input_or_visible_pid = None;
        let mut fallback_any_pid = None;
        for (_child_hwnd, child_pid, child_class, is_visible) in self.inner.child_windows(root_hwnd) {
            if child_pid == 0 || child_pid == host_pid {
                continue;
            }
            if child_class == "Windows.UI.Core.CoreWindow"
                || child_class == "Windows.UI.Composition.DesktopWindowContentBridge"
                || child_class == "Microsoft.UI.Content.DesktopChildSiteBridge"
            {
                return Some(child_pid);
            }
            if fallback_input_or_visible_pid.is_none()
                && (is_visible || child_class == "Windows.UI.Input.InputSite.WindowClass")
            {
                fallback_input_or_visible_pid = Some(child_pid);
            }
            if fallback_any_pid.is_none() {
                fallback_any_pid = Some(child_pid);
            }
        }
        fallback_input_or_visible_pid.or(fallback_any_pid)
    }
}

impl Win32WindowInspector<OsProcessInspector> {
    pub fn os_default() -> Self {
        Self::new(OsProcessInspector::new())
    }
}

impl<P: ProcessInspector> WindowInspector for Win32WindowInspector<P> {
    fn foreground_hwnd(&self) -> Option<RawHwnd> {
        (self.fg_provider)()
    }

    fn inspect(&mut self, hwnd: RawHwnd) -> Option<WindowInfo> {
        if hwnd == 0 {
            return None;
        }
        // Preserve original HWND's PID BEFORE walking up to GA_ROOT:
        // When `EVENT_SYSTEM_FOREGROUND` arrives directly for a UWP `CoreWindow` child,
        // `orig_pid` is already the true app PID (`SystemSettings.exe` / `CalculatorApp.exe`)!
        let orig_pid = self.inner.window_pid(hwnd);
        let root_raw = self.inner.root_window(hwnd);
        let root = if root_raw != 0 { root_raw } else { hwnd };

        let is_cloaked = self.inner.is_cloaked(root);
        let class_name = self.inner.window_class(root);
        let title = self.inner.window_title(root);
        let host_pid = if root == hwnd {
            orig_pid.or_else(|| self.inner.window_pid(root))?
        } else {
            self.inner.window_pid(root).or(orig_pid)?
        };
        if host_pid == 0 {
            return None;
        }

        let (mut exe_basename, mut resolution) = self.resolve_pid(host_pid);
        let mut effective_pid = host_pid;
        let mut uwp_unresolved = false;
        let mut uwp_title_display: Option<String> = None;

        // Pitfall 2: Unwrap UWP / WinUI / Store app `ApplicationFrameHost.exe`
        if exe_basename == "applicationframehost.exe" {
            // Priority A: `hwnd` itself was already a non-host child (e.g. `CoreWindow`)
            let direct_child_pid = orig_pid.filter(|&p| p != 0 && p != host_pid);
            let child_pid = direct_child_pid.or_else(|| self.unwrap_uwp_child_pid(root, host_pid));

            if let Some(cpid) = child_pid {
                let (real_base, real_res) = self.resolve_pid(cpid);
                if !real_base.is_empty() && real_base != "applicationframehost.exe" {
                    effective_pid = cpid;
                    exe_basename = real_base;
                    resolution = real_res;
                } else {
                    uwp_unresolved = true;
                }
            } else {
                // Suspended / splash-screen UWP app: CoreWindow hasn't attached yet.
                uwp_unresolved = true;
            }

            // NEVER silently drop or expose `"applicationframehost.exe"`:
            // apply clean well-known Win10/11 title fallback while keeping `uwp_unresolved = true`
            // so `engine.rs` follow-up re-inspection (`300ms`/`1200ms`) upgrades to the true binary.
            if uwp_unresolved {
                resolution = ProcessResolution::UnknownFallback;
                if let Some((fallback_exe, fallback_name)) = resolve_uwp_by_title(&title) {
                    exe_basename = fallback_exe.to_string();
                    uwp_title_display = Some(fallback_name.to_string());
                } else if !title.trim().is_empty() {
                    exe_basename = synthesize_uwp_exe_from_title(&title);
                    uwp_title_display = Some(title.trim().to_string());
                }
            }
        }

        let is_shell_chrome = is_shell_chrome_with_title(&class_name, &exe_basename, &title);

        let app_display_name = if let Some(uwp_name) = uwp_title_display {
            uwp_name
        } else if uwp_unresolved {
            let trimmed_title = title.trim();
            if !trimmed_title.is_empty() {
                trimmed_title.to_string()
            } else {
                "Windows App".to_string()
            }
        } else if exe_basename.is_empty() {
            let trimmed_title = title.trim();
            if !trimmed_title.is_empty() {
                trimmed_title.to_string()
            } else if !class_name.is_empty() {
                class_name.clone()
            } else {
                "Unknown App".to_string()
            }
        } else {
            let full_path = match &resolution {
                ProcessResolution::FullPath(p) => Some(p.as_path()),
                _ => None,
            };
            self.name_cache
                .resolve(&exe_basename, full_path, &mut self.inner)
        };

        Some(WindowInfo {
            hwnd: root,
            pid: effective_pid,
            class_name,
            title,
            exe_basename,
            resolution,
            app_display_name,
            uwp_unresolved,
            is_cloaked,
            is_shell_chrome,
        })
    }
}

// ============================================================================
// Real Win32 `OsProcessInspector`
// ============================================================================

fn os_foreground_hwnd() -> Option<RawHwnd> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        None
    } else {
        Some(fg.0 as isize)
    }
}

/// Real Windows implementation of `ProcessInspector` using zero-alloc stack buffers,
/// short-TTL PID image caching, and rate-limited Toolhelp32 elevated fallback.
#[derive(Default)]
pub struct OsProcessInspector {
    snapshot_cache: HashMap<u32, String>,
    last_snapshot_at: Option<Instant>,
    pid_image_cache: RefCell<HashMap<u32, (PathBuf, Instant)>>,
}

impl OsProcessInspector {
    pub fn new() -> Self {
        Self::default()
    }

    fn refresh_process_snapshot(&mut self) {
        let now = Instant::now();
        if let Some(prev) = self.last_snapshot_at {
            if now.duration_since(prev) < SNAPSHOT_COOLDOWN {
                return;
            }
        }
        self.last_snapshot_at = Some(now);
        self.snapshot_cache.clear();

        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return;
            };
            let _guard = OwnedHandle(snap);
            let mut pe: PROCESSENTRY32W = zeroed();
            pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut pe).is_ok() {
                loop {
                    let len = pe
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(pe.szExeFile.len());
                    if len > 0 {
                        let name = String::from_utf16_lossy(&pe.szExeFile[..len]);
                        self.snapshot_cache.insert(pe.th32ProcessID, name);
                    }
                    if Process32NextW(snap, &mut pe).is_err() {
                        break;
                    }
                }
            }
        }
    }
}

impl ProcessInspector for OsProcessInspector {
    fn root_window(&self, hwnd: RawHwnd) -> RawHwnd {
        if hwnd == 0 {
            return 0;
        }
        let root = unsafe { GetAncestor(HWND(hwnd as *mut c_void), GA_ROOT) };
        if root.0.is_null() {
            hwnd
        } else {
            root.0 as isize
        }
    }

    fn window_pid(&self, hwnd: RawHwnd) -> Option<u32> {
        if hwnd == 0 {
            return None;
        }
        let mut pid = 0u32;
        unsafe {
            let _ = GetWindowThreadProcessId(HWND(hwnd as *mut c_void), Some(&mut pid));
        }
        if pid == 0 { None } else { Some(pid) }
    }

    fn window_title(&self, hwnd: RawHwnd) -> String {
        if hwnd == 0 {
            return String::new();
        }
        // Deadlock-proof cross-process read directly from internal caption buffer (no WM_GETTEXT).
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(HWND(hwnd as *mut c_void), &mut buf) };
        if len <= 0 {
            return String::new();
        }
        let n = (len as usize).min(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }

    fn window_class(&self, hwnd: RawHwnd) -> String {
        if hwnd == 0 {
            return String::new();
        }
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(HWND(hwnd as *mut c_void), &mut buf) };
        if len <= 0 {
            return String::new();
        }
        let n = (len as usize).min(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }

    fn is_cloaked(&self, hwnd: RawHwnd) -> bool {
        if hwnd == 0 {
            return false;
        }
        let mut cloaked = 0u32;
        unsafe {
            let ok = DwmGetWindowAttribute(
                HWND(hwnd as *mut c_void),
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            );
            ok.is_ok() && cloaked != 0
        }
    }

    fn child_windows(&self, hwnd: RawHwnd) -> Vec<(RawHwnd, u32, String, bool)> {
        if hwnd == 0 {
            return Vec::new();
        }
        unsafe extern "system" fn enum_proc(child: HWND, lparam: LPARAM) -> BOOL {
            let list = &mut *(lparam.0 as *mut Vec<(RawHwnd, u32, String, bool)>);
            if list.len() >= 128 {
                return BOOL(0);
            }
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(child, Some(&mut pid));
            let mut cls_buf = [0u16; 128];
            let len = GetClassNameW(child, &mut cls_buf);
            let cls = if len > 0 {
                String::from_utf16_lossy(&cls_buf[..(len as usize).min(cls_buf.len())])
            } else {
                String::new()
            };
            let visible = IsWindowVisible(child).as_bool();
            list.push((child.0 as isize, pid, cls, visible));
            BOOL(1)
        }

        let mut out: Vec<(RawHwnd, u32, String, bool)> = Vec::with_capacity(16);
        unsafe {
            let _ = EnumChildWindows(
                HWND(hwnd as *mut c_void),
                Some(enum_proc),
                LPARAM((&mut out as *mut Vec<(RawHwnd, u32, String, bool)>) as isize),
            );
        }
        out
    }

    fn query_process_image(&self, pid: u32) -> Result<PathBuf, u32> {
        let now = Instant::now();
        if let Ok(cache) = self.pid_image_cache.try_borrow() {
            if let Some((path, ts)) = cache.get(&pid) {
                if now.duration_since(*ts) <= PID_IMAGE_CACHE_TTL {
                    return Ok(path.clone());
                }
            }
        }
        let resolved = unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                .map_err(|_| GetLastError().0)?;
            let _guard = OwnedHandle(handle);
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .map_err(|_| GetLastError().0)?;
            let n = (len as usize).min(buf.len());
            if n == 0 {
                return Err(0);
            }
            PathBuf::from(String::from_utf16_lossy(&buf[..n]))
        };
        if let Ok(mut cache) = self.pid_image_cache.try_borrow_mut() {
            if cache.len() >= PID_IMAGE_CACHE_CAP {
                cache.retain(|_, (_, ts)| now.duration_since(*ts) <= PID_IMAGE_CACHE_TTL);
                if cache.len() >= PID_IMAGE_CACHE_CAP {
                    cache.clear();
                }
            }
            cache.insert(pid, (resolved.clone(), now));
        }
        Ok(resolved)
    }

    fn snapshot_pid_basename(&mut self, pid: u32) -> Option<String> {
        if let Some(hit) = self.snapshot_cache.get(&pid) {
            return Some(hit.clone());
        }
        self.refresh_process_snapshot();
        self.snapshot_cache.get(&pid).cloned()
    }

    fn file_description(&mut self, path: &Path) -> Option<String> {
        read_pe_version_description(path)
    }
}

fn read_pe_version_description(path: &Path) -> Option<String> {
    let wide_path: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(wide_path.as_ptr()), None);
        if size == 0 || size > 512 * 1024 {
            return None;
        }
        // 4-byte aligned backing buffer for `GetFileVersionInfoW` / `VerQueryValueW`.
        let mut buf = vec![0u32; (size as usize).div_ceil(4)];
        let buf_start = buf.as_ptr() as usize;
        let buf_end = buf_start + buf.len() * size_of::<u32>();
        GetFileVersionInfoW(
            PCWSTR(wide_path.as_ptr()),
            0,
            size,
            buf.as_mut_ptr().cast(),
        )
        .ok()?;

        // Read \VarFileInfo\Translation to discover language/codepage pairs
        let mut trans_ptr: *mut c_void = std::ptr::null_mut();
        let mut trans_len = 0u32;
        let mut lang_cps: Vec<(u16, u16)> = Vec::new();
        if VerQueryValueW(
            buf.as_ptr().cast(),
            w!("\\VarFileInfo\\Translation"),
            &mut trans_ptr,
            &mut trans_len,
        )
        .as_bool()
            && !trans_ptr.is_null()
            && trans_len >= 4
        {
            let ptr_addr = trans_ptr as usize;
            let count = (trans_len as usize / 4).min(8);
            let byte_len = count * 4;
            if ptr_addr >= buf_start && ptr_addr.saturating_add(byte_len) <= buf_end {
                let p = trans_ptr.cast::<[u16; 2]>();
                for i in 0..count {
                    // SAFETY: Bounds checked within `buf`; `read_unaligned` is sound for any
                    // interior byte offset returned by `VerQueryValueW`.
                    let [lang, cp] = std::ptr::read_unaligned(p.add(i));
                    lang_cps.push((lang, cp));
                }
            }
        }
        // Standard fallbacks: en-US Unicode, zh-CN Unicode, en-US ANSI
        for fallback in [(0x0409, 0x04b0), (0x0804, 0x04b0), (0x0409, 0x04e4)] {
            if !lang_cps.contains(&fallback) {
                lang_cps.push(fallback);
            }
        }

        for &(lang, cp) in &lang_cps {
            for field in ["FileDescription", "ProductName"] {
                let sub = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{field}");
                let sub_wide: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
                let mut val_ptr: *mut c_void = std::ptr::null_mut();
                let mut val_len = 0u32;
                if VerQueryValueW(
                    buf.as_ptr().cast(),
                    PCWSTR(sub_wide.as_ptr()),
                    &mut val_ptr,
                    &mut val_len,
                )
                .as_bool()
                    && !val_ptr.is_null()
                    && val_len > 1
                {
                    let ptr_addr = val_ptr as usize;
                    let units_cap = (val_len as usize).min(256);
                    let byte_len = units_cap * size_of::<u16>();
                    if ptr_addr >= buf_start && ptr_addr.saturating_add(byte_len) <= buf_end {
                        let p = val_ptr.cast::<u16>();
                        let mut units = Vec::with_capacity(units_cap);
                        for i in 0..units_cap {
                            // SAFETY: Bounds checked within `buf`; `read_unaligned` eliminates
                            // any misaligned-slice UB on interior `VerQueryValueW` pointers.
                            let u = std::ptr::read_unaligned(p.add(i));
                            if u == 0 {
                                break;
                            }
                            units.push(u);
                        }
                        let s = String::from_utf16_lossy(&units).trim().to_string();
                        if let Some(clean) = sanitize_file_description(&s) {
                            return Some(clean);
                        }
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockProcessInspector {
        roots: HashMap<RawHwnd, RawHwnd>,
        pids: HashMap<RawHwnd, u32>,
        titles: HashMap<RawHwnd, String>,
        classes: HashMap<RawHwnd, String>,
        cloaked: HashMap<RawHwnd, bool>,
        children: HashMap<RawHwnd, Vec<(RawHwnd, u32, String, bool)>>,
        images: HashMap<u32, Result<PathBuf, u32>>,
        snapshots: HashMap<u32, String>,
        descriptions: HashMap<PathBuf, String>,
        desc_calls: usize,
    }

    impl ProcessInspector for MockProcessInspector {
        fn root_window(&self, hwnd: RawHwnd) -> RawHwnd {
            self.roots.get(&hwnd).copied().unwrap_or(hwnd)
        }
        fn window_pid(&self, hwnd: RawHwnd) -> Option<u32> {
            self.pids.get(&hwnd).copied()
        }
        fn window_title(&self, hwnd: RawHwnd) -> String {
            self.titles.get(&hwnd).cloned().unwrap_or_default()
        }
        fn window_class(&self, hwnd: RawHwnd) -> String {
            self.classes.get(&hwnd).cloned().unwrap_or_default()
        }
        fn is_cloaked(&self, hwnd: RawHwnd) -> bool {
            self.cloaked.get(&hwnd).copied().unwrap_or(false)
        }
        fn child_windows(&self, hwnd: RawHwnd) -> Vec<(RawHwnd, u32, String, bool)> {
            self.children.get(&hwnd).cloned().unwrap_or_default()
        }
        fn query_process_image(&self, pid: u32) -> Result<PathBuf, u32> {
            self.images.get(&pid).cloned().unwrap_or(Err(87))
        }
        fn snapshot_pid_basename(&mut self, pid: u32) -> Option<String> {
            self.snapshots.get(&pid).cloned()
        }
        fn file_description(&mut self, path: &Path) -> Option<String> {
            self.desc_calls += 1;
            self.descriptions.get(path).cloned()
        }
    }

    #[test]
    fn uwp_application_frame_host_unwraps_core_window() {
        let mut mock = MockProcessInspector::default();
        mock.pids.insert(100, 10);
        mock.titles.insert(100, "Settings".into());
        mock.classes.insert(100, "ApplicationFrameWindow".into());
        mock.images.insert(
            10,
            Ok(PathBuf::from("C:\\Windows\\System32\\ApplicationFrameHost.exe")),
        );
        mock.children.insert(
            100,
            vec![
                (101, 10, "ApplicationFrameInputSinkWindow".into(), true),
                (102, 20, "Windows.UI.Core.CoreWindow".into(), true),
            ],
        );
        mock.images.insert(
            20,
            Ok(PathBuf::from("C:\\Windows\\ImmersiveControlPanel\\SystemSettings.exe")),
        );

        let mut inspector = Win32WindowInspector::with_foreground_provider(mock, || Some(100));
        let info = inspector.inspect(100).unwrap();
        assert_eq!(info.pid, 20);
        assert_eq!(info.exe_basename, "systemsettings.exe");
        assert_eq!(info.app_display_name, "Windows Settings");
        assert!(!info.uwp_unresolved);
    }

    #[test]
    fn uwp_unwraps_xaml_islands_bridge() {
        let mut mock = MockProcessInspector::default();
        mock.pids.insert(200, 10);
        mock.titles.insert(200, "Calculator".into());
        mock.images.insert(
            10,
            Ok(PathBuf::from("C:\\Windows\\System32\\ApplicationFrameHost.exe")),
        );
        mock.children.insert(
            200,
            vec![(
                201,
                30,
                "Windows.UI.Composition.DesktopWindowContentBridge".into(),
                true,
            )],
        );
        mock.images.insert(
            30,
            Ok(PathBuf::from("C:\\Program Files\\WindowsApps\\CalculatorApp.exe")),
        );

        let mut inspector = Win32WindowInspector::with_foreground_provider(mock, || Some(200));
        let info = inspector.inspect(200).unwrap();
        assert_eq!(info.exe_basename, "calculatorapp.exe");
        assert_eq!(info.app_display_name, "Calculator");
        assert!(!info.uwp_unresolved);
    }

    #[test]
    fn uwp_splash_screen_marks_unresolved_and_hides_fake_host_name() {
        let mut mock = MockProcessInspector::default();
        mock.pids.insert(300, 10);
        mock.titles.insert(300, "Microsoft Store".into());
        mock.images.insert(
            10,
            Ok(PathBuf::from("C:\\Windows\\System32\\ApplicationFrameHost.exe")),
        );
        mock.children.insert(300, vec![]);

        let mut inspector = Win32WindowInspector::with_foreground_provider(mock, || Some(300));
        let info = inspector.inspect(300).unwrap();
        assert!(info.uwp_unresolved);
        assert_eq!(info.app_display_name, "Microsoft Store");
        assert!(!info.app_display_name.contains("ApplicationFrameHost"));
    }

    #[test]
    fn elevated_access_denied_falls_back_to_toolhelp_snapshot() {
        let mut mock = MockProcessInspector::default();
        mock.pids.insert(400, 999);
        mock.titles.insert(400, "Task Manager".into());
        mock.images.insert(999, Err(5)); // ERROR_ACCESS_DENIED
        mock.snapshots.insert(999, "Taskmgr.exe".into());

        let mut inspector = Win32WindowInspector::with_foreground_provider(mock, || Some(400));
        let info = inspector.inspect(400).unwrap();
        assert_eq!(info.exe_basename, "taskmgr.exe");
        assert_eq!(info.app_display_name, "Task Manager");
        assert_eq!(
            info.resolution,
            ProcessResolution::ElevatedBasename("taskmgr.exe".into())
        );
    }

    #[test]
    fn exited_pid_gracefully_falls_back_without_panic() {
        let mut mock = MockProcessInspector::default();
        mock.pids.insert(500, 777);
        mock.titles.insert(500, "Transient Dialog".into());
        mock.classes.insert(500, "#32770".into());

        let mut inspector = Win32WindowInspector::with_foreground_provider(mock, || Some(500));
        let info = inspector.inspect(500).unwrap();
        assert_eq!(info.resolution, ProcessResolution::UnknownFallback);
        assert_eq!(info.app_display_name, "Transient Dialog");
    }

    #[test]
    fn app_name_cache_hits_and_rejects_generic_electron() {
        let mut mock = MockProcessInspector::default();
        let p_custom = PathBuf::from("C:\\Tools\\awesome-cli.exe");
        let p_electron = PathBuf::from("C:\\Apps\\my-note-app.exe");
        mock.descriptions.insert(p_custom.clone(), "Awesome Tool".into());
        mock.descriptions.insert(p_electron.clone(), "Electron".into());

        let mut cache = AppNameCache::new();
        assert_eq!(
            cache.resolve("awesome-cli.exe", Some(&p_custom), &mut mock),
            "Awesome Tool"
        );
        assert_eq!(mock.desc_calls, 1);
        // Second call hits cache without invoking `file_description`
        assert_eq!(
            cache.resolve("awesome-cli.exe", Some(&p_custom), &mut mock),
            "Awesome Tool"
        );
        assert_eq!(mock.desc_calls, 1);
        // Generic "Electron" description is rejected in favor of prettified exe basename
        assert_eq!(
            cache.resolve("my-note-app.exe", Some(&p_electron), &mut mock),
            "My Note App"
        );
    }

    #[test]
    fn uwp_chinese_settings_and_calculator_title_fallback_and_access_denied() {
        let mut mock = MockProcessInspector::default();
        // Case 1: Win11 Chinese Settings (`设置`) with 0 children yet (splash / reveal)
        mock.pids.insert(600, 10);
        mock.titles.insert(600, "设置".into());
        mock.classes.insert(600, "ApplicationFrameWindow".into());
        mock.images.insert(
            10,
            Ok(PathBuf::from("C:\\Windows\\System32\\ApplicationFrameHost.exe")),
        );
        mock.children.insert(600, vec![]);

        // Case 2: Win11 Chinese Calculator (`计算器`) where child PID returns ERROR_ACCESS_DENIED
        // and Toolhelp32 snapshot also misses -> MUST gracefully resolve via title fallback!
        mock.pids.insert(601, 10);
        mock.titles.insert(601, "计算器".into());
        mock.classes.insert(601, "ApplicationFrameWindow".into());
        mock.children.insert(
            601,
            vec![(602, 77, "Windows.UI.Core.CoreWindow".into(), true)],
        );
        mock.images.insert(77, Err(5)); // ERROR_ACCESS_DENIED

        // Case 3: Win11 Settings where child PID returns ERROR_ACCESS_DENIED, Toolhelp32 succeeds!
        mock.pids.insert(603, 10);
        mock.titles.insert(603, "设置".into());
        mock.classes.insert(603, "ApplicationFrameWindow".into());
        mock.children.insert(
            603,
            vec![(604, 88, "Windows.UI.Input.InputSite.WindowClass".into(), false)],
        );
        mock.images.insert(88, Err(5));
        mock.snapshots.insert(88, "SystemSettings.exe".into());

        // Case 4: EVENT_SYSTEM_FOREGROUND arrives directly on child `CoreWindow` HWND!
        // `orig_pid` (99) is preserved before GA_ROOT walks up to ApplicationFrameWindow (pid 10).
        mock.roots.insert(606, 605);
        mock.pids.insert(605, 10);
        mock.pids.insert(606, 99);
        mock.titles.insert(605, "计算器".into());
        mock.classes.insert(605, "ApplicationFrameWindow".into());
        mock.images.insert(
            99,
            Ok(PathBuf::from("C:\\Program Files\\WindowsApps\\CalculatorApp.exe")),
        );

        let mut inspector = Win32WindowInspector::with_foreground_provider(mock, || Some(600));

        let s1 = inspector.inspect(600).unwrap();
        assert_eq!(s1.exe_basename, "systemsettings.exe");
        assert_eq!(s1.app_display_name, "Windows Settings");
        assert!(s1.uwp_unresolved);
        assert!(!s1.is_shell_chrome);

        let s2 = inspector.inspect(601).unwrap();
        assert_eq!(s2.exe_basename, "calculatorapp.exe");
        assert_eq!(s2.app_display_name, "Calculator");
        assert!(s2.uwp_unresolved);

        let s3 = inspector.inspect(603).unwrap();
        assert_eq!(s3.exe_basename, "systemsettings.exe");
        assert_eq!(s3.app_display_name, "Windows Settings");
        assert!(!s3.uwp_unresolved);
        assert_eq!(
            s3.resolution,
            ProcessResolution::ElevatedBasename("systemsettings.exe".into())
        );

        let s4 = inspector.inspect(606).unwrap();
        assert_eq!(s4.exe_basename, "calculatorapp.exe");
        assert_eq!(s4.app_display_name, "Calculator");
        assert_eq!(s4.pid, 99);
        assert!(!s4.uwp_unresolved);
    }

    #[test]
    fn filters_trace_self_windows_launchers_and_empty_explorer() {
        assert_eq!(curated_app_display_name("trace.exe"), Some("Trace"));
        assert_eq!(curated_app_display_name("gemini.exe"), Some("Gemini"));
        assert_eq!(curated_app_display_name("claude.exe"), Some("Claude"));
        assert_eq!(curated_app_display_name("chatgpt.exe"), Some("ChatGPT"));

        assert!(is_shell_chrome_window("TracePanelClass", "trace.exe"));
        assert!(is_shell_chrome_window("TraceCapsuleClass", "trace.exe"));
        assert!(is_shell_chrome_window("TracePanelWnd", "other.exe"));
        assert!(is_shell_chrome_window("HwndWrapper", "powertoys.powerlauncher.exe"));
        assert!(is_shell_chrome_window("HwndWrapper", "flow.launcher.exe"));
        assert!(is_shell_chrome_window("Chrome_WidgetWin_1", "utools.exe"));

        // Empty-title desktop/taskbar Explorer and Snipaste overlay are filtered;
        // real File Explorer windows with folder titles stay tracked!
        assert!(is_shell_chrome_with_title("CabinetWClass", "explorer.exe", ""));
        assert!(is_shell_chrome_with_title("CabinetWClass", "explorer.exe", "   "));
        assert!(!is_shell_chrome_with_title("CabinetWClass", "explorer.exe", "time-trace - 文件资源管理器"));
        assert!(is_shell_chrome_with_title("Qt5QWindowToolSaveBits", "snipaste.exe", ""));
    }
}
