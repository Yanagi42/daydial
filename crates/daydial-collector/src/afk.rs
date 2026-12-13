//! Three-signal AFK / Lock / Media-Aware state machine with 49.7-day rollover-safe
//! `GetLastInputInfo` math, orthogonal WTS/Display/Suspend latches, context-gated WASAPI
//! peak metering (`eConsole` + `eCommunications` fallback), and exact backfill cutoffs.

use std::mem::size_of;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use daydial_core::model::{AfkState, CollectorConfig, SegmentState};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eCommunications, eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_E_DEVICE_INVALIDATED,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};

use crate::traits::{Clock, IdleProbe, NotificationState};

const CLOCK_JUMP_GAP_SECS: i64 = 120;
const AUDIO_NO_DEVICE_BACKOFF: Duration = Duration::from_secs(60);
const E_NOTFOUND_HRESULT: i32 = 0x8007_0490_u32 as i32;

/// 49.7-day rollover-safe unsigned 32-bit tick difference.
#[inline]
pub fn compute_idle_ms(now_tick_u32: u32, last_input_tick_u32: u32) -> u32 {
    now_tick_u32.wrapping_sub(last_input_tick_u32)
}

/// Concrete transition action emitted by `AfkMachine` for `engine.rs` to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfkAction {
    None,
    /// Signal A (Lock / DisplayOff / Suspend): immediately close active segment at `cutoff_unix_secs`.
    HardStop {
        cutoff_unix_secs: i64,
        away_state: SegmentState,
    },
    /// Signal B/C idle timeout: backfill-close active segment at `cutoff_unix_secs` (never bills idle tail).
    EnterIdle { cutoff_unix_secs: i64 },
    /// Entered passive media/meeting guard while input idle >= soft threshold.
    EnterPassiveMedia,
    /// Returned to active user input or unlocked session.
    ResumeActive {
        resume_unix_secs: i64,
        from_locked: bool,
    },
    /// Belt-and-suspenders watchdog detected sudden hibernate/sleep wall-clock jump > 120s.
    ClockJumpGap { cutoff_unix_secs: i64 },
}

/// Pure, deterministic 3-signal AFK / Lock / Media-Aware state machine.
#[derive(Debug, Clone)]
pub struct AfkMachine {
    cfg: CollectorConfig,
    state: AfkState,
    // Three orthogonal Signal A hard-stop latches (never collapsed!)
    session_locked: bool,
    display_off: bool,
    system_suspended: bool,
    // Timestamps for exact backfill cutoff & watchdog math
    last_confirmed_active_unix: Option<i64>,
    last_passive_unix: Option<i64>,
    passive_entered_mono: Option<Duration>,
    idle_entered_unix: Option<i64>,
    last_heartbeat_wall_unix: Option<i64>,
    last_heartbeat_mono: Option<Duration>,
    last_idle_secs: u32,
}

impl AfkMachine {
    pub fn new(cfg: CollectorConfig) -> Self {
        Self {
            cfg,
            state: AfkState::Active,
            session_locked: false,
            display_off: false,
            system_suspended: false,
            last_confirmed_active_unix: None,
            last_passive_unix: None,
            passive_entered_mono: None,
            idle_entered_unix: None,
            last_heartbeat_wall_unix: None,
            last_heartbeat_mono: None,
            last_idle_secs: 0,
        }
    }

    pub fn state(&self) -> AfkState {
        self.state
    }

    pub fn config(&self) -> &CollectorConfig {
        &self.cfg
    }

    pub fn update_config(&mut self, cfg: CollectorConfig) {
        self.cfg = cfg;
    }

    pub fn is_hard_stopped(&self) -> bool {
        self.session_locked || self.display_off || self.system_suspended
    }

    pub fn last_idle_secs(&self) -> u32 {
        self.last_idle_secs
    }

