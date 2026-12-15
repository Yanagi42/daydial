//! Collector engine orchestrator tying `daydial-hook-pump`, `daydial-collector`,
//! optional `daydial-uia`, UWP unwrapping, 3-signal AFK, zero-plugin title parsing,
//! 1.5s debounce / 5s anti-starvation / midnight split, and `daydial-core::storage` together.

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, NaiveDate, TimeZone, Timelike};
use daydial_core::analytics::LiveMetricsTracker;
use daydial_core::continuity::ContinuitySignature;
use daydial_core::merger::local_day_start_unix;
use daydial_core::model::{
    ActivitySegment, AfkState, AppConfig, AppPathDict, AppPathDictEntry, CapsuleStatus, Category,
    DomainSource, LiveCapsuleState, LiveState, PathId, RulesConfig, SegmentState,
};
use daydial_core::rules::{normalize_win_path_key, PathIndex, RuleEngine, SegmentClassification};
use daydial_core::storage::{
    canonicalize_local_exe_path, clip_segment_against_purge_records, is_uwp_host_exe_path,
    resolve_rule_path_aliases, DataDir, DataStore, PurgeRecord, PurgeTarget,
};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};

use crate::afk::{AfkAction, AfkMachine, OsClock, OsIdleProbe};
use crate::hook::{dispatch_collector_event, HookPumpHandle, OverflowTracker};
use crate::title::{
    build_activity_key, clean_title, fnv1a_64, is_terminal_exe, parse_window_context_cleaned,
    terminal_context_bucket,
};
use crate::traits::{
    ActivityKey, Clock, CollectorEvent, IdleProbe, ParsedContext, ProcessResolution, RawHwnd,
    SegmentSink, SessionEventSource, WindowInfo, WindowInspector,
};
use crate::uia::UiaReaderHandle;
use crate::uwp::Win32WindowInspector;

const CHANNEL_CAPACITY: usize = 256;
const RETROACTIVE_UIA_WINDOW_SECS: i64 = 5;
const UWP_FOLLOWUP_FIRST_MS: u64 = 300;
const UWP_FOLLOWUP_SECOND_MS: u64 = 1200;
const RECORDED_APP_PATHS_CAP: usize = 512;

/// Launch options passed by `daydial-app::daemon_host` when starting the collector service.
#[derive(Debug, Clone)]
pub struct CollectorOptions {
    pub data_dir: DataDir,
    pub config: AppConfig,
    pub rules: RulesConfig,
    /// Resident capsule HWND to notify via `PostMessageW` when `LiveCapsuleState` updates.
    pub notify_hwnd: Option<RawHwnd>,
    /// Custom `WM_APP_COLLECTOR_EVENT` message ID for UI wakeup.
    pub notify_msg: u32,
    /// Optional `WM_APP_DATA_UPDATED` message ID forwarded to `DayDialPanelClass`.
    pub panel_data_msg: u32,
}

// ============================================================================
// Pure, Headless-Testable `CollectorEngine`
// ============================================================================

#[derive(Debug, Clone)]
struct ActiveTrack {
    key: ActivityKey,
    hwnd: RawHwnd,
    title_hash: u64,
    start_unix: i64,
    last_seen_mono: Duration,
    segment: ActivitySegment,
    classified: SegmentClassification,
    is_browser: bool,
    is_media_or_meeting: bool,
    uwp_unresolved: bool,
    uia_probed: bool,
    uia_stable_since_mono: Duration,
    last_checkpoint_mono: Duration,
}

#[derive(Debug, Clone)]
struct PendingCandidate {
    key: ActivityKey,
    hwnd: RawHwnd,
    title_hash: u64,
    path_id: Option<PathId>,
    info: WindowInfo,
    ctx: ParsedContext,
    cleaned_title: String,
    first_seen_mono: Duration,
    candidate_start_unix: i64,
    deadline_mono: Duration,
}

#[derive(Debug, Clone)]
struct RecentCommit {
    hwnd: RawHwnd,
    title_hash: u64,
    committed_at_unix: i64,
    segment: ActivitySegment,
}

/// Platform-independent collector core driving debounce, UWP splash re-inspect,
/// 3-signal AFK, midnight splits, opt-in UIA dwell, and live state projection.
pub struct CollectorEngine {
    config: AppConfig,
    rules: RuleEngine,
    afk: AfkMachine,
    paused: bool,
    /// Optional monotonic deadline for timed pause (`None` = indefinite pause when `paused == true`).
    paused_until_mono: Option<Duration>,
    active: Option<ActiveTrack>,
    pending: Option<PendingCandidate>,
    recent_commit: Option<RecentCommit>,
    today_date: NaiveDate,
    today_date_str: String,
    today_committed: Vec<ActivitySegment>,
    metrics_tracker: LiveMetricsTracker,
    focus_streak_start_unix: Option<i64>,
    focus_streak_group_mask: u32,
    distraction_streak_start_unix: Option<i64>,
    continuous_screen_start_unix: Option<i64>,
    last_live_push_mono: Option<Duration>,
    /// Active away span `(start_unix, Idle | Locked | Sleep)` recorded on AFK/Lock/DisplayOff
    /// and committed as a midnight-split `__system__` segment upon resume or shutdown.
    away_span: Option<(i64, SegmentState)>,
    /// Most recent substantial away span (`[5m, 8h]`) on `today_date` exposed for an optional,
    /// non-intrusive offline-activity backfill prompt (auto-expires 30m after return).
    recent_away_span: Option<(i64, i64)>,
    /// One-shot follow-up re-inspection timestamps (`+300ms`, `+1200ms`) for UWP splash
    /// attachment and Start Menu / shell handoff recovery (empty in steady state -> 0% CPU).
    followup_checks: Vec<Duration>,
    /// Last HWND returned by `inspector.foreground_hwnd()` for zero-cost drift detection.
    last_polled_fg_hwnd: Option<RawHwnd>,
    /// Deferred switch timestamp when `update_rules` drops a pending candidate that just became
    /// ignored while a prior `active` segment is still open (closed on next `Reload*` / `tick`).
    pending_ignored_close_unix: Option<i64>,
    /// Bounded cache mapping lowercase `exe_basename` -> last recorded full executable path
    /// in `cache/app_paths.json` (detects auto-updater path changes like `app-1.26.0` -> `app-1.27.4`
    /// while performing zero disk I/O when the path is unchanged).
    recorded_app_paths: HashMap<String, String>,
    app_path_recorder: Option<Box<dyn FnMut(&str, &str) + Send>>,
    path_dict: AppPathDict,
    known_path_ids: HashMap<(String, String), PathId>,
    path_dict_persister:
        Option<Box<dyn FnMut(&str, &str) -> io::Result<Option<(PathId, AppPathDictEntry)>> + Send>>,
    uia_trigger: Option<Box<dyn FnMut(RawHwnd, u64, String) + Send>>,
}

impl CollectorEngine {
    pub fn new(config: AppConfig, rules: RulesConfig, today: NaiveDate) -> Self {
        let afk = AfkMachine::new(config.collector.clone());
        let today_date_str = format!("{:04}-{:02}-{:02}", today.year(), today.month(), today.day());
        let aliases = resolve_rule_path_aliases(&rules);
        let rule_engine = RuleEngine::from_config_with_paths(rules, PathIndex::default(), aliases);
        Self {
            config,
            rules: rule_engine,
            afk,
            paused: false,
            paused_until_mono: None,
            active: None,
            pending: None,
            recent_commit: None,
            today_date: today,
            today_date_str,
            today_committed: Vec::new(),
            metrics_tracker: LiveMetricsTracker::new(),
            focus_streak_start_unix: None,
            focus_streak_group_mask: 0,
            distraction_streak_start_unix: None,
            continuous_screen_start_unix: None,
            last_live_push_mono: None,
            away_span: None,
            recent_away_span: None,
            followup_checks: Vec::new(),
            last_polled_fg_hwnd: None,
            pending_ignored_close_unix: None,
            recorded_app_paths: HashMap::new(),
            app_path_recorder: None,
            path_dict: AppPathDict::default(),
            known_path_ids: HashMap::new(),
            path_dict_persister: None,
            uia_trigger: None,
        }
    }

    /// Pre-seeds the salted executable path dictionary (`cache/app_path_dict.json`) plus legacy
    /// `cache/app_paths.json` entries so steady-state classification resolves `PathId` and
    /// unambiguous 1:1 legacy fallbacks in O(1) memory with zero syscalls and zero disk I/O.
    pub fn seed_app_path_dict(
        &mut self,
        dict: AppPathDict,
        legacy_app_paths: &BTreeMap<String, String>,
    ) {
        self.path_dict = dict;
        self.known_path_ids.clear();
        for (&pid, entry) in &self.path_dict.entries {
            let exe_key = entry.exe.trim().to_ascii_lowercase();
            let norm_key = normalize_win_path_key(&entry.path);
            if !exe_key.is_empty() && !norm_key.is_empty() {
                self.known_path_ids.insert((exe_key, norm_key), pid);
            }
        }
        let idx = PathIndex::from_dict_and_legacy(&self.path_dict, legacy_app_paths);
        self.rules.set_path_index(idx);
        if !self.today_committed.is_empty() {
            self.metrics_tracker
                .rebuild(&self.today_committed, &self.rules);
        }
    }

    /// Attaches a write-before-publish persistence callback invoked ONLY when a brand-new
    /// `(exe_basename, full_path)` pair is observed. If the callback returns `Err` or `Ok(None)`,
    /// the collector refuses to publish a dangling `PathId` onto segments or `PathIndex`.
    pub fn set_path_dict_persister<F>(&mut self, f: Option<F>)
    where
        F: FnMut(&str, &str) -> io::Result<Option<(PathId, AppPathDictEntry)>> + Send + 'static,
    {
        self.path_dict_persister = f.map(|cb| {
            Box::new(cb)
                as Box<
                    dyn FnMut(&str, &str) -> io::Result<Option<(PathId, AppPathDictEntry)>> + Send,
                >
        });
    }

    fn resolve_or_record_window_path_id(&mut self, info: &WindowInfo) -> Option<PathId> {
        if info.uwp_unresolved || info.exe_basename.is_empty() {
            return None;
        }
        let ProcessResolution::FullPath(ref full_path) = info.resolution else {
            return None;
        };
        let exe_key = info.exe_basename.trim().to_ascii_lowercase();
        let path_str = full_path.to_string_lossy();
        let path_trimmed = path_str.trim();
        if exe_key.is_empty()
            || path_trimmed.is_empty()
            || (exe_key != "applicationframehost.exe" && is_uwp_host_exe_path(path_trimmed))
        {
            return None;
        }
        let norm_path_key = normalize_win_path_key(path_trimmed);
        if norm_path_key.is_empty() {
            return None;
        }
        let cache_key = (exe_key, norm_path_key);
        if let Some(&pid) = self.known_path_ids.get(&cache_key) {
            return Some(pid);
        }

        if let Some(persister) = self.path_dict_persister.as_mut() {
            // Write-before-publish invariant: persist `cache/app_path_dict.json` FIRST; on I/O
            // failure, fall back to `None` rather than emitting an unresolvable `PathId`.
            let Ok(Some((pid, entry))) = persister(&info.exe_basename, path_trimmed) else {
                return None;
            };
            self.path_dict.epoch = self.path_dict.epoch.saturating_add(1);
            self.path_dict.entries.insert(pid, entry.clone());
            self.rules
                .path_index_mut()
                .upsert_entry(pid, &entry, self.path_dict.epoch);
            self.known_path_ids.insert(cache_key, pid);
            Some(pid)
        } else {
            let real = canonicalize_local_exe_path(path_trimmed);
            let (pid, _) =
                self.path_dict
                    .upsert_entry(&info.exe_basename, path_trimmed, real)?;
            let entry = self.path_dict.entries.get(&pid)?.clone();
            self.rules
                .path_index_mut()
                .upsert_entry(pid, &entry, self.path_dict.epoch);
            self.known_path_ids.insert(cache_key, pid);
            Some(pid)
        }
    }

    pub fn focus_streak_group_mask(&self) -> u32 {
        self.focus_streak_group_mask
    }

    /// Pre-seeds known `(exe_basename, full_path)` entries (e.g. from `cache/app_paths.json`
    /// at daemon startup) so steady-state observation performs zero disk I/O unless an app's
    /// executable path actually changes (such as Squirrel/MSIX version upgrades).
    pub fn seed_recorded_app_paths<I: IntoIterator<Item = (String, String)>>(&mut self, entries: I) {
        for (key, path) in entries {
            let norm = key.trim().to_ascii_lowercase();
            let val = path.trim();
            if norm.is_empty()
                || val.is_empty()
                || (norm != "applicationframehost.exe" && is_uwp_host_exe_path(val))
            {
                continue;
            }
            if !self.recorded_app_paths.contains_key(&norm)
                && self.recorded_app_paths.len() >= RECORDED_APP_PATHS_CAP
            {
                continue;
            }
            self.recorded_app_paths.insert(norm, val.to_string());
        }
    }

    /// Attaches a lazy callback invoked when an unseen `exe_basename` or a changed
    /// `ProcessResolution::FullPath` is observed (used to persist `cache/app_paths.json`).
    pub fn set_app_path_recorder<F>(&mut self, f: Option<F>)
    where
        F: FnMut(&str, &str) + Send + 'static,
    {
        self.app_path_recorder = f.map(|cb| Box::new(cb) as Box<dyn FnMut(&str, &str) + Send>);
    }

    fn record_app_path_if_changed(
        recorded: &mut HashMap<String, String>,
        recorder: &mut Option<Box<dyn FnMut(&str, &str) + Send>>,
        info: &WindowInfo,
    ) {
        if info.uwp_unresolved || info.exe_basename.is_empty() {
            return;
        }
        let ProcessResolution::FullPath(ref full_path) = info.resolution else {
            return;
        };
        let exe_key = info.exe_basename.trim().to_ascii_lowercase();
        let path_str = full_path.to_string_lossy();
        let path_trimmed = path_str.trim();
        if exe_key.is_empty()
            || path_trimmed.is_empty()
            || (exe_key != "applicationframehost.exe" && is_uwp_host_exe_path(path_trimmed))
        {
            return;
        }
        if let Some(prev) = recorded.get_mut(&exe_key) {
            if prev.eq_ignore_ascii_case(path_trimmed) {
                return;
            }
            prev.clear();
            prev.push_str(path_trimmed);
        } else if recorded.len() < RECORDED_APP_PATHS_CAP {
            recorded.insert(exe_key, path_trimmed.to_string());
        } else {
            return;
        }
        if let Some(cb) = recorder.as_mut() {
            cb(&info.exe_basename, path_trimmed);
        }
    }

    fn maybe_record_app_path(&mut self, info: &WindowInfo) {
        Self::record_app_path_if_changed(
            &mut self.recorded_app_paths,
            &mut self.app_path_recorder,
            info,
        );
    }

    pub fn today_date(&self) -> NaiveDate {
        self.today_date
    }

    /// Seeds already-persisted today segments (e.g. after daemon restart mid-day) so live
    /// capsule counters match the day's real totals from the first second.
    pub fn seed_today_segments(&mut self, segments: Vec<ActivitySegment>) {
        self.today_committed = segments;
        self.metrics_tracker
            .rebuild(&self.today_committed, &self.rules);
    }

    fn clear_all_streaks(&mut self) {
        self.focus_streak_start_unix = None;
        self.focus_streak_group_mask = 0;
        self.distraction_streak_start_unix = None;
        self.continuous_screen_start_unix = None;
    }

    fn clamp_streak_starts(&mut self, floor_unix: i64) {
        if let Some(s) = &mut self.focus_streak_start_unix {
            *s = (*s).max(floor_unix);
        }
        if let Some(s) = &mut self.distraction_streak_start_unix {
            *s = (*s).max(floor_unix);
        }
        if let Some(s) = &mut self.continuous_screen_start_unix {
            *s = (*s).max(floor_unix);
        }
    }

    /// Invalidates or truncates in-memory `active`, `pending`, `recent_commit`, and `away_span`
    /// state covered by newly appended `PurgeRecord` tombstones so purged activity can never be
    /// flushed back onto `events/*.jsonl` or `live_state.json`.
    pub fn apply_purge_records(&mut self, records: &[PurgeRecord], now_unix: i64) {
        for rec in records {
            match &rec.target {
                PurgeTarget::App { app, fence_unix } => {
                    let needle = app.trim().to_ascii_lowercase();
                    if !needle.is_empty() {
                        self.recorded_app_paths.remove(&needle);
                        self.known_path_ids.retain(|(exe, _), _| exe != &needle);
                        let before_len = self.path_dict.entries.len();
                        self.path_dict
                            .entries
                            .retain(|_, e| !e.exe.trim().eq_ignore_ascii_case(&needle));
                        if self.path_dict.entries.len() != before_len {
                            self.path_dict.epoch = self.path_dict.epoch.saturating_add(1);
                        }
                        self.rules
                            .path_index_mut()
                            .purge_exe(&needle, self.path_dict.epoch);
                    }
                    if self.active.as_ref().is_some_and(|a| {
                        a.segment.app.trim().eq_ignore_ascii_case(app)
                            && a.start_unix <= *fence_unix
                    }) {
                        self.active = None;
                        self.pending_ignored_close_unix = None;
                        self.clear_all_streaks();
                    }
                    if self.pending.as_ref().is_some_and(|p| {
                        p.info.exe_basename.trim().eq_ignore_ascii_case(app)
                            && p.candidate_start_unix <= *fence_unix
                    }) {
                        self.pending = None;
                    }
                    if self.recent_commit.as_ref().is_some_and(|r| {
                        r.segment.app.trim().eq_ignore_ascii_case(app)
                            && r.segment.s <= *fence_unix
                    }) {
                        self.recent_commit = None;
                    }
                }
                PurgeTarget::Date { date, fence_unix } => {
                    if date == &self.today_date_str {
                        if self
                            .active
                            .as_ref()
                            .is_some_and(|a| a.start_unix <= *fence_unix)
                        {
                            self.active = None;
                            self.pending_ignored_close_unix = None;
                            self.clear_all_streaks();
                        }
                        if self
                            .pending
                            .as_ref()
                            .is_some_and(|p| p.candidate_start_unix <= *fence_unix)
                        {
                            self.pending = None;
                        }
                        self.recent_commit = None;
                        self.recent_away_span = None;
                        if self.away_span.is_some_and(|(s, _)| s <= *fence_unix) {
                            self.away_span = None;
                        }
                    } else {
                        let single = std::slice::from_ref(rec);
                        if let Some(act) = &mut self.active {
                            let mut probe_seg = act.segment.clone();
                            probe_seg.s = act.start_unix;
                            probe_seg.e = now_unix.max(act.start_unix);
                            let rem = clip_segment_against_purge_records(&probe_seg, single);
                            if let Some(last) = rem.last() {
                                act.start_unix = last.s;
                                act.segment.s = last.s;
                                act.segment.e = now_unix.max(last.s);
                                self.clamp_streak_starts(last.s);
                            } else {
                                self.active = None;
                                self.pending_ignored_close_unix = None;
                                self.clear_all_streaks();
                            }
                        }
                        if let Some((away_s, away_st)) = self.away_span {
                            let probe_away = ActivitySegment {
                                v: ActivitySegment::SCHEMA_VERSION,
                                s: away_s,
                                e: now_unix.max(away_s),
                                app: "__system__".into(),
                                name: String::new(),
                                title: String::new(),
                                proj: None,
                                dom: None,
                                src: None,
                                cat: Some(Category::IdleAfk),
                                cat_id: None,
                                note: None,
                                manual: false,
                                state: away_st,
                                path_id: None,
                            };
                            let rem = clip_segment_against_purge_records(&probe_away, single);
                            self.away_span = rem.last().map(|l| (l.s, away_st));
                        }
                        if self.recent_commit.as_ref().is_some_and(|r| {
                            let rem = clip_segment_against_purge_records(&r.segment, single);
                            rem.len() != 1
                                || rem[0].s != r.segment.s
                                || rem[0].e != r.segment.e
                        }) {
                            self.recent_commit = None;
                        }
                    }
                }
                PurgeTarget::Before { cutoff_unix } => {
                    if *cutoff_unix >= now_unix {
                        self.active = None;
                        self.pending = None;
                        self.pending_ignored_close_unix = None;
                        self.recent_commit = None;
                        self.away_span = None;
                        self.recent_away_span = None;
                        self.clear_all_streaks();
                    } else {
                        if let Some(act) = &mut self.active {
                            if act.start_unix < *cutoff_unix {
                                act.start_unix = *cutoff_unix;
                                act.segment.s = *cutoff_unix;
                                act.segment.e = now_unix.max(*cutoff_unix);
                            }
                        }
                        self.clamp_streak_starts(*cutoff_unix);
                        if let Some(pend) = &mut self.pending {
                            if pend.candidate_start_unix < *cutoff_unix {
                                pend.candidate_start_unix = *cutoff_unix;
                            }
                        }
                        if let Some((away_s, away_st)) = self.away_span {
                            if away_s < *cutoff_unix {
                                self.away_span = Some((*cutoff_unix, away_st));
                            }
                        }
                        if self.recent_away_span.is_some_and(|(s, _)| s < *cutoff_unix) {
                            self.recent_away_span = None;
                        }
                        if self
                            .recent_commit
                            .as_ref()
                            .is_some_and(|r| r.segment.s < *cutoff_unix)
                        {
                            self.recent_commit = None;
                        }
                    }
                }
            }
        }
        if !records.is_empty() && !self.today_committed.is_empty() {
            let min_secs = self.config.collector.min_segment_secs;
            let mut clipped = Vec::with_capacity(self.today_committed.len());
            for seg in self.today_committed.drain(..) {
                clipped.extend(
                    clip_segment_against_purge_records(&seg, records)
                        .into_iter()
                        .filter(|p| p.duration_secs() >= min_secs),
                );
            }
            self.today_committed = clipped;
            self.metrics_tracker
                .rebuild(&self.today_committed, &self.rules);
        }
    }

    pub fn refresh_live_after_purge<S: SegmentSink>(
        &mut self,
        now_unix: i64,
        now_mono: Duration,
        sink: &mut S,
    ) {
        self.sync_active_streaks(now_unix);
        self.push_live(now_unix, now_mono, sink);
    }

    /// Synchronize distraction and continuous-screen timers with the current `ActiveTrack`
    /// (focus streak & active `FocusGroup` bitmask are projected through `continuity.rs` via
    /// `LiveMetricsTracker` so `<60s` lock screens and `FocusGroup` transitions match `analyze_day`).
    fn sync_active_streaks(&mut self, at_unix: i64) {
        if self.paused || matches!(self.afk.state(), AfkState::Idle | AfkState::Locked) {
            self.clear_all_streaks();
            return;
        }
        let Some((act_start_unix, is_distraction)) = self
            .active
            .as_ref()
            .map(|act| (act.start_unix, act.classified.is_distraction))
        else {
            self.distraction_streak_start_unix = None;
            return;
        };

        if is_distraction {
            self.distraction_streak_start_unix
                .get_or_insert(act_start_unix.min(at_unix));
        } else {
            self.distraction_streak_start_unix = None;
        }
        self.continuous_screen_start_unix
            .get_or_insert(act_start_unix.min(at_unix));
    }

    /// Attaches a callback invoked ONLY when `enable_browser_uia == true` and a browser
    /// `(hwnd, title_hash)` has dwelled continuously for `>= uia_dwell_ms`.
    pub fn set_uia_trigger<F>(&mut self, f: Option<F>)
    where
        F: FnMut(RawHwnd, u64, String) + Send + 'static,
    {
        self.uia_trigger = f.map(|cb| Box::new(cb) as Box<dyn FnMut(RawHwnd, u64, String) + Send>);
    }

