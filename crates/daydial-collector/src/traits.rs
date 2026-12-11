//! Frozen mockable OS & collector trait boundaries (aligned with `docs/WIN32_SPEC.md` Section 7.1).
//! Enables 100% deterministic unit testing of debounce, UWP resolution, 3-signal AFK,
//! 49.7-day tick wraparound, and title/domain parsing without touching live desktop state.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local};
use daydial_core::model::{ActivitySegment, Category, LiveCapsuleState, LiveState};

pub type RawHwnd = isize;

/// Monotonic + wall clock abstraction for deterministic time control in tests.
pub trait Clock: Send + Sync {
    fn now_mono(&self) -> Duration;
    fn now_wall(&self) -> DateTime<Local>;
    fn tick_count_u32(&self) -> u32;
}

/// Resolution tier achieved for a window's owning process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessResolution {
    FullPath(PathBuf),
    ElevatedBasename(String),
    UnknownFallback,
}

/// Resolved Win32 window & process metadata (post-UWP unwrapping).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: RawHwnd,
    pub pid: u32,
    pub class_name: String,
    pub title: String,
    pub exe_basename: String, // lowercase, e.g. "code.exe"
    pub resolution: ProcessResolution,
    pub app_display_name: String,
    pub uwp_unresolved: bool,
    pub is_cloaked: bool,
    pub is_shell_chrome: bool,
}

/// Semantic identity key used by debounce/coalescing to avoid splitting on noisy title ticks.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ActivityKey {
    pub app_id: String,
    pub project: Option<String>,
    pub site: Option<String>,
    pub context_bucket: String,
}

/// Output of the zero-plugin title & app context extractor.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedContext {
    pub app_name: String,
    pub category_hint: Option<Category>,
    pub project: Option<String>,
    pub document: Option<String>,
    pub site: Option<String>,
    pub is_browser: bool,
    pub is_media_or_meeting: bool,
}

/// Low-level OS primitives mocked to unit-test UWP unwrapping & elevated Admin fallbacks.
pub trait ProcessInspector: Send {
    fn root_window(&self, hwnd: RawHwnd) -> RawHwnd;
    fn window_pid(&self, hwnd: RawHwnd) -> Option<u32>;
    fn window_title(&self, hwnd: RawHwnd) -> String;
    fn window_class(&self, hwnd: RawHwnd) -> String;
    fn is_cloaked(&self, hwnd: RawHwnd) -> bool;
    /// Returns `(child_hwnd, child_pid, class_name, is_visible)`.
    fn child_windows(&self, hwnd: RawHwnd) -> Vec<(RawHwnd, u32, String, bool)>;
    /// `Ok(full_path)` or `Err(win32_error_code)`.
    fn query_process_image(&self, pid: u32) -> Result<PathBuf, u32>;
    /// Toolhelp32 fallback for elevated / PPL processes.
    fn snapshot_pid_basename(&mut self, pid: u32) -> Option<String>;
    /// Cached `FileDescription` / `ProductName` from `version.dll`.
    fn file_description(&mut self, path: &Path) -> Option<String>;
}

/// High-level window inspector combining `ProcessInspector` + UWP unwrapping + display name cache.
pub trait WindowInspector: Send {
    fn foreground_hwnd(&self) -> Option<RawHwnd>;
    fn inspect(&mut self, hwnd: RawHwnd) -> Option<WindowInfo>;
}

/// Wrapper over `SHQueryUserNotificationState` (`QUNS_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationState {
    #[default]
    Normal,
    Busy,
    D3dFullscreen,
    PresentationMode,
    NotPresent,
}

impl NotificationState {
    pub const fn is_fullscreen_or_presenting(self) -> bool {
        matches!(self, Self::Busy | Self::D3dFullscreen | Self::PresentationMode)
    }
}

/// Input idle + lazy Signal C audio/fullscreen probes.
pub trait IdleProbe: Send {
    fn last_input_tick_u32(&self) -> Option<u32>;
    fn audio_peak(&mut self) -> Option<f32>;
    fn notification_state(&mut self) -> NotificationState;
}

/// Events delivered from `daydial-hook-pump`, `daydial-uia`, or host commands to `daydial-collector`.
#[derive(Debug, Clone)]
pub enum CollectorEvent {
    ForegroundChanged { hwnd: RawHwnd, at_mono: Duration },
    TitleChanged { hwnd: RawHwnd, at_mono: Duration },
    SessionLocked { at_mono: Duration },
    SessionUnlocked { at_mono: Duration },
    DisplayOff { at_mono: Duration },
    DisplayOn { at_mono: Duration },
    SystemSuspend { at_mono: Duration },
    SystemResume { at_mono: Duration },
    DomainEnriched { hwnd: RawHwnd, title_hash: u64, domain: String },
    ReloadConfig,
    ReloadRules,
    SetPaused(bool),
    FlushNow,
    /// Non-blocking sideband wakeup nudge emitted after recording a `CriticalEdge`
    /// in `OverflowTracker` so an `INFINITE`-waiting worker wakes without duplicating state.
    Wakeup,
    Shutdown,
}

/// Abstract event source driving the collector worker loop.
pub trait SessionEventSource {
    fn recv_timeout(&mut self, timeout: Option<Duration>) -> Option<CollectorEvent>;
}

/// Output sink notified whenever live state changes or a segment commits.
pub trait SegmentSink: Send {
    fn on_live_update(&mut self, live: &LiveState, capsule: &LiveCapsuleState);
    fn on_segment_commit(&mut self, seg: ActivitySegment);
    fn on_flush(&mut self);
}