    /// Marks user activity observed (e.g. a real foreground/title change while unlocked).
    pub fn note_activity(&mut self, now_unix: i64, now_mono: Duration) {
        self.last_heartbeat_wall_unix = Some(now_unix);
        self.last_heartbeat_mono = Some(now_mono);
        if !self.is_hard_stopped() {
            self.last_confirmed_active_unix = Some(now_unix);
            self.last_idle_secs = 0;
        }
    }

    // ------------------------------------------------------------------------
    // Signal A: Hard-Stop Event Handlers (Orthogonal Latches)
    // ------------------------------------------------------------------------

    pub fn on_session_locked(
        &mut self,
        now_unix: i64,
        idle_secs: u32,
        seg_start_unix: Option<i64>,
    ) -> AfkAction {
        let was_stopped = self.is_hard_stopped();
        self.session_locked = true;
        self.transition_hard_stop(was_stopped, now_unix, idle_secs, seg_start_unix, SegmentState::Locked)
    }

    pub fn on_session_unlocked(&mut self, now_unix: i64) -> AfkAction {
        self.session_locked = false;
        self.maybe_resume_from_hard_stop(now_unix)
    }

    pub fn on_display_off(
        &mut self,
        now_unix: i64,
        idle_secs: u32,
        seg_start_unix: Option<i64>,
    ) -> AfkAction {
        let was_stopped = self.is_hard_stopped();
        self.display_off = true;
        self.transition_hard_stop(was_stopped, now_unix, idle_secs, seg_start_unix, SegmentState::Locked)
    }

    pub fn on_display_on(&mut self, now_unix: i64) -> AfkAction {
        self.display_off = false;
        self.maybe_resume_from_hard_stop(now_unix)
    }

    pub fn on_system_suspend(
        &mut self,
        now_unix: i64,
        idle_secs: u32,
        seg_start_unix: Option<i64>,
    ) -> AfkAction {
        let was_stopped = self.is_hard_stopped();
        self.system_suspended = true;
        self.transition_hard_stop(was_stopped, now_unix, idle_secs, seg_start_unix, SegmentState::Sleep)
    }

    pub fn on_system_resume(&mut self, now_unix: i64) -> AfkAction {
        self.system_suspended = false;
        // CRITICAL: Never resume if `session_locked` or `display_off` is still latched!
        // Blocks 3 AM Windows Update wakeups on a locked machine from counting 0 -> N seconds.
        self.maybe_resume_from_hard_stop(now_unix)
    }

    fn transition_hard_stop(
        &mut self,
        was_stopped: bool,
        now_unix: i64,
        idle_secs: u32,
        seg_start_unix: Option<i64>,
        away_state: SegmentState,
    ) -> AfkAction {
        let prev_state = self.state;
        self.state = AfkState::Locked;
        self.last_heartbeat_wall_unix = Some(now_unix);
        self.last_heartbeat_mono = None;
        self.passive_entered_mono = None;
        self.last_passive_unix = None;

        if was_stopped || prev_state == AfkState::Idle {
            return AfkAction::None;
        }

        // Exact backfill rule on hard stop:
        // - If user was actively typing (< soft threshold) or watching PassiveMedia: cut at `now_unix`.
        // - If user had already walked away (>= soft threshold) and Windows auto-locked: backfill to `last_input_at`.
        let raw_cutoff = if prev_state == AfkState::PassiveMedia
            || idle_secs < self.cfg.idle_soft_secs
        {
            now_unix
        } else {
            now_unix.saturating_sub(idle_secs as i64)
        };
        let cutoff = clamp_cutoff(raw_cutoff, seg_start_unix, now_unix);
        AfkAction::HardStop {
            cutoff_unix_secs: cutoff,
            away_state,
        }
    }

    fn maybe_resume_from_hard_stop(&mut self, now_unix: i64) -> AfkAction {
        self.last_heartbeat_wall_unix = Some(now_unix);
        self.last_heartbeat_mono = None;
        if self.is_hard_stopped() {
            // Another latch is still active (e.g. system resumed while still locked) -> stay Locked.
            self.state = AfkState::Locked;
            return AfkAction::None;
        }
        if self.state == AfkState::Locked {
            self.state = AfkState::Active;
            self.last_confirmed_active_unix = Some(now_unix);
            self.idle_entered_unix = None;
            self.last_idle_secs = 0;
            return AfkAction::ResumeActive {
                resume_unix_secs: now_unix,
                from_locked: true,
            };
        }
        AfkAction::None
    }