    pub fn afk_state(&self) -> AfkState {
        self.afk.state()
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Remaining timed-pause duration in seconds, or `None` when not paused / paused indefinitely.
    pub fn pause_remaining_secs(&self, now_mono: Duration) -> Option<u32> {
        if !self.paused {
            return None;
        }
        let until = self.paused_until_mono?;
        let rem = until.saturating_sub(now_mono).as_secs();
        if rem == 0 {
            None
        } else {
            Some(rem.min(u32::MAX as u64) as u32)
        }
    }

    /// Pauses collection indefinitely (`duration == None`) or for a fixed duration (`Some(dur)`).
    pub fn pause_for<S: SegmentSink>(
        &mut self,
        duration: Option<Duration>,
        now_mono: Duration,
        now_unix: i64,
        sink: &mut S,
    ) {
        self.paused = true;
        self.paused_until_mono = duration.filter(|d| !d.is_zero()).map(|d| now_mono + d);
        self.pending = None;
        self.clear_all_streaks();
        self.close_active_at(now_unix, sink);
        sink.on_flush();
        self.push_live(now_unix, now_mono, sink);
    }

    /// Resumes collection immediately (clears any timed pause deadline) and re-probes foreground.
    pub fn resume_tracking<W: WindowInspector, S: SegmentSink>(
        &mut self,
        now_mono: Duration,
        now_unix: i64,
        inspector: &mut W,
        sink: &mut S,
    ) {
        let was_paused = self.paused;
        self.paused = false;
        self.paused_until_mono = None;
        if was_paused && !self.afk.is_hard_stopped() {
            if let Some(fg) = inspector.foreground_hwnd() {
                self.observe_hwnd(fg, now_mono, now_unix, inspector, sink);
                return;
            }
        }
        self.push_live(now_unix, now_mono, sink);
    }

    pub fn active_segment(&self) -> Option<&ActivitySegment> {
        self.active.as_ref().map(|a| &a.segment)
    }

    pub fn update_config(&mut self, config: AppConfig) {
        let was_uia = self.config.collector.enable_browser_uia;
        let now_uia = config.collector.enable_browser_uia;
        self.afk.update_config(config.collector.clone());
        self.config = config;
        self.metrics_tracker.invalidate_cache();
        if !was_uia && now_uia {
            if let Some(act) = &mut self.active {
                if act.is_browser {
                    act.uia_probed = false;
                }
            }
        }
    }

    pub fn set_browser_uia_enabled(&mut self, enabled: bool) {
        let was_uia = self.config.collector.enable_browser_uia;
        self.config.collector.enable_browser_uia = enabled;
        self.afk.update_config(self.config.collector.clone());
        if !was_uia && enabled {
            if let Some(act) = &mut self.active {
                if act.is_browser {
                    act.uia_probed = false;
                }
            }
        }
    }

    pub fn is_browser_uia_enabled(&self) -> bool {
        self.config.collector.enable_browser_uia
    }

    pub fn update_rules(&mut self, rules: RulesConfig) {
        let prev_path_index = self.rules.path_index().clone();
        let aliases = resolve_rule_path_aliases(&rules);
        self.rules = RuleEngine::from_config_with_paths(rules, prev_path_index, aliases);
        self.metrics_tracker
            .rebuild(&self.today_committed, &self.rules);
        if let Some(switch_ts) = self.pending.as_ref().and_then(|pend| {
            (!pend.info.exe_basename.is_empty()
                && self.rules.is_ignored_app(&pend.info.exe_basename))
            .then_some(pend.candidate_start_unix)
        }) {
            self.pending = None;
            if self.active.is_some() {
                self.pending_ignored_close_unix = Some(switch_ts);
            }
        }
        if self.active.as_ref().is_some_and(|act| {
            !act.segment.app.is_empty() && self.rules.is_ignored_app(&act.segment.app)
        }) {
            self.active = None;
            self.pending_ignored_close_unix = None;
            self.clear_all_streaks();
            return;
        }
        let at_unix = if let Some(act) = &mut self.active {
            act.classified = self.rules.classify_meta(&act.segment);
            if let Some(proj) = act.classified.project.as_deref() {
                act.key.project = Some(proj.to_string());
                act.key.context_bucket.clear();
            } else if is_terminal_exe(&act.key.app_id) {
                act.key.project = None;
                act.key.context_bucket = terminal_context_bucket(&act.segment.title);
            } else {
                act.key.project = None;
            }
            Some(act.segment.e.max(act.start_unix))
        } else {
            None
        };
        if let Some(ts) = at_unix {
            self.sync_active_streaks(ts);
            let cur_seg = self.active.as_ref().map(|a| {
                let mut s = a.segment.clone();
                s.e = ts.max(a.start_unix);
                s
            });
            let metrics = self.metrics_tracker.evaluate(
                cur_seg.as_ref(),
                self.active.as_ref().map(|a| &a.classified),
                &self.rules,
                &self.config.collector,
            );
            if !self.paused && self.afk.state() == AfkState::Active {
                let floor_unix = local_day_start_unix(self.today_date);
                self.focus_streak_start_unix = metrics
                    .focus_projection
                    .run_start_unix
                    .map(|s| s.max(floor_unix));
                self.focus_streak_group_mask = metrics.focus_projection.group_mask;
            } else {
                self.focus_streak_start_unix = None;
                self.focus_streak_group_mask = 0;
            }
        }
    }

    /// Computes next kernel sleep duration for `recv_timeout`:
    /// returns `None` (`INFINITE` wait -> `0.0%` CPU) when locked/sleeping/indefinitely paused!
    pub fn next_wait_timeout(&self, now_mono: Duration) -> Option<Duration> {
        if self.paused {
            return self.paused_until_mono.map(|until| {
                until
                    .saturating_sub(now_mono)
                    .min(Duration::from_secs(30))
            });
        }
        if self.afk.is_hard_stopped() || self.afk.state() == AfkState::Locked {
            return None;
        }
        let mut best: Option<Duration> = self.afk.next_poll_interval();

        if let Some(&next_fu) = self.followup_checks.iter().min() {
            let rem = next_fu.saturating_sub(now_mono);
            best = Some(match best {
                Some(b) => b.min(rem),
                None => rem,
            });
        }

        if let Some(pend) = &self.pending {
            let rem = pend.deadline_mono.saturating_sub(now_mono);
            best = Some(match best {
                Some(b) => b.min(rem),
                None => rem,
            });
        }

        if self.config.collector.enable_browser_uia {
            if let Some(act) = &self.active {
                if act.is_browser && !act.uia_probed {
                    let dwell = Duration::from_millis(self.config.collector.uia_dwell_ms as u64);
                    let due = act.uia_stable_since_mono + dwell;
                    let rem = due.saturating_sub(now_mono);
                    best = Some(match best {
                        Some(b) => b.min(rem),
                        None => rem,
                    });
                }
            }
        }

        if let Some(act) = &self.active {
            let cp = Duration::from_secs(self.config.collector.checkpoint_secs.max(5) as u64);
            let due = act.last_checkpoint_mono + cp;
            let rem = due.saturating_sub(now_mono);
            best = Some(match best {
                Some(b) => b.min(rem),
                None => rem,
            });
        }

        best
    }

    /// Processes one incoming `CollectorEvent`. Returns `true` if `Shutdown` was received.
    pub fn handle_event<C, W, I, S>(
        &mut self,
        event: CollectorEvent,
        clock: &C,
        inspector: &mut W,
        probe: &mut I,
        sink: &mut S,
    ) -> bool
    where
        C: Clock,
        W: WindowInspector,
        I: IdleProbe,
        S: SegmentSink,
    {
        let now_wall = clock.now_wall();
        let now_unix = now_wall.timestamp();
        let now_mono = clock.now_mono();
        self.roll_day_if_needed(now_wall.date_naive(), now_unix, sink);
        if let Some(switch_ts) = self.pending_ignored_close_unix.take() {
            if self.active.is_some() {
                self.close_active_at(switch_ts, sink);
                self.clear_all_streaks();
                self.push_live(now_unix.max(switch_ts), now_mono, sink);
            }
        }

        match event {
            CollectorEvent::ForegroundChanged { hwnd, at_mono }
            | CollectorEvent::TitleChanged { hwnd, at_mono } => {
                if self.paused || self.afk.is_hard_stopped() {
                    return false;
                }
                if self.afk.state() == AfkState::Idle {
                    // Any foreground/title event wakes from Idle immediately if input also occurred
                    let action = self.afk.evaluate(
                        clock,
                        probe,
                        self.current_is_media_or_meeting(),
                        self.active.as_ref().map(|a| a.start_unix),
                    );
                    self.apply_afk_action(action, now_unix, now_mono, inspector, sink);
                    if self.afk.state() == AfkState::Idle {
                        return false;
                    }
                }
                self.afk.note_activity(now_unix, now_mono);
                self.observe_hwnd(hwnd, at_mono, now_unix, inspector, sink);
            }
            CollectorEvent::SessionLocked { .. } => {
                let idle_secs = self.current_idle_secs(clock, probe);
                let action = self.afk.on_session_locked(
                    now_unix,
                    idle_secs,
                    self.active.as_ref().map(|a| a.start_unix),
                );
                self.apply_afk_action(action, now_unix, now_mono, inspector, sink);
            }
            CollectorEvent::SessionUnlocked { .. } => {
                let action = self.afk.on_session_unlocked(now_unix);
                self.apply_afk_action(action, now_unix, now_mono, inspector, sink);
            }
            CollectorEvent::DisplayOff { .. } => {
                let idle_secs = self.current_idle_secs(clock, probe);
                let action = self.afk.on_display_off(
                    now_unix,
                    idle_secs,
                    self.active.as_ref().map(|a| a.start_unix),
                );
                self.apply_afk_action(action, now_unix, now_mono, inspector, sink);
            }
            CollectorEvent::DisplayOn { .. } => {
                let action = self.afk.on_display_on(now_unix);
                self.apply_afk_action(action, now_unix, now_mono, inspector, sink);
            }
            CollectorEvent::SystemSuspend { .. } => {
                let idle_secs = self.current_idle_secs(clock, probe);
                let action = self.afk.on_system_suspend(
                    now_unix,
                    idle_secs,
                    self.active.as_ref().map(|a| a.start_unix),
                );
                self.apply_afk_action(action, now_unix, now_mono, inspector, sink);
            }
            CollectorEvent::SystemResume { .. } => {
                let action = self.afk.on_system_resume(now_unix);
                self.apply_afk_action(action, now_unix, now_mono, inspector, sink);
            }
            CollectorEvent::DomainEnriched {
                hwnd,
                title_hash,
                domain,
            } => {
                self.apply_domain_enrichment(hwnd, title_hash, domain, now_unix, now_mono, sink);
            }
            CollectorEvent::SetPaused(p) => {
                if p {
                    if !self.paused {
                        self.pause_for(None, now_mono, now_unix, sink);
                    }
                } else if self.paused {
                    self.resume_tracking(now_mono, now_unix, inspector, sink);
                }
            }
            CollectorEvent::FlushNow => {
                self.flush_due_pending(now_mono, now_unix, inspector, sink);
                self.checkpoint_active(now_unix, now_mono, sink);
                sink.on_flush();
            }
            CollectorEvent::ReloadConfig | CollectorEvent::ReloadRules => {
                if let Some(switch_ts) = self.pending_ignored_close_unix.take() {
                    if self.active.is_some() {
                        self.close_active_at(switch_ts, sink);
                        self.clear_all_streaks();
                    }
                }
                self.push_live(now_unix, now_mono, sink);
            }
            CollectorEvent::Wakeup => {}
            CollectorEvent::Shutdown => {
                self.pending = None;
                self.close_active_at(now_unix, sink);
                self.emit_pending_away_until(now_unix, sink);
                sink.on_flush();
                self.push_live(now_unix, now_mono, sink);
                return true;
            }
        }
        false
    }

    /// Runs periodic timers: debounce expiry, 3-signal AFK evaluation, UIA dwell trigger,
    /// and checkpoint refresh.
    pub fn tick<C, W, I, S>(
        &mut self,
        clock: &C,
        inspector: &mut W,
        probe: &mut I,
        sink: &mut S,
    ) where
        C: Clock,
        W: WindowInspector,
        I: IdleProbe,
        S: SegmentSink,
    {
        let now_wall = clock.now_wall();
        let now_unix = now_wall.timestamp();
        let now_mono = clock.now_mono();
        self.roll_day_if_needed(now_wall.date_naive(), now_unix, sink);
        if let Some(switch_ts) = self.pending_ignored_close_unix.take() {
            if self.active.is_some() {
                self.close_active_at(switch_ts, sink);
                self.clear_all_streaks();
                self.push_live(now_unix.max(switch_ts), now_mono, sink);
            }
        }

        if self.paused {
            if let Some(until) = self.paused_until_mono {
                if now_mono >= until {
                    self.resume_tracking(now_mono, now_unix, inspector, sink);
                } else {
                    let cp = Duration::from_secs(30);
                    if self
                        .last_live_push_mono
                        .is_none_or(|prev| now_mono.saturating_sub(prev) >= cp)
                    {
                        self.push_live(now_unix, now_mono, sink);
                    }
                    return;
                }
            } else {
                return;
            }
        }

        // 1. Run one-shot follow-up re-inspections (`+300ms`, `+1200ms`) for UWP CoreWindow
        //    attachment and Start Menu / shell handoff recovery, plus zero-cost foreground drift check.
        self.process_due_followups(now_mono, now_unix, inspector, sink);
        self.check_foreground_drift(now_mono, now_unix, inspector, sink);

        // 2. Flush any pending 1.5s debounce candidate whose deadline has expired
        self.flush_due_pending(now_mono, now_unix, inspector, sink);

        // 3. Evaluate 3-signal AFK state machine (0 Signal C calls while idle < soft or Locked!)
        let action = self.afk.evaluate(
            clock,
            probe,
            self.current_is_media_or_meeting(),
            self.active.as_ref().map(|a| a.start_unix),
        );
        self.apply_afk_action(action, now_unix, now_mono, inspector, sink);

        // 4. Opt-in UIA browser dwell gate (`>= 2.0s` stable same HWND + title_hash)
        self.maybe_trigger_uia(now_mono);

        // 5. Periodic live checkpoint (keeps capsule & `live_state.json` fresh during active sprints;
        //    zero idle churn / disk writes when `self.active` is `None` and already pushed!)
        let cp = Duration::from_secs(self.config.collector.checkpoint_secs.max(5) as u64);
        if let Some(act) = &self.active {
            if now_mono.saturating_sub(act.last_checkpoint_mono) >= cp {
                self.checkpoint_active(now_unix, now_mono, sink);
            }
        } else if self.last_live_push_mono.is_none() {
            self.push_live(now_unix, now_mono, sink);
        }
    }

    /// Drains any pending critical lifecycle edges (`SessionLocked`/`Unlocked`, `DisplayOff`/`On`,
    /// `SystemSuspend`/`Resume`, `Shutdown`) from `overflow` in causal order.
    /// Returns `true` if `Shutdown` was processed.
    pub fn drain_critical_overflow<C, W, I, S>(
        &mut self,
        overflow: &OverflowTracker,
        clock: &C,
        inspector: &mut W,
        probe: &mut I,
        sink: &mut S,
    ) -> bool
    where
        C: Clock,
        W: WindowInspector,
        I: IdleProbe,
        S: SegmentSink,
    {
        for edge in overflow.take_critical_edges() {
            let ev = edge.into_event(clock.now_mono());
            if self.handle_event(ev, clock, inspector, probe, sink) {
                return true;
            }
        }
        false
    }

    fn recover_foreground_overflow<C, W, I, S>(
        &mut self,
        overflow: &OverflowTracker,
        clock: &C,
        inspector: &mut W,
        probe: &mut I,
        sink: &mut S,
    ) where
        C: Clock,
        W: WindowInspector,
        I: IdleProbe,
        S: SegmentSink,
    {
        if overflow.take_overflow().is_some() {
            if let Some(fg) = inspector.foreground_hwnd() {
                let _ = self.handle_event(
                    CollectorEvent::ForegroundChanged {
                        hwnd: fg,
                        at_mono: clock.now_mono(),
                    },
                    clock,
                    inspector,
                    probe,
                    sink,
                );
            }
        }
    }

    /// Drives the engine over an abstract `SessionEventSource` until `Shutdown` or EOF.
    pub fn run_loop<C, W, I, E, S>(
        &mut self,
        clock: &C,
        inspector: &mut W,
        probe: &mut I,
        source: &mut E,
        sink: &mut S,
        overflow: Option<&OverflowTracker>,
    ) where
        C: Clock,
        W: WindowInspector,
        I: IdleProbe,
        E: SessionEventSource,
        S: SegmentSink,
    {
        'outer: loop {
            let timeout = loop {
                if let Some(ov) = overflow {
                    if self.drain_critical_overflow(ov, clock, inspector, probe, sink) {
                        break 'outer;
                    }
                }
                let t = self.next_wait_timeout(clock.now_mono());
                if t.is_none() {
                    if let Some(ov) = overflow {
                        std::sync::atomic::fence(Ordering::SeqCst);
                        if ov.has_critical_edges() {
                            continue;
                        }
                    }
                }
                break t;
            };

            let received = source.recv_timeout(timeout);
            // Drain pending critical lifecycle edges FIRST on every wakeup so a saturated
            // foreground burst can never delay or outrun Lock / DisplayOff / Suspend / Shutdown.
            if let Some(ov) = overflow {
                if self.drain_critical_overflow(ov, clock, inspector, probe, sink) {
                    break;
                }
            }

            match received {
                Some(ev) => {
                    if self.handle_event(ev, clock, inspector, probe, sink) {
                        break;
                    }
                    if let Some(ov) = overflow {
                        if self.drain_critical_overflow(ov, clock, inspector, probe, sink) {
                            break;
                        }
                        self.recover_foreground_overflow(ov, clock, inspector, probe, sink);
                    }
                }
                None => {
                    self.tick(clock, inspector, probe, sink);
                    if let Some(ov) = overflow {
                        if self.drain_critical_overflow(ov, clock, inspector, probe, sink) {
                            break;
                        }
                        self.recover_foreground_overflow(ov, clock, inspector, probe, sink);
                    }
                }
            }
        }
    }

    fn current_idle_secs<C: Clock, I: IdleProbe>(&self, clock: &C, probe: &I) -> u32 {
        match probe.last_input_tick_u32() {
            Some(last) => crate::afk::compute_idle_ms(clock.tick_count_u32(), last) / 1000,
            None => 0,
        }
    }

    fn current_is_media_or_meeting(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(Self::is_passive_media_eligible)
    }

    fn is_passive_media_eligible_parts(
        app_exe: &str,
        is_media_or_meeting: bool,
        seg_cat: Option<Category>,
        classified_cat: Category,
    ) -> bool {
        if is_media_or_meeting {
            return true;
        }
        let exe_lower = app_exe.trim().to_ascii_lowercase();
        let excluded_non_passive = matches!(
            exe_lower.as_str(),
            "spotify.exe"
                | "cloudmusic.exe"
                | "qqmusic.exe"
                | "ms-teams.exe"
                | "teams.exe"
                | "wemeetapp.exe"
                | "zoom.exe"
        );
        !excluded_non_passive
            && (seg_cat == Some(Category::MediaMeeting) || classified_cat == Category::MediaMeeting)
    }

    fn is_passive_media_eligible(act: &ActiveTrack) -> bool {
        Self::is_passive_media_eligible_parts(
            &act.segment.app,
            act.is_media_or_meeting,
            act.segment.cat,
            act.classified.category,
        )
    }

    fn build_probe_segment(
        exe_basename: &str,
        ctx: &ParsedContext,
        cleaned_title: &str,
        path_id: Option<PathId>,
    ) -> ActivitySegment {
        let app_exe = if exe_basename.is_empty() {
            "unknown.exe".to_string()
        } else {
            exe_basename.to_string()
        };
        ActivitySegment {
            v: ActivitySegment::SCHEMA_VERSION,
            s: 0,
            e: 0,
            app: app_exe,
            name: ctx.app_name.clone(),
            title: cleaned_title.to_string(),
            proj: ctx.project.clone(),
            dom: ctx.site.clone(),
            src: ctx.site.as_ref().map(|_| DomainSource::Title),
            cat: ctx.category_hint,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id,
        }
    }

    fn classify_probe_with_rules(
        rules: &RuleEngine,
        exe_basename: &str,
        ctx: &ParsedContext,
        cleaned_title: &str,
        path_id: Option<PathId>,
    ) -> (ActivitySegment, SegmentClassification) {
        let probe_seg = Self::build_probe_segment(exe_basename, ctx, cleaned_title, path_id);
        let cls = rules.classify_meta(&probe_seg);
        (probe_seg, cls)
    }

    fn build_effective_activity_key_with_rules(
        rules: &RuleEngine,
        exe_basename: &str,
        ctx: &ParsedContext,
        cleaned_title: &str,
        path_id: Option<PathId>,
    ) -> (ActivityKey, ActivitySegment, SegmentClassification) {
        let (probe_seg, classified) =
            Self::classify_probe_with_rules(rules, exe_basename, ctx, cleaned_title, path_id);
        let mut key = build_activity_key(exe_basename, ctx);
        if let Some(proj) = classified.project.as_deref() {
            key.project = Some(proj.to_string());
            key.context_bucket.clear();
        } else if is_terminal_exe(&key.app_id) {
            key.project = None;
            key.context_bucket = terminal_context_bucket(cleaned_title);
        }
        (key, probe_seg, classified)
    }

    fn classify_probe(
        &self,
        exe_basename: &str,
        ctx: &ParsedContext,
        cleaned_title: &str,
        path_id: Option<PathId>,
    ) -> (ActivitySegment, SegmentClassification) {
        Self::classify_probe_with_rules(&self.rules, exe_basename, ctx, cleaned_title, path_id)
    }

    fn build_effective_activity_key(
        &self,
        exe_basename: &str,
        ctx: &ParsedContext,
        cleaned_title: &str,
        path_id: Option<PathId>,
    ) -> (ActivityKey, ActivitySegment, SegmentClassification) {
        Self::build_effective_activity_key_with_rules(
            &self.rules,
            exe_basename,
            ctx,
            cleaned_title,
            path_id,
        )
    }

    fn prepare_segment_for_commit(
        &self,
        mut seg: ActivitySegment,
        classified: &SegmentClassification,
    ) -> ActivitySegment {
        if !self.config.collector.record_window_titles {
            seg.cat = Some(classified.category);
            if let Some(proj) = &classified.project {
                seg.proj = Some(proj.clone());
            }
            seg.title.clear();
        }
        seg
    }