    // ------------------------------------------------------------------------
    // Signal B + C Evaluation (Zero Signal C calls when idle < soft or Locked!)
    // ------------------------------------------------------------------------

    pub fn evaluate<C: Clock, I: IdleProbe>(
        &mut self,
        clock: &C,
        probe: &mut I,
        current_is_media_or_meeting: bool,
        seg_start_unix: Option<i64>,
    ) -> AfkAction {
        let now_unix = clock.now_wall().timestamp();
        let now_mono = clock.now_mono();

        // 1. Hard-stopped latch: 0 probes, 0 audio/QUNS calls!
        if self.is_hard_stopped() {
            self.state = AfkState::Locked;
            self.last_heartbeat_wall_unix = Some(now_unix);
            self.last_heartbeat_mono = Some(now_mono);
            return AfkAction::None;
        }

        // 2. Signal B: 49.7-day rollover-safe GetLastInputInfo
        let idle_ms = match probe.last_input_tick_u32() {
            Some(last_tick) => compute_idle_ms(clock.tick_count_u32(), last_tick),
            None => 0,
        };
        let idle_secs = idle_ms / 1000;
        self.last_idle_secs = idle_secs;
        let last_input_unix = now_unix.saturating_sub(idle_secs as i64);

        // 3. Belt-and-suspenders clock-jump / silent-hibernate watchdog:
        // Triggers ONLY on true wall-vs-monotonic drift (> 60s) OR silent S0ix wakeup where
        // heartbeats stopped > 120s while input looks recent (< idle_timeout_secs).
        if let Some(prev_wall) = self.last_heartbeat_wall_unix {
            let wall_gap = now_unix.saturating_sub(prev_wall);
            let mono_gap = self
                .last_heartbeat_mono
                .map(|pm| now_mono.saturating_sub(pm).as_secs() as i64)
                .unwrap_or(wall_gap);
            let wall_mono_drift = (wall_gap - mono_gap).abs();
            let timeout_secs = self.cfg.idle_timeout_secs.max(self.cfg.idle_soft_secs);
            if wall_gap > CLOCK_JUMP_GAP_SECS
                && (wall_mono_drift > 60 || idle_secs < timeout_secs)
                && matches!(self.state, AfkState::Active | AfkState::PassiveMedia)
            {
                let cutoff_raw = self.last_confirmed_active_unix.unwrap_or(prev_wall);
                let cutoff = clamp_cutoff(cutoff_raw, seg_start_unix, now_unix);
                self.last_heartbeat_wall_unix = Some(now_unix);
                self.last_heartbeat_mono = Some(now_mono);
                self.last_confirmed_active_unix = Some(now_unix);
                self.last_passive_unix = None;
                self.passive_entered_mono = None;
                self.state = AfkState::Active;
                return AfkAction::ClockJumpGap {
                    cutoff_unix_secs: cutoff,
                };
            }
        }
        self.last_heartbeat_wall_unix = Some(now_unix);
        self.last_heartbeat_mono = Some(now_mono);

        // 4. Below soft threshold (< 60s): NEVER invoke Signal C (0% overhead!)
        if idle_secs < self.cfg.idle_soft_secs {
            self.last_confirmed_active_unix = Some(now_unix);
            self.last_passive_unix = None;
            self.passive_entered_mono = None;

            if self.state == AfkState::Idle {
                let resume_ts = self
                    .idle_entered_unix
                    .map(|entered| last_input_unix.clamp(entered, now_unix))
                    .unwrap_or(now_unix);
                self.idle_entered_unix = None;
                self.state = AfkState::Active;
                return AfkAction::ResumeActive {
                    resume_unix_secs: resume_ts,
                    from_locked: false,
                };
            }
            if self.state == AfkState::PassiveMedia {
                self.state = AfkState::Active;
                return AfkAction::ResumeActive {
                    resume_unix_secs: now_unix,
                    from_locked: false,
                };
            }
            return AfkAction::None;
        }

        // If already Idle, wait until fresh input (`idle_secs < 5` handled above since soft >= 60s)
        if self.state == AfkState::Idle {
            return AfkAction::None;
        }

        // 5. Signal C: Context-gated WASAPI + QUNS passive media/meeting guard
        // Anti-background-music & multi-monitor QUNS_BUSY policy:
        // Only a media/meeting foreground window (`current_is_media_or_meeting == true`) may enter
        // `PassiveMedia`. Background audio or secondary-monitor fullscreen (`QUNS_BUSY`) while
        // focused on a terminal/IDE/browser doc MUST NEVER downgrade active work into `PassiveMedia`.
        if self.cfg.media_afk_guard && current_is_media_or_meeting {
            let within_cap = match self.passive_entered_mono {
                Some(entered) => {
                    now_mono.saturating_sub(entered).as_secs()
                        < self.cfg.max_passive_media_secs as u64
                }
                None => true,
            };

            if within_cap {
                let peak = probe.audio_peak().unwrap_or(0.0);
                let audio_active = peak > self.cfg.audio_peak_threshold;
                let notif = probe.notification_state();
                let fs_or_pres = notif.is_fullscreen_or_presenting();

                let passive_ok =
                    audio_active || (fs_or_pres && notif == NotificationState::PresentationMode);

                if passive_ok {
                    self.last_passive_unix = Some(now_unix);
                    self.last_confirmed_active_unix = Some(now_unix);
                    if self.state != AfkState::PassiveMedia {
                        self.state = AfkState::PassiveMedia;
                        self.passive_entered_mono = Some(now_mono);
                        return AfkAction::EnterPassiveMedia;
                    }
                    return AfkAction::None;
                }
            }
        }

        // 6. Idle timeout reached? Compute exact backfill cutoff!
        let timeout_secs = self.cfg.idle_timeout_secs.max(self.cfg.idle_soft_secs);
        if self.state == AfkState::PassiveMedia {
            let lp = self.last_passive_unix.unwrap_or(last_input_unix);
            let silent_secs = now_unix.saturating_sub(lp).max(0) as u32;
            let cap_exceeded = self
                .passive_entered_mono
                .is_some_and(|e| now_mono.saturating_sub(e).as_secs() >= self.cfg.max_passive_media_secs as u64);
            if silent_secs >= timeout_secs || cap_exceeded {
                let cutoff = clamp_cutoff(lp, seg_start_unix, now_unix);
                self.state = AfkState::Idle;
                self.idle_entered_unix = Some(now_unix);
                self.last_passive_unix = None;
                self.passive_entered_mono = None;
                return AfkAction::EnterIdle {
                    cutoff_unix_secs: cutoff,
                };
            }
            return AfkAction::None;
        }

        // Active -> Idle
        if idle_secs >= timeout_secs {
            let cutoff = clamp_cutoff(last_input_unix, seg_start_unix, now_unix);
            self.state = AfkState::Idle;
            self.idle_entered_unix = Some(now_unix);
            return AfkAction::EnterIdle {
                cutoff_unix_secs: cutoff,
            };
        }

        AfkAction::None
    }

    /// Adaptive worker sleep duration: `None` means `INFINITE` wait (0.0% CPU overnight when locked).
    pub fn next_poll_interval(&self) -> Option<Duration> {
        if self.is_hard_stopped() || self.state == AfkState::Locked {
            return None;
        }
        match self.state {
            AfkState::Locked => None,
            AfkState::Idle => Some(Duration::from_secs(5)),
            AfkState::PassiveMedia => Some(Duration::from_secs(15)),
            AfkState::Active => {
                if self.last_idle_secs < self.cfg.idle_soft_secs {
                    let rem = self.cfg.idle_soft_secs.saturating_sub(self.last_idle_secs);
                    Some(Duration::from_secs(rem.clamp(5, 30) as u64))
                } else {
                    let rem = self
                        .cfg
                        .idle_timeout_secs
                        .saturating_sub(self.last_idle_secs);
                    Some(Duration::from_secs(rem.clamp(5, 15) as u64))
                }
            }
        }
    }
}

#[inline]
fn clamp_cutoff(raw: i64, seg_start: Option<i64>, now_unix: i64) -> i64 {
    let lo = seg_start.unwrap_or(raw).min(now_unix);
    raw.clamp(lo, now_unix)
}

// ============================================================================
// Real Win32 `OsClock` and Lazy COM `OsIdleProbe`
// ============================================================================