    fn roll_day_if_needed<S: SegmentSink>(&mut self, date: NaiveDate, now_unix: i64, sink: &mut S) {
        if date == self.today_date {
            return;
        }
        let midnight_unix = local_day_start_unix(date);

        // Flush pre-midnight portion of an ongoing active segment before clearing today's state
        // so the new day's `metrics_tracker` and `live_state.json` never inherit yesterday's time.
        let pre_midnight_active = if let Some(act) = &mut self.active {
            if act.start_unix < midnight_unix {
                let mut prev_seg = act.segment.clone();
                prev_seg.s = act.start_unix;
                prev_seg.e = midnight_unix;
                let cls = act.classified.clone();
                let next_start = midnight_unix.min(now_unix.max(midnight_unix));
                act.start_unix = next_start;
                act.segment.s = next_start;
                act.segment.e = now_unix.max(next_start);
                Some((prev_seg, cls))
            } else {
                None
            }
        } else {
            None
        };

        let pre_midnight_away = if let Some((away_start, away_state)) = self.away_span {
            if away_start < midnight_unix {
                self.away_span = Some((midnight_unix, away_state));
                Some((away_start, midnight_unix, away_state))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((seg, cls)) = pre_midnight_active {
            if seg.duration_secs() >= self.config.collector.min_segment_secs {
                let prepared = self.prepare_segment_for_commit(seg, &cls);
                for piece in split_segment_at_local_midnight(prepared) {
                    if piece.duration_secs() >= self.config.collector.min_segment_secs {
                        sink.on_segment_commit(piece);
                    }
                }
            }
        }
        if let Some((away_s, away_e, away_state)) = pre_midnight_away {
            self.emit_away_segment(away_s, away_e, away_state, sink);
        }

        self.today_date = date;
        self.today_date_str = format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day());
        self.today_committed.clear();
        self.today_committed.shrink_to_fit();
        self.metrics_tracker.clear();
        self.recent_away_span = None;

        if self.active.is_some() {
            if let Some(s) = &mut self.focus_streak_start_unix {
                *s = (*s).max(midnight_unix);
            }
            if let Some(s) = &mut self.distraction_streak_start_unix {
                *s = (*s).max(midnight_unix);
            }
            if let Some(s) = &mut self.continuous_screen_start_unix {
                *s = (*s).max(midnight_unix);
            }
        } else {
            self.clear_all_streaks();
            self.last_live_push_mono = None;
        }
    }

    fn record_today_committed(&mut self, piece: ActivitySegment) {
        let ok = self.metrics_tracker.push_committed(&piece, &self.rules);
        self.today_committed.push(piece);
        if !ok {
            self.metrics_tracker
                .rebuild(&self.today_committed, &self.rules);
        }
    }

    fn schedule_uwp_followups(&mut self, now_mono: Duration) {
        let t1 = now_mono + Duration::from_millis(UWP_FOLLOWUP_FIRST_MS);
        let t2 = now_mono + Duration::from_millis(UWP_FOLLOWUP_SECOND_MS);
        self.followup_checks.retain(|&t| t > now_mono);
        if self.followup_checks.len() < 2 {
            self.followup_checks.push(t1);
            self.followup_checks.push(t2);
        }
    }

    fn process_due_followups<W: WindowInspector, S: SegmentSink>(
        &mut self,
        now_mono: Duration,
        now_unix: i64,
        inspector: &mut W,
        sink: &mut S,
    ) {
        if self.followup_checks.is_empty() {
            return;
        }
        let mut fired = false;
        self.followup_checks.retain(|&due| {
            if now_mono >= due {
                fired = true;
                false
            } else {
                true
            }
        });
        if !fired || self.afk.is_hard_stopped() || self.afk.state() == AfkState::Idle {
            return;
        }

        // 1. Upgrade pending unresolved UWP candidate once `CoreWindow` attaches
        let mut ignored_pending_switch: Option<i64> = None;
        let pending_uwp_hwnd = self.pending.as_ref().and_then(|pend| {
            (pend.info.uwp_unresolved || pend.info.class_name == "ApplicationFrameWindow")
                .then_some((pend.hwnd, pend.candidate_start_unix))
        });
        if let Some((pend_hwnd, pend_start_unix)) = pending_uwp_hwnd {
            if let Some(fresh) = inspector.inspect(pend_hwnd) {
                if !fresh.is_shell_chrome && !fresh.exe_basename.is_empty() {
                    if self.rules.is_ignored_app(&fresh.exe_basename) {
                        ignored_pending_switch = Some(pend_start_unix);
                    } else {
                        self.maybe_record_app_path(&fresh);
                        let fresh_pid = self.resolve_or_record_window_path_id(&fresh);
                        let cleaned = clean_title(&fresh.title);
                        let ctx = parse_window_context_cleaned(
                            &fresh.exe_basename,
                            &fresh.app_display_name,
                            &cleaned,
                        );
                        let (key, _, _) = self.build_effective_activity_key(
                            &fresh.exe_basename,
                            &ctx,
                            &cleaned,
                            fresh_pid,
                        );
                        if let Some(pend) = &mut self.pending {
                            pend.key = key;
                            pend.title_hash = fnv1a_64(&cleaned);
                            pend.path_id = fresh_pid;
                            pend.cleaned_title = cleaned;
                            pend.ctx = ctx;
                            pend.info = fresh;
                        }
                    }
                }
            }
        }
        if let Some(switch_ts) = ignored_pending_switch {
            self.pending = None;
            if self.active.is_some() {
                self.close_active_at(switch_ts, sink);
                self.clear_all_streaks();
                self.push_live(now_unix.max(switch_ts), now_mono, sink);
            }
        }

        // 2. Upgrade active unresolved UWP track in-place and immediately refresh Focus Capsule
        let mut active_upgraded = false;
        let mut drop_ignored_active = false;
        let active_uwp_hwnd = self
            .active
            .as_ref()
            .and_then(|act| act.uwp_unresolved.then_some(act.hwnd));
        if let Some(act_hwnd) = active_uwp_hwnd {
            if let Some(fresh) = inspector.inspect(act_hwnd) {
                if !fresh.exe_basename.is_empty()
                    && self.rules.is_ignored_app(&fresh.exe_basename)
                {
                    drop_ignored_active = true;
                } else if !fresh.uwp_unresolved && !fresh.exe_basename.is_empty() {
                    self.maybe_record_app_path(&fresh);
                    let fresh_pid = self.resolve_or_record_window_path_id(&fresh);
                    let cleaned = clean_title(&fresh.title);
                    let ctx = parse_window_context_cleaned(
                        &fresh.exe_basename,
                        &fresh.app_display_name,
                        &cleaned,
                    );
                    let (eff_key, _, _) = self.build_effective_activity_key(
                        &fresh.exe_basename,
                        &ctx,
                        &cleaned,
                        fresh_pid,
                    );
                    if let Some(act) = &mut self.active {
                        act.key = eff_key;
                        act.title_hash = fnv1a_64(&cleaned);
                        act.segment.app = fresh.exe_basename;
                        act.segment.name = ctx.app_name;
                        act.segment.title = cleaned;
                        act.segment.proj = ctx.project;
                        act.segment.cat = ctx.category_hint;
                        act.segment.path_id = fresh_pid;
                        act.is_browser = ctx.is_browser;
                        act.is_media_or_meeting = ctx.is_media_or_meeting;
                        act.classified = self.rules.classify_meta(&act.segment);
                        act.uwp_unresolved = false;
                        active_upgraded = true;
                    }
                }
            }
        }
        if drop_ignored_active {
            self.active = None;
            self.clear_all_streaks();
            self.push_live(now_unix, now_mono, sink);
        } else if active_upgraded {
            self.sync_active_streaks(now_unix);
            self.push_live(now_unix, now_mono, sink);
        }

        // 3. Re-check foreground HWND (catches Start Menu / Search -> UWP Settings/Calculator handoff)
        if let Some(fg) = inspector.foreground_hwnd() {
            self.last_polled_fg_hwnd = Some(fg);
            let active_same = self.active.as_ref().is_some_and(|a| a.hwnd == fg);
            let pending_same = self.pending.as_ref().is_some_and(|p| p.hwnd == fg);
            if !active_same && !pending_same {
                self.observe_hwnd(fg, now_mono, now_unix, inspector, sink);
            }
        }
    }

    fn check_foreground_drift<W: WindowInspector, S: SegmentSink>(
        &mut self,
        now_mono: Duration,
        now_unix: i64,
        inspector: &mut W,
        sink: &mut S,
    ) {
        if self.afk.is_hard_stopped()
            || self.afk.state() == AfkState::Idle
            || self.pending.is_some()
        {
            return;
        }
        let Some(fg) = inspector.foreground_hwnd() else {
            return;
        };
        let prev_polled = self.last_polled_fg_hwnd;
        self.last_polled_fg_hwnd = Some(fg);
        // Only trigger when the OS foreground HWND actually moved away from the last polled value
        // AND differs from our active track (handles missed Win11 UWP foreground hooks without
        // disturbing mock tests that pin a static foreground provider).
        if prev_polled.is_some()
            && prev_polled != Some(fg)
            && self.active.as_ref().is_none_or(|a| a.hwnd != fg)
        {
            self.observe_hwnd(fg, now_mono, now_unix, inspector, sink);
        }
    }

    fn observe_hwnd<W: WindowInspector, S: SegmentSink>(
        &mut self,
        hwnd: RawHwnd,
        at_mono: Duration,
        now_unix: i64,
        inspector: &mut W,
        sink: &mut S,
    ) {
        let Some(mut info) = inspector.inspect(hwnd) else {
            return;
        };
        let is_uwp_frame = info.class_name == "ApplicationFrameWindow";

        if info.is_shell_chrome {
            // Start Menu / Search / Taskbar / Alt+Tab frequently hand focus to UWP apps
            // (Settings / Calculator) 50–300ms later; schedule one-shot follow-up re-checks.
            self.schedule_uwp_followups(at_mono);
            return;
        }

        // Win11 UWP `ApplicationFrameWindow` can be transiently `DWMWA_CLOAKED` during its
        // reveal animation right when `EVENT_SYSTEM_FOREGROUND` fires! Never drop it silently.
        if info.is_cloaked {
            let is_live_fg = inspector.foreground_hwnd() == Some(info.hwnd);
            if is_uwp_frame || is_live_fg {
                info.uwp_unresolved = true;
                self.schedule_uwp_followups(at_mono);
            } else {
                return;
            }
        }

        if !info.exe_basename.is_empty() && self.rules.is_ignored_app(&info.exe_basename) {
            self.pending = None;
            self.pending_ignored_close_unix = None;
            if self
                .active
                .as_ref()
                .is_some_and(|a| a.hwnd == info.hwnd && a.uwp_unresolved)
            {
                // This window was only tracked as an unresolved UWP splash placeholder before its
                // real ignored executable resolved; drop it without committing the placeholder.
                self.active = None;
                self.clear_all_streaks();
                self.push_live(now_unix, at_mono, sink);
            } else if self.active.is_some() {
                self.close_active_at(now_unix, sink);
                self.clear_all_streaks();
                self.push_live(now_unix, at_mono, sink);
            }
            return;
        }

        if info.uwp_unresolved || is_uwp_frame {
            self.schedule_uwp_followups(at_mono);
        }

        // Lazy app exe path recording & write-before-publish `PathId` resolution
        // (0 steady-state syscalls / disk I/O unless a brand-new `(exe, full_path)` is observed)
        self.maybe_record_app_path(&info);
        let probe_path_id = self.resolve_or_record_window_path_id(&info);

        let cleaned_title = clean_title(&info.title);
        let ctx = parse_window_context_cleaned(
            &info.exe_basename,
            &info.app_display_name,
            &cleaned_title,
        );
        let (key, probe_seg, classified) = self.build_effective_activity_key(
            &info.exe_basename,
            &ctx,
            &cleaned_title,
            probe_path_id,
        );
        let title_hash = fnv1a_64(&cleaned_title);

        // If no active segment exists yet:
        // - Normal window -> open immediately so second 0 is captured.
        // - Unresolved UWP splash screen -> hold in pending debounce so we re-inspect after 1.5s!
        if self.active.is_none() {
            if info.uwp_unresolved {
                self.stage_pending(
                    key,
                    probe_path_id,
                    info,
                    ctx,
                    cleaned_title,
                    title_hash,
                    at_mono,
                    now_unix,
                );
            } else {
                self.open_active(
                    key,
                    probe_path_id,
                    info,
                    ctx,
                    cleaned_title,
                    title_hash,
                    at_mono,
                    now_unix,
                    now_unix,
                    sink,
                );
            }
            return;
        }

        // Compare against current active segment's semantic ActivityKey, binary `path_id`,
        // effective RuleEngine project/category, AND `ContinuitySignature` (including `FocusGroup`
        // membership & distraction status) so `UIA=OFF` browser tab switches across group/rule
        // boundaries or multi-venv `python.exe` switches commit cleanly without fragmenting
        // ordinary untagged tabs.
        let probe_sig = ContinuitySignature::of(&probe_seg, &classified);
        let same_as_active = self.active.as_ref().is_some_and(|a| {
            a.key == key
                && a.segment.path_id == probe_path_id
                && a.classified.project == classified.project
                && a.classified.category_id == classified.category_id
                && ContinuitySignature::of(&a.segment, &a.classified) == probe_sig
        });
        if same_as_active {
            // Focus returned to A (or noisy title tick on A): cancel any transient pending B!
            self.pending = None;
            let mut classification_changed = false;
            if let Some(act) = &mut self.active {
                act.last_seen_mono = at_mono;
                act.is_media_or_meeting = ctx.is_media_or_meeting;
                if act.title_hash != title_hash {
                    let prev_sig = ContinuitySignature::of(&act.segment, &act.classified);
                    act.title_hash = title_hash;
                    act.segment.title = cleaned_title;
                    act.classified = self.rules.classify_meta(&act.segment);
                    act.uia_stable_since_mono = at_mono;
                    act.uia_probed = false;
                    classification_changed =
                        ContinuitySignature::of(&act.segment, &act.classified) != prev_sig;
                }
            }
            if classification_changed {
                self.sync_active_streaks(now_unix);
                self.push_live(now_unix, at_mono, sink);
            }
            return;
        }

        // Different semantic activity: stage in 1.5s debounce with 5s anti-starvation cap
        self.stage_pending(
            key,
            probe_path_id,
            info,
            ctx,
            cleaned_title,
            title_hash,
            at_mono,
            now_unix,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_pending(
        &mut self,
        key: ActivityKey,
        path_id: Option<PathId>,
        info: WindowInfo,
        ctx: ParsedContext,
        cleaned_title: String,
        title_hash: u64,
        at_mono: Duration,
        now_unix: i64,
    ) {
        let debounce = Duration::from_millis(self.config.collector.debounce_ms as u64);
        let max_hold = Duration::from_millis(self.config.collector.max_debounce_hold_ms as u64);

        let first_seen_mono = self
            .pending
            .as_ref()
            .map_or(at_mono, |prev| prev.first_seen_mono);
        let hard_cap = first_seen_mono + max_hold;
        let deadline_mono = (at_mono + debounce).min(hard_cap);

        self.pending = Some(PendingCandidate {
            key,
            hwnd: info.hwnd,
            title_hash,
            path_id,
            info,
            ctx,
            cleaned_title,
            first_seen_mono,
            candidate_start_unix: now_unix,
            deadline_mono,
        });
    }

    fn flush_due_pending<W: WindowInspector, S: SegmentSink>(
        &mut self,
        now_mono: Duration,
        now_unix: i64,
        inspector: &mut W,
        sink: &mut S,
    ) {
        let due = self
            .pending
            .as_ref()
            .is_some_and(|p| now_mono >= p.deadline_mono);
        if !due {
            return;
        }
        let Some(mut cand) = self.pending.take() else {
            return;
        };

        // Pitfall 2 splash-screen UWP recovery: re-inspect once after 1.5s debounce!
        if cand.info.uwp_unresolved || cand.info.class_name == "ApplicationFrameWindow" {
            if let Some(fresh) = inspector.inspect(cand.hwnd) {
                if !fresh.is_shell_chrome && !fresh.exe_basename.is_empty() {
                    if !self.rules.is_ignored_app(&fresh.exe_basename) {
                        self.maybe_record_app_path(&fresh);
                        cand.path_id = self.resolve_or_record_window_path_id(&fresh);
                    }
                    let cleaned = clean_title(&fresh.title);
                    let ctx = parse_window_context_cleaned(
                        &fresh.exe_basename,
                        &fresh.app_display_name,
                        &cleaned,
                    );
                    let (eff_key, _, _) = self.build_effective_activity_key(
                        &fresh.exe_basename,
                        &ctx,
                        &cleaned,
                        cand.path_id,
                    );
                    cand.key = eff_key;
                    cand.title_hash = fnv1a_64(&cleaned);
                    cand.cleaned_title = cleaned;
                    cand.ctx = ctx;
                    cand.info = fresh;
                }
            }
        }

        if !cand.info.exe_basename.is_empty() && self.rules.is_ignored_app(&cand.info.exe_basename)
        {
            let switch_ts = cand.candidate_start_unix;
            if self.active.is_some() {
                self.close_active_at(switch_ts, sink);
                self.clear_all_streaks();
                self.push_live(now_unix.max(switch_ts), now_mono, sink);
            }
            return;
        }

        // If re-inspection matched current active key, path_id, project & continuity signature, keep active unbroken
        let (cand_probe_seg, cand_classified) = self.classify_probe(
            &cand.info.exe_basename,
            &cand.ctx,
            &cand.cleaned_title,
            cand.path_id,
        );
        let cand_sig = ContinuitySignature::of(&cand_probe_seg, &cand_classified);
        if self.active.as_ref().is_some_and(|a| {
            a.key == cand.key
                && a.segment.path_id == cand.path_id
                && a.classified.project == cand_classified.project
                && a.classified.category_id == cand_classified.category_id
                && ContinuitySignature::of(&a.segment, &a.classified) == cand_sig
        }) {
            return;
        }

        // Exact boundary timestamping: close A at `t_switch` (NOT `t_switch + 1.5s`!),
        // while pushing live state at the real current timestamp so distraction detection
        // and `updated_at` stay strictly up to date.
        let switch_ts = cand.candidate_start_unix;
        self.close_active_at(switch_ts, sink);
        self.open_active(
            cand.key,
            cand.path_id,
            cand.info,
            cand.ctx,
            cand.cleaned_title,
            cand.title_hash,
            now_mono,
            switch_ts,
            now_unix.max(switch_ts),
            sink,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_active<S: SegmentSink>(
        &mut self,
        key: ActivityKey,
        path_id: Option<PathId>,
        info: WindowInfo,
        ctx: ParsedContext,
        cleaned_title: String,
        title_hash: u64,
        now_mono: Duration,
        start_unix: i64,
        live_now_unix: i64,
        sink: &mut S,
    ) {
        let dom_src = ctx.site.as_ref().map(|_| DomainSource::Title);
        let app_exe = if info.exe_basename.is_empty() {
            "unknown.exe".to_string()
        } else {
            info.exe_basename
        };

        let mut segment = ActivitySegment {
            v: ActivitySegment::SCHEMA_VERSION,
            s: start_unix,
            e: live_now_unix.max(start_unix),
            app: app_exe,
            name: ctx.app_name.clone(),
            title: cleaned_title,
            proj: ctx.project.clone(),
            dom: ctx.site.clone(),
            src: dom_src,
            cat: ctx.category_hint,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id,
        };

        let mut classified = self.rules.classify_meta(&segment);
        if self.afk.state() == AfkState::PassiveMedia
            && Self::is_passive_media_eligible_parts(
                &segment.app,
                ctx.is_media_or_meeting,
                ctx.category_hint,
                classified.category,
            )
        {
            segment.state = SegmentState::PassiveMedia;
            classified = self.rules.classify_meta(&segment);
        }

        self.active = Some(ActiveTrack {
            key,
            hwnd: info.hwnd,
            title_hash,
            start_unix,
            last_seen_mono: now_mono,
            segment,
            classified,
            is_browser: ctx.is_browser,
            is_media_or_meeting: ctx.is_media_or_meeting,
            uwp_unresolved: info.uwp_unresolved,
            uia_probed: false,
            uia_stable_since_mono: now_mono,
            last_checkpoint_mono: now_mono,
        });
        self.sync_active_streaks(start_unix);
        self.push_live(live_now_unix.max(start_unix), now_mono, sink);
    }

    fn close_active_at<S: SegmentSink>(&mut self, end_unix: i64, sink: &mut S) {
        let Some(mut act) = self.active.take() else {
            return;
        };
        let clamped_end = end_unix.max(act.start_unix);
        act.segment.e = clamped_end;

        let dur = act.segment.duration_secs();
        if dur < self.config.collector.min_segment_secs {
            return;
        }

        // Respect privacy setting `record_window_titles == false`: keep full in-memory parsing
        // & rule classification (including title-matching rules), then scrub raw `title` before
        // persisting to JSONL.
        let prepared = self.prepare_segment_for_commit(act.segment, &act.classified);

        // Split cleanly across local midnight (`23:59:59 -> 00:00:00`)
        let pieces = split_segment_at_local_midnight(prepared);
        for piece in pieces {
            if piece.duration_secs() < self.config.collector.min_segment_secs {
                continue;
            }
            if let Some(dt) = Local.timestamp_opt(piece.s, 0).earliest() {
                if dt.date_naive() == self.today_date {
                    self.record_today_committed(piece.clone());
                }
            }
            self.recent_commit = Some(RecentCommit {
                hwnd: act.hwnd,
                title_hash: act.title_hash,
                committed_at_unix: clamped_end,
                segment: piece.clone(),
            });
            sink.on_segment_commit(piece);
        }
    }

    fn emit_away_segment<S: SegmentSink>(
        &mut self,
        start_unix: i64,
        end_unix: i64,
        away_state: SegmentState,
        sink: &mut S,
    ) {
        if end_unix <= start_unix {
            return;
        }
        let name = match away_state {
            SegmentState::Locked => "锁屏",
            SegmentState::Sleep => "休眠",
            _ => "离开",
        };
        let seg = ActivitySegment {
            v: ActivitySegment::SCHEMA_VERSION,
            s: start_unix,
            e: end_unix,
            app: "__system__".to_string(),
            name: name.to_string(),
            title: String::new(),
            proj: None,
            dom: None,
            src: None,
            cat: Some(Category::IdleAfk),
            cat_id: None,
            note: None,
            manual: false,
            state: away_state,
            path_id: None,
        };
        let pieces = split_segment_at_local_midnight(seg);
        for piece in pieces {
            if piece.duration_secs() < self.config.collector.min_segment_secs {
                continue;
            }
            if let Some(dt) = Local.timestamp_opt(piece.s, 0).earliest() {
                if dt.date_naive() == self.today_date {
                    let dur = piece.duration_secs();
                    if (300..=8 * 3600).contains(&dur) {
                        self.recent_away_span = Some((piece.s, piece.e));
                    }
                    self.record_today_committed(piece.clone());
                }
            }
            sink.on_segment_commit(piece);
        }
    }

    fn emit_pending_away_until<S: SegmentSink>(&mut self, end_unix: i64, sink: &mut S) {
        if let Some((start_unix, away_state)) = self.away_span.take() {
            self.emit_away_segment(start_unix, end_unix, away_state, sink);
        }
    }

    /// Splits the currently open `ActiveTrack` cleanly at `split_unix` when its `SegmentState`
    /// transitions between `Active` and `PassiveMedia`, committing the completed prefix instead
    /// of rewriting history in-place.
    fn transition_active_state<S: SegmentSink>(
        &mut self,
        split_unix: i64,
        next_state: SegmentState,
        sink: &mut S,
    ) {
        let Some(act) = &mut self.active else {
            return;
        };
        if act.segment.state == next_state {
            return;
        }
        let split_ts = split_unix.max(act.start_unix);
        let prefix_dur = split_ts.saturating_sub(act.start_unix).clamp(0, u32::MAX as i64) as u32;
        let committed_prefix = if prefix_dur >= self.config.collector.min_segment_secs {
            let mut prev_seg = act.segment.clone();
            prev_seg.s = act.start_unix;
            prev_seg.e = split_ts;
            let cls = act.classified.clone();
            act.start_unix = split_ts;
            act.segment.s = split_ts;
            act.segment.e = split_ts;
            act.segment.state = next_state;
            act.classified = self.rules.classify_meta(&act.segment);
            Some((prev_seg, cls))
        } else {
            act.segment.state = next_state;
            act.classified = self.rules.classify_meta(&act.segment);
            None
        };
        if let Some((seg, cls)) = committed_prefix {
            let prepared = self.prepare_segment_for_commit(seg, &cls);
            for piece in split_segment_at_local_midnight(prepared) {
                if piece.duration_secs() < self.config.collector.min_segment_secs {
                    continue;
                }
                if let Some(dt) = Local.timestamp_opt(piece.s, 0).earliest() {
                    if dt.date_naive() == self.today_date {
                        self.record_today_committed(piece.clone());
                    }
                }
                sink.on_segment_commit(piece);
            }
        }
    }

    fn apply_afk_action<W: WindowInspector, S: SegmentSink>(
        &mut self,
        action: AfkAction,
        now_unix: i64,
        now_mono: Duration,
        inspector: &mut W,
        sink: &mut S,
    ) {
        match action {
            AfkAction::None => {}
            AfkAction::HardStop {
                cutoff_unix_secs,
                away_state,
            } => {
                self.pending = None;
                self.clear_all_streaks();
                self.close_active_at(cutoff_unix_secs, sink);
                if self.away_span.is_none() {
                    self.away_span = Some((cutoff_unix_secs, away_state));
                }
                sink.on_flush();
                self.push_live(now_unix, now_mono, sink);
            }
            AfkAction::EnterIdle { cutoff_unix_secs } => {
                self.pending = None;
                self.clear_all_streaks();
                self.close_active_at(cutoff_unix_secs, sink);
                if self.away_span.is_none() {
                    self.away_span = Some((cutoff_unix_secs, SegmentState::Idle));
                }
                sink.on_flush();
                self.push_live(now_unix, now_mono, sink);
            }
            AfkAction::ClockJumpGap { cutoff_unix_secs } => {
                self.pending = None;
                self.clear_all_streaks();
                self.close_active_at(cutoff_unix_secs, sink);
                let away_start = self
                    .away_span
                    .take()
                    .map_or(cutoff_unix_secs, |(prev_s, _)| prev_s.min(cutoff_unix_secs));
                self.emit_away_segment(away_start, now_unix, SegmentState::Sleep, sink);
                sink.on_flush();
                if let Some(fg) = inspector.foreground_hwnd() {
                    self.observe_hwnd(fg, now_mono, now_unix, inspector, sink);
                } else {
                    self.push_live(now_unix, now_mono, sink);
                }
            }
            AfkAction::EnterPassiveMedia => {
                // Defense-in-depth guard: NEVER downgrade non-media/meeting foreground windows
                // (e.g. Windows Terminal / IDEs / docs) into `SegmentState::PassiveMedia`.
                if self
                    .active
                    .as_ref()
                    .is_some_and(Self::is_passive_media_eligible)
                {
                    let passive_start = now_unix.saturating_sub(self.afk.last_idle_secs() as i64);
                    self.transition_active_state(passive_start, SegmentState::PassiveMedia, sink);
                    self.sync_active_streaks(now_unix);
                    self.push_live(now_unix, now_mono, sink);
                }
            }
            AfkAction::ResumeActive {
                resume_unix_secs,
                from_locked,
            } => {
                self.emit_pending_away_until(resume_unix_secs, sink);
                if from_locked || self.active.is_none() {
                    if let Some(fg) = inspector.foreground_hwnd() {
                        self.observe_hwnd(fg, now_mono, resume_unix_secs, inspector, sink);
                    } else {
                        self.push_live(now_unix, now_mono, sink);
                    }
                } else {
                    self.transition_active_state(resume_unix_secs, SegmentState::Active, sink);
                    self.sync_active_streaks(now_unix);
                    self.push_live(now_unix, now_mono, sink);
                }
            }
        }
    }

    fn maybe_trigger_uia(&mut self, now_mono: Duration) {
        if !self.config.collector.enable_browser_uia {
            return;
        }
        let Some(trigger) = self.uia_trigger.as_mut() else {
            return;
        };
        let dwell = Duration::from_millis(self.config.collector.uia_dwell_ms as u64);
        if let Some(act) = &mut self.active {
            if act.is_browser
                && !act.uia_probed
                && now_mono.saturating_sub(act.uia_stable_since_mono) >= dwell
            {
                act.uia_probed = true;
                trigger(act.hwnd, act.title_hash, act.segment.app.clone());
            }
        }
    }

    fn apply_domain_enrichment<S: SegmentSink>(
        &mut self,
        hwnd: RawHwnd,
        title_hash: u64,
        domain: String,
        now_unix: i64,
        now_mono: Duration,
        sink: &mut S,
    ) {
        let supports_title_proj = domain_supports_title_project(&domain);
        // Strictly require BOTH `hwnd` AND `title_hash` to match so a delayed UIA reply from
        // Tab A can NEVER stamp the wrong domain onto newly-focused Tab B!
        if let Some(act) = &mut self.active {
            if act.hwnd == hwnd && act.title_hash == title_hash {
                if !supports_title_proj && act.segment.proj.is_some() {
                    let prev_was_title_proj_site = act.segment.src == Some(DomainSource::Title)
                        && act
                            .segment
                            .dom
                            .as_deref()
                            .is_some_and(domain_supports_title_project);
                    act.segment.proj = None;
                    if prev_was_title_proj_site {
                        act.segment.cat = Some(Category::ResearchWeb);
                    }
                }
                act.segment.dom = Some(domain.clone());
                act.segment.src = Some(DomainSource::Uia);
                act.key.site = Some(domain);
                act.classified = self.rules.classify_meta(&act.segment);
                act.key.project = act.classified.project.clone();
                self.sync_active_streaks(now_unix);
                self.push_live(now_unix, now_mono, sink);
                return;
            }
        }
        if let Some(recent) = &mut self.recent_commit {
            if recent.hwnd == hwnd
                && recent.title_hash == title_hash
                && now_unix.saturating_sub(recent.committed_at_unix) <= RETROACTIVE_UIA_WINDOW_SECS
            {
                let clear_conflicting_proj = !supports_title_proj && recent.segment.proj.is_some();
                let reset_cat = clear_conflicting_proj
                    && recent.segment.src == Some(DomainSource::Title)
                    && recent
                        .segment
                        .dom
                        .as_deref()
                        .is_some_and(domain_supports_title_project);
                if clear_conflicting_proj {
                    recent.segment.proj = None;
                    if reset_cat {
                        recent.segment.cat = Some(Category::ResearchWeb);
                    }
                }
                recent.segment.dom = Some(domain.clone());
                recent.segment.src = Some(DomainSource::Uia);
                let mut updated_committed = false;
                if let Some(last) = self.today_committed.last_mut() {
                    if last.s == recent.segment.s && last.app == recent.segment.app {
                        if clear_conflicting_proj {
                            last.proj = None;
                            if reset_cat {
                                last.cat = Some(Category::ResearchWeb);
                            }
                        }
                        last.dom = Some(domain);
                        last.src = Some(DomainSource::Uia);
                        updated_committed = true;
                    }
                }
                if updated_committed {
                    self.metrics_tracker
                        .rebuild(&self.today_committed, &self.rules);
                    self.sync_active_streaks(now_unix);
                    self.push_live(now_unix, now_mono, sink);
                }
            }
        }
    }

    fn checkpoint_active<S: SegmentSink>(
        &mut self,
        now_unix: i64,
        now_mono: Duration,
        sink: &mut S,
    ) {
        if let Some(act) = &mut self.active {
            act.last_checkpoint_mono = now_mono;
            act.segment.e = now_unix.max(act.start_unix);
        }
        self.sync_active_streaks(now_unix);
        self.push_live(now_unix, now_mono, sink);
    }

    fn push_live<S: SegmentSink>(&mut self, now_unix: i64, now_mono: Duration, sink: &mut S) {
        self.last_live_push_mono = Some(now_mono);

        // Auto-expire the optional AFK-return backfill suggestion 30m after returning
        if let Some((_, away_end)) = self.recent_away_span {
            if now_unix.saturating_sub(away_end) > 30 * 60 {
                self.recent_away_span = None;
            }
        }

        let current_seg = self.active.as_ref().map(|a| {
            let mut seg = a.segment.clone();
            seg.e = now_unix.max(a.start_unix);
            seg
        });

        let metrics = self.metrics_tracker.evaluate(
            current_seg.as_ref(),
            self.active.as_ref().map(|a| &a.classified),
            &self.rules,
            &self.config.collector,
        );
        let today_active_secs = metrics.active_secs;

        let is_distracting = !self.paused
            && !matches!(self.afk.state(), AfkState::Idle | AfkState::Locked)
            && self
                .active
                .as_ref()
                .is_some_and(|a| a.classified.is_distraction);

        let active_and_awake = !self.paused && self.afk.state() == AfkState::Active;
        if active_and_awake {
            let floor_unix = local_day_start_unix(self.today_date);
            self.focus_streak_start_unix = metrics
                .focus_projection
                .run_start_unix
                .map(|s| s.max(floor_unix));
            self.focus_streak_group_mask = metrics.focus_projection.group_mask;
        } else {
            self.focus_streak_start_unix = None;
            self.focus_streak_group_mask = 0;
        }

        let currently_in_focus_streak = active_and_awake
            && metrics.focus_projection.currently_eligible
            && self.focus_streak_start_unix.is_some();

        let streak_secs = if currently_in_focus_streak {
            self.focus_streak_start_unix
                .map(|s| now_unix.saturating_sub(s).clamp(0, u32::MAX as i64) as u32)
                .unwrap_or(0)
        } else {
            current_seg.as_ref().map_or(0, ActivitySegment::duration_secs)
        };

        let streak_start_hhmm = if currently_in_focus_streak {
            self.focus_streak_start_unix
        } else {
            current_seg.as_ref().map(|s| s.s)
        }
        .and_then(|ts| Local.timestamp_opt(ts, 0).earliest())
        .map(|dt| format!("{:02}:{:02}", dt.hour(), dt.minute()))
        .unwrap_or_default();

        let (mut label, app_name, category) = match (&current_seg, &self.active) {
            (Some(seg), Some(act)) => {
                let classified = &act.classified;
                let lbl = classified
                    .project
                    .clone()
                    .or_else(|| seg.dom.clone())
                    .unwrap_or_else(|| seg.name.clone());
                (lbl, seg.name.clone(), classified.category)
            }
            _ => (String::new(), String::new(), Category::IdleAfk),
        };

        let mut capsule_streak_secs = streak_secs;
        if self.paused {
            if let Some(rem) = self.pause_remaining_secs(now_mono) {
                capsule_streak_secs = rem;
                label = format!("剩余 {}m", rem.div_ceil(60));
            } else {
                capsule_streak_secs = 0;
                label.clear();
            }
        }

        let status = if self.paused {
            CapsuleStatus::Paused
        } else if self.config.privacy_mode {
            CapsuleStatus::PrivacyLocked
        } else {
            match self.afk.state() {
                AfkState::Idle | AfkState::Locked => CapsuleStatus::Idle,
                AfkState::PassiveMedia => CapsuleStatus::MeetingMedia,
                AfkState::Active => {
                    let in_deep_now = if current_seg.as_ref().is_some_and(|s| s.duration_secs() > 0)
                    {
                        metrics.current_in_deep_block
                    } else {
                        streak_secs >= self.config.collector.deep_focus_min_secs
                            && metrics.longest_deep_secs >= self.config.collector.deep_focus_min_secs
                    };
                    if category == Category::MediaMeeting
                        && !is_distracting
                        && !(currently_in_focus_streak
                            && in_deep_now
                            && self.focus_streak_group_mask != 0)
                    {
                        CapsuleStatus::MeetingMedia
                    } else if currently_in_focus_streak && in_deep_now {
                        CapsuleStatus::DeepFocus
                    } else {
                        CapsuleStatus::Shallow
                    }
                }
            }
        };

        let persisted_current_seg = match (current_seg, &self.active) {
            (Some(mut seg), Some(act)) => {
                if !self.config.collector.record_window_titles {
                    seg.cat = Some(act.classified.category);
                    if let Some(proj) = &act.classified.project {
                        seg.proj = Some(proj.clone());
                    }
                    seg.title.clear();
                }
                Some(seg)
            }
            (seg, _) => seg,
        };

        let live = LiveState {
            v: 1,
            pid: std::process::id(),
            updated_at: now_unix,
            date: self.today_date_str.clone(),
            afk_state: self.afk.state(),
            tracking_paused: self.paused,
            current_segment: persisted_current_seg,
            current_focus_streak_secs: streak_secs,
            today_active_secs,
            today_deep_secs: metrics.deep_focus_secs,
            today_longest_deep_secs: metrics.longest_deep_secs,
            today_switches: metrics.context_switches,
            today_focus_score: metrics.focus_score,
            recent_away_span: self.recent_away_span,
        };

        let distraction_streak_secs = if self.paused
            || matches!(self.afk.state(), AfkState::Idle | AfkState::Locked)
        {
            0
        } else {
            self.distraction_streak_start_unix
                .map(|s| now_unix.saturating_sub(s).clamp(0, u32::MAX as i64) as u32)
                .unwrap_or(0)
        };
        let continuous_screen_secs = if self.paused
            || matches!(self.afk.state(), AfkState::Idle | AfkState::Locked)
        {
            0
        } else {
            self.continuous_screen_start_unix
                .map(|s| now_unix.saturating_sub(s).clamp(0, u32::MAX as i64) as u32)
                .unwrap_or(0)
        };

        let capsule = LiveCapsuleState {
            status,
            label,
            app_name,
            category,
            streak_secs: capsule_streak_secs,
            streak_start_hhmm,
            today_active_secs,
            today_deep_secs: metrics.deep_focus_secs,
            today_deep_goal_secs: self.config.collector.daily_deep_goal_secs,
            deep_focus_min_secs: self.config.collector.deep_focus_min_secs,
            today_longest_deep_secs: metrics.longest_deep_secs,
            today_switches: metrics.context_switches,
            today_focus_score: metrics.focus_score,
            is_distracting,
            distraction_streak_secs,
            continuous_screen_secs,
            timer_phase: daydial_core::model::FocusTimerPhase::Idle,
            timer_remaining_secs: 0,
            timer_total_secs: 0,
            timer_distractions: 0,
            privacy_mode: self.config.privacy_mode,
            redacted: false,
            tracking_paused: self.paused,
            panel_open: false,
            recent_away_span: self.recent_away_span,
            language: self.config.language,
        };

        sink.on_live_update(&live, &capsule);
    }
}

fn domain_supports_title_project(domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    let d = d.strip_prefix("www.").unwrap_or(&d);
    d == "github.com"
        || d.ends_with(".github.com")
        || d == "gitlab.com"
        || d.starts_with("gitlab.")
        || d.contains(".gitlab.")
        || d == "bitbucket.org"
        || d.ends_with(".bitbucket.org")
        || d == "figma.com"
        || d.ends_with(".figma.com")
        || d == "linear.app"
        || d.ends_with(".linear.app")
        || d == "notion.so"
        || d.ends_with(".notion.so")
        || d == "gitee.com"
        || d.ends_with(".gitee.com")
        || d == "codeberg.org"
}

/// Splits an `ActivitySegment` cleanly along local midnight (`00:00:00`) boundaries
/// so daily JSONL logs never bleed across calendar days.
pub fn split_segment_at_local_midnight(seg: ActivitySegment) -> Vec<ActivitySegment> {
    if seg.e <= seg.s {
        return Vec::new();
    }
    let Some(first_dt) = Local.timestamp_opt(seg.s, 0).earliest() else {
        return vec![seg];
    };
    let first_next_mid = first_dt
        .date_naive()
        .succ_opt()
        .and_then(|next_day| {
            Local
                .with_ymd_and_hms(next_day.year(), next_day.month(), next_day.day(), 0, 0, 0)
                .earliest()
        })
        .map(|dt| dt.timestamp());

    // Zero-clone fast path for the 99.9% same-day segment case
    if !matches!(first_next_mid, Some(mid) if mid > seg.s && mid < seg.e) {
        return vec![seg];
    }

    let mut out = Vec::with_capacity(2);
    let mut cur_s = seg.s;
    // Cap iterations to prevent pathological loop on extreme bogus timestamps
    for _ in 0..32 {
        if cur_s >= seg.e {
            break;
        }
        let Some(start_dt) = Local.timestamp_opt(cur_s, 0).earliest() else {
            let mut piece = seg.clone();
            piece.s = cur_s;
            out.push(piece);
            break;
        };
        let cur_date = start_dt.date_naive();
        let next_midnight_ts = cur_date
            .succ_opt()
            .and_then(|next_day| {
                Local
                    .with_ymd_and_hms(next_day.year(), next_day.month(), next_day.day(), 0, 0, 0)
                    .earliest()
            })
            .map(|dt| dt.timestamp());

        match next_midnight_ts {
            Some(mid) if mid > cur_s && mid < seg.e => {
                let mut piece = seg.clone();
                piece.s = cur_s;
                piece.e = mid;
                out.push(piece);
                cur_s = mid;
            }
            _ => {
                let mut piece = seg.clone();
                piece.s = cur_s;
                piece.e = seg.e;
                out.push(piece);
                break;
            }
        }
    }
    out
}

// ============================================================================
// Production Channel Source, Persistent Sink & `CollectorHandle`
// ============================================================================

struct ChannelEventSource {
    rx: Receiver<CollectorEvent>,
}

impl SessionEventSource for ChannelEventSource {
    fn recv_timeout(&mut self, timeout: Option<Duration>) -> Option<CollectorEvent> {
        match timeout {
            None => self.rx.recv().ok().or(Some(CollectorEvent::Shutdown)),
            Some(dur) => match self.rx.recv_timeout(dur) {
                Ok(ev) => Some(ev),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(CollectorEvent::Shutdown),
            },
        }
    }
}

fn live_state_materially_equal(a: &LiveState, b: &LiveState) -> bool {
    a.v == b.v
        && a.pid == b.pid
        && a.date == b.date
        && a.afk_state == b.afk_state
        && a.tracking_paused == b.tracking_paused
        && a.current_focus_streak_secs == b.current_focus_streak_secs
        && a.today_active_secs == b.today_active_secs
        && a.today_deep_secs == b.today_deep_secs
        && a.today_longest_deep_secs == b.today_longest_deep_secs
        && a.today_switches == b.today_switches
        && a.today_focus_score == b.today_focus_score
        && a.current_segment == b.current_segment
        && a.recent_away_span == b.recent_away_span
}

struct PersistentSink {
    controls: Arc<PendingControls>,
    tx_wakeup: SyncSender<CollectorEvent>,
    store: DataStore,
    latest_capsule: Arc<Mutex<LiveCapsuleState>>,
    notify_hwnd: Option<RawHwnd>,
    notify_msg: u32,
    panel_data_msg: u32,
    last_persisted_live: Option<LiveState>,
    last_capsule: Option<LiveCapsuleState>,
    seen_purge_gen: u64,
    min_segment_secs: u32,
}

impl PersistentSink {
    fn check_new_purge_records(&self) -> Option<(u64, Vec<PurgeRecord>)> {
        if self.seen_purge_gen == 0 && !self.store.dir().purge_journal_path().exists() {
            return None;
        }
        let journal = self.store.load_purge_journal();
        if journal.generation > self.seen_purge_gen {
            let recs = journal
                .records
                .into_iter()
                .filter(|r| r.seq > self.seen_purge_gen)
                .collect();
            Some((journal.generation, recs))
        } else {
            None
        }
    }

    fn reconcile_purges(
        &mut self,
        engine: &mut CollectorEngine,
        now_unix: i64,
        now_mono: Duration,
    ) {
        let journal = self.store.load_purge_journal();
        if journal.generation > self.seen_purge_gen {
            let new_recs: Vec<PurgeRecord> = journal
                .records
                .into_iter()
                .filter(|r| r.seq > self.seen_purge_gen)
                .collect();
            engine.apply_purge_records(&new_recs, now_unix);
            self.seen_purge_gen = journal.generation;
        }
        let dict = self.store.load_app_path_dict();
        let legacy_paths = self.store.load_app_paths();
        engine.seed_app_path_dict(dict, &legacy_paths);
        if let Ok(effective) = self.store.read_day_segments_effective(engine.today_date()) {
            engine.seed_today_segments(effective);
        }
        self.last_persisted_live = None;
        self.min_segment_secs = engine.config.collector.min_segment_secs;
        engine.refresh_live_after_purge(now_unix, now_mono, self);
        self.notify_panel();
    }

    fn mark_recording_error(&self) {
        if !self.controls.recording_failed.swap(true, Ordering::Relaxed) {
            self.notify_ui();
            self.notify_panel();
        }
    }

    fn notify_ui(&self) {
        if let Some(hwnd_raw) = self.notify_hwnd {
            if hwnd_raw != 0 && self.notify_msg != 0 {
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut c_void),
                        self.notify_msg,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }

    fn notify_panel(&self) {
        if self.panel_data_msg == 0 {
            return;
        }
        unsafe {
            if let Ok(panel) = FindWindowW(w!("DayDialPanelClass"), None) {
                if !panel.0.is_null() {
                    let _ = PostMessageW(panel, self.panel_data_msg, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

impl SegmentSink for PersistentSink {
    fn on_live_update(&mut self, live: &LiveState, capsule: &LiveCapsuleState) {
        if self.check_new_purge_records().is_some() {
            // External or UI purge mutated storage since our last check: refuse to overwrite
            // freshly purged `live_state.json` and wake the collector worker to reconcile first.
            self.last_persisted_live = None;
            self.controls.request_purge_sync();
            let _ = self.tx_wakeup.try_send(CollectorEvent::Wakeup);
            return;
        }
        if self.last_capsule.as_ref() != Some(capsule) {
            if let Ok(mut guard) = self.latest_capsule.lock() {
                *guard = capsule.clone();
            }
            self.last_capsule = Some(capsule.clone());
            self.notify_ui();
        }
        let should_persist = self
            .last_persisted_live
            .as_ref()
            .is_none_or(|prev| !live_state_materially_equal(prev, live));
        if should_persist {
            if self.store.save_live_state(live).is_ok() {
                self.last_persisted_live = Some(live.clone());
            } else {
                self.mark_recording_error();
            }
        }
    }

    fn on_segment_commit(&mut self, seg: ActivitySegment) {
        if let Some((_, recs)) = self.check_new_purge_records() {
            self.last_persisted_live = None;
            self.controls.request_purge_sync();
            let _ = self.tx_wakeup.try_send(CollectorEvent::Wakeup);
            let min_secs = self.min_segment_secs;
            let kept: Vec<ActivitySegment> = clip_segment_against_purge_records(&seg, &recs)
                .into_iter()
                .filter(|p| p.duration_secs() >= min_secs)
                .collect();
            if kept.is_empty() {
                return;
            }
            if self.store.append_segments(&kept).is_ok() {
                self.notify_panel();
            } else {
                self.mark_recording_error();
            }
            return;
        }
        if self.store.append_segments(std::slice::from_ref(&seg)).is_ok() {
            self.notify_panel();
        } else {
            self.mark_recording_error();
        }
    }

    fn on_flush(&mut self) {}
}

#[derive(Debug, Clone, Copy)]
enum PauseCommand {
    Pause(Option<Duration>),
    Resume,
}

#[derive(Default)]
struct PendingControls {
    recording_failed: AtomicBool,
    dirty: AtomicBool,
    config: Mutex<Option<AppConfig>>,
    rules: Mutex<Option<RulesConfig>>,
    uia_toggle: Mutex<Option<bool>>,
    pause_cmd: Mutex<Option<PauseCommand>>,
    flush_requested: AtomicBool,
    purge_sync_requested: AtomicBool,
}

struct TakenControls {
    config: Option<AppConfig>,
    rules: Option<RulesConfig>,
    uia_toggle: Option<bool>,
    pause_cmd: Option<PauseCommand>,
    flush: bool,
    purge_sync: bool,
}

impl PendingControls {
    fn set_config(&self, cfg: AppConfig) {
        if let Ok(mut slot) = self.config.lock() {
            *slot = Some(cfg);
        }
        self.dirty.store(true, Ordering::Release);
    }

    fn set_uia_toggle(&self, enabled: bool) {
        if let Ok(mut slot) = self.uia_toggle.lock() {
            *slot = Some(enabled);
        }
        self.dirty.store(true, Ordering::Release);
    }

    fn set_rules(&self, rules: RulesConfig) {
        if let Ok(mut slot) = self.rules.lock() {
            *slot = Some(rules);
        }
        self.dirty.store(true, Ordering::Release);
    }

    fn set_pause_cmd(&self, cmd: PauseCommand) {
        if let Ok(mut slot) = self.pause_cmd.lock() {
            *slot = Some(cmd);
        }
        self.dirty.store(true, Ordering::Release);
    }

    fn request_flush(&self) {
        self.flush_requested.store(true, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    fn request_purge_sync(&self) {
        self.purge_sync_requested.store(true, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    fn take_all(&self) -> Option<TakenControls> {
        if !self.dirty.load(Ordering::Acquire) {
            return None;
        }
        self.dirty.swap(false, Ordering::AcqRel);
        let config = self.config.lock().ok().and_then(|mut s| s.take());
        let rules = self.rules.lock().ok().and_then(|mut s| s.take());
        let uia_toggle = self.uia_toggle.lock().ok().and_then(|mut s| s.take());
        let pause_cmd = self.pause_cmd.lock().ok().and_then(|mut s| s.take());
        let flush = self.flush_requested.swap(false, Ordering::AcqRel);
        let purge_sync = self.purge_sync_requested.swap(false, Ordering::AcqRel);
        Some(TakenControls {
            config,
            rules,
            uia_toggle,
            pause_cmd,
            flush,
            purge_sync,
        })
    }
}

fn apply_taken_controls<C, W, I, S>(
    taken: TakenControls,
    engine: &mut CollectorEngine,
    clock: &C,
    inspector: &mut W,
    probe: &mut I,
    sink: &mut S,
) -> Option<bool>
where
    C: Clock,
    W: WindowInspector,
    I: IdleProbe,
    S: SegmentSink,
{
    let mut uia_changed: Option<bool> = None;
    let mut need_live_push = false;

    if let Some(new_cfg) = taken.config {
        uia_changed = Some(new_cfg.collector.enable_browser_uia);
        engine.update_config(new_cfg);
        need_live_push = true;
    }
    if let Some(enabled) = taken.uia_toggle {
        engine.set_browser_uia_enabled(enabled);
        uia_changed = Some(enabled);
        need_live_push = true;
    }
    if let Some(new_rules) = taken.rules {
        engine.update_rules(new_rules);
        need_live_push = true;
    }
    if let Some(cmd) = taken.pause_cmd {
        let now_mono = clock.now_mono();
        let now_unix = clock.now_wall().timestamp();
        match cmd {
            PauseCommand::Pause(dur) => {
                engine.pause_for(dur, now_mono, now_unix, sink);
            }
            PauseCommand::Resume => {
                engine.resume_tracking(now_mono, now_unix, inspector, sink);
            }
        }
        need_live_push = false;
    }
    if taken.flush {
        let _ = engine.handle_event(CollectorEvent::FlushNow, clock, inspector, probe, sink);
    }
    if need_live_push {
        let _ = engine.handle_event(CollectorEvent::ReloadConfig, clock, inspector, probe, sink);
    }

    uia_changed
}

/// Live handle owned by `daydial-app::daemon_host` to control the running collector cleanly.
pub struct CollectorHandle {
    tx: SyncSender<CollectorEvent>,
    overflow: Arc<OverflowTracker>,
    latest_capsule: Arc<Mutex<LiveCapsuleState>>,
    controls: Arc<PendingControls>,
    paused_until: Arc<Mutex<Option<Instant>>>,
    hook_pump: Option<HookPumpHandle>,
    worker_join: Option<JoinHandle<()>>,
}

impl CollectorHandle {
    pub fn start(opts: CollectorOptions) -> Result<Self, String> {
        let store = DataStore::new(opts.data_dir.clone());
        store.ensure_dirs().map_err(|e| e.to_string())?;
        store.salvage_live_state().map_err(|e| e.to_string())?;

        let (tx, rx) = mpsc::sync_channel::<CollectorEvent>(CHANNEL_CAPACITY);
        let epoch = Instant::now();
        let overflow = Arc::new(OverflowTracker::new());

        let hook_pump = HookPumpHandle::start_with_epoch(tx.clone(), epoch, Arc::clone(&overflow))?;

        let latest_capsule = Arc::new(Mutex::new(LiveCapsuleState::default()));
        let controls = Arc::new(PendingControls::default());
        let paused_until = Arc::new(Mutex::new(None::<Instant>));

        let latest_bg = Arc::clone(&latest_capsule);
        let controls_bg = Arc::clone(&controls);
        let paused_until_bg = Arc::clone(&paused_until);
        let overflow_bg = Arc::clone(&overflow);
        let tx_bg = tx.clone();

        let worker_join = thread::Builder::new()
            .name("daydial-collector".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                run_collector_worker(
                    opts,
                    store,
                    epoch,
                    rx,
                    tx_bg,
                    overflow_bg,
                    latest_bg,
                    controls_bg,
                    paused_until_bg,
                );
            })
            .map_err(|e| format!("failed to spawn daydial-collector: {e}"))?;

        Ok(Self {
            tx,
            overflow,
            latest_capsule,
            controls,
            paused_until,
            hook_pump: Some(hook_pump),
            worker_join: Some(worker_join),
        })
    }

    pub fn recording_failed(&self) -> bool {
        self.controls.recording_failed.load(Ordering::Relaxed)
            || self.worker_join.as_ref().is_none_or(|worker| worker.is_finished())
    }

    pub fn latest_capsule(&self) -> LiveCapsuleState {
        self.latest_capsule
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn reload_config(&self, cfg: AppConfig) {
        self.controls.set_config(cfg);
        let _ = self.tx.try_send(CollectorEvent::ReloadConfig);
    }

    /// Live-toggles the opt-in Browser UIA domain reader thread (`daydial-uia`) on the running
    /// daemon without restarting: spawns `daydial-uia` when `true` and stops/joins it when `false`.
    pub fn set_browser_uia_enabled(&self, enabled: bool) {
        self.controls.set_uia_toggle(enabled);
        let _ = self.tx.try_send(CollectorEvent::ReloadConfig);
    }

    pub fn reload_rules(&self, rules: RulesConfig) {
        self.controls.set_rules(rules);
        let _ = self.tx.try_send(CollectorEvent::ReloadRules);
    }

    /// Pauses collection indefinitely (`None`) or for a fixed duration (`Some(dur)`),
    /// auto-resuming automatically when the timer elapses.
    pub fn pause_for(&self, duration: Option<Duration>) {
        let valid_dur = duration.filter(|d| !d.is_zero());
        if let Ok(mut until) = self.paused_until.lock() {
            *until = valid_dur.map(|d| Instant::now() + d);
        }
        self.controls.set_pause_cmd(PauseCommand::Pause(valid_dur));
        let _ = self.tx.try_send(CollectorEvent::SetPaused(true));
    }

    /// Resumes collection immediately (cancelling any active timed pause).
    pub fn resume(&self) {
        if let Ok(mut until) = self.paused_until.lock() {
            *until = None;
        }
        self.controls.set_pause_cmd(PauseCommand::Resume);
        let _ = self.tx.try_send(CollectorEvent::SetPaused(false));
    }

    /// Returns remaining seconds of an active timed pause, or `None` if not paused / indefinite.
    pub fn pause_remaining_secs(&self) -> Option<u32> {
        let until = (*self.paused_until.lock().ok()?)?;
        let now = Instant::now();
        if until > now {
            let secs = until.duration_since(now).as_secs();
            if secs == 0 {
                None
            } else {
                Some(secs.min(u32::MAX as u64) as u32)
            }
        } else {
            None
        }
    }

    pub fn set_paused(&self, paused: bool) {
        if paused {
            self.pause_for(None);
        } else {
            self.resume();
        }
    }

    pub fn flush_now(&self) {
        self.controls.request_flush();
        let _ = self.tx.try_send(CollectorEvent::FlushNow);
    }

    /// Reconciles the running collector against `cache/purge_journal.json` and on-disk daily logs
    /// so purged apps/dates/cutoffs drop or truncate affected in-memory active state immediately.
    pub fn sync_after_purge(&self) {
        self.controls.request_purge_sync();
        let _ = self.tx.try_send(CollectorEvent::Wakeup);
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        dispatch_collector_event(&self.tx, &self.overflow, CollectorEvent::Shutdown);
        if let Some(pump) = self.hook_pump.take() {
            pump.stop();
        }
        if let Some(join) = self.worker_join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for CollectorHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_collector_worker(
    opts: CollectorOptions,
    store: DataStore,
    epoch: Instant,
    rx: Receiver<CollectorEvent>,
    tx_self: SyncSender<CollectorEvent>,
    overflow: Arc<OverflowTracker>,
    latest_capsule: Arc<Mutex<LiveCapsuleState>>,
    controls: Arc<PendingControls>,
    paused_until: Arc<Mutex<Option<Instant>>>,
) {
    let clock = OsClock::new(epoch);
    let mut inspector = Win32WindowInspector::os_default();
    let mut probe = OsIdleProbe::new();
    let today = clock.now_wall().date_naive();

    let mut engine = CollectorEngine::new(opts.config.clone(), opts.rules.clone(), today);
    let initial_dict = store.load_app_path_dict();
    let initial_app_paths = store.load_app_paths();
    engine.seed_app_path_dict(initial_dict, &initial_app_paths);
    if let Ok(existing) = store.read_day_segments_effective(today) {
        engine.seed_today_segments(existing);
    }

    // Write-before-publish salted executable `PathId` dictionary (`cache/app_path_dict.json`)
    let dict_store = store.clone();
    engine.set_path_dict_persister(Some(move |exe: &str, full_path: &str| {
        dict_store.record_app_path_entry(exe, full_path)
    }));

    // Lazy executable path cache (`cache/app_paths.json`) for crisp real Win32 app icons:
    // pre-seed valid `(exe, full_path)` entries so steady-state tracking performs zero disk I/O
    // while immediately refreshing paths when auto-updating apps change version directories.
    let path_store = store.clone();
    engine.seed_recorded_app_paths(
        initial_app_paths
            .into_iter()
            .filter(|(_, full_path)| {
                !is_uwp_host_exe_path(full_path) && std::path::Path::new(full_path).exists()
            }),
    );
    engine.set_app_path_recorder(Some(move |exe: &str, full_path: &str| {
        if std::path::Path::new(full_path).exists() {
            let _ = path_store.record_app_path(exe, full_path);
        }
    }));

    // Opt-in UIA reader: strictly NOT spawned when `enable_browser_uia == false` (default)!
    let uia_handle: Arc<Mutex<Option<UiaReaderHandle>>> = Arc::new(Mutex::new(None));
    sync_uia_thread(
        opts.config.collector.enable_browser_uia,
        &uia_handle,
        &tx_self,
        &mut engine,
    );

    let initial_purge_gen = store.load_purge_journal().generation;
    let initial_min_seg_secs = engine.config.collector.min_segment_secs;
    let mut sink = PersistentSink {
        controls: Arc::clone(&controls),
        tx_wakeup: tx_self.clone(),
        store,
        latest_capsule,
        notify_hwnd: opts.notify_hwnd,
        notify_msg: opts.notify_msg,
        panel_data_msg: opts.panel_data_msg,
        last_persisted_live: None,
        last_capsule: None,
        seen_purge_gen: initial_purge_gen,
        min_segment_secs: initial_min_seg_secs,
    };
    let mut source = ChannelEventSource { rx };

    'worker: loop {
        let timeout = loop {
            if engine.drain_critical_overflow(
                &overflow,
                &clock,
                &mut inspector,
                &mut probe,
                &mut sink,
            ) {
                break 'worker;
            }
            let t = engine.next_wait_timeout(clock.now_mono());
            if t.is_none() {
                std::sync::atomic::fence(Ordering::SeqCst);
                if overflow.has_critical_edges() {
                    continue;
                }
            }
            break t;
        };
        let received = source.recv_timeout(timeout);

        // Drain critical lifecycle edges immediately upon wakeup so Lock / DisplayOff /
        // Suspend / Shutdown can never be delayed or outrun by a saturated UI event burst.
        if engine.drain_critical_overflow(
            &overflow,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        ) {
            break;
        }

        // Drain any queued control updates on EVERY loop turn so full-channel `try_send`
        // drops or rapid pause/resume toggles can never lose or reorder control state.
        if let Some(mut taken) = controls.take_all() {
            let purge_sync = taken.purge_sync;
            taken.purge_sync = false;
            if purge_sync {
                let now_mono = clock.now_mono();
                let now_unix = clock.now_wall().timestamp();
                sink.reconcile_purges(&mut engine, now_unix, now_mono);
            }
            let reload_today_effective = taken.rules.is_some();
            let config_changed = taken.config.is_some();
            if let Some(want_uia) = apply_taken_controls(
                taken,
                &mut engine,
                &clock,
                &mut inspector,
                &mut probe,
                &mut sink,
            ) {
                sync_uia_thread(want_uia, &uia_handle, &tx_self, &mut engine);
                if want_uia {
                    engine.maybe_trigger_uia(clock.now_mono());
                }
            }
            if config_changed {
                sink.min_segment_secs = engine.config.collector.min_segment_secs;
            }
            if reload_today_effective {
                if let Ok(effective) = sink.store.read_day_segments_effective(engine.today_date()) {
                    engine.seed_today_segments(effective);
                    let _ = engine.handle_event(
                        CollectorEvent::ReloadRules,
                        &clock,
                        &mut inspector,
                        &mut probe,
                        &mut sink,
                    );
                }
            }
        }

        match received {
            Some(ev) => {
                if matches!(ev, CollectorEvent::Wakeup) {
                    engine.recover_foreground_overflow(
                        &overflow,
                        &clock,
                        &mut inspector,
                        &mut probe,
                        &mut sink,
                    );
                    continue;
                }
                if matches!(
                    ev,
                    CollectorEvent::ReloadConfig
                        | CollectorEvent::ReloadRules
                        | CollectorEvent::SetPaused(_)
                        | CollectorEvent::FlushNow
                ) {
                    continue;
                }
                if engine.handle_event(ev, &clock, &mut inspector, &mut probe, &mut sink) {
                    break;
                }
                if engine.drain_critical_overflow(
                    &overflow,
                    &clock,
                    &mut inspector,
                    &mut probe,
                    &mut sink,
                ) {
                    break;
                }
                engine.recover_foreground_overflow(
                    &overflow,
                    &clock,
                    &mut inspector,
                    &mut probe,
                    &mut sink,
                );
            }
            None => {
                let was_paused = engine.is_paused();
                engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
                if was_paused && !engine.is_paused() {
                    if let Ok(mut until) = paused_until.lock() {
                        *until = None;
                    }
                }
                if engine.drain_critical_overflow(
                    &overflow,
                    &clock,
                    &mut inspector,
                    &mut probe,
                    &mut sink,
                ) {
                    break;
                }
                engine.recover_foreground_overflow(
                    &overflow,
                    &clock,
                    &mut inspector,
                    &mut probe,
                    &mut sink,
                );
            }
        }
    }

    // Stop optional UIA thread cleanly before exiting worker
    engine.set_uia_trigger::<fn(RawHwnd, u64, String)>(None);
    if let Ok(mut slot) = uia_handle.lock() {
        if let Some(handle) = slot.take() {
            handle.stop();
        }
    };
}

fn sync_uia_thread(
    enable: bool,
    uia_slot: &Arc<Mutex<Option<UiaReaderHandle>>>,
    tx_self: &SyncSender<CollectorEvent>,
    engine: &mut CollectorEngine,
) {
    if enable {
        let mut needs_spawn = false;
        if let Ok(slot) = uia_slot.lock() {
            needs_spawn = slot.is_none();
        }
        if needs_spawn {
            if let Ok(handle) = UiaReaderHandle::start(tx_self.clone()) {
                if let Ok(mut slot) = uia_slot.lock() {
                    *slot = Some(handle);
                }
            }
        }
        let slot_cb = Arc::clone(uia_slot);
        engine.set_uia_trigger(Some(move |hwnd: RawHwnd, hash: u64, exe: String| {
            if let Ok(slot) = slot_cb.lock() {
                if let Some(h) = slot.as_ref() {
                    h.request_probe(hwnd, hash, exe);
                }
            }
        }));
    } else {
        engine.set_uia_trigger::<fn(RawHwnd, u64, String)>(None);
        if let Ok(mut slot) = uia_slot.lock() {
            if let Some(handle) = slot.take() {
                handle.stop();
            }
        }
    }
}

// ============================================================================
// Full 5-Suite Headless Integration & Unit Test Matrix (Zero Live Desktop!)
// ============================================================================

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use chrono::{DateTime, Local, TimeZone};
    use daydial_core::model::CollectorConfig;

    use super::*;
    use crate::traits::NotificationState;
    use crate::uwp::Win32WindowInspector;
    use crate::ProcessInspector;

    struct TestClock {
        mono_ms: u64,
        wall_unix: i64,
        tick_u32: u32,
    }

    impl TestClock {
        fn at_local(y: i32, m: u32, d: u32, h: u32, min: u32, sec: u32) -> Self {
            let dt = Local.with_ymd_and_hms(y, m, d, h, min, sec).earliest().unwrap();
            Self {
                mono_ms: 0,
                wall_unix: dt.timestamp(),
                tick_u32: 100_000,
            }
        }

        fn advance_ms(&mut self, ms: u64) {
            self.mono_ms += ms;
            self.wall_unix += (ms / 1000) as i64;
            self.tick_u32 = self.tick_u32.wrapping_add(ms as u32);
        }

        fn advance_secs(&mut self, secs: u64) {
            self.advance_ms(secs * 1000);
        }
    }

    impl Clock for TestClock {
        fn now_mono(&self) -> Duration {
            Duration::from_millis(self.mono_ms)
        }
        fn now_wall(&self) -> DateTime<Local> {
            Local.timestamp_opt(self.wall_unix, 0).earliest().unwrap()
        }
        fn tick_count_u32(&self) -> u32 {
            self.tick_u32
        }
    }

    #[derive(Default)]
    struct TestProcessInspector {
        pids: HashMap<RawHwnd, u32>,
        titles: HashMap<RawHwnd, String>,
        classes: HashMap<RawHwnd, String>,
        cloaked: HashMap<RawHwnd, bool>,
        children: HashMap<RawHwnd, Vec<(RawHwnd, u32, String, bool)>>,
        images: HashMap<u32, Result<PathBuf, u32>>,
        snapshots: HashMap<u32, String>,
    }

    impl TestProcessInspector {
        fn add_win(&mut self, hwnd: RawHwnd, pid: u32, exe_path: &str, title: &str, class: &str) {
            self.pids.insert(hwnd, pid);
            self.titles.insert(hwnd, title.into());
            self.classes.insert(hwnd, class.into());
            self.images.insert(pid, Ok(PathBuf::from(exe_path)));
        }
    }

    impl ProcessInspector for TestProcessInspector {
        fn root_window(&self, hwnd: RawHwnd) -> RawHwnd {
            hwnd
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
            self.images.get(&pid).cloned().unwrap_or(Err(5))
        }
        fn snapshot_pid_basename(&mut self, pid: u32) -> Option<String> {
            self.snapshots.get(&pid).cloned()
        }
        fn file_description(&mut self, _path: &Path) -> Option<String> {
            None
        }
    }

    struct TestIdleProbe {
        last_input_tick: u32,
        audio_peak: f32,
        notif: NotificationState,
        audio_calls: usize,
    }

    impl TestIdleProbe {
        fn active_at(tick: u32) -> Self {
            Self {
                last_input_tick: tick,
                audio_peak: 0.0,
                notif: NotificationState::Normal,
                audio_calls: 0,
            }
        }
    }

    impl IdleProbe for TestIdleProbe {
        fn last_input_tick_u32(&self) -> Option<u32> {
            Some(self.last_input_tick)
        }
        fn audio_peak(&mut self) -> Option<f32> {
            self.audio_calls += 1;
            Some(self.audio_peak)
        }
        fn notification_state(&mut self) -> NotificationState {
            self.notif
        }
    }

    #[derive(Default)]
    struct MemorySink {
        committed: Vec<ActivitySegment>,
        last_live: Option<LiveState>,
        last_capsule: Option<LiveCapsuleState>,
        live_updates: usize,
        flushes: usize,
    }

    impl SegmentSink for MemorySink {
        fn on_live_update(&mut self, live: &LiveState, capsule: &LiveCapsuleState) {
            self.live_updates += 1;
            self.last_live = Some(live.clone());
            self.last_capsule = Some(capsule.clone());
        }
        fn on_segment_commit(&mut self, seg: ActivitySegment) {
            self.committed.push(seg);
        }
        fn on_flush(&mut self) {
            self.flushes += 1;
        }
    }

    #[test]
    fn ignored_foreground_ends_previous_work_without_crediting_the_gap() {
        let mut clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, r"C:\Apps\Code.exe", "main.rs - alpha - Visual Studio Code", "Editor");
        raw.add_win(2, 20, r"C:\Apps\Hidden.exe", "Excluded", "Hidden");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(2));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut rules = RulesConfig::default();
        rules.ignore_apps.push("hidden.exe".into());
        let mut engine = CollectorEngine::new(AppConfig::default(), rules, clock.now_wall().date_naive());
        for (hwnd, seconds) in [(1, 600), (2, 1200)] {
            engine.handle_event(CollectorEvent::ForegroundChanged { hwnd, at_mono: clock.now_mono() },
                &clock, &mut inspector, &mut probe, &mut sink);
            clock.advance_secs(seconds);
            probe.last_input_tick = clock.tick_u32;
        }
        engine.handle_event(CollectorEvent::Shutdown, &clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(sink.committed.len(), 1);
        assert_eq!(sink.committed[0].duration_secs(), 600);
    }

    #[test]
    fn suite1_debounce_absorbs_transient_and_preserves_exact_switch_boundary() {
        let mut clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let t0 = clock.wall_unix;
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "engine.rs - time-trace - Visual Studio Code", "Chrome_WidgetWin_1");
        raw.add_win(2, 20, "C:\\Apps\\WeChat.exe", "微信", "WeChatMainWndForPC");
        raw.add_win(3, 30, "C:\\Windows\\explorer.exe", "Taskbar", "Shell_TrayWnd");

        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        // Start in VS Code at t0
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(10);
        probe.last_input_tick = clock.tick_u32;

        // Transient switch to WeChat for 400ms then back to VS Code -> MUST NOT split VS Code!
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 2, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(400);
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(5);
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert!(sink.committed.is_empty(), "transient <1.5s switch must not split active segment");

        // Shell_TrayWnd (Alt+Tab / taskbar glance) -> MUST NOT split!
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 3, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(5);
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert!(sink.committed.is_empty());

        // Real switch to WeChat lasting >= 1.5s: boundary MUST be exact t_switch (NOT t_switch + 1.5s)
        let t_switch = clock.wall_unix;
        probe.last_input_tick = clock.tick_u32;
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 2, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(1600);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);

        assert_eq!(sink.committed.len(), 1);
        assert_eq!(sink.committed[0].app, "code.exe");
        assert_eq!(sink.committed[0].s, t0);
        assert_eq!(sink.committed[0].e, t_switch);
        assert_eq!(engine.active_segment().unwrap().app, "wechat.exe");
        assert_eq!(engine.active_segment().unwrap().s, t_switch);
    }

    #[test]
    fn suite1_anti_starvation_cap_and_midnight_split() {
        let mut clock = TestClock::at_local(2026, 12, 1, 23, 59, 30);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "a.rs - projA - Visual Studio Code", "Chrome_WidgetWin_1");
        raw.add_win(2, 20, "C:\\Apps\\chrome.exe", "Page 1 - Google Chrome", "Chrome_WidgetWin_1");
        raw.add_win(3, 30, "C:\\Apps\\chrome.exe", "Page 2 - Google Chrome", "Chrome_WidgetWin_1");

        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        // Open VS Code at 23:59:30, close at 00:01:10 -> splits cleanly at 00:00:00!
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(100); // 00:01:10 next day
        probe.last_input_tick = clock.tick_u32;
        engine.handle_event(CollectorEvent::Shutdown, &clock, &mut inspector, &mut probe, &mut sink);

        assert_eq!(sink.committed.len(), 2);
        assert_eq!(sink.committed[0].duration_secs(), 30);
        assert_eq!(sink.committed[1].duration_secs(), 70);
        assert_eq!(sink.committed[0].e, sink.committed[1].s);

        // Anti-starvation cap: flip distinct targets every 600ms -> MUST commit by 5000ms
        let mut clock2 = TestClock::at_local(2026, 12, 2, 9, 0, 0);
        let mut sink2 = MemorySink::default();
        let mut probe2 = TestIdleProbe::active_at(clock2.tick_u32);
        let mut engine2 = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock2.now_wall().date_naive(),
        );
        engine2.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock2.now_mono() },
            &clock2, &mut inspector, &mut probe2, &mut sink2,
        );
        clock2.advance_secs(10);
        for i in 0..10 {
            let h = if i % 2 == 0 { 2 } else { 3 };
            probe2.last_input_tick = clock2.tick_u32;
            engine2.handle_event(
                CollectorEvent::ForegroundChanged { hwnd: h, at_mono: clock2.now_mono() },
                &clock2, &mut inspector, &mut probe2, &mut sink2,
            );
            clock2.advance_ms(600);
            engine2.tick(&clock2, &mut inspector, &mut probe2, &mut sink2);
        }
        assert!(
            !sink2.committed.is_empty(),
            "5s max_debounce_hold_ms must force commit during continuous flipping"
        );
    }

    #[test]
    fn suite2_uwp_splash_re_inspects_after_debounce_expiry() {
        let mut clock = TestClock::at_local(2026, 12, 1, 11, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(10, 100, "C:\\Windows\\System32\\ApplicationFrameHost.exe", "Settings", "ApplicationFrameWindow");
        // Initially 0 children (splash screen!)
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(10));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 10, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        // Held in pending because UWP splash is unresolved
        assert!(engine.active_segment().is_none());

        // Real UWP CoreWindow attaches before 1.5s!
        inspector.inner_mut().children.insert(
            10,
            vec![(11, 200, "Windows.UI.Core.CoreWindow".into(), true)],
        );
        inspector.inner_mut().images.insert(
            200,
            Ok(PathBuf::from("C:\\Windows\\ImmersiveControlPanel\\SystemSettings.exe")),
        );

        clock.advance_ms(1600);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);

        let active = engine.active_segment().unwrap();
        assert_eq!(active.app, "systemsettings.exe");
        assert_eq!(active.name, "Windows Settings");
    }

    #[test]
    fn suite3_afk_locked_infinite_wait_and_backfill_cutoff() {
        let mut clock = TestClock::at_local(2026, 12, 1, 14, 0, 0);
        let t0 = clock.wall_unix;
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "lib.rs - trace - Visual Studio Code", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(120); // Active for 2m
        probe.last_input_tick = clock.tick_u32;
        let last_active_ts = clock.wall_unix;

        // Walk away for 5 minutes (no mouse/keyboard)
        clock.advance_secs(300);
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);

        assert_eq!(engine.afk_state(), AfkState::Idle);
        assert_eq!(sink.committed.len(), 1);
        assert_eq!(sink.committed[0].s, t0);
        // Backfilled cutoff excludes the 5-minute AFK tail!
        assert_eq!(sink.committed[0].e, last_active_ts);

        // Lock screen -> next_wait_timeout() MUST be None (INFINITE wait = 0.0% CPU overnight!)
        engine.handle_event(
            CollectorEvent::SessionLocked { at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        assert_eq!(engine.next_wait_timeout(clock.now_mono()), None);
    }

    #[test]
    fn suite5_opt_in_uia_dwell_and_retroactive_domain_enrichment() {
        let mut clock = TestClock::at_local(2026, 12, 1, 15, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(50, 500, "C:\\Apps\\chrome.exe", "Internal Wiki - Google Chrome", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(50));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        // Default config has enable_browser_uia == false -> trigger MUST NEVER fire!
        let triggered = Arc::new(Mutex::new(Vec::<(RawHwnd, u64, String)>::new()));
        let t_clone = Arc::clone(&triggered);
        let mut cfg = AppConfig::default();
        assert!(!cfg.collector.enable_browser_uia);

        let mut engine_off = CollectorEngine::new(
            cfg.clone(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );
        engine_off.set_uia_trigger(Some(move |h, hash, exe| {
            t_clone.lock().unwrap().push((h, hash, exe));
        }));
        engine_off.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 50, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(5);
        probe.last_input_tick = clock.tick_u32;
        engine_off.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert!(triggered.lock().unwrap().is_empty(), "UIA must not trigger when disabled");

        // Now opt-in (`enable_browser_uia = true`) with 2000ms dwell
        cfg.collector = CollectorConfig {
            enable_browser_uia: true,
            uia_dwell_ms: 2000,
            ..CollectorConfig::default()
        };
        let t_clone2 = Arc::clone(&triggered);
        let mut engine_on = CollectorEngine::new(
            cfg,
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );
        engine_on.set_uia_trigger(Some(move |h, hash, exe| {
            t_clone2.lock().unwrap().push((h, hash, exe));
        }));
        engine_on.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 50, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        // At 1s (< 2s dwell): not yet triggered
        clock.advance_ms(1000);
        probe.last_input_tick = clock.tick_u32;
        engine_on.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert!(triggered.lock().unwrap().is_empty());

        // At 2.1s (>= 2s dwell): triggered once!
        clock.advance_ms(1100);
        probe.last_input_tick = clock.tick_u32;
        engine_on.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(triggered.lock().unwrap().len(), 1);
        let (h, hash, _) = triggered.lock().unwrap()[0].clone();

        // Enrich domain retroactively
        engine_on.handle_event(
            CollectorEvent::DomainEnriched {
                hwnd: h,
                title_hash: hash,
                domain: "wiki.internal.dev".into(),
            },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        let act = engine_on.active_segment().unwrap();
        assert_eq!(act.dom.as_deref(), Some("wiki.internal.dev"));
        assert_eq!(act.src, Some(DomainSource::Uia));
    }

    #[test]
    fn suite1_rapid_terminal_title_spam_and_min_segment_filter() {
        let mut clock = TestClock::at_local(2026, 12, 1, 16, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            10,
            "C:\\Apps\\WindowsTerminal.exe",
            "cargo build [1/50] 2%",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );

        // 50 rapid title updates over 1 second -> MUST produce 0 splits!
        for i in 2..=51 {
            clock.advance_ms(20);
            inspector
                .inner_mut()
                .titles
                .insert(1, format!("cargo build [{i}/50] {}%", i * 2));
            engine.handle_event(
                CollectorEvent::TitleChanged { hwnd: 1, at_mono: clock.now_mono() },
                &clock, &mut inspector, &mut probe, &mut sink,
            );
        }
        assert!(sink.committed.is_empty(), "50 rapid terminal ticks must not split segment");

        // Closing after only 1s (< min_segment_secs = 2) filters micro-noise cleanly!
        engine.handle_event(CollectorEvent::Shutdown, &clock, &mut inspector, &mut probe, &mut sink);
        assert!(sink.committed.is_empty(), "segment < min_segment_secs must be filtered");
    }

    #[test]
    fn suite3_display_off_cuts_immediately_without_lock_and_resumes_on_display_on() {
        let mut clock = TestClock::at_local(2026, 12, 1, 17, 0, 0);
        let t0 = clock.wall_unix;
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "afk.rs - trace - Visual Studio Code", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(45);
        probe.last_input_tick = clock.tick_u32;
        let t_off = clock.wall_unix;

        // Monitor turns off without screen lock -> immediately cuts & stops polling!
        engine.handle_event(
            CollectorEvent::DisplayOff { at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        assert_eq!(engine.afk_state(), AfkState::Locked);
        assert_eq!(engine.next_wait_timeout(clock.now_mono()), None);
        assert_eq!(sink.committed.len(), 1);
        assert_eq!(sink.committed[0].s, t0);
        assert_eq!(sink.committed[0].e, t_off);

        // Display turns back on -> resumes Active and re-probes foreground window!
        clock.advance_secs(600);
        probe.last_input_tick = clock.tick_u32;
        engine.handle_event(
            CollectorEvent::DisplayOn { at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        assert_eq!(engine.afk_state(), AfkState::Active);
        assert_eq!(engine.active_segment().unwrap().app, "code.exe");
    }

    #[test]
    fn suite2_win11_cloaked_uwp_settings_and_start_menu_handoff_update_capsule() {
        use std::sync::atomic::{AtomicIsize, Ordering};

        let mut clock = TestClock::at_local(2026, 12, 1, 18, 0, 0);
        let fg_cell = Arc::new(AtomicIsize::new(1));
        let fg_read = Arc::clone(&fg_cell);

        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "engine.rs - time-trace - Visual Studio Code", "Chrome_WidgetWin_1");
        raw.add_win(2, 20, "C:\\Windows\\System32\\ApplicationFrameHost.exe", "设置", "ApplicationFrameWindow");
        // Initially transiently DWMWA_CLOAKED during Win11 reveal animation + 0 child windows!
        raw.cloaked.insert(2, true);
        raw.add_win(3, 30, "C:\\Windows\\SystemApps\\StartMenuExperienceHost.exe", "开始", "Windows.UI.Core.CoreWindow");
        raw.add_win(4, 20, "C:\\Windows\\System32\\ApplicationFrameHost.exe", "计算器", "ApplicationFrameWindow");

        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, move || {
            Some(fg_read.load(Ordering::Relaxed))
        });
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        // 1. Start in VS Code
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        assert_eq!(sink.last_capsule.as_ref().unwrap().app_name, "VS Code");
        clock.advance_secs(10);
        probe.last_input_tick = clock.tick_u32;

        // 2. Switch to Win11 Settings (`设置`) while DWMWA_CLOAKED is transiently true!
        fg_cell.store(2, Ordering::Relaxed);
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 2, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        // At 300ms follow-up: uncloaked + CoreWindow attached (ACCESS_DENIED -> Toolhelp32)!
        clock.advance_ms(350);
        probe.last_input_tick = clock.tick_u32;
        inspector.inner_mut().cloaked.insert(2, false);
        inspector.inner_mut().children.insert(2, vec![(21, 200, "Windows.UI.Core.CoreWindow".into(), true)]);
        inspector.inner_mut().images.insert(200, Err(5)); // ERROR_ACCESS_DENIED
        inspector.inner_mut().snapshots.insert(200, "SystemSettings.exe".into());
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);

        // After 1.5s debounce: Focus Capsule MUST update to "Windows Settings" (NOT stuck on VS Code!)
        clock.advance_ms(1250);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(engine.active_segment().unwrap().app, "systemsettings.exe");
        assert_eq!(sink.last_capsule.as_ref().unwrap().app_name, "Windows Settings");
        assert_eq!(sink.last_capsule.as_ref().unwrap().label, "Windows Settings");

        // 3. Open Start Menu (`is_shell_chrome`) which hands focus to Calculator (`计算器`) WITHOUT
        //    firing a second EVENT_SYSTEM_FOREGROUND -> 300ms follow-up recovers it automatically!
        clock.advance_secs(5);
        probe.last_input_tick = clock.tick_u32;
        fg_cell.store(3, Ordering::Relaxed);
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 3, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        // Start Menu closes onto Calculator (even with 0 children -> title fallback!)
        fg_cell.store(4, Ordering::Relaxed);
        clock.advance_ms(350);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        // After 1.5s debounce, Capsule updates cleanly to Calculator!
        clock.advance_ms(1600);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(engine.active_segment().unwrap().app, "calculatorapp.exe");
        assert_eq!(sink.last_capsule.as_ref().unwrap().app_name, "Calculator");
    }

    #[test]
    fn suite5_live_browser_uia_toggle_rearms_active_browser_and_updates_live_state() {
        let mut clock = TestClock::at_local(2026, 12, 1, 19, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(60, 600, "C:\\Apps\\msedge.exe", "Rust Programming Language - Personal - Microsoft\u{200B} Edge", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(60));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        // Start with UIA OFF (default)
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );
        let probes = Arc::new(Mutex::new(Vec::<(RawHwnd, u64, String)>::new()));
        let probes_bg = Arc::clone(&probes);
        engine.set_uia_trigger(Some(move |h, hash, exe| {
            probes_bg.lock().unwrap().push((h, hash, exe));
        }));

        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 60, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(3);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert!(probes.lock().unwrap().is_empty(), "UIA OFF must never probe");

        // User toggles UIA ON live without restart!
        engine.set_browser_uia_enabled(true);
        assert!(engine.is_browser_uia_enabled());
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(probes.lock().unwrap().len(), 1, "Live UIA toggle ON must arm active browser probe");

        // UIA delivers hostname -> LiveState.current_segment immediately reflects DomainSource::Uia
        let (h, hash, _) = probes.lock().unwrap()[0].clone();
        engine.handle_event(
            CollectorEvent::DomainEnriched {
                hwnd: h,
                title_hash: hash,
                domain: "rust-lang.org".into(),
            },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        let live_seg = sink.last_live.as_ref().unwrap().current_segment.as_ref().unwrap();
        assert_eq!(live_seg.dom.as_deref(), Some("rust-lang.org"));
        assert_eq!(live_seg.src, Some(DomainSource::Uia));
        assert_eq!(sink.last_capsule.as_ref().unwrap().label, "rust-lang.org");

        // User toggles UIA OFF live
        engine.set_browser_uia_enabled(false);
        assert!(!engine.is_browser_uia_enabled());
    }

    #[test]
    fn suite3_emits_idle_and_locked_away_segments_with_midnight_split() {
        let mut clock = TestClock::at_local(2026, 12, 1, 23, 50, 0);
        let t0 = clock.wall_unix;
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "lib.rs - trace - Visual Studio Code", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        // 1. Active 2m (23:50:00 -> 23:52:00), then Idle for 5m (backfilled to 23:52:00 -> 23:57:00),
        //    then user moves mouse at 23:58:00 -> MUST emit Idle `__system__` segment [23:52:00..23:58:00]!
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(120); // 23:52:00
        probe.last_input_tick = clock.tick_u32;
        let idle_start = clock.wall_unix;

        clock.advance_secs(300); // 23:57:00 -> enters Idle
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(engine.afk_state(), AfkState::Idle);
        assert_eq!(sink.committed.len(), 1);
        assert_eq!(sink.committed[0].s, t0);
        assert_eq!(sink.committed[0].e, idle_start);

        // Resume at 23:58:00 -> emits 6-min Idle away segment!
        clock.advance_secs(60); // 23:58:00
        probe.last_input_tick = clock.tick_u32;
        let resume1 = clock.wall_unix;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(engine.afk_state(), AfkState::Active);
        assert_eq!(sink.committed.len(), 2);
        assert_eq!(sink.committed[1].app, "__system__");
        assert_eq!(sink.committed[1].state, SegmentState::Idle);
        assert_eq!(sink.committed[1].cat, Some(Category::IdleAfk));
        assert_eq!(sink.committed[1].s, idle_start);
        assert_eq!(sink.committed[1].e, resume1);

        // 2. Lock screen at 23:59:00 and unlock at 00:02:00 -> MUST emit midnight-split Locked segments!
        clock.advance_secs(60); // 23:59:00
        probe.last_input_tick = clock.tick_u32;
        let lock_ts = clock.wall_unix;
        engine.handle_event(
            CollectorEvent::SessionLocked { at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(180); // 00:02:00 next day
        probe.last_input_tick = clock.tick_u32;
        engine.handle_event(
            CollectorEvent::SessionUnlocked { at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );

        let locked_segs: Vec<&ActivitySegment> = sink
            .committed
            .iter()
            .filter(|s| s.state == SegmentState::Locked)
            .collect();
        assert_eq!(locked_segs.len(), 2, "cross-midnight lock must split into 2 Locked segments");
        assert_eq!(locked_segs[0].app, "__system__");
        assert_eq!(locked_segs[0].s, lock_ts);
        assert_eq!(locked_segs[0].duration_secs(), 60);
        assert_eq!(locked_segs[1].duration_secs(), 120);
        assert_eq!(locked_segs[0].e, locked_segs[1].s);
    }

    #[test]
    fn suite5_uia_rejects_stale_cross_tab_title_hash_mismatch() {
        let mut clock = TestClock::at_local(2026, 12, 1, 18, 8, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(70, 700, "C:\\Apps\\brave.exe", "起始页 - Brave", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(70));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut cfg = AppConfig::default();
        cfg.collector.enable_browser_uia = true;
        let mut engine = CollectorEngine::new(
            cfg,
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 70, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        let tab_a_hash = fnv1a_64("起始页 - Brave");

        // User switches to Tab B (different title, dom = None) on the SAME browser HWND
        clock.advance_ms(500);
        inspector
            .inner_mut()
            .titles
            .insert(70, "Another Unclassified Page - Brave".into());
        engine.handle_event(
            CollectorEvent::TitleChanged { hwnd: 70, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );

        // Delayed UIA reply from Tab A arrives -> MUST BE REJECTED because title_hash != Tab B!
        engine.handle_event(
            CollectorEvent::DomainEnriched {
                hwnd: 70,
                title_hash: tab_a_hash,
                domain: "startpage.0061026.xyz".into(),
            },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        assert_eq!(
            engine.active_segment().unwrap().dom,
            None,
            "stale UIA reply from Tab A must NEVER stamp Tab B"
        );
    }

    #[test]
    fn suite1_filters_trace_panel_powertoys_and_prevents_terminal_micro_splits() {
        let mut clock = TestClock::at_local(2026, 12, 1, 17, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\WindowsTerminal.exe", "agy · 15:47", "CASCADIA_HOSTING_WINDOW_CLASS");
        raw.add_win(2, 20, "C:\\Apps\\trace.exe", "Trace", "TracePanelClass");
        raw.add_win(3, 30, "C:\\Apps\\PowerToys.PowerLauncher.exe", "PowerToys.Run", "HwndWrapper");
        raw.add_win(4, 40, "C:\\Windows\\explorer.exe", "", "CabinetWClass");

        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );

        // Same-tab volatile clock & Braille spinner ticks + Trace Panel + PowerToys Run + Desktop
        for title in ["⠋ agy · 15:47", "⠙ agy · 15:48", "⠹ agy · 15:49", "agy · 15:50"] {
            clock.advance_secs(3);
            probe.last_input_tick = clock.tick_u32;
            inspector.inner_mut().titles.insert(1, title.into());
            engine.handle_event(
                CollectorEvent::TitleChanged { hwnd: 1, at_mono: clock.now_mono() },
                &clock, &mut inspector, &mut probe, &mut sink,
            );
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }

        for noise_hwnd in [2, 3, 4] {
            clock.advance_secs(4);
            probe.last_input_tick = clock.tick_u32;
            engine.handle_event(
                CollectorEvent::ForegroundChanged { hwnd: noise_hwnd, at_mono: clock.now_mono() },
                &clock, &mut inspector, &mut probe, &mut sink,
            );
            clock.advance_secs(3);
            probe.last_input_tick = clock.tick_u32;
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }

        assert!(
            sink.committed.is_empty(),
            "same-tab terminal clock/spinner ticks, trace.exe panel, PowerToys Run, and empty explorer must produce 0 splits"
        );
        assert_eq!(engine.active_segment().unwrap().app, "windowsterminal.exe");
    }

    #[test]
    fn gap5_timed_pause_auto_resumes_and_updates_countdown() {
        let mut clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let t0 = clock.wall_unix;
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "main.rs - trace - Visual Studio Code", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(60);
        probe.last_input_tick = clock.tick_u32;

        // Pause for 30 minutes (1800s) -> closes active segment, exposes remaining countdown, finite wait timeout
        engine.pause_for(
            Some(Duration::from_secs(1800)),
            clock.now_mono(),
            clock.wall_unix,
            &mut sink,
        );
        assert!(engine.is_paused());
        assert_eq!(engine.pause_remaining_secs(clock.now_mono()), Some(1800));
        assert!(engine.next_wait_timeout(clock.now_mono()).is_some());
        assert_eq!(sink.committed.len(), 1);
        assert_eq!(sink.committed[0].s, t0);
        assert_eq!(sink.last_capsule.as_ref().unwrap().status, CapsuleStatus::Paused);
        assert_eq!(sink.last_capsule.as_ref().unwrap().streak_secs, 1800);

        // Advance 10 minutes: still paused with 1200s remaining (20m)
        clock.advance_secs(600);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert!(engine.is_paused());
        assert_eq!(engine.pause_remaining_secs(clock.now_mono()), Some(1200));
        assert_eq!(sink.last_capsule.as_ref().unwrap().streak_secs, 1200);

        // Advance remaining 20 minutes -> auto-resumes and re-opens active foreground window!
        clock.advance_secs(1200);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert!(!engine.is_paused());
        assert_eq!(engine.pause_remaining_secs(clock.now_mono()), None);
        assert_eq!(engine.active_segment().unwrap().app, "code.exe");

        // Indefinite pause (`None`) -> next_wait_timeout MUST be None (INFINITE, 0% CPU)
        engine.pause_for(None, clock.now_mono(), clock.wall_unix, &mut sink);
        assert!(engine.is_paused());
        assert_eq!(engine.pause_remaining_secs(clock.now_mono()), None);
        assert_eq!(engine.next_wait_timeout(clock.now_mono()), None);
    }

    #[test]
    fn gap4_lazy_app_path_recorder_fires_once_per_unique_exe() {
        let mut clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "a.rs - trace - Visual Studio Code", "Chrome_WidgetWin_1");
        raw.add_win(2, 20, "C:\\Apps\\brave.exe", "GitHub - Brave", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let recorded = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let rec_bg = Arc::clone(&recorded);
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );
        engine.set_app_path_recorder(Some(move |exe: &str, path: &str| {
            rec_bg.lock().unwrap().push((exe.to_string(), path.to_string()));
        }));

        // Observe Code.exe twice and brave.exe once -> records exactly 2 unique entries!
        for h in [1, 1, 2, 1] {
            clock.advance_secs(2);
            probe.last_input_tick = clock.tick_u32;
            engine.handle_event(
                CollectorEvent::ForegroundChanged { hwnd: h, at_mono: clock.now_mono() },
                &clock, &mut inspector, &mut probe, &mut sink,
            );
        }
        let entries = recorded.lock().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], ("code.exe".into(), "C:\\Apps\\Code.exe".into()));
        assert_eq!(entries[1], ("brave.exe".into(), "C:\\Apps\\brave.exe".into()));
        drop(entries);

        // Pre-seeded exe with matching path must NEVER trigger recorder callback again (0 steady-state I/O)
        let mut engine2 = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );
        engine2.seed_recorded_app_paths(vec![(
            "CODE.EXE".to_string(),
            "C:\\Apps\\Code.exe".to_string(),
        )]);
        let rec2 = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let rec2_bg = Arc::clone(&rec2);
        engine2.set_app_path_recorder(Some(move |exe: &str, path: &str| {
            rec2_bg.lock().unwrap().push((exe.to_string(), path.to_string()));
        }));
        engine2.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        assert!(rec2.lock().unwrap().is_empty());

        // Auto-updated exe moving to a new versioned directory MUST update cache in-place
        let mut engine3 = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );
        engine3.seed_recorded_app_paths(vec![(
            "gemini.exe".to_string(),
            "C:\\Users\\dev\\AppData\\Local\\Google\\Gemini\\app-1.26.0\\Gemini.exe".to_string(),
        )]);
        let rec3 = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let rec3_bg = Arc::clone(&rec3);
        engine3.set_app_path_recorder(Some(move |exe: &str, path: &str| {
            rec3_bg.lock().unwrap().push((exe.to_string(), path.to_string()));
        }));
        let mut raw_gem = TestProcessInspector::default();
        raw_gem.add_win(
            3,
            30,
            "C:\\Users\\dev\\AppData\\Local\\Google\\Gemini\\app-1.27.4\\Gemini.exe",
            "Gemini",
            "Chrome_WidgetWin_1",
        );
        // Unresolved UWP window must never record `ApplicationFrameHost.exe`
        raw_gem.add_win(
            4,
            40,
            "C:\\Windows\\System32\\ApplicationFrameHost.exe",
            "计算器",
            "ApplicationFrameWindow",
        );
        let mut insp_gem = Win32WindowInspector::with_foreground_provider(raw_gem, || Some(3));
        clock.advance_secs(2);
        probe.last_input_tick = clock.tick_u32;
        engine3.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 3, at_mono: clock.now_mono() },
            &clock, &mut insp_gem, &mut probe, &mut sink,
        );
        clock.advance_secs(2);
        probe.last_input_tick = clock.tick_u32;
        engine3.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 3, at_mono: clock.now_mono() },
            &clock, &mut insp_gem, &mut probe, &mut sink,
        );
        clock.advance_secs(2);
        probe.last_input_tick = clock.tick_u32;
        engine3.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 4, at_mono: clock.now_mono() },
            &clock, &mut insp_gem, &mut probe, &mut sink,
        );
        assert_eq!(
            *rec3.lock().unwrap(),
            vec![(
                "gemini.exe".to_string(),
                "C:\\Users\\dev\\AppData\\Local\\Google\\Gemini\\app-1.27.4\\Gemini.exe".to_string()
            )]
        );
    }

    #[test]
    fn gap2_record_window_titles_false_keeps_parsing_but_clears_persisted_title() {
        let mut clock = TestClock::at_local(2026, 12, 1, 14, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            10,
            "C:\\Apps\\Code.exe",
            "secret_salary_calc.rs - time-trace - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        raw.add_win(
            2,
            20,
            "C:\\Apps\\brave.exe",
            "Pull requests · octocat/time-trace - Brave",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut cfg = AppConfig::default();
        cfg.collector.record_window_titles = false;

        let mut engine = CollectorEngine::new(
            cfg,
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        // 1) Focus VS Code -> in-memory parsing extracts `time-trace` project & Engineering,
        //    while `LiveState.current_segment.title` is strictly empty!
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        let live_seg = sink
            .last_live
            .as_ref()
            .and_then(|l| l.current_segment.as_ref())
            .expect("live segment present");
        assert_eq!(live_seg.title, "", "live_state.json must not persist raw window title");
        assert_eq!(live_seg.proj.as_deref(), Some("time-trace"));
        assert_eq!(live_seg.cat, Some(Category::Engineering));
        assert_eq!(sink.last_capsule.as_ref().unwrap().label, "time-trace");

        // 2) Switch to Brave GitHub PR tab -> commits VS Code with empty title + intact project,
        //    and live Brave segment keeps clean repo `time-trace` & `github.com` domain with empty title!
        clock.advance_secs(45);
        probe.last_input_tick = clock.tick_u32;
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 2, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(2000);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);

        assert_eq!(sink.committed.len(), 1);
        assert_eq!(sink.committed[0].app, "code.exe");
        assert_eq!(sink.committed[0].title, "", "JSONL segment must not persist raw window title");
        assert_eq!(sink.committed[0].proj.as_deref(), Some("time-trace"));
        assert_eq!(sink.committed[0].cat, Some(Category::Engineering));

        // 3) Flush via Shutdown -> commits Brave segment with `proj = Some("time-trace")`,
        //    `dom = Some("github.com")`, and `title == ""`!
        clock.advance_secs(30);
        probe.last_input_tick = clock.tick_u32;
        engine.handle_event(
            CollectorEvent::Shutdown,
            &clock, &mut inspector, &mut probe, &mut sink,
        );

        assert_eq!(sink.committed.len(), 2);
        assert_eq!(sink.committed[1].app, "brave.exe");
        assert_eq!(sink.committed[1].title, "");
        assert_eq!(sink.committed[1].proj.as_deref(), Some("time-trace"));
        assert_eq!(sink.committed[1].dom.as_deref(), Some("github.com"));
        assert_eq!(sink.committed[1].cat, Some(Category::Engineering));
    }

    #[test]
    fn tracks_distraction_and_continuous_screen_streaks_and_resets_on_lock() {
        let mut clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            10,
            "C:\\Apps\\Code.exe",
            "engine.rs - daydial - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        raw.add_win(
            2,
            20,
            "C:\\Apps\\WeChat.exe",
            "WeChat",
            "WeChatMainWndForPC",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock.now_wall().date_naive(),
        );

        // 1) Start in VS Code for 200s (4 × 50s ticks) -> continuous screen grows, distraction stays 0
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        for _ in 0..4 {
            clock.advance_secs(50);
            probe.last_input_tick = clock.tick_u32;
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }
        let c1 = sink.last_capsule.as_ref().unwrap();
        assert_eq!(c1.distraction_streak_secs, 0);
        assert!(c1.continuous_screen_secs >= 200, "got {}", c1.continuous_screen_secs);

        // 2) Switch to WeChat (default CommsChat distraction) and stay 120s
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 2, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(2000);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        for _ in 0..3 {
            clock.advance_secs(40);
            probe.last_input_tick = clock.tick_u32;
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }
        let c2 = sink.last_capsule.as_ref().unwrap();
        assert!(c2.distraction_streak_secs >= 120, "got {}", c2.distraction_streak_secs);
        assert!(c2.continuous_screen_secs >= 320, "got {}", c2.continuous_screen_secs);

        // 3) Return to VS Code -> distraction streak clears immediately, continuous screen keeps running
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(2000);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        let c3 = sink.last_capsule.as_ref().unwrap();
        assert_eq!(c3.distraction_streak_secs, 0);
        assert!(c3.continuous_screen_secs >= 320);

        // 4) Session lock -> both continuous screen and distraction reset to 0
        engine.handle_event(
            CollectorEvent::SessionLocked { at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        let c4 = sink.last_capsule.as_ref().unwrap();
        assert_eq!(c4.distraction_streak_secs, 0);
        assert_eq!(c4.continuous_screen_secs, 0);
    }

    #[test]
    fn idle_ticks_skip_redundant_live_updates_and_reset_across_midnight() {
        let mut clock = TestClock::at_local(2026, 12, 1, 23, 50, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            10,
            "C:\\Apps\\Code.exe",
            "engine.rs - daydial - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut cfg = AppConfig::default();
        cfg.collector.idle_soft_secs = 60;
        cfg.collector.idle_timeout_secs = 120;
        cfg.collector.checkpoint_secs = 15;
        let mut engine = CollectorEngine::new(cfg, RulesConfig::default(), clock.now_wall().date_naive());

        // Start active in VS Code, then stop user input until Idle
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(125);
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(engine.afk_state(), AfkState::Idle);
        assert!(engine.active_segment().is_none());

        // Stay idle for 5 minutes (20 × 15s ticks): must emit ZERO redundant live updates!
        let updates_at_idle = sink.live_updates;
        for _ in 0..20 {
            clock.advance_secs(15);
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }
        assert_eq!(
            sink.live_updates, updates_at_idle,
            "idle ticks must not push redundant live updates"
        );

        // Cross midnight while still idle (23:57:05 -> 00:00:20): pushes ONCE for new date, then stays silent
        clock.advance_secs(200);
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(sink.live_updates, updates_at_idle + 1);
        let post_mid = sink.last_live.as_ref().unwrap();
        assert_eq!(post_mid.date, "2026-12-02");
        assert_eq!(post_mid.today_active_secs, 0);

        for _ in 0..5 {
            clock.advance_secs(15);
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }
        assert_eq!(sink.live_updates, updates_at_idle + 1);
    }

    #[test]
    fn persistent_sink_skips_unchanged_live_writes_but_persists_checkpoint_progress() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = std::env::temp_dir().join(format!("daydial-sink-test-{unique}"));
        let store = DataStore::new(DataDir::resolve(Some(tmp_dir.clone()), false));
        store.ensure_dirs().unwrap();

        let latest_capsule = Arc::new(Mutex::new(LiveCapsuleState::default()));
        let (tx_wakeup, _rx_wakeup) = mpsc::sync_channel::<CollectorEvent>(4);
        let mut sink = PersistentSink {
            controls: Arc::new(PendingControls::default()),
            tx_wakeup,
            store: store.clone(),
            latest_capsule: Arc::clone(&latest_capsule),
            notify_hwnd: None,
            notify_msg: 0,
            panel_data_msg: 0,
            last_persisted_live: None,
            last_capsule: None,
            seen_purge_gen: 0,
            min_segment_secs: 2,
        };

        let seg1 = ActivitySegment {
            v: 1,
            s: 1_764_580_000,
            e: 1_764_580_015,
            app: "code.exe".into(),
            name: "VS Code".into(),
            title: "engine.rs".into(),
            proj: Some("daydial".into()),
            dom: None,
            src: None,
            cat: Some(Category::Engineering),
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        };
        let mut live1 = LiveState {
            v: 1,
            pid: 1234,
            updated_at: 1_764_580_015,
            date: "2026-12-01".into(),
            afk_state: AfkState::Active,
            tracking_paused: false,
            current_segment: Some(seg1.clone()),
            current_focus_streak_secs: 15,
            today_active_secs: 15,
            today_deep_secs: 0,
            today_longest_deep_secs: 0,
            today_switches: 0,
            today_focus_score: 0,
            recent_away_span: None,
        };
        let capsule1 = LiveCapsuleState {
            status: CapsuleStatus::Shallow,
            label: "daydial".into(),
            app_name: "VS Code".into(),
            category: Category::Engineering,
            streak_secs: 15,
            today_active_secs: 15,
            ..LiveCapsuleState::default()
        };

        // 1. First push writes `live_state.json`
        sink.on_live_update(&live1, &capsule1);
        let loaded1 = store.load_live_state().expect("live_state.json written");
        assert_eq!(loaded1.updated_at, 1_764_580_015);

        // 2. Identical state with only `updated_at` bumped -> materially equal -> skips disk rewrite
        let mut live_same = live1.clone();
        live_same.updated_at = 1_764_580_030;
        assert!(live_state_materially_equal(&live1, &live_same));
        sink.on_live_update(&live_same, &capsule1);
        let loaded_same = store.load_live_state().unwrap();
        assert_eq!(
            loaded_same.updated_at, 1_764_580_015,
            "unchanged live state must skip redundant disk write"
        );

        // 3. Active checkpoint advances `current_segment.e` -> materially changed -> persists immediately!
        live1.updated_at = 1_764_580_030;
        live1.today_active_secs = 30;
        live1.current_focus_streak_secs = 30;
        if let Some(s) = &mut live1.current_segment {
            s.e = 1_764_580_030;
        }
        assert!(!live_state_materially_equal(&loaded_same, &live1));
        sink.on_live_update(&live1, &capsule1);
        let loaded2 = store.load_live_state().unwrap();
        assert_eq!(loaded2.updated_at, 1_764_580_030);
        assert_eq!(loaded2.current_segment.unwrap().e, 1_764_580_030);

        // A regular file in place of the data directory forces a real write error.
        let blocked = tmp_dir.join("blocked");
        std::fs::write(&blocked, b"test").unwrap();
        sink.store = DataStore::new(DataDir::resolve(Some(blocked), false));
        assert!(!sink.controls.recording_failed.load(Ordering::Relaxed));
        sink.on_segment_commit(live1.current_segment.unwrap());
        assert!(sink.controls.recording_failed.load(Ordering::Relaxed));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn collector_engine_live_metrics_match_analyze_day_across_active_sprints() {
        let mut clock = TestClock::at_local(2026, 12, 1, 9, 0, 0);
        let date = clock.now_wall().date_naive();
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            10,
            "C:\\Apps\\Code.exe",
            "engine.rs - daydial - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        raw.add_win(
            2,
            20,
            "C:\\Apps\\WindowsTerminal.exe",
            "daydial - PowerShell",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        );
        raw.add_win(
            3,
            30,
            "C:\\Apps\\WeChat.exe",
            "WeChat",
            "WeChatMainWndForPC",
        );
        raw.add_win(
            4,
            40,
            "C:\\Apps\\msedge.exe",
            "New Tab - Microsoft Edge",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let cfg = AppConfig::default();
        let rules_cfg = daydial_core::rules::default_rules_config();
        let rule_engine = RuleEngine::from_config(rules_cfg.clone());
        let mut engine = CollectorEngine::new(cfg.clone(), rules_cfg.clone(), date);

        let verify_live = |label: &str, sink: &MemorySink, rules: &RuleEngine| {
            let live = sink.last_live.as_ref().expect("live pushed");
            let mut all = sink.committed.clone();
            if let Some(cur) = &live.current_segment {
                if cur.duration_secs() > 0 {
                    all.push(cur.clone());
                }
            }
            let expected = daydial_core::analytics::analyze_day(date, &all, rules, &cfg.collector);
            assert_eq!(live.today_active_secs, expected.active_secs, "{label}: active");
            assert_eq!(live.today_deep_secs, expected.deep_focus_secs, "{label}: deep");
            assert_eq!(
                live.today_longest_deep_secs,
                expected.longest_deep.as_ref().map_or(0, |b| b.focus_secs),
                "{label}: longest_deep"
            );
            assert_eq!(live.today_switches, expected.context_switches, "{label}: switches");
            assert_eq!(live.today_focus_score, expected.focus_score, "{label}: score");
        };

        // 1) 26m VS Code (crosses 25m deep_focus_min_secs threshold!) with checkpoint ticks
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        for _ in 0..26 {
            clock.advance_secs(60);
            probe.last_input_tick = clock.tick_u32;
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }
        verify_live("vscode-26m", &sink, &rule_engine);
        assert!(sink.last_live.as_ref().unwrap().today_deep_secs >= 1560);

        // 2) Intra-project hop to WindowsTerminal for 3m -> stays deep, 0 switches
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 2, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(2000);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        clock.advance_secs(180);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        verify_live("terminal-companion", &sink, &rule_engine);

        // 3) Switch to WeChat (distraction) for 4m -> counts interruption & switch
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 3, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(2000);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        clock.advance_secs(240);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        verify_live("wechat-distraction", &sink, &rule_engine);

        // 4) Switch to Edge + live UIA domain enrichment to bilibili.com
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 4, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(2000);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        clock.advance_secs(120);
        probe.last_input_tick = clock.tick_u32;
        let edge_hash = fnv1a_64(&clean_title("New Tab - Microsoft Edge"));
        engine.handle_event(
            CollectorEvent::DomainEnriched {
                hwnd: 4,
                title_hash: edge_hash,
                domain: "bilibili.com".into(),
            },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        verify_live("edge-enriched", &sink, &rule_engine);

        // 5) Reload rules ignoring WeChat.exe -> live KPIs immediately recompute identically!
        let mut rules_cfg2 = rules_cfg;
        daydial_core::rules::add_ignored_app(&mut rules_cfg2, "WeChat.exe");
        let rule_engine2 = RuleEngine::from_config(rules_cfg2.clone());
        engine.update_rules(rules_cfg2);
        engine.handle_event(
            CollectorEvent::ReloadRules,
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        verify_live("after-rule-reload", &sink, &rule_engine2);
    }

    #[test]
    fn recent_away_span_captures_substantial_afk_return_and_auto_expires() {
        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 500;
        let rules = daydial_core::rules::default_rules_config();
        let mut clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            100,
            "C:\\Apps\\Code.exe",
            "main.rs - daydial - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut engine = CollectorEngine::new(cfg, rules, clock.now_wall().date_naive());
        engine.handle_event(
            CollectorEvent::ForegroundChanged {
                hwnd: 1,
                at_mono: clock.now_mono(),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        clock.advance_secs(60);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(sink.last_live.as_ref().unwrap().recent_away_span, None);

        // Lock screen for 15 minutes (900s >= 300s) -> unlock -> captures recent_away_span
        let lock_ts = clock.now_wall().timestamp();
        engine.handle_event(
            CollectorEvent::SessionLocked {
                at_mono: clock.now_mono(),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        clock.advance_secs(900);
        let unlock_ts = clock.now_wall().timestamp();
        probe.last_input_tick = clock.tick_u32;
        engine.handle_event(
            CollectorEvent::SessionUnlocked {
                at_mono: clock.now_mono(),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        assert_eq!(
            sink.last_live.as_ref().unwrap().recent_away_span,
            Some((lock_ts, unlock_ts))
        );
        assert_eq!(
            sink.last_capsule.as_ref().unwrap().recent_away_span,
            Some((lock_ts, unlock_ts))
        );

        // 31 minutes of continuous active work later -> auto-expires cleanly without nagging
        for _ in 0..62 {
            clock.advance_secs(30);
            probe.last_input_tick = clock.tick_u32;
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }
        assert_eq!(sink.last_live.as_ref().unwrap().recent_away_span, None);
    }

    #[test]
    fn recorded_app_paths_matches_seeded_lowercase_keys_and_respects_cap() {
        struct MixedCaseInspector;
        impl WindowInspector for MixedCaseInspector {
            fn inspect(&mut self, hwnd: RawHwnd) -> Option<WindowInfo> {
                match hwnd {
                    1 => Some(WindowInfo {
                        hwnd: 1,
                        pid: 100,
                        exe_basename: "Code.exe".into(),
                        app_display_name: "VS Code".into(),
                        title: "main.rs - daydial - Visual Studio Code".into(),
                        class_name: "Chrome_WidgetWin_1".into(),
                        resolution: ProcessResolution::FullPath("C:\\Apps\\Code.exe".into()),
                        is_shell_chrome: false,
                        is_cloaked: false,
                        uwp_unresolved: false,
                    }),
                    2 => Some(WindowInfo {
                        hwnd: 2,
                        pid: 101,
                        exe_basename: "Firefox.exe".into(),
                        app_display_name: "Firefox".into(),
                        title: "Docs - Mozilla Firefox".into(),
                        class_name: "MozillaWindowClass".into(),
                        resolution: ProcessResolution::FullPath("C:\\Apps\\Firefox.exe".into()),
                        is_shell_chrome: false,
                        is_cloaked: false,
                        uwp_unresolved: false,
                    }),
                    3 => Some(WindowInfo {
                        hwnd: 3,
                        pid: 102,
                        exe_basename: "OverflowApp.exe".into(),
                        app_display_name: "OverflowApp".into(),
                        title: "Overflow".into(),
                        class_name: "OverflowClass".into(),
                        resolution: ProcessResolution::FullPath("C:\\Apps\\OverflowApp.exe".into()),
                        is_shell_chrome: false,
                        is_cloaked: false,
                        uwp_unresolved: false,
                    }),
                    _ => None,
                }
            }
            fn foreground_hwnd(&self) -> Option<RawHwnd> {
                Some(1)
            }
        }

        let cfg = AppConfig::default();
        let rules = daydial_core::rules::default_rules_config();
        let clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let mut inspector = MixedCaseInspector;
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut engine = CollectorEngine::new(cfg, rules, clock.now_wall().date_naive());
        engine.seed_recorded_app_paths([(
            "code.exe".to_string(),
            "c:\\apps\\code.exe".to_string(),
        )]);
        let recorded = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let rec_clone = Arc::clone(&recorded);
        engine.set_app_path_recorder(Some(move |exe: &str, path: &str| {
            rec_clone.lock().unwrap().push((exe.to_string(), path.to_string()));
        }));

        // Mixed-case `Code.exe` with same path (different casing) matches pre-seeded entry -> 0 recorder writes
        engine.handle_event(
            CollectorEvent::ForegroundChanged {
                hwnd: 1,
                at_mono: clock.now_mono(),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        assert!(recorded.lock().unwrap().is_empty());

        // Unseen `Firefox.exe` records once even across repeated mixed-case observations
        engine.handle_event(
            CollectorEvent::ForegroundChanged {
                hwnd: 2,
                at_mono: clock.now_mono() + Duration::from_secs(2),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        engine.handle_event(
            CollectorEvent::ForegroundChanged {
                hwnd: 2,
                at_mono: clock.now_mono() + Duration::from_secs(4),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![("Firefox.exe".to_string(), "C:\\Apps\\Firefox.exe".to_string())]
        );

        // Once RECORDED_APP_PATHS_CAP is reached, new unseen exes must not churn recorder I/O,
        // while existing entries whose path changes (e.g. versioned auto-update) still update in-place.
        engine.seed_recorded_app_paths(
            (0..RECORDED_APP_PATHS_CAP).map(|i| (format!("app{i}.exe"), format!("C:\\Apps\\app{i}.exe"))),
        );
        engine.handle_event(
            CollectorEvent::ForegroundChanged {
                hwnd: 3,
                at_mono: clock.now_mono() + Duration::from_secs(6),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![("Firefox.exe".to_string(), "C:\\Apps\\Firefox.exe".to_string())]
        );

        // Existing key `code.exe` seeded with stale path still refreshes even when at cap
        engine.seed_recorded_app_paths([(
            "code.exe".to_string(),
            "C:\\Old\\Code.exe".to_string(),
        )]);
        engine.handle_event(
            CollectorEvent::ForegroundChanged {
                hwnd: 1,
                at_mono: clock.now_mono() + Duration::from_secs(8),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![
                ("Firefox.exe".to_string(), "C:\\Apps\\Firefox.exe".to_string()),
                ("Code.exe".to_string(), "C:\\Apps\\Code.exe".to_string()),
            ]
        );
    }

    #[test]
    fn pending_controls_drains_updates_without_channel_wakeup_and_handles_rapid_toggles() {
        let cfg = AppConfig::default();
        let rules = daydial_core::rules::default_rules_config();
        let clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 100, "C:\\Apps\\Code.exe", "main.rs", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut engine = CollectorEngine::new(cfg, rules, clock.now_wall().date_naive());

        let controls = PendingControls::default();
        assert!(controls.take_all().is_none());

        // Simulate full-channel control writes (no channel wakeup needed to drain)
        let mut next_cfg = AppConfig::default();
        next_cfg.collector.enable_browser_uia = true;
        controls.set_config(next_cfg);
        controls.set_uia_toggle(false);
        controls.set_pause_cmd(PauseCommand::Pause(Some(Duration::from_secs(300))));
        controls.set_pause_cmd(PauseCommand::Resume);
        controls.request_flush();

        let taken = controls.take_all().expect("dirty controls");
        let uia_changed = apply_taken_controls(
            taken,
            &mut engine,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        // Explicit `set_uia_toggle(false)` overrides config's `true`; rapid Pause->Resume ends resumed
        assert_eq!(uia_changed, Some(false));
        assert!(!engine.is_browser_uia_enabled());
        assert!(!engine.is_paused());
        assert!(controls.take_all().is_none());
    }

    fn advance_active_ticks<W: WindowInspector, S: SegmentSink>(
        engine: &mut CollectorEngine,
        clock: &mut TestClock,
        inspector: &mut W,
        probe: &mut TestIdleProbe,
        sink: &mut S,
        total_secs: u64,
    ) {
        let mut rem = total_secs;
        while rem > 0 {
            let step = rem.min(30);
            clock.advance_secs(step);
            probe.last_input_tick = clock.tick_u32;
            engine.tick(clock, inspector, probe, sink);
            rem -= step;
        }
    }

    fn switch_window_now<W: WindowInspector, S: SegmentSink>(
        engine: &mut CollectorEngine,
        clock: &TestClock,
        inspector: &mut W,
        probe: &mut TestIdleProbe,
        sink: &mut S,
        hwnd: RawHwnd,
    ) {
        engine.handle_event(
            CollectorEvent::ForegroundChanged {
                hwnd,
                at_mono: clock.now_mono(),
            },
            clock,
            inspector,
            probe,
            sink,
        );
        engine.tick(clock, inspector, probe, sink);
    }

    #[test]
    fn live_focus_streak_and_capsule_align_with_focus_role_grace_and_cross_project() {
        let mut clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "main.rs - alpha - Visual Studio Code", "Chrome_WidgetWin_1");
        raw.add_win(2, 10, "C:\\Apps\\Code.exe", "lib.rs - beta - Visual Studio Code", "Chrome_WidgetWin_1");
        raw.add_win(3, 20, "C:\\Apps\\msedge.exe", "Gemini - Google AI - Microsoft Edge", "Chrome_WidgetWin_1");
        raw.add_win(4, 20, "C:\\Apps\\msedge.exe", "知乎 - 有问题，就会有答案 - Microsoft Edge", "Chrome_WidgetWin_1");
        raw.add_win(5, 30, "C:\\Apps\\WeChat.exe", "微信", "WeChatMainWndForPC");
        raw.add_win(6, 40, "C:\\Apps\\Zoom.exe", "Zoom Meeting", "ZPContentViewWndClass");

        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;
        let rules = daydial_core::rules::default_rules_config();
        let mut engine = CollectorEngine::new(cfg, rules, clock.now_wall().date_naive());

        // 1. 2s Code + 30m Gemini must NOT turn capsule into DeepFocus (<50% core deep)
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 2);
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 3);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 1_800);
        let cap_gemini = sink.last_capsule.as_ref().unwrap();
        assert_eq!(cap_gemini.status, CapsuleStatus::Shallow);
        assert_eq!(cap_gemini.today_deep_secs, 0);

        // 2. Social feed (zhihu.com) immediately sets `is_distracting == true` even at < 15s and clears streak
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 4);
        let cap_zhihu_0 = sink.last_capsule.as_ref().unwrap();
        assert!(cap_zhihu_0.is_distracting, "zhihu.com must set is_distracting immediately (<15s)");
        assert_eq!(cap_zhihu_0.status, CapsuleStatus::Shallow);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 120);

        // 3. 20m Code(alpha) -> 45s WeChat (Policy 1 grace) -> 10m Code(beta) (Policy 2 cross-project)
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 1_200);
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 5);
        let cap_wc = sink.last_capsule.as_ref().unwrap();
        assert!(cap_wc.is_distracting);
        assert_eq!(cap_wc.status, CapsuleStatus::Shallow);

        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 45);
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 2);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 600);
        let cap_deep = sink.last_capsule.as_ref().unwrap();
        assert_eq!(cap_deep.status, CapsuleStatus::DeepFocus);
        assert_eq!(cap_deep.today_deep_secs, 1_800);

        // 4. Zoom Meeting (MediaMeeting) drops DeepFocus status and expires streak after > 90s
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 6);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 120);
        let cap_zoom = sink.last_capsule.as_ref().unwrap();
        assert_eq!(cap_zoom.status, CapsuleStatus::MeetingMedia);
        assert!(!cap_zoom.is_distracting);
    }

    #[test]
    fn roll_day_at_midnight_splits_ongoing_active_segment_and_clamps_streaks() {
        let mut clock = TestClock::at_local(2026, 12, 1, 23, 50, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Code.exe", "main.rs - alpha - Visual Studio Code", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;
        let rules = daydial_core::rules::default_rules_config();
        let mut engine = CollectorEngine::new(cfg, rules, clock.now_wall().date_naive());

        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        // Advance 15 minutes in active 30s ticks across midnight -> 00:05:00 on 2026-12-02
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 900);

        assert_eq!(engine.today_date(), NaiveDate::from_ymd_opt(2026, 12, 2).unwrap());
        // Yesterday's 10m piece (23:50..00:00) must have been committed!
        assert!(
            sink.committed.iter().any(|s| s.duration_secs() == 600),
            "pre-midnight 10m slice must be committed: {:?}",
            sink.committed
        );
        // Today's active & streak must only reflect the 5m after midnight (300s), not 900s!
        let cap = sink.last_capsule.as_ref().unwrap();
        assert_eq!(cap.today_active_secs, 300);
        assert_eq!(cap.streak_secs, 300);
    }

    #[test]
    fn passive_media_transition_splits_segment_without_rewriting_history() {
        let mut clock = TestClock::at_local(2026, 12, 1, 14, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, "C:\\Apps\\Zoom.exe", "Zoom Meeting", "ZPContentViewWndClass");
        raw.add_win(2, 20, "C:\\Apps\\Code.exe", "main.rs - alpha - Visual Studio Code", "Chrome_WidgetWin_1");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        probe.audio_peak = 0.25;
        let mut sink = MemorySink::default();
        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;
        cfg.collector.idle_timeout_secs = 60;
        let rules = daydial_core::rules::default_rules_config();
        let mut engine = CollectorEngine::new(cfg, rules, clock.now_wall().date_naive());

        // Start active in Zoom with user input for 30s
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 30);

        // Stop mouse/keyboard input for 75s with active audio -> EnterPassiveMedia
        for _ in 0..5 {
            clock.advance_secs(15);
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }
        assert_eq!(engine.afk_state(), AfkState::PassiveMedia);

        // Stay in PassiveMedia for 120s, then move mouse -> ResumeActive
        for _ in 0..8 {
            clock.advance_secs(15);
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        }
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(engine.afk_state(), AfkState::Active);

        // Stay Active 60s then switch to Code to commit final Active slice
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 60);
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 2);

        let zoom_states: Vec<SegmentState> = sink
            .committed
            .iter()
            .filter(|s| s.app.eq_ignore_ascii_case("Zoom.exe"))
            .map(|s| s.state)
            .collect();
        assert_eq!(
            zoom_states,
            vec![
                SegmentState::Active,
                SegmentState::PassiveMedia,
                SegmentState::Active
            ],
            "PassiveMedia transition must split segments instead of mutating state in-place"
        );
    }

    fn drain_channel_and_overflow<C, W, I, S>(
        engine: &mut CollectorEngine,
        rx: &Receiver<CollectorEvent>,
        overflow: &OverflowTracker,
        clock: &C,
        inspector: &mut W,
        probe: &mut I,
        sink: &mut S,
    ) -> bool
    where
        C: Clock,
        W: WindowInspector,
        I: IdleProbe,
        S: SegmentSink,
    {
        if engine.drain_critical_overflow(overflow, clock, inspector, probe, sink) {
            return true;
        }
        while let Ok(ev) = rx.try_recv() {
            if engine.drain_critical_overflow(overflow, clock, inspector, probe, sink) {
                return true;
            }
            if engine.handle_event(ev, clock, inspector, probe, sink) {
                return true;
            }
            if engine.drain_critical_overflow(overflow, clock, inspector, probe, sink) {
                return true;
            }
            engine.recover_foreground_overflow(overflow, clock, inspector, probe, sink);
        }
        engine.recover_foreground_overflow(overflow, clock, inspector, probe, sink);
        false
    }

    #[test]
    fn saturated_channel_never_drops_lock_display_suspend_or_shutdown() {
        let mut clock = TestClock::at_local(2026, 12, 1, 10, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            10,
            "C:\\Apps\\Code.exe",
            "hook.rs - daydial - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();
        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;
        let rules = daydial_core::rules::default_rules_config();
        let mut engine = CollectorEngine::new(cfg, rules, clock.now_wall().date_naive());

        let (tx, rx) = mpsc::sync_channel::<CollectorEvent>(4);
        let overflow = OverflowTracker::new();

        // 1. SessionLocked under full-channel burst saturation cuts active segment immediately
        //    and prevents active duration from inflating across a 2-hour lock!
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 60);
        for _ in 0..20 {
            dispatch_collector_event(
                &tx,
                &overflow,
                CollectorEvent::TitleChanged {
                    hwnd: 1,
                    at_mono: clock.now_mono(),
                },
            );
        }
        dispatch_collector_event(
            &tx,
            &overflow,
            CollectorEvent::SessionLocked {
                at_mono: clock.now_mono(),
            },
        );
        assert!(!drain_channel_and_overflow(
            &mut engine,
            &rx,
            &overflow,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        ));
        assert_eq!(engine.afk_state(), AfkState::Locked);
        assert!(engine.active_segment().is_none());
        assert_eq!(engine.next_wait_timeout(clock.now_mono()), None);

        // Advance 2 hours while locked -> active tracked duration MUST stay exactly 60s!
        clock.advance_secs(7_200);
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(engine.afk_state(), AfkState::Locked);
        let code_secs_after_lock: u32 = sink
            .committed
            .iter()
            .filter(|s| s.app.eq_ignore_ascii_case("Code.exe"))
            .map(ActivitySegment::duration_secs)
            .sum();
        assert_eq!(code_secs_after_lock, 60);

        // Unlock under burst saturation -> commits 2h Locked away segment & resumes Active.
        for _ in 0..12 {
            dispatch_collector_event(
                &tx,
                &overflow,
                CollectorEvent::TitleChanged {
                    hwnd: 1,
                    at_mono: clock.now_mono(),
                },
            );
        }
        dispatch_collector_event(
            &tx,
            &overflow,
            CollectorEvent::SessionUnlocked {
                at_mono: clock.now_mono(),
            },
        );
        assert!(!drain_channel_and_overflow(
            &mut engine,
            &rx,
            &overflow,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        ));
        assert_eq!(engine.afk_state(), AfkState::Active);
        assert!(sink
            .committed
            .iter()
            .any(|s| s.state == SegmentState::Locked && s.duration_secs() == 7_200));

        // 2. DisplayOff -> DisplayOn under saturation
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 45);
        for _ in 0..12 {
            dispatch_collector_event(
                &tx,
                &overflow,
                CollectorEvent::TitleChanged {
                    hwnd: 1,
                    at_mono: clock.now_mono(),
                },
            );
        }
        dispatch_collector_event(
            &tx,
            &overflow,
            CollectorEvent::DisplayOff {
                at_mono: clock.now_mono(),
            },
        );
        assert!(!drain_channel_and_overflow(
            &mut engine,
            &rx,
            &overflow,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        ));
        assert_eq!(engine.afk_state(), AfkState::Locked);
        assert!(engine.active_segment().is_none());

        clock.advance_secs(300);
        for _ in 0..12 {
            dispatch_collector_event(
                &tx,
                &overflow,
                CollectorEvent::TitleChanged {
                    hwnd: 1,
                    at_mono: clock.now_mono(),
                },
            );
        }
        dispatch_collector_event(
            &tx,
            &overflow,
            CollectorEvent::DisplayOn {
                at_mono: clock.now_mono(),
            },
        );
        assert!(!drain_channel_and_overflow(
            &mut engine,
            &rx,
            &overflow,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        ));
        assert_eq!(engine.afk_state(), AfkState::Active);

        // 3. SystemSuspend + SessionLocked + SystemResume (3 AM wakeup while locked) under saturation
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 30);
        for _ in 0..12 {
            dispatch_collector_event(
                &tx,
                &overflow,
                CollectorEvent::TitleChanged {
                    hwnd: 1,
                    at_mono: clock.now_mono(),
                },
            );
        }
        dispatch_collector_event(
            &tx,
            &overflow,
            CollectorEvent::SessionLocked {
                at_mono: clock.now_mono(),
            },
        );
        dispatch_collector_event(
            &tx,
            &overflow,
            CollectorEvent::SystemSuspend {
                at_mono: clock.now_mono(),
            },
        );
        dispatch_collector_event(
            &tx,
            &overflow,
            CollectorEvent::SystemResume {
                at_mono: clock.now_mono(),
            },
        );
        assert!(!drain_channel_and_overflow(
            &mut engine,
            &rx,
            &overflow,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        ));
        assert_eq!(
            engine.afk_state(),
            AfkState::Locked,
            "SystemResume while session_locked must remain Locked"
        );
        dispatch_collector_event(
            &tx,
            &overflow,
            CollectorEvent::SessionUnlocked {
                at_mono: clock.now_mono(),
            },
        );
        assert!(!drain_channel_and_overflow(
            &mut engine,
            &rx,
            &overflow,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        ));
        assert_eq!(engine.afk_state(), AfkState::Active);

        // 4. Shutdown under full-channel saturation MUST terminate `run_loop` cleanly
        //    even while `tx` stays alive (never disconnected)!
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 25);
        for _ in 0..20 {
            dispatch_collector_event(
                &tx,
                &overflow,
                CollectorEvent::TitleChanged {
                    hwnd: 1,
                    at_mono: clock.now_mono(),
                },
            );
        }
        dispatch_collector_event(&tx, &overflow, CollectorEvent::Shutdown);

        let flushes_before = sink.flushes;
        let mut source = ChannelEventSource { rx };
        engine.run_loop(
            &clock,
            &mut inspector,
            &mut probe,
            &mut source,
            &mut sink,
            Some(&overflow),
        );
        // Keep `tx` alive past `run_loop` to prove exit came from critical `Shutdown`, not EOF!
        drop(tx);
        assert!(sink.flushes > flushes_before);
        assert!(engine.active_segment().is_none());
        let total_code_secs: u32 = sink
            .committed
            .iter()
            .filter(|s| s.app.eq_ignore_ascii_case("Code.exe"))
            .map(ActivitySegment::duration_secs)
            .sum();
        assert_eq!(total_code_secs, 60 + 45 + 30 + 25);
    }

    #[test]
    fn saturated_channel_preserves_causal_order_and_wakes_locked_worker_without_lost_wakeup() {
        use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64};
        use std::sync::Condvar;

        struct AtomicTestClock {
            mono_ms: AtomicU64,
            wall_unix: AtomicI64,
            tick_u32: AtomicU32,
        }

        impl Clock for AtomicTestClock {
            fn now_mono(&self) -> Duration {
                Duration::from_millis(self.mono_ms.load(Ordering::Acquire))
            }
            fn now_wall(&self) -> DateTime<Local> {
                Local
                    .timestamp_opt(self.wall_unix.load(Ordering::Acquire), 0)
                    .earliest()
                    .unwrap()
            }
            fn tick_count_u32(&self) -> u32 {
                self.tick_u32.load(Ordering::Acquire)
            }
        }

        struct SignalingSink {
            inner: MemorySink,
            state_signal: Arc<(Mutex<AfkState>, Condvar)>,
        }

        impl SegmentSink for SignalingSink {
            fn on_live_update(&mut self, live: &LiveState, capsule: &LiveCapsuleState) {
                self.inner.on_live_update(live, capsule);
                let (lock, cv) = &*self.state_signal;
                if let Ok(mut st) = lock.lock() {
                    *st = live.afk_state;
                    cv.notify_all();
                }
            }
            fn on_segment_commit(&mut self, seg: ActivitySegment) {
                self.inner.on_segment_commit(seg);
            }
            fn on_flush(&mut self) {
                self.inner.on_flush();
            }
        }

        // Part A: Causal ordering at the exact channel-full boundary (slot cap-1 = TitleChanged,
        // then SessionLocked, then SessionUnlocked -> MUST NOT invert into Locked!).
        let mut clock_a = TestClock::at_local(2026, 12, 1, 11, 0, 0);
        let mut raw_a = TestProcessInspector::default();
        raw_a.add_win(
            1,
            10,
            "C:\\Apps\\Code.exe",
            "engine.rs - daydial - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        let mut inspector_a = Win32WindowInspector::with_foreground_provider(raw_a, || Some(1));
        let mut probe_a = TestIdleProbe::active_at(clock_a.tick_u32);
        let mut sink_a = MemorySink::default();
        let mut cfg_a = AppConfig::default();
        cfg_a.collector.debounce_ms = 0;
        let mut engine_a = CollectorEngine::new(
            cfg_a,
            daydial_core::rules::default_rules_config(),
            clock_a.now_wall().date_naive(),
        );
        switch_window_now(
            &mut engine_a,
            &clock_a,
            &mut inspector_a,
            &mut probe_a,
            &mut sink_a,
            1,
        );
        advance_active_ticks(
            &mut engine_a,
            &mut clock_a,
            &mut inspector_a,
            &mut probe_a,
            &mut sink_a,
            40,
        );

        let (tx_a, rx_a) = mpsc::sync_channel::<CollectorEvent>(2);
        let ov_a = OverflowTracker::new();
        // Fill cap - 1 = 1 slot so SessionLocked would fit into the channel under a buggy
        // fallback-only design while SessionUnlocked overflowed and jumped ahead!
        dispatch_collector_event(
            &tx_a,
            &ov_a,
            CollectorEvent::TitleChanged {
                hwnd: 1,
                at_mono: clock_a.now_mono(),
            },
        );
        dispatch_collector_event(
            &tx_a,
            &ov_a,
            CollectorEvent::SessionLocked {
                at_mono: clock_a.now_mono(),
            },
        );
        dispatch_collector_event(
            &tx_a,
            &ov_a,
            CollectorEvent::SessionUnlocked {
                at_mono: clock_a.now_mono(),
            },
        );
        assert!(!drain_channel_and_overflow(
            &mut engine_a,
            &rx_a,
            &ov_a,
            &clock_a,
            &mut inspector_a,
            &mut probe_a,
            &mut sink_a,
        ));
        assert_eq!(engine_a.afk_state(), AfkState::Active);
        assert!(sink_a
            .committed
            .iter()
            .any(|s| s.app.eq_ignore_ascii_case("Code.exe") && s.duration_secs() == 40));

        // Reverse order (starting Locked -> Unlock -> Lock under saturation -> MUST end Locked!).
        dispatch_collector_event(
            &tx_a,
            &ov_a,
            CollectorEvent::SessionLocked {
                at_mono: clock_a.now_mono(),
            },
        );
        assert!(!drain_channel_and_overflow(
            &mut engine_a,
            &rx_a,
            &ov_a,
            &clock_a,
            &mut inspector_a,
            &mut probe_a,
            &mut sink_a,
        ));
        assert_eq!(engine_a.afk_state(), AfkState::Locked);

        for _ in 0..8 {
            dispatch_collector_event(
                &tx_a,
                &ov_a,
                CollectorEvent::TitleChanged {
                    hwnd: 1,
                    at_mono: clock_a.now_mono(),
                },
            );
        }
        dispatch_collector_event(
            &tx_a,
            &ov_a,
            CollectorEvent::SessionUnlocked {
                at_mono: clock_a.now_mono(),
            },
        );
        dispatch_collector_event(
            &tx_a,
            &ov_a,
            CollectorEvent::SessionLocked {
                at_mono: clock_a.now_mono(),
            },
        );
        assert!(!drain_channel_and_overflow(
            &mut engine_a,
            &rx_a,
            &ov_a,
            &clock_a,
            &mut inspector_a,
            &mut probe_a,
            &mut sink_a,
        ));
        assert_eq!(engine_a.afk_state(), AfkState::Locked);

        // Part B: Multi-threaded real `ChannelEventSource` wakeup from `AfkState::Locked`
        // (`next_wait_timeout() == None` / `INFINITE` wait) + saturated `Shutdown`!
        let dt = Local.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).earliest().unwrap();
        let clock_b = Arc::new(AtomicTestClock {
            mono_ms: AtomicU64::new(0),
            wall_unix: AtomicI64::new(dt.timestamp()),
            tick_u32: AtomicU32::new(50_000),
        });
        let state_signal = Arc::new((Mutex::new(AfkState::Active), Condvar::new()));
        let (tx_b, rx_b) = mpsc::sync_channel::<CollectorEvent>(4);
        let ov_b = Arc::new(OverflowTracker::new());

        let clock_w = Arc::clone(&clock_b);
        let signal_w = Arc::clone(&state_signal);
        let ov_w = Arc::clone(&ov_b);
        let worker = thread::spawn(move || {
            let mut raw = TestProcessInspector::default();
            raw.add_win(
                1,
                10,
                "C:\\Apps\\Code.exe",
                "main.rs - daydial - Visual Studio Code",
                "Chrome_WidgetWin_1",
            );
            let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
            let mut probe = TestIdleProbe::active_at(50_000);
            let mut sink = SignalingSink {
                inner: MemorySink::default(),
                state_signal: signal_w,
            };
            let mut cfg = AppConfig::default();
            cfg.collector.debounce_ms = 0;
            let mut engine = CollectorEngine::new(
                cfg,
                daydial_core::rules::default_rules_config(),
                clock_w.now_wall().date_naive(),
            );
            let mut source = ChannelEventSource { rx: rx_b };
            engine.run_loop(
                &*clock_w,
                &mut inspector,
                &mut probe,
                &mut source,
                &mut sink,
                Some(&ov_w),
            );
            (engine.afk_state(), sink.inner.flushes)
        });

        // Saturate channel + lock -> worker must reach `Locked` (and enter `INFINITE` recv).
        for _ in 0..16 {
            dispatch_collector_event(
                &tx_b,
                &ov_b,
                CollectorEvent::TitleChanged {
                    hwnd: 1,
                    at_mono: clock_b.now_mono(),
                },
            );
        }
        dispatch_collector_event(
            &tx_b,
            &ov_b,
            CollectorEvent::SessionLocked {
                at_mono: clock_b.now_mono(),
            },
        );
        {
            let (lock, cv) = &*state_signal;
            let guard = lock.lock().unwrap();
            let (guard, timeout_res) = cv
                .wait_timeout_while(guard, Duration::from_secs(5), |st| *st != AfkState::Locked)
                .unwrap();
            assert!(!timeout_res.timed_out(), "worker failed to reach Locked");
            assert_eq!(*guard, AfkState::Locked);
        }

        // Now wake worker out of `INFINITE` wait with `SessionUnlocked`!
        clock_b.mono_ms.fetch_add(10_000, Ordering::AcqRel);
        clock_b.wall_unix.fetch_add(10, Ordering::AcqRel);
        clock_b.tick_u32.fetch_add(10_000, Ordering::AcqRel);
        dispatch_collector_event(
            &tx_b,
            &ov_b,
            CollectorEvent::SessionUnlocked {
                at_mono: clock_b.now_mono(),
            },
        );
        {
            let (lock, cv) = &*state_signal;
            let guard = lock.lock().unwrap();
            let (guard, timeout_res) = cv
                .wait_timeout_while(guard, Duration::from_secs(5), |st| *st != AfkState::Active)
                .unwrap();
            assert!(
                !timeout_res.timed_out(),
                "lost wakeup: worker stayed asleep in INFINITE recv after SessionUnlocked"
            );
            assert_eq!(*guard, AfkState::Active);
        }

        // Flood again and fire `Shutdown` while keeping `tx_b` alive.
        for _ in 0..16 {
            dispatch_collector_event(
                &tx_b,
                &ov_b,
                CollectorEvent::TitleChanged {
                    hwnd: 1,
                    at_mono: clock_b.now_mono(),
                },
            );
        }
        dispatch_collector_event(&tx_b, &ov_b, CollectorEvent::Shutdown);

        let (final_state, flushes) = worker.join().expect("worker thread must exit cleanly");
        drop(tx_b);
        assert_eq!(final_state, AfkState::Active);
        assert!(flushes >= 1);
    }

    #[test]
    fn ignore_rules_take_effect_on_rule_reload_and_uwp_secondary_resolution() {
        // 1. Reloading rules to ignore the currently active app drops it without committing
        let mut clock = TestClock::at_local(2026, 12, 12, 10, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, r"C:\Apps\Code.exe", "main.rs - daydial - Visual Studio Code", "Chrome_WidgetWin_1");
        raw.add_win(2, 20, r"C:\Apps\SecretChat.exe", "SecretChat", "ChatWnd");
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(2));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;
        let mut rules = RulesConfig::default();
        let mut engine = CollectorEngine::new(cfg.clone(), rules.clone(), clock.now_wall().date_naive());

        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 2, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(120);
        probe.last_input_tick = clock.tick_u32;

        // Add SecretChat.exe to ignore_apps while it is active -> must clear immediately and never commit
        rules.ignore_apps.push("secretchat.exe".into());
        engine.update_rules(rules.clone());
        engine.handle_event(
            CollectorEvent::ReloadRules,
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        assert!(
            sink.last_live.as_ref().and_then(|l| l.current_segment.as_ref()).is_none(),
            "ignored active app must disappear from live_state immediately on rule reload"
        );
        engine.handle_event(CollectorEvent::Shutdown, &clock, &mut inspector, &mut probe, &mut sink);
        assert!(
            sink.committed.is_empty(),
            "newly ignored active app must not be committed on shutdown"
        );

        // 2. UWP splash screen resolving on secondary inspection to an ignored app must end prior work
        //    at switch_ts and never open or commit the ignored UWP app.
        let mut clock2 = TestClock::at_local(2026, 12, 12, 11, 0, 0);
        let mut raw2 = TestProcessInspector::default();
        raw2.add_win(1, 10, r"C:\Apps\Code.exe", "lib.rs - daydial - Visual Studio Code", "Chrome_WidgetWin_1");
        // Initially unresolved ApplicationFrameHost splash screen
        raw2.add_win(99, 500, r"C:\Windows\System32\ApplicationFrameHost.exe", "PrivateUwp", "ApplicationFrameWindow");
        let mut inspector2 = Win32WindowInspector::with_foreground_provider(raw2, || Some(99));
        let mut probe2 = TestIdleProbe::active_at(clock2.tick_u32);
        let mut sink2 = MemorySink::default();

        let mut cfg2 = AppConfig::default();
        cfg2.collector.debounce_ms = 1500;
        let mut rules2 = RulesConfig::default();
        rules2.ignore_apps.push("privateuwp.exe".into());
        let mut engine2 = CollectorEngine::new(cfg2, rules2, clock2.now_wall().date_naive());

        // Work 10m in VS Code
        engine2.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock2.now_mono() },
            &clock2, &mut inspector2, &mut probe2, &mut sink2,
        );
        clock2.advance_secs(600);
        probe2.last_input_tick = clock2.tick_u32;

        // Switch to unresolved UWP window (staged as pending)
        engine2.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 99, at_mono: clock2.now_mono() },
            &clock2, &mut inspector2, &mut probe2, &mut sink2,
        );
        // CoreWindow attaches 400ms later resolving to ignored PrivateUwp.exe
        inspector2.inner_mut().children.insert(
            99,
            vec![(100, 600, "Windows.UI.Core.CoreWindow".into(), true)],
        );
        inspector2.inner_mut().images.insert(
            600,
            Ok(PathBuf::from(r"C:\Program Files\WindowsApps\PrivateUwp.exe")),
        );
        clock2.advance_ms(400);
        probe2.last_input_tick = clock2.tick_u32;
        engine2.tick(&clock2, &mut inspector2, &mut probe2, &mut sink2);

        // Stay actively using the ignored UWP app for 15 minutes (60s ticks avoid sleep-jump detection)
        for _ in 0..15 {
            clock2.advance_secs(60);
            probe2.last_input_tick = clock2.tick_u32;
            engine2.tick(&clock2, &mut inspector2, &mut probe2, &mut sink2);
        }
        engine2.handle_event(CollectorEvent::Shutdown, &clock2, &mut inspector2, &mut probe2, &mut sink2);

        assert_eq!(
            sink2.committed.len(),
            1,
            "only VS Code segment must be committed, got: {:?}",
            sink2.committed
        );
        assert_eq!(sink2.committed[0].app, "code.exe");
        assert_eq!(
            sink2.committed[0].duration_secs(),
            600,
            "VS Code must close at switch time without absorbing ignored UWP time"
        );

        // 3. Unresolved UWP that enters active before resolving must also be dropped if ignored
        let mut clock3 = TestClock::at_local(2026, 12, 12, 12, 0, 0);
        let mut raw3 = TestProcessInspector::default();
        raw3.add_win(88, 700, r"C:\Windows\System32\ApplicationFrameHost.exe", "PrivateUwp", "ApplicationFrameWindow");
        let mut inspector3 = Win32WindowInspector::with_foreground_provider(raw3, || Some(88));
        let mut probe3 = TestIdleProbe::active_at(clock3.tick_u32);
        let mut sink3 = MemorySink::default();
        let mut cfg3 = AppConfig::default();
        cfg3.collector.debounce_ms = 200;
        let mut rules3 = RulesConfig::default();
        rules3.ignore_apps.push("privateuwp.exe".into());
        let mut engine3 = CollectorEngine::new(cfg3, rules3, clock3.now_wall().date_naive());

        engine3.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 88, at_mono: clock3.now_mono() },
            &clock3, &mut inspector3, &mut probe3, &mut sink3,
        );
        // Debounce expires at +250ms while UWP is still unresolved -> opens unresolved active
        clock3.advance_ms(250);
        probe3.last_input_tick = clock3.tick_u32;
        engine3.tick(&clock3, &mut inspector3, &mut probe3, &mut sink3);
        assert!(engine3.active_segment().is_some());

        // Secondary followup (+1200ms) resolves real exe -> ignored PrivateUwp.exe -> dropped cleanly
        inspector3.inner_mut().children.insert(
            88,
            vec![(89, 701, "Windows.UI.Core.CoreWindow".into(), true)],
        );
        inspector3.inner_mut().images.insert(
            701,
            Ok(PathBuf::from(r"C:\Program Files\WindowsApps\PrivateUwp.exe")),
        );
        clock3.advance_ms(1000);
        probe3.last_input_tick = clock3.tick_u32;
        engine3.tick(&clock3, &mut inspector3, &mut probe3, &mut sink3);
        assert!(engine3.active_segment().is_none(), "resolved ignored UWP active track must be dropped");
        engine3.handle_event(CollectorEvent::Shutdown, &clock3, &mut inspector3, &mut probe3, &mut sink3);
        assert!(sink3.committed.is_empty(), "ignored UWP must never commit after active resolution");

        // 4. Ignored resolved UWP window in foreground must NOT schedule infinite 300ms wakeups,
        //    and late resolution (>1200ms) via TitleChanged must drop unresolved UWP placeholder.
        let mut clock4 = TestClock::at_local(2026, 12, 12, 13, 0, 0);
        let mut raw4 = TestProcessInspector::default();
        raw4.add_win(77, 800, r"C:\Windows\System32\ApplicationFrameHost.exe", "PrivateUwp", "ApplicationFrameWindow");
        let mut inspector4 = Win32WindowInspector::with_foreground_provider(raw4, || Some(77));
        let mut probe4 = TestIdleProbe::active_at(clock4.tick_u32);
        let mut sink4 = MemorySink::default();
        let mut cfg4 = AppConfig::default();
        cfg4.collector.debounce_ms = 200;
        let mut rules4 = RulesConfig::default();
        rules4.ignore_apps.push("privateuwp.exe".into());
        let mut engine4 = CollectorEngine::new(cfg4, rules4, clock4.now_wall().date_naive());

        // Enter unresolved active and let both +300ms/+1200ms followups expire
        engine4.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 77, at_mono: clock4.now_mono() },
            &clock4, &mut inspector4, &mut probe4, &mut sink4,
        );
        clock4.advance_secs(5);
        probe4.last_input_tick = clock4.tick_u32;
        engine4.tick(&clock4, &mut inspector4, &mut probe4, &mut sink4);
        assert!(engine4.active_segment().is_some());

        // Resolve to ignored PrivateUwp.exe late (after followups expired) and send TitleChanged
        inspector4.inner_mut().children.insert(
            77,
            vec![(78, 801, "Windows.UI.Core.CoreWindow".into(), true)],
        );
        inspector4.inner_mut().images.insert(
            801,
            Ok(PathBuf::from(r"C:\Program Files\WindowsApps\PrivateUwp.exe")),
        );
        engine4.handle_event(
            CollectorEvent::TitleChanged { hwnd: 77, at_mono: clock4.now_mono() },
            &clock4, &mut inspector4, &mut probe4, &mut sink4,
        );
        assert!(engine4.active_segment().is_none(), "late ignored UWP must drop placeholder");
        assert!(sink4.committed.is_empty(), "unresolved UWP placeholder must never commit");
        assert!(
            engine4.followup_checks.is_empty(),
            "resolved ignored UWP must not schedule followup wakeups"
        );

        // 5. Pending newly-ignored app dropped by update_rules must close prior active at switch_ts
        let mut clock5 = TestClock::at_local(2026, 12, 12, 14, 0, 0);
        let mut raw5 = TestProcessInspector::default();
        raw5.add_win(1, 10, r"C:\Apps\Code.exe", "main.rs - daydial - Visual Studio Code", "Chrome_WidgetWin_1");
        raw5.add_win(2, 20, r"C:\Apps\WeChat.exe", "WeChat", "WeChatMainWndForPC");
        let mut inspector5 = Win32WindowInspector::with_foreground_provider(raw5, || Some(2));
        let mut probe5 = TestIdleProbe::active_at(clock5.tick_u32);
        let mut sink5 = MemorySink::default();
        let mut cfg5 = AppConfig::default();
        cfg5.collector.debounce_ms = 1500;
        let mut rules5 = RulesConfig::default();
        let mut engine5 = CollectorEngine::new(cfg5, rules5.clone(), clock5.now_wall().date_naive());

        engine5.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock5.now_mono() },
            &clock5, &mut inspector5, &mut probe5, &mut sink5,
        );
        clock5.advance_secs(600);
        probe5.last_input_tick = clock5.tick_u32;
        // Switch to WeChat (staged as pending)
        engine5.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 2, at_mono: clock5.now_mono() },
            &clock5, &mut inspector5, &mut probe5, &mut sink5,
        );
        clock5.advance_ms(500);
        // Ignore WeChat while it is still pending -> ReloadRules closes Code.exe at switch_ts (600s)
        rules5.ignore_apps.push("wechat.exe".into());
        engine5.update_rules(rules5);
        engine5.handle_event(
            CollectorEvent::ReloadRules,
            &clock5, &mut inspector5, &mut probe5, &mut sink5,
        );
        assert!(engine5.active_segment().is_none());
        assert_eq!(sink5.committed.len(), 1);
        assert_eq!(sink5.committed[0].duration_secs(), 600);
    }

    #[test]
    fn terminal_tab_switch_commits_previous_segment_without_overwriting_title_or_project() {
        // Case A: Registered project in RulesConfig (inferred by RuleEngine from title)
        let mut clock = TestClock::at_local(2026, 12, 12, 18, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            10,
            r"C:\Apps\WindowsTerminal.exe",
            "⠋ DayDial 采集器修复 | agent-home",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut rules = daydial_core::rules::default_rules_config();
        rules.projects.push(daydial_core::model::ProjectMeta {
            name: "daydial".into(),
            category: Category::Engineering,
            category_id: None,
            sensitive: false,
            aliases: vec!["DayDial".into()],
        });
        let mut engine = CollectorEngine::new(
            AppConfig::default(),
            rules,
            clock.now_wall().date_naive(),
        );

        // Work 60s in DayDial tab with Braille spinner ticking -> stays 1 unbroken segment
        engine.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(30);
        probe.last_input_tick = clock.tick_u32;
        inspector
            .inner_mut()
            .titles
            .insert(1, "⠙ DayDial 采集器修复 | agent-home".into());
        engine.handle_event(
            CollectorEvent::TitleChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_secs(30);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert!(sink.committed.is_empty(), "spinner tick on same tab must not split");

        // Switch to `agy · 18:01` tab -> commits previous DayDial segment intact!
        inspector.inner_mut().titles.insert(1, "agy · 18:01".into());
        engine.handle_event(
            CollectorEvent::TitleChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(2000);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);

        assert_eq!(sink.committed.len(), 1);
        assert!(
            sink.committed[0].title.contains("DayDial"),
            "previous terminal tab title must be preserved, got: {}",
            sink.committed[0].title
        );
        assert_eq!(sink.committed[0].duration_secs(), 60);
        assert_eq!(engine.active_segment().unwrap().title, "agy · 18:01");

        // Switch from `agy · 18:01` to `PowerShell` -> commits `agy · 18:01` intact!
        clock.advance_secs(20);
        probe.last_input_tick = clock.tick_u32;
        inspector.inner_mut().titles.insert(1, "PowerShell".into());
        engine.handle_event(
            CollectorEvent::TitleChanged { hwnd: 1, at_mono: clock.now_mono() },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        clock.advance_ms(2000);
        probe.last_input_tick = clock.tick_u32;
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);

        assert_eq!(sink.committed.len(), 2);
        assert_eq!(sink.committed[1].title, "agy · 18:01");
        assert_eq!(engine.active_segment().unwrap().title, "PowerShell");

        // Case B: Empty rules (project not registered yet) still splits distinct terminal tabs
        // via `terminal_context_bucket` so `DayDial...` is never overwritten by `PowerShell`!
        let mut clock2 = TestClock::at_local(2026, 12, 12, 19, 0, 0);
        let mut raw2 = TestProcessInspector::default();
        raw2.add_win(
            1,
            10,
            r"C:\Apps\WindowsTerminal.exe",
            "⠋ DayDial专注提升 | agent-home",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        );
        let mut inspector2 = Win32WindowInspector::with_foreground_provider(raw2, || Some(1));
        let mut probe2 = TestIdleProbe::active_at(clock2.tick_u32);
        let mut sink2 = MemorySink::default();
        let mut engine2 = CollectorEngine::new(
            AppConfig::default(),
            RulesConfig::default(),
            clock2.now_wall().date_naive(),
        );
        engine2.handle_event(
            CollectorEvent::ForegroundChanged { hwnd: 1, at_mono: clock2.now_mono() },
            &clock2, &mut inspector2, &mut probe2, &mut sink2,
        );
        clock2.advance_secs(45);
        probe2.last_input_tick = clock2.tick_u32;
        inspector2.inner_mut().titles.insert(1, "PowerShell".into());
        engine2.handle_event(
            CollectorEvent::TitleChanged { hwnd: 1, at_mono: clock2.now_mono() },
            &clock2, &mut inspector2, &mut probe2, &mut sink2,
        );
        clock2.advance_ms(2000);
        probe2.last_input_tick = clock2.tick_u32;
        engine2.tick(&clock2, &mut inspector2, &mut probe2, &mut sink2);
        assert_eq!(sink2.committed.len(), 1);
        assert!(sink2.committed[0].title.contains("DayDial专注提升"));
        assert_eq!(sink2.committed[0].proj, None);
        assert_eq!(sink2.committed[0].duration_secs(), 45);
    }

    #[test]
    fn terminal_and_ide_never_downgrade_to_passive_media_under_quns_busy_and_audio() {
        let mut clock = TestClock::at_local(2026, 12, 12, 19, 17, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            10,
            r"C:\Apps\WindowsTerminal.exe",
            "agy · 18:37",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        );
        raw.add_win(
            2,
            20,
            r"C:\Apps\Code.exe",
            "engine.rs - daydial - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        probe.audio_peak = 0.40; // background video/music playing
        probe.notif = NotificationState::Busy; // secondary-monitor fullscreen QUNS_BUSY
        let mut sink = MemorySink::default();

        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;
        cfg.collector.idle_soft_secs = 60;
        cfg.collector.idle_timeout_secs = 300;
        let mut engine = CollectorEngine::new(
            cfg,
            daydial_core::rules::default_rules_config(),
            clock.now_wall().date_naive(),
        );

        // Open Windows Terminal and wait 120s without keyboard/mouse input (watching CLI output)
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        for _ in 0..8 {
            clock.advance_secs(15);
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
            assert_eq!(
                engine.afk_state(),
                AfkState::Active,
                "Windows Terminal must NEVER enter AfkState::PassiveMedia under QUNS_BUSY + audio"
            );
            assert_eq!(
                engine.active_segment().unwrap().state,
                SegmentState::Active,
                "Windows Terminal segment must stay Active"
            );
        }

        // User types again, then switches to VS Code and pauses 90s -> also stays Active!
        probe.last_input_tick = clock.tick_u32;
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 2);
        for _ in 0..6 {
            clock.advance_secs(15);
            engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
            assert_eq!(engine.afk_state(), AfkState::Active);
            assert_eq!(engine.active_segment().unwrap().state, SegmentState::Active);
        }

        engine.handle_event(
            CollectorEvent::Shutdown,
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        assert!(
            sink.committed
                .iter()
                .all(|s| s.state != SegmentState::PassiveMedia),
            "non-media apps must never commit PassiveMedia segments: {:?}",
            sink.committed
        );
    }

    #[test]
    fn uia_domain_enrichment_clears_conflicting_title_project_on_non_project_sites() {
        let mut clock = TestClock::at_local(2026, 12, 12, 16, 0, 0);
        let mut raw = TestProcessInspector::default();
        // Pattern 4 in match_github (`owner/repo: description`) mis-identifies a forum post title
        raw.add_win(
            70,
            700,
            r"C:\Apps\brave.exe",
            "someone/FeatherKit: 分享一个轻量组件 - Brave",
            "Chrome_WidgetWin_1",
        );
        raw.add_win(
            71,
            700,
            r"C:\Apps\brave.exe",
            "Yanagi42/daydial: Native Windows screen-time tracker - Brave",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(70));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;
        cfg.collector.enable_browser_uia = true;
        let mut engine = CollectorEngine::new(
            cfg,
            daydial_core::rules::default_rules_config(),
            clock.now_wall().date_naive(),
        );

        // 1. Mis-parsed forum post gets UIA enrichment `linux.do` -> MUST clear stale `proj`!
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 70);
        assert_eq!(
            engine.active_segment().unwrap().proj.as_deref(),
            Some("FeatherKit")
        );
        let hash70 = fnv1a_64("someone/FeatherKit: 分享一个轻量组件 - Brave");
        engine.handle_event(
            CollectorEvent::DomainEnriched {
                hwnd: 70,
                title_hash: hash70,
                domain: "linux.do".into(),
            },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        let seg70 = engine.active_segment().unwrap();
        assert_eq!(seg70.dom.as_deref(), Some("linux.do"));
        assert_eq!(seg70.src, Some(DomainSource::Uia));
        assert_eq!(
            seg70.proj, None,
            "UIA enrichment to non-project site linux.do must clear conflicting title-parsed proj"
        );

        // 2. Genuine GitHub page gets UIA enrichment `github.com` -> MUST preserve `proj`!
        clock.advance_secs(5);
        probe.last_input_tick = clock.tick_u32;
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 71);
        assert_eq!(
            engine.active_segment().unwrap().proj.as_deref(),
            Some("daydial")
        );
        let hash71 = fnv1a_64("Yanagi42/daydial: Native Windows screen-time tracker - Brave");
        engine.handle_event(
            CollectorEvent::DomainEnriched {
                hwnd: 71,
                title_hash: hash71,
                domain: "github.com".into(),
            },
            &clock, &mut inspector, &mut probe, &mut sink,
        );
        let seg71 = engine.active_segment().unwrap();
        assert_eq!(seg71.dom.as_deref(), Some("github.com"));
        assert_eq!(seg71.proj.as_deref(), Some("daydial"));
    }

    #[test]
    fn purge_invalidates_running_collector_active_segment_across_ipc_sync_and_sink_race() {
        use daydial_core::storage::{purge_app, purge_before_date, purge_date};

        let tmp_dir = std::env::temp_dir().join(format!(
            "daydial-collector-purge-sync-test-{}-{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let store = DataStore::open(DataDir::resolve(Some(tmp_dir.clone()), false));
        store.ensure_dirs().unwrap();

        let mut clock = TestClock::at_local(2026, 12, 11, 10, 0, 0);
        let today = clock.now_wall().date_naive();
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, r"C:\Apps\WeChat.exe", "微信", "WeChatMainWndForPC");
        raw.add_win(
            2,
            20,
            r"C:\Apps\Code.exe",
            "engine.rs - daydial - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);

        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;
        let controls = Arc::new(PendingControls::default());
        let (tx, _rx) = mpsc::sync_channel::<CollectorEvent>(16);
        let latest_capsule = Arc::new(Mutex::new(LiveCapsuleState::default()));
        let mut sink = PersistentSink {
            controls: Arc::clone(&controls),
            tx_wakeup: tx,
            store: store.clone(),
            latest_capsule,
            notify_hwnd: None,
            notify_msg: 0,
            panel_data_msg: 0,
            last_persisted_live: None,
            last_capsule: None,
            seen_purge_gen: store.load_purge_journal().generation,
            min_segment_secs: cfg.collector.min_segment_secs,
        };
        let mut engine = CollectorEngine::new(
            cfg,
            daydial_core::rules::default_rules_config(),
            today,
        );

        // 1. Track WeChat.exe for 20 minutes (persisted into live_state.json, active in memory)
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 1200);
        assert!(engine.active_segment().is_some());
        assert_eq!(
            store
                .load_live_state()
                .and_then(|l| l.current_segment)
                .as_ref()
                .map(|s| s.app.as_str()),
            Some("wechat.exe")
        );

        // Case A (Sink race gate): external CLI `purge_app` runs, and BEFORE worker processes IPC,
        // user switches to Code.exe (which tries to commit the 20m in-memory WeChat segment!).
        let (_, removed) = purge_app(&store, "WeChat.exe").unwrap();
        assert_eq!(removed, 1);
        assert!(store.load_live_state().unwrap().current_segment.is_none());

        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 2);
        // PersistentSink MUST block the pre-purge WeChat commit and queue purge reconciliation
        let on_disk = store.read_day_segments(today).unwrap();
        assert!(
            on_disk.is_empty(),
            "race before IPC sync must never resurrect purged WeChat segment onto disk: got {on_disk:?}"
        );
        assert!(controls.purge_sync_requested.load(Ordering::Acquire));

        // Worker processes queued reconciliation; active Code.exe (opened at purge time, <= fence)
        // stays intact since only WeChat.exe was purged!
        let _ = controls.take_all();
        sink.reconcile_purges(&mut engine, clock.now_wall().timestamp(), clock.now_mono());
        assert_eq!(
            engine.active_segment().map(|s| s.app.as_str()),
            Some("code.exe")
        );

        // 2. Advance 15m in Code.exe, then run `purge_date(today)` + immediate IPC reconciliation:
        //    in-memory Code.exe active segment MUST drop and Shutdown MUST NOT resurrect today!
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 900);
        assert!(store.load_live_state().unwrap().current_segment.is_some());

        let removed_date = purge_date(&store, today).unwrap();
        assert_eq!(removed_date, 1);
        sink.reconcile_purges(&mut engine, clock.now_wall().timestamp(), clock.now_mono());
        assert!(
            engine.active_segment().is_none(),
            "purge_date(today) must invalidate active in-memory segment"
        );
        assert!(
            store.load_live_state().unwrap().current_segment.is_none(),
            "live_state.json current_segment must stay None after reconciliation"
        );

        // 3. Cross-midnight active segment truncated cleanly by `purge_before_date(tomorrow)`
        //    Jump clock to 23:55:00 on `today`, open Code.exe, and step actively across midnight to 00:10:00
        let end_of_today = Local
            .with_ymd_and_hms(2026, 12, 11, 23, 55, 0)
            .earliest()
            .unwrap()
            .timestamp();
        let jump_secs = (end_of_today - clock.wall_unix).max(0) as u64;
        clock.advance_secs(jump_secs);
        probe.last_input_tick = clock.tick_u32;
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 2);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 900);
        let tomorrow = clock.now_wall().date_naive();
        assert_ne!(tomorrow, today);

        // Purge everything strictly before `tomorrow` -> deletes `today`'s pre-midnight 5m commit,
        // while keeping `tomorrow`'s post-midnight 10m active segment; then purge before `tomorrow + 1`!
        purge_before_date(&store, tomorrow).unwrap();
        sink.reconcile_purges(&mut engine, clock.now_wall().timestamp(), clock.now_mono());
        assert!(store.read_day_segments(today).unwrap().is_empty());
        assert_eq!(
            engine.active_segment().map(|s| s.app.as_str()),
            Some("code.exe")
        );

        let next_day = tomorrow.succ_opt().unwrap();
        purge_before_date(&store, next_day).unwrap();
        sink.reconcile_purges(&mut engine, clock.now_wall().timestamp(), clock.now_mono());
        assert!(engine.active_segment().is_none());

        engine.handle_event(
            CollectorEvent::Shutdown,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        assert!(store.read_day_segments(today).unwrap().is_empty());
        assert!(store.read_day_segments(tomorrow).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn write_before_publish_refuses_dangling_path_id_and_splits_multi_venv_python() {
        use daydial_core::model::MatchRule;

        let tmp_dir = std::env::temp_dir().join(format!(
            "daydial_wbp_path_id_{}_{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let store = DataStore::open(DataDir::resolve(Some(tmp_dir.clone()), false));

        let mut clock = TestClock::at_local(2026, 12, 15, 9, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(
            1,
            101,
            r"D:\Work\venv\Scripts\python.exe",
            "python train.py",
            "ConsoleWindowClass",
        );
        raw.add_win(
            2,
            202,
            r"D:\Side\venv\Scripts\python.exe",
            "python train.py",
            "ConsoleWindowClass",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;

        let mut rules = daydial_core::rules::default_rules_config();
        rules.rules.push(MatchRule {
            id: "r-work-py".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_app: vec!["python.exe".into()],
            match_path: vec![r"D:\Work".into()],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("WorkProj".into()),
            ..MatchRule::default()
        });
        rules.rules.push(MatchRule {
            id: "r-side-py".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_app: vec!["python.exe".into()],
            match_path: vec![r"D:\Side".into()],
            assign_category: Category::ResearchWeb,
            category_id: Some("research_web".into()),
            assign_project: Some("SideProj".into()),
            ..MatchRule::default()
        });

        let mut engine = CollectorEngine::new(cfg, rules.clone(), clock.now_wall().date_naive());

        // 1. Failing persister -> write-before-publish MUST refuse to publish any dangling `PathId`!
        engine.set_path_dict_persister(Some(|_exe: &str, _path: &str| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "disk read-only"))
        }));
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        assert_eq!(
            engine.active_segment().unwrap().path_id,
            None,
            "write-before-publish must keep path_id == None when app_path_dict write fails"
        );
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 30);

        // 2. Attach real DataStore persister, switch to `D:\Side\...\python.exe` then back to `D:\Work\...\python.exe`
        let dict_store = store.clone();
        engine.set_path_dict_persister(Some(move |exe: &str, full_path: &str| {
            dict_store.record_app_path_entry(exe, full_path)
        }));
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 2);
        let pid_side = engine
            .active_segment()
            .unwrap()
            .path_id
            .expect("Side python must receive persisted PathId");
        assert!(store.load_app_path_dict().entries.contains_key(&pid_side));
        assert_eq!(
            sink.last_capsule.as_ref().unwrap().label,
            "SideProj",
            "pre-injected probe_path_id must classify directory rule at second 0"
        );
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 60);

        // Live `update_rules` MUST preserve live `PathIndex` in memory!
        engine.update_rules(rules);

        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        let pid_work = engine
            .active_segment()
            .unwrap()
            .path_id
            .expect("Work python must receive persisted PathId");
        assert_ne!(pid_work, pid_side);
        assert_eq!(sink.last_capsule.as_ref().unwrap().label, "WorkProj");
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 60);

        engine.handle_event(
            CollectorEvent::Shutdown,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        // 3 committed segments: [None (failed write), Some(pid_side), Some(pid_work)]
        assert_eq!(sink.committed.len(), 3);
        assert_eq!(sink.committed[0].path_id, None);
        assert_eq!(sink.committed[1].path_id, Some(pid_side));
        assert_eq!(sink.committed[2].path_id, Some(pid_work));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn uia_off_browser_tab_switch_splits_across_focus_group_without_fragmenting_untagged_tabs() {
        use daydial_core::model::{FocusGroup, MatchRule, RuleSelector};

        let mut clock = TestClock::at_local(2026, 12, 15, 10, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, r"C:\Apps\Zotero.exe", "Zotero", "MozillaWindowClass");
        raw.add_win(
            2,
            20,
            r"C:\Apps\msedge.exe",
            "实验室内部文献库 - Microsoft Edge",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, || Some(1));
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut cfg = AppConfig::default();
        cfg.collector.enable_browser_uia = false;
        cfg.collector.debounce_ms = 0;

        let mut rules = daydial_core::rules::default_rules_config();
        rules.rules.push(MatchRule {
            id: "r-zotero-deep".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_app: vec!["Zotero.exe".into()],
            assign_category: Category::DesignWriting,
            category_id: Some("design_writing".into()),
            mark_distraction: Some(false),
            ..MatchRule::default()
        });
        rules.focus_groups.push(FocusGroup {
            id: "fg-lit".into(),
            name: "内部文献组".into(),
            enabled: true,
            members: vec![
                RuleSelector {
                    match_app: vec!["Zotero.exe".into()],
                    ..RuleSelector::default()
                },
                RuleSelector {
                    match_app: vec!["@browser".into()],
                    match_title_contains: vec!["内部文献库".into()],
                    ..RuleSelector::default()
                },
            ],
        });

        let mut engine = CollectorEngine::new(cfg, rules, clock.now_wall().date_naive());

        // 1. 20m Zotero (anchor)
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 1_200);

        // 2. 10m Edge Tab 1 ("实验室内部文献库", ctx.site == None, in FocusGroup!) -> reaches 30m DeepFocus!
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 2);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 600);
        assert_eq!(sink.last_capsule.as_ref().unwrap().status, CapsuleStatus::DeepFocus);
        assert_eq!(sink.last_capsule.as_ref().unwrap().today_deep_secs, 1_800);

        // 3. Switch tab inside SAME Edge HWND 2 to untagged Tab 2 ("今日娱乐八卦", NOT in FocusGroup)
        //    -> ContinuitySignature differs, so Tab 1 MUST commit cleanly at `t_switch` instead of being overwritten!
        inspector
            .inner_mut()
            .titles
            .insert(2, "今日娱乐八卦 - Microsoft Edge".into());
        engine.handle_event(
            CollectorEvent::TitleChanged {
                hwnd: 2,
                at_mono: clock.now_mono(),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(
            sink.committed.len(),
            2,
            "Tab 1 in FocusGroup must commit cleanly when switching to non-group Tab 2 with UIA=OFF"
        );
        assert!(sink.committed[1].title.contains("内部文献库"));
        assert_eq!(sink.committed[1].duration_secs(), 600);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 300);

        // 4. Switch to another ordinary untagged Tab 3 ("本地天气查询", also NOT in FocusGroup)
        //    -> Same ContinuitySignature -> coalesces in-place without fragmenting untagged tabs!
        inspector
            .inner_mut()
            .titles
            .insert(2, "本地天气查询 - Microsoft Edge".into());
        engine.handle_event(
            CollectorEvent::TitleChanged {
                hwnd: 2,
                at_mono: clock.now_mono(),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        engine.tick(&clock, &mut inspector, &mut probe, &mut sink);
        assert_eq!(
            sink.committed.len(),
            2,
            "ordinary untagged non-group tabs must coalesce without fragmentation"
        );
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 300);

        engine.handle_event(
            CollectorEvent::Shutdown,
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        assert_eq!(sink.committed.len(), 3);
        assert_eq!(sink.committed[2].duration_secs(), 600);
    }

    #[test]
    fn brief_under_60s_lock_screen_restores_focus_group_mask_and_deep_capsule() {
        use daydial_core::model::{FocusGroup, MatchRule, RuleSelector};

        let active_fg = Arc::new(std::sync::atomic::AtomicIsize::new(1));
        let fg_clone = Arc::clone(&active_fg);

        let mut clock = TestClock::at_local(2026, 12, 15, 14, 0, 0);
        let mut raw = TestProcessInspector::default();
        raw.add_win(1, 10, r"C:\Apps\Zotero.exe", "Zotero", "MozillaWindowClass");
        raw.add_win(
            2,
            20,
            r"C:\Apps\msedge.exe",
            "ChatGPT - Microsoft Edge",
            "Chrome_WidgetWin_1",
        );
        let mut inspector = Win32WindowInspector::with_foreground_provider(raw, move || {
            Some(fg_clone.load(Ordering::SeqCst))
        });
        let mut probe = TestIdleProbe::active_at(clock.tick_u32);
        let mut sink = MemorySink::default();

        let mut cfg = AppConfig::default();
        cfg.collector.debounce_ms = 0;

        let mut rules = daydial_core::rules::default_rules_config();
        rules.rules.push(MatchRule {
            id: "r-zotero-deep".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_app: vec!["Zotero.exe".into()],
            assign_category: Category::DesignWriting,
            category_id: Some("design_writing".into()),
            mark_distraction: Some(false),
            ..MatchRule::default()
        });
        rules.focus_groups.push(FocusGroup {
            id: "fg-paper".into(),
            name: "论文组".into(),
            enabled: true,
            members: vec![
                RuleSelector {
                    match_app: vec!["Zotero.exe".into()],
                    ..RuleSelector::default()
                },
                RuleSelector {
                    match_domain: vec!["chatgpt.com".into()],
                    ..RuleSelector::default()
                },
            ],
        });

        let mut engine = CollectorEngine::new(cfg, rules, clock.now_wall().date_naive());

        // 1. 20m (1200s) in Zotero (anchor of group bit 0)
        switch_window_now(&mut engine, &clock, &mut inspector, &mut probe, &mut sink, 1);
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 1_200);
        assert_eq!(engine.focus_streak_group_mask(), 1);

        // 2. Lock screen for 30s (<= 60s away grace)
        engine.handle_event(
            CollectorEvent::SessionLocked {
                at_mono: clock.now_mono(),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        assert_eq!(engine.focus_streak_group_mask(), 0);
        assert_eq!(sink.last_capsule.as_ref().unwrap().status, CapsuleStatus::Idle);

        clock.advance_secs(30);
        probe.last_input_tick = clock.tick_u32;

        // 3. Unlock directly onto Edge ChatGPT (companion of group bit 0) and work 10m (600s)
        active_fg.store(2, Ordering::SeqCst);
        engine.handle_event(
            CollectorEvent::SessionUnlocked {
                at_mono: clock.now_mono(),
            },
            &clock,
            &mut inspector,
            &mut probe,
            &mut sink,
        );
        assert_eq!(
            engine.focus_streak_group_mask(),
            1,
            "<60s lock screen must restore active FocusGroup bitmask upon unlock onto group companion"
        );
        advance_active_ticks(&mut engine, &mut clock, &mut inspector, &mut probe, &mut sink, 600);

        let cap = sink.last_capsule.as_ref().unwrap();
        assert_eq!(
            cap.status,
            CapsuleStatus::DeepFocus,
            "20m Zotero -> 30s Lock -> 10m ChatGPT companion must qualify as DeepFocus"
        );
        assert_eq!(cap.today_deep_secs, 1_800);
    }
}