pub struct OsClock {
    epoch: Instant,
}

impl OsClock {
    pub fn new(epoch: Instant) -> Self {
        Self { epoch }
    }
}

impl Default for OsClock {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

impl Clock for OsClock {
    fn now_mono(&self) -> Duration {
        self.epoch.elapsed()
    }

    fn now_wall(&self) -> DateTime<Local> {
        Local::now()
    }

    fn tick_count_u32(&self) -> u32 {
        unsafe { GetTickCount() }
    }
}

struct WasapiCache {
    _enumerator: IMMDeviceEnumerator,
    console_meter: Option<IAudioMeterInformation>,
    comms_meter: Option<IAudioMeterInformation>,
}

// SAFETY: `WasapiCache` is only populated after `CoInitializeEx(None, COINIT_MULTITHREADED)`
// (COM MTA free-threaded interfaces) and is owned exclusively by a single collector worker thread.
unsafe impl Send for WasapiCache {}

/// Real Win32 `IdleProbe` with lazy COM MTA initialization (0 COM overhead while active!).
#[derive(Default)]
pub struct OsIdleProbe {
    com_initialized: bool,
    wasapi: Option<WasapiCache>,
    no_device_until: Option<Instant>,
}

impl OsIdleProbe {
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_com(&mut self) -> bool {
        if self.com_initialized {
            return true;
        }
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            // S_OK (0) or S_FALSE (1) mean we must pair with CoUninitialize;
            // RPC_E_CHANGED_MODE (0x80010106) means COM is already initialized on this thread.
            if hr.is_ok() {
                self.com_initialized = true;
                true
            } else {
                hr.0 == 0x8001_0106_u32 as i32
            }
        }
    }

    fn ensure_wasapi(&mut self) -> Option<&mut WasapiCache> {
        if let Some(until) = self.no_device_until {
            if Instant::now() < until {
                return None;
            }
            self.no_device_until = None;
        }
        if !self.ensure_com() {
            return None;
        }
        if self.wasapi.is_none() {
            let enumerator: IMMDeviceEnumerator =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()? };
            let console_meter = acquire_meter(&enumerator, eConsole);
            let comms_meter = acquire_meter(&enumerator, eCommunications);
            if console_meter.is_none() && comms_meter.is_none() {
                self.no_device_until = Some(Instant::now() + AUDIO_NO_DEVICE_BACKOFF);
                return None;
            }
            self.wasapi = Some(WasapiCache {
                _enumerator: enumerator,
                console_meter,
                comms_meter,
            });
        }
        self.wasapi.as_mut()
    }

    fn probe_peak_once(&mut self) -> Result<f32, i32> {
        let Some(cache) = self.ensure_wasapi() else {
            return Ok(0.0);
        };
        let mut best = 0.0f32;
        if let Some(meter) = &cache.console_meter {
            match unsafe { meter.GetPeakValue() } {
                Ok(v) => best = best.max(v),
                Err(e) => return Err(e.code().0),
            }
        }
        // Bluetooth headset call audio fallback (`eCommunications` role)
        if best <= 0.001 {
            if let Some(meter) = &cache.comms_meter {
                match unsafe { meter.GetPeakValue() } {
                    Ok(v) => best = best.max(v),
                    Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED => return Err(e.code().0),
                    Err(_) => {}
                }
            }
        }
        Ok(best)
    }
}

fn acquire_meter(
    enumerator: &IMMDeviceEnumerator,
    role: windows::Win32::Media::Audio::ERole,
) -> Option<IAudioMeterInformation> {
    unsafe {
        let dev = enumerator.GetDefaultAudioEndpoint(eRender, role).ok()?;
        dev.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok()
    }
}

impl Drop for OsIdleProbe {
    fn drop(&mut self) {
        // Drop COM interfaces strictly BEFORE calling CoUninitialize!
        self.wasapi = None;
        if self.com_initialized {
            unsafe {
                CoUninitialize();
            }
            self.com_initialized = false;
        }
    }
}

impl IdleProbe for OsIdleProbe {
    fn last_input_tick_u32(&self) -> Option<u32> {
        let mut lii = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if unsafe { GetLastInputInfo(&mut lii).as_bool() } {
            Some(lii.dwTime)
        } else {
            None
        }
    }

    fn audio_peak(&mut self) -> Option<f32> {
        match self.probe_peak_once() {
            Ok(v) => Some(v),
            Err(code) => {
                // Device hot-swap / unplug: invalidate cache and retry once.
                self.wasapi = None;
                if code == E_NOTFOUND_HRESULT {
                    self.no_device_until = Some(Instant::now() + AUDIO_NO_DEVICE_BACKOFF);
                    return Some(0.0);
                }
                match self.probe_peak_once() {
                    Ok(v) => Some(v),
                    Err(_) => {
                        self.wasapi = None;
                        self.no_device_until = Some(Instant::now() + AUDIO_NO_DEVICE_BACKOFF);
                        None
                    }
                }
            }
        }
    }

    fn notification_state(&mut self) -> NotificationState {
        match unsafe { SHQueryUserNotificationState() } {
            Ok(s) if s == QUNS_BUSY => NotificationState::Busy,
            Ok(s) if s == QUNS_RUNNING_D3D_FULL_SCREEN => NotificationState::D3dFullscreen,
            Ok(s) if s == QUNS_PRESENTATION_MODE => NotificationState::PresentationMode,
            Ok(s) if s == QUNS_NOT_PRESENT => NotificationState::NotPresent,
            _ => NotificationState::Normal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    struct FakeClock {
        mono_ms: u64,
        wall_unix: i64,
        tick_u32: u32,
    }

    impl FakeClock {
        fn new(wall_unix: i64, tick_u32: u32) -> Self {
            Self {
                mono_ms: 0,
                wall_unix,
                tick_u32,
            }
        }
        fn advance_secs(&mut self, secs: u64) {
            self.mono_ms += secs * 1000;
            self.wall_unix += secs as i64;
            self.tick_u32 = self.tick_u32.wrapping_add((secs * 1000) as u32);
        }
    }

    impl Clock for FakeClock {
        fn now_mono(&self) -> Duration {
            Duration::from_millis(self.mono_ms)
        }
        fn now_wall(&self) -> DateTime<Local> {
            Local.timestamp_opt(self.wall_unix, 0).single().unwrap()
        }
        fn tick_count_u32(&self) -> u32 {
            self.tick_u32
        }
    }

    struct FakeProbe {
        last_input_tick: u32,
        peak: f32,
        notif: NotificationState,
        audio_calls: usize,
        notif_calls: usize,
    }

    impl FakeProbe {
        fn new(last_input_tick: u32) -> Self {
            Self {
                last_input_tick,
                peak: 0.0,
                notif: NotificationState::Normal,
                audio_calls: 0,
                notif_calls: 0,
            }
        }
    }

    impl IdleProbe for FakeProbe {
        fn last_input_tick_u32(&self) -> Option<u32> {
            Some(self.last_input_tick)
        }
        fn audio_peak(&mut self) -> Option<f32> {
            self.audio_calls += 1;
            Some(self.peak)
        }
        fn notification_state(&mut self) -> NotificationState {
            self.notif_calls += 1;
            self.notif
        }
    }

    #[test]
    fn tick_count_49_7_day_wraparound_math() {
        assert_eq!(compute_idle_ms(0x0000_0500, 0xFFFF_F000), 0x1500);
        assert_eq!(compute_idle_ms(0x0000_0000, 0xFFFF_FFFF), 1);
        assert_eq!(compute_idle_ms(5000, 5000), 0);
    }

    #[test]
    fn active_to_idle_backfills_cutoff_and_skips_signal_c_below_soft() {
        let cfg = CollectorConfig::default(); // soft=60, timeout=300
        let mut afk = AfkMachine::new(cfg);
        let mut clock = FakeClock::new(1_700_000_000, 0xFFFF_F000);
        let mut probe = FakeProbe::new(0xFFFF_F000);

        // At idle = 30s (< 60s): Signal C MUST NOT be called!
        clock.advance_secs(30);
        assert_eq!(afk.evaluate(&clock, &mut probe, false, Some(1_699_999_900)), AfkAction::None);
        assert_eq!(probe.audio_calls, 0);
        assert_eq!(probe.notif_calls, 0);

        // At idle = 300s (across 32-bit tick wraparound!): enters Idle with cutoff backfilled to t0!
        clock.advance_secs(270);
        assert_eq!(
            afk.evaluate(&clock, &mut probe, false, Some(1_699_999_900)),
            AfkAction::EnterIdle {
                cutoff_unix_secs: 1_700_000_000
            }
        );
        assert_eq!(afk.state(), AfkState::Idle);
    }

    #[test]
    fn passive_media_tracks_video_then_cuts_at_last_passive_at() {
        let cfg = CollectorConfig::default();
        let mut afk = AfkMachine::new(cfg);
        let mut clock = FakeClock::new(1_700_000_000, 10_000);
        let mut probe = FakeProbe::new(10_000);
        probe.peak = 0.25;

        // Watch Bilibili for 45 minutes without moving mouse
        clock.advance_secs(60);
        assert_eq!(
            afk.evaluate(&clock, &mut probe, true, Some(1_700_000_000)),
            AfkAction::EnterPassiveMedia
        );
        for _ in 0..44 {
            clock.advance_secs(60);
            assert_eq!(afk.evaluate(&clock, &mut probe, true, Some(1_700_000_000)), AfkAction::None);
        }
        let video_end_ts = clock.wall_unix;

        // Video finishes -> audio drops to 0 -> 300s later enters Idle cutting at `video_end_ts`!
        probe.peak = 0.0;
        for _ in 0..4 {
            clock.advance_secs(60);
            assert_eq!(afk.evaluate(&clock, &mut probe, true, Some(1_700_000_000)), AfkAction::None);
        }
        clock.advance_secs(60);
        assert_eq!(
            afk.evaluate(&clock, &mut probe, true, Some(1_700_000_000)),
            AfkAction::EnterIdle {
                cutoff_unix_secs: video_end_ts
            }
        );
    }

    #[test]
    fn background_music_on_vscode_does_not_prevent_afk() {
        let cfg = CollectorConfig::default();
        let mut afk = AfkMachine::new(cfg);
        let mut clock = FakeClock::new(1_700_000_000, 10_000);
        let mut probe = FakeProbe::new(10_000);
        probe.peak = 0.35; // Spotify playing in background, VS Code foreground (`is_media_or_meeting = false`)

        clock.advance_secs(60);
        assert_eq!(afk.evaluate(&clock, &mut probe, false, Some(1_700_000_000)), AfkAction::None);
        assert_eq!(afk.state(), AfkState::Active);

        clock.advance_secs(240);
        assert_eq!(
            afk.evaluate(&clock, &mut probe, false, Some(1_700_000_000)),
            AfkAction::EnterIdle {
                cutoff_unix_secs: 1_700_000_000
            }
        );
    }

    #[test]
    fn orthogonal_latches_block_3am_windows_update_resume_while_locked() {
        let mut afk = AfkMachine::new(CollectorConfig::default());
        let clock = FakeClock::new(1_700_010_000, 50_000);
        let mut probe = FakeProbe::new(50_000);

        // User locks screen at 23:00
        assert_eq!(
            afk.on_session_locked(1_700_000_000, 2, Some(1_699_999_000)),
            AfkAction::HardStop {
                cutoff_unix_secs: 1_700_000_000,
                away_state: SegmentState::Locked,
            }
        );
        // Monitor turns off & system suspends
        assert_eq!(afk.on_display_off(1_700_000_060, 62, None), AfkAction::None);
        assert_eq!(afk.on_system_suspend(1_700_000_120, 122, None), AfkAction::None);
        assert_eq!(afk.next_poll_interval(), None); // INFINITE wait -> 0% CPU overnight

        // 3 AM Windows Update wakes PC (`PBT_APMRESUMEAUTOMATIC`), screen still locked!
        assert_eq!(afk.on_system_resume(1_700_010_000), AfkAction::None);
        assert_eq!(afk.state(), AfkState::Locked);
        assert_eq!(afk.evaluate(&clock, &mut probe, false, None), AfkAction::None);
        assert_eq!(probe.audio_calls, 0);

        // Morning: display turns on -> still locked
        assert_eq!(afk.on_display_on(1_700_030_000), AfkAction::None);
        assert_eq!(afk.state(), AfkState::Locked);

        // Morning: user unlocks -> resumes Active!
        assert_eq!(
            afk.on_session_unlocked(1_700_030_005),
            AfkAction::ResumeActive {
                resume_unix_secs: 1_700_030_005,
                from_locked: true,
            }
        );
        assert_eq!(afk.state(), AfkState::Active);
    }

    #[test]
    fn clock_jump_watchdog_caps_silent_hibernate_gap() {
        let mut afk = AfkMachine::new(CollectorConfig::default());
        let mut clock = FakeClock::new(1_700_000_000, 10_000);
        let mut probe = FakeProbe::new(10_000);

        assert_eq!(afk.evaluate(&clock, &mut probe, false, Some(1_699_999_500)), AfkAction::None);

        // Sudden 3-hour silent hibernate (no PBT_APMSUSPEND fired)
        clock.wall_unix += 10_800;
        probe.last_input_tick = clock.tick_u32;
        assert_eq!(
            afk.evaluate(&clock, &mut probe, false, Some(1_699_999_500)),
            AfkAction::ClockJumpGap {
                cutoff_unix_secs: 1_700_000_000
            }
        );
    }

    #[test]
    fn non_media_foreground_with_audio_and_quns_busy_never_enters_passive_media() {
        for notif in [
            NotificationState::Busy,
            NotificationState::D3dFullscreen,
            NotificationState::PresentationMode,
        ] {
            let cfg = CollectorConfig::default(); // soft=60, timeout=300
            let mut afk = AfkMachine::new(cfg);
            let mut clock = FakeClock::new(1_700_000_000, 10_000);
            let mut probe = FakeProbe::new(10_000);
            probe.peak = 0.45;
            probe.notif = notif;

            // Terminal/IDE foreground (`current_is_media_or_meeting = false`) waiting 90s while
            // background video plays on another display (`QUNS_BUSY` + audio) -> MUST stay Active!
            clock.advance_secs(90);
            assert_eq!(
                afk.evaluate(&clock, &mut probe, false, Some(1_700_000_000)),
                AfkAction::None,
                "notif={notif:?} must not trigger EnterPassiveMedia for non-media foreground"
            );
            assert_eq!(afk.state(), AfkState::Active);

            // Reaching idle timeout transitions cleanly to Idle backfilled to last input
            clock.advance_secs(210);
            assert_eq!(
                afk.evaluate(&clock, &mut probe, false, Some(1_700_000_000)),
                AfkAction::EnterIdle {
                    cutoff_unix_secs: 1_700_000_000
                }
            );
            assert_eq!(afk.state(), AfkState::Idle);
        }
    }
}
