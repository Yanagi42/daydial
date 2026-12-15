//! Data directory resolution, shared append-only JSONL event log,
//! atomic JSON persistence (`config.json`, `rules.json`, `live_state.json`),
//! crash-salvage recovery, and `(file_len, mtime_secs, rules_hash)` daily summary cache.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration as StdDuration, UNIX_EPOCH};

use chrono::{Datelike, Duration, Local, NaiveDate};
use memchr::memchr_iter;
use serde::{Deserialize, Serialize};

use crate::analytics::{
    analyze_day_with_overrides, cache_day_get, compute_period_summary_from_lookup,
    compute_range_summary_from_lookup, compute_rhythm_summary, deep_ratio_pct,
    effective_browser_domain, effective_segments_with_overrides, format_ymd,
    friendly_app_with_site, period_date_range, period_detail_from_day, summarize_for_cache_inner,
    DayPeriodView,
};
use crate::merger::{local_date_of_unix, next_local_midnight_unix, split_at_local_midnight};
use crate::model::{
    ActivitySegment, AppBreakdown, AppConfig, AppPathDict, AppPathDictEntry, Category,
    CollectorConfig, DaemonRuntimeState, DailyCache, DashboardSnapshot, DayAnnotation, DaySummary,
    FocusSessionRecord, FocusSessionSummary, LanguageMode, LiveState, PathId, PeriodScope,
    PeriodSummary, ProjectBreakdown, ProjectDossier, ProjectDossierApp, ProjectDossierDay,
    ProjectDossierNote, PurgePreview, RulesConfig, SearchHit, SegmentState,
    MAX_ENABLED_FOCUS_GROUPS, OFFLINE_APP_EXE,
};
use crate::privacy::Redactor;
use crate::rules::{
    contains_ascii_ci_prelowered, default_rules_config, ensure_builtin_categories,
    is_local_drive_win_path, normalize_win_path_display, normalize_win_path_key,
    strip_regex_prefix, PathIndex, RuleEngine,
};

const PERIOD_DETAIL_RETENTION_DAYS: i64 = 62;

/// Returns `true` when `full_path` points to the Win32 UWP host binary `ApplicationFrameHost.exe`.
#[inline]
pub fn is_uwp_host_exe_path(full_path: &str) -> bool {
    let base = full_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(full_path)
        .trim();
    base.eq_ignore_ascii_case("applicationframehost.exe")
}

/// One-time local-drive (`A:\..Z:\`) junction/symlink physical path resolver (`std::fs::canonicalize`).
/// Strictly skips UNC network paths (`\\server\share`) so SMB shares can never block the caller.
/// Returns `Some(canonical_display_path)` ONLY when canonicalization succeeds and differs
/// case-insensitively from `raw_path`.
pub fn canonicalize_local_exe_path(raw_path: &str) -> Option<String> {
    if !is_local_drive_win_path(raw_path) {
        return None;
    }
    let norm = normalize_win_path_display(raw_path);
    let canon = fs::canonicalize(&norm).ok()?;
    let canon_disp = normalize_win_path_display(&canon.to_string_lossy());
    if canon_disp.is_empty() || canon_disp.eq_ignore_ascii_case(&norm) {
        None
    } else {
        Some(canon_disp)
    }
}

/// Canonicalize a concrete local-drive directory or file pattern (`A:\..Z:\` with zero wildcards),
/// walking up existing ancestor prefixes when leaf directories do not exist yet on disk so
/// junction roots (such as `C:\Users\<user>\scoop -> C:\Env\Scoop`) still resolve cleanly without
/// losing lexical fallback.
fn canonicalize_local_rule_pattern(raw_pat: &str) -> Option<String> {
    if strip_regex_prefix(raw_pat).is_some()
        || raw_pat.contains('*')
        || raw_pat.contains('?')
        || !is_local_drive_win_path(raw_pat)
    {
        return None;
    }
    let norm = normalize_win_path_display(raw_pat);
    if let Ok(canon) = fs::canonicalize(&norm) {
        let disp = normalize_win_path_display(&canon.to_string_lossy());
        if !disp.is_empty() && !disp.eq_ignore_ascii_case(&norm) {
            return Some(disp);
        }
        return None;
    }

    // Walk up ancestor prefixes in case a leaf directory under a junction doesn't exist yet.
    let mut cur = Path::new(&norm);
    let mut missing_tail: Vec<&str> = Vec::new();
    while let Some(parent) = cur.parent() {
        let Some(leaf) = cur.file_name().and_then(|s| s.to_str()) else {
            break;
        };
        missing_tail.push(leaf);
        cur = parent;
        if let Ok(canon_anc) = fs::canonicalize(cur) {
            let mut joined = canon_anc;
            for seg in missing_tail.iter().rev() {
                joined.push(seg);
            }
            let disp = normalize_win_path_display(&joined.to_string_lossy());
            if !disp.is_empty() && !disp.eq_ignore_ascii_case(&norm) {
                return Some(disp);
            }
            break;
        }
    }
    None
}

/// Resolve forward `fs::canonicalize` aliases once at rule load for all concrete local-drive
/// `match_path` and `exclude_path` patterns in `MatchRule`s and enabled `FocusGroup`s.
/// Steady-state classification performs zero syscalls.
pub fn resolve_rule_path_aliases(rules: &RulesConfig) -> BTreeMap<String, String> {
    if !rules.has_path_selectors() {
        return BTreeMap::new();
    }
    let mut aliases = BTreeMap::new();
    let mut inspect_one = |pat: &str| {
        if strip_regex_prefix(pat).is_some()
            || pat.contains('*')
            || pat.contains('?')
            || !is_local_drive_win_path(pat)
        {
            return;
        }
        let key = normalize_win_path_key(pat);
        if key.is_empty() || aliases.contains_key(&key) {
            return;
        }
        if let Some(canon) = canonicalize_local_rule_pattern(pat) {
            aliases.insert(key, canon);
        }
    };

    for rule in &rules.rules {
        for p in &rule.match_path {
            inspect_one(p);
        }
        for p in &rule.exclude_path {
            inspect_one(p);
        }
    }
    for group in rules
        .focus_groups
        .iter()
        .filter(|g| g.enabled)
        .take(MAX_ENABLED_FOCUS_GROUPS)
    {
        for sel in &group.members {
            for p in &sel.match_path {
                inspect_one(p);
            }
            for p in &sel.exclude_path {
                inspect_one(p);
            }
        }
    }
    aliases
}

/// Build a `RuleEngine` from an `AppPathDict`, legacy `app_paths`, and one-time forward junction aliases.
pub fn build_rule_engine_with_path_dict(
    rules_cfg: RulesConfig,
    app_path_dict: &AppPathDict,
    legacy_app_paths: &BTreeMap<String, String>,
) -> RuleEngine {
    let path_index = PathIndex::from_dict_and_legacy(app_path_dict, legacy_app_paths);
    let path_aliases = resolve_rule_path_aliases(&rules_cfg);
    RuleEngine::from_config_with_paths(rules_cfg, path_index, path_aliases)
}

/// Build a `RuleEngine` directly from a `DashboardSnapshot` without cloning `app_path_dict`,
/// resolving forward junction aliases for real snapshots (skipped for synthetic `--demo` data).
pub fn build_rule_engine_from_snapshot(
    snapshot: &DashboardSnapshot,
    rules_cfg: RulesConfig,
) -> RuleEngine {
    let path_index =
        PathIndex::from_entries_and_legacy(&snapshot.app_path_dict, 0, &snapshot.app_paths);
    let path_aliases = if snapshot.is_demo {
        BTreeMap::new()
    } else {
        resolve_rule_path_aliases(&rules_cfg)
    };
    RuleEngine::from_config_with_paths(rules_cfg, path_index, path_aliases)
}

/// Effective cache key combining `rules.rules_hash()` with deep-focus threshold settings and
/// (ONLY when `rules.has_path_selectors()` is true) `(canonical alias hash, PathIndex.epoch, unambiguous exe map hash)`.
/// Keeps the exact legacy `rules_hash()` string for default thresholds (1500s / 90s) without path
/// selectors so existing on-disk `daily_summaries.json` caches remain warm across upgrades.
fn effective_cache_rules_key<'a>(rules: &'a RuleEngine, cfg: &CollectorConfig) -> Cow<'a, str> {
    let base = rules.rules_hash();
    let path_suffix = rules.path_cache_key_suffix();
    let default_thresholds = cfg.deep_focus_min_secs == 1500 && cfg.deep_focus_grace_secs == 90;
    match (default_thresholds, path_suffix) {
        (true, None) => Cow::Borrowed(base),
        (true, Some(ps)) => Cow::Owned(format!("{base}{ps}")),
        (false, None) => Cow::Owned(format!(
            "{base}:df{}:gr{}",
            cfg.deep_focus_min_secs, cfg.deep_focus_grace_secs
        )),
        (false, Some(ps)) => Cow::Owned(format!(
            "{base}:df{}:gr{}{ps}",
            cfg.deep_focus_min_secs, cfg.deep_focus_grace_secs
        )),
    }
}

/// Fast zero-alloc ASCII `YYYY-MM-DD` date parser avoiding `chrono`'s format-string parser.
#[inline]
fn parse_ymd_ascii(s: &str) -> Option<NaiveDate> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    #[inline]
    fn digit(c: u8) -> Option<u32> {
        c.checked_sub(b'0').filter(|&d| d <= 9).map(u32::from)
    }
    let y = digit(b[0])? * 1000 + digit(b[1])? * 100 + digit(b[2])? * 10 + digit(b[3])?;
    let m = digit(b[5])? * 10 + digit(b[6])?;
    let d = digit(b[8])? * 10 + digit(b[9])?;
    NaiveDate::from_ymd_opt(y as i32, m, d)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Resolved local storage root (`--data-dir` > portable > `%LOCALAPPDATA%\DayDial`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDir {
    pub root: PathBuf,
    pub is_portable: bool,
}

impl DataDir {
    pub fn resolve(override_dir: Option<PathBuf>, force_portable: bool) -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        Self::resolve_with_env(override_dir, force_portable, exe_dir, local_appdata)
    }

    /// Deterministic environment-injected resolver for tests and tooling.
    pub fn resolve_with_env(
        override_dir: Option<PathBuf>,
        force_portable: bool,
        exe_dir: Option<PathBuf>,
        local_appdata: Option<PathBuf>,
    ) -> Self {
        if let Some(dir) = override_dir {
            return Self {
                root: dir,
                is_portable: force_portable,
            };
        }
        if let Some(dir) = exe_dir {
            let marker = dir.join("daydial.portable");
            let legacy_marker = dir.join("trace.portable");
            let portable_data = dir.join("data");
            if force_portable || marker.exists() || legacy_marker.exists() || portable_data.is_dir()
            {
                return Self {
                    root: portable_data,
                    is_portable: true,
                };
            }
        }
        let base = local_appdata.unwrap_or_else(|| PathBuf::from("."));
        Self {
            root: base.join("DayDial"),
            is_portable: false,
        }
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.json")
    }

    pub fn rules_path(&self) -> PathBuf {
        self.root.join("rules.json")
    }

    pub fn live_state_path(&self) -> PathBuf {
        self.root.join("live_state.json")
    }

    pub fn daemon_runtime_path(&self) -> PathBuf {
        self.root.join("daemon_runtime.json")
    }

    pub fn cache_path(&self) -> PathBuf {
        self.root.join("cache").join("daily_summaries.json")
    }

    pub fn app_paths_cache_path(&self) -> PathBuf {
        self.root.join("cache").join("app_paths.json")
    }

    pub fn app_path_dict_path(&self) -> PathBuf {
        self.root.join("cache").join("app_path_dict.json")
    }

    pub fn purge_journal_path(&self) -> PathBuf {
        self.root.join("cache").join("purge_journal.json")
    }

    pub fn events_dir(&self) -> PathBuf {
        self.root.join("events")
    }

    pub fn event_file_for(&self, date: NaiveDate) -> PathBuf {
        let mut name = format_ymd(date);
        name.push_str(".jsonl");
        self.events_dir().join(name)
    }

    pub fn annotations_dir(&self) -> PathBuf {
        self.root.join("annotations")
    }

    pub fn annotation_file_for(&self, date: NaiveDate) -> PathBuf {
        let mut name = format_ymd(date);
        name.push_str(".jsonl");
        self.annotations_dir().join(name)
    }
}

/// High-level local storage facade over `<data_dir>`.
#[derive(Debug, Clone)]
pub struct DataStore {
    dir: DataDir,
}

impl DataStore {
    pub fn new(dir: DataDir) -> Self {
        Self { dir }
    }

    pub fn open(dir: DataDir) -> Self {
        Self::new(dir)
    }

    pub fn dir(&self) -> &DataDir {
        &self.dir
    }

    pub fn ensure_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir.root)?;
        fs::create_dir_all(self.dir.events_dir())?;
        if let Some(parent) = self.dir.cache_path().parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(())
    }

    /// Load `config.json`, falling back to `AppConfig::default()` on missing or corrupt JSON
    /// (backing up any corrupt file to `config.json.corrupt.bak`).
    pub fn load_config(&self) -> AppConfig {
        load_json_with_backup(&self.dir.config_path(), AppConfig::default)
    }

    /// Load `config.json` and reconcile `autostart` against the authoritative OS startup state.
    /// Persists the updated `config.json` only when `autostart` actually differed (preventing
    /// installer-configured HKCU Run entries or Task Manager toggles from drifting out of sync
    /// with `config.json`).
    pub fn load_config_synced(&self, os_autostart_enabled: bool) -> AppConfig {
        let mut cfg = self.load_config();
        if cfg.reconcile_autostart(os_autostart_enabled) {
            let _ = self.save_config(&cfg);
        }
        cfg
    }

    pub fn save_config(&self, cfg: &AppConfig) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(cfg)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.dir.config_path(), &bytes)
    }

    /// Load `rules.json`, falling back to curated `default_rules_config()` when missing or corrupt,
    /// and auto-upgrading legacy files missing the `categories` field via `ensure_builtin_categories`.
    pub fn load_rules(&self) -> RulesConfig {
        let mut cfg = load_json_with_backup(&self.dir.rules_path(), default_rules_config);
        ensure_builtin_categories(&mut cfg);
        cfg
    }

    pub fn save_rules(&self, rules: &RulesConfig) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(rules)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.dir.rules_path(), &bytes)
    }

    /// Construct a `RuleEngine` injected with this store's `PathIndex` (`app_path_dict.json` +
    /// unambiguous `app_paths.json` fallback) and one-time forward junction aliases.
    pub fn build_rule_engine(&self, rules: RulesConfig) -> RuleEngine {
        let aliases = resolve_rule_path_aliases(&rules);
        let path_index = self.load_path_index();
        RuleEngine::from_config_with_paths(rules, path_index, aliases)
    }

    /// Single-entry-point `RuleEngine` loader over `<data_dir>/rules.json` + `cache/app_path_dict.json`.
    pub fn load_rule_engine(&self) -> RuleEngine {
        self.build_rule_engine(self.load_rules())
    }

    /// Atomically read `live_state.json`, returning `None` if absent or malformed.
    pub fn load_live_state(&self) -> Option<LiveState> {
        let bytes = fs::read(self.dir.live_state_path()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Atomically write `live_state.json` via sibling temp file + rename.
    pub fn save_live_state(&self, live: &LiveState) -> io::Result<()> {
        let bytes = serde_json::to_vec(live)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.dir.live_state_path(), &bytes)
    }

    /// Atomically read `daemon_runtime.json`, returning `None` if absent or malformed.
    pub fn load_daemon_runtime(&self) -> Option<DaemonRuntimeState> {
        let bytes = fs::read(self.dir.daemon_runtime_path()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Atomically write `daemon_runtime.json` via sibling temp file + rename.
    pub fn save_daemon_runtime(&self, state: &DaemonRuntimeState) -> io::Result<()> {
        let bytes = serde_json::to_vec(state)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.dir.daemon_runtime_path(), &bytes)
    }

    /// Persist a completed or >=60s aborted focus sprint record into `annotations/YYYY-MM-DD.jsonl`.
    pub fn append_focus_session(
        &self,
        date: NaiveDate,
        session: &FocusSessionRecord,
    ) -> io::Result<()> {
        let ann = DayAnnotation::FocusSession {
            v: 1,
            id: session.id.clone(),
            s: session.start_unix,
            e: session.end_unix,
            planned_secs: session.planned_secs,
            actual_secs: session.actual_secs,
            distractions: session.distractions,
            completed: session.completed,
            project: session
                .project
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string),
        };
        self.append_day_annotation(date, &ann)
    }

    /// Crash-salvage guarantee (`docs/ARCHITECTURE.md` Section 5.4):
    /// On daemon startup, if `live_state.json` holds an unflushed `current_segment`
    /// with `e > s` newer than the last segment persisted in `events/<date>.jsonl`,
    /// append it safely and clear `current_segment` so it is never duplicated.
    pub fn salvage_live_state(&self) -> io::Result<Option<ActivitySegment>> {
        let Some(mut live) = self.load_live_state() else {
            return Ok(None);
        };
        let Some(seg) = live.current_segment.clone() else {
            return Ok(None);
        };
        if seg.e <= seg.s {
            live.current_segment = None;
            self.save_live_state(&live)?;
            return Ok(None);
        }

        // A crash can occur between the two appends for a midnight split.
        // Check each day independently, then clear the checkpoint after every write succeeds.
        let mut recovered = false;
        for part in split_at_local_midnight(seg.clone()) {
            let date = local_date_of_unix(part.s);
            // Finish a valid last record (or isolate a torn one) before deduplication.
            let path = self.dir.event_file_for(date);
            match OpenOptions::new().read(true).append(true).open(path) {
                Ok(mut file) => Self::append_line(&mut file, &[])?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let existing = self.read_day_segments(date)?;
            if let Some(trimmed) = clip_live_part_against_committed(part, &existing) {
                self.append_segments(std::slice::from_ref(&trimmed))?;
                recovered = true;
            }
        }
        live.current_segment = None;
        self.save_live_state(&live)?;
        Ok(recovered.then_some(seg))
    }

    /// Append finalized segments into their respective local `events/YYYY-MM-DD.jsonl` files.
    /// Automatically enforces local midnight splitting and ignores invalid `e <= s` records.
    pub fn append_segments(&self, segments: &[ActivitySegment]) -> io::Result<()> {
        if segments.is_empty() {
            return Ok(());
        }

        // Fast path for the common single-segment, single-day daemon commit (zero BTreeMap/clone)
        if segments.len() == 1 {
            let seg = &segments[0];
            if seg.e <= seg.s {
                return Ok(());
            }
            if seg.e <= next_local_midnight_unix(seg.s) {
                let mut buf = Vec::with_capacity(256);
                serde_json::to_writer(&mut buf, seg)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                buf.push(b'\n');
                let date = local_date_of_unix(seg.s);
                return self.append_raw_bytes_to_day(date, &buf);
            }
        }

        let mut by_day: BTreeMap<NaiveDate, Vec<u8>> = BTreeMap::new();
        for seg in segments {
            if seg.e <= seg.s {
                continue;
            }
            if seg.e <= next_local_midnight_unix(seg.s) {
                let date = local_date_of_unix(seg.s);
                let buf = by_day.entry(date).or_default();
                serde_json::to_writer(&mut *buf, seg)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                buf.push(b'\n');
            } else {
                for part in split_at_local_midnight(seg.clone()) {
                    if part.e <= part.s {
                        continue;
                    }
                    let date = local_date_of_unix(part.s);
                    let buf = by_day.entry(date).or_default();
                    serde_json::to_writer(&mut *buf, &part)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    buf.push(b'\n');
                }
            }
        }

        for (date, bytes) in by_day {
            if bytes.is_empty() {
                continue;
            }
            self.append_raw_bytes_to_day(date, &bytes)?;
        }
        Ok(())
    }

    // A crash can leave an unterminated JSON record. Isolate it from the next
    // append without truncating the journal or modifying any previous bytes.
    fn append_line(file: &mut File, bytes: &[u8]) -> io::Result<()> {
        if file.metadata()?.len() > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                file.write_all(b"\n")?;
            }
        }
        file.write_all(bytes)?;
        file.flush()
    }

    fn append_raw_bytes_to_day(&self, date: NaiveDate, bytes: &[u8]) -> io::Result<()> {
        let path = self.dir.event_file_for(date);
        let mut file = match OpenOptions::new().create(true).read(true).append(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(self.dir.events_dir())?;
                OpenOptions::new().create(true).read(true).append(true).open(&path)?
            }
            Err(e) => return Err(e),
        };
        Self::append_line(&mut file, bytes)
    }

    /// Read all valid `\n`-terminated `ActivitySegment` lines from `events/YYYY-MM-DD.jsonl`.
    /// Silently skips corrupt JSON lines and any partial trailing line lacking `\n`.
    pub fn read_day_segments(&self, date: NaiveDate) -> io::Result<Vec<ActivitySegment>> {
        let path = self.dir.event_file_for(date);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(parse_jsonl_complete_lines(&bytes).0)
    }

    /// Append a non-destructive manual annotation (offline activity or per-segment
    /// category override / note) to `annotations/YYYY-MM-DD.jsonl`.
    /// Raw collector logs in `events/` are never modified.
    pub fn append_day_annotation(&self, date: NaiveDate, ann: &DayAnnotation) -> io::Result<()> {
        let (s, e) = ann.span();
        if e <= s {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "annotation end timestamp must be strictly greater than start timestamp",
            ));
        }

        // If an offline activity crosses local midnight, split across calendar days cleanly.
        if let DayAnnotation::OfflineActivity {
            v,
            id,
            s,
            e,
            title,
            category,
            category_id,
            project,
            note,
            created_at,
        } = ann
        {
            let first_mid = next_local_midnight_unix(*s);
            if *e > first_mid {
                let max_parts = crate::merger::MAX_MIDNIGHT_SPLIT_PARTS as u32;
                let mut cur_s = *s;
                let mut next_mid = first_mid;
                let mut part_idx = 0u32;
                while cur_s < *e {
                    let is_last =
                        *e <= next_mid || next_mid <= cur_s || part_idx + 1 >= max_parts;
                    let piece_e = if is_last { *e } else { next_mid };
                    let piece_date = local_date_of_unix(cur_s);
                    let piece = DayAnnotation::OfflineActivity {
                        v: *v,
                        id: if part_idx == 0 {
                            id.clone()
                        } else {
                            format!("{id}-p{part_idx}")
                        },
                        s: cur_s,
                        e: piece_e,
                        title: title.clone(),
                        category: *category,
                        category_id: category_id.clone(),
                        project: project.clone(),
                        note: note.clone(),
                        created_at: *created_at,
                    };
                    self.append_single_annotation_line(piece_date, &piece)?;
                    if is_last {
                        break;
                    }
                    cur_s = piece_e;
                    next_mid = next_local_midnight_unix(cur_s);
                    part_idx += 1;
                }
                return Ok(());
            }
        }

        self.append_single_annotation_line(date, ann)
    }

    fn append_single_annotation_line(
        &self,
        date: NaiveDate,
        ann: &DayAnnotation,
    ) -> io::Result<()> {
        let mut buf = Vec::with_capacity(256);
        serde_json::to_writer(&mut buf, ann)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        buf.push(b'\n');

        let path = self.dir.annotation_file_for(date);
        let mut file = match OpenOptions::new().create(true).read(true).append(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(self.dir.annotations_dir())?;
                OpenOptions::new().create(true).read(true).append(true).open(&path)?
            }
            Err(e) => return Err(e),
        };
        Self::append_line(&mut file, &buf)
    }

    /// Read all valid `\n`-terminated `DayAnnotation` records from `annotations/YYYY-MM-DD.jsonl`.
    pub fn read_day_annotations(&self, date: NaiveDate) -> io::Result<Vec<DayAnnotation>> {
        let path = self.dir.annotation_file_for(date);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(parse_annotation_complete_lines(&bytes))
    }

    /// Locate the newest active `OfflineActivity` covering `[s, e)` with no newer overlapping
    /// offline entry shadowing it.
    fn locate_active_offline_entry(
        active: &[DayAnnotation],
        s: i64,
        e: i64,
    ) -> Option<(usize, String)> {
        let (idx, id) = active.iter().enumerate().rev().find_map(|(i, a)| match a {
            DayAnnotation::OfflineActivity {
                id,
                s: start,
                e: end,
                ..
            } if *start <= s && e <= *end => Some((i, id.clone())),
            _ => None,
        })?;
        // Reject if any newer offline entry overlaps `[s, e)` so undoing/editing a stale selection
        // never clobbers a newer nested/overlapping manual activity.
        if active[idx + 1..].iter().any(|a| match a {
            DayAnnotation::OfflineActivity {
                s: start, e: end, ..
            } => *end > s && *start < e,
            _ => false,
        }) {
            return None;
        }
        Some((idx, id))
    }

    pub fn undo_offline(&self, date: NaiveDate, s: i64, e: i64) -> io::Result<()> {
        if e <= s {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "undo span must have end > start",
            ));
        }
        let entries = self.read_day_annotations(date)?;
        let active = resolve_offline_undos(&entries);
        let Some((_, id)) = Self::locate_active_offline_entry(&active, s, e) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "offline entry changed",
            ));
        };
        self.append_day_annotation(date, &DayAnnotation::UndoOffline { v: 1, s, e, id })
    }

    /// Non-destructively edit an existing manual offline activity `[orig_start, orig_end)` on `date`:
    /// validates target presence and new `OfflineActivity` span, then atomically appends
    /// `UndoOffline` + the updated `OfflineActivity` without mutating raw event logs.
    /// Returns `Ok(false)` if the original offline entry no longer exists or was superseded.
    ///
    /// Note semantics: `updated.note == None` inherits the note currently effective on the
    /// original span (the newest `SegmentOverride.note` overlapping it, else the original
    /// `OfflineActivity.note`), because undoing the old entry would otherwise silently drop it.
    /// Pass `Some("")` to explicitly clear the note.
    pub fn edit_offline(
        &self,
        date: NaiveDate,
        orig_start: i64,
        orig_end: i64,
        updated: DayAnnotation,
    ) -> io::Result<bool> {
        let mut updated = updated;
        if orig_end <= orig_start {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "original offline span must have end > start",
            ));
        }
        let (new_s, new_e) = match &updated {
            DayAnnotation::OfflineActivity { s, e, .. } if *e > *s => (*s, *e),
            DayAnnotation::OfflineActivity { .. } => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "updated offline span must have end > start",
                ));
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "edit_offline requires DayAnnotation::OfflineActivity",
                ));
            }
        };

        let entries = self.read_day_annotations(date)?;
        let active = resolve_offline_undos(&entries);
        let Some((idx, orig_id)) = Self::locate_active_offline_entry(&active, orig_start, orig_end)
        else {
            return Ok(false);
        };

        if let DayAnnotation::OfflineActivity { note: new_note, .. } = &mut updated {
            if new_note.is_none() {
                let base_note = match &active[idx] {
                    DayAnnotation::OfflineActivity { note, .. } => note.clone(),
                    _ => None,
                };
                // Later per-segment notes on the original span win (last-write-wins, including `Some("")` clear).
                let override_note = active[idx + 1..].iter().rev().find_map(|a| match a {
                    DayAnnotation::SegmentOverride {
                        s: os,
                        e: oe,
                        note: Some(n),
                        ..
                    } if *oe > orig_start && *os < orig_end => Some(n.clone()),
                    _ => None,
                });
                *new_note = override_note
                    .or(base_note)
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty());
            } else {
                *new_note = new_note
                    .take()
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty());
            }
        }

        let undo = DayAnnotation::UndoOffline {
            v: 1,
            s: orig_start,
            e: orig_end,
            id: orig_id,
        };

        // Single-day crash-atomic append when updated entry remains on `date`
        if new_e <= next_local_midnight_unix(new_s) && local_date_of_unix(new_s) == date {
            let mut buf = Vec::with_capacity(512);
            serde_json::to_writer(&mut buf, &undo)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            buf.push(b'\n');
            serde_json::to_writer(&mut buf, &updated)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            buf.push(b'\n');

            let path = self.dir.annotation_file_for(date);
            let mut file = match OpenOptions::new().create(true).read(true).append(true).open(&path)
            {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir_all(self.dir.annotations_dir())?;
                    OpenOptions::new().create(true).read(true).append(true).open(&path)?
                }
                Err(e) => return Err(e),
            };
            Self::append_line(&mut file, &buf)?;
        } else {
            self.append_single_annotation_line(date, &undo)?;
            self.append_day_annotation(local_date_of_unix(new_s), &updated)?;
        }
        Ok(true)
    }

    /// Read raw day segments and overlay any append-only `annotations/YYYY-MM-DD.jsonl`
    /// records (offline activities + per-segment category overrides / notes).
    pub fn read_day_segments_effective(&self, date: NaiveDate) -> io::Result<Vec<ActivitySegment>> {
        let raw = self.read_day_segments(date)?;
        let anns = self.read_day_annotations(date)?;
        Ok(apply_day_annotations(raw, &anns))
    }

    /// Incrementally read newly appended `\n`-terminated segments starting from `byte_offset`.
    /// Returns `(new_segments, next_byte_offset)` stopping at the final `\n` so partial writes
    /// in flight are safely deferred until completed.
    pub fn read_day_segments_from_offset(
        &self,
        date: NaiveDate,
        byte_offset: u64,
    ) -> io::Result<(Vec<ActivitySegment>, u64)> {
        let path = self.dir.event_file_for(date);
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
            Err(e) => return Err(e),
        };
        let len = file.metadata()?.len();
        let start = if byte_offset > len { 0 } else { byte_offset };
        file.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::with_capacity((len - start) as usize);
        file.read_to_end(&mut buf)?;
        let (segs, consumed) = parse_jsonl_complete_lines(&buf);
        Ok((segs, start + consumed as u64))
    }

    /// Load `cache/daily_summaries.json` (returns empty cache if missing or corrupt).
    pub fn load_daily_cache(&self) -> DailyCache {
        let Ok(bytes) = fs::read(self.dir.cache_path()) else {
            return DailyCache {
                v: 2,
                ..DailyCache::default()
            };
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|_| DailyCache {
            v: 2,
            ..DailyCache::default()
        })
    }

    /// Atomically persist `cache/daily_summaries.json`.
    pub fn save_daily_cache(&self, cache: &DailyCache) -> io::Result<()> {
        let bytes = serde_json::to_vec(cache)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.dir.cache_path(), &bytes)
    }

    /// Load `cache/purge_journal.json` (returns generation 0 empty journal if missing or corrupt).
    pub fn load_purge_journal(&self) -> PurgeJournal {
        let Ok(bytes) = fs::read(self.dir.purge_journal_path()) else {
            return PurgeJournal::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// Append a durable `PurgeTarget` tombstone to `cache/purge_journal.json` when the data
    /// directory exists so any active collector worker drops/truncates pre-purge in-memory state.
    pub fn record_purge_target(&self, target: PurgeTarget) -> io::Result<u64> {
        if !self.dir.root.is_dir() {
            return Ok(0);
        }
        let mut journal = self.load_purge_journal();
        journal.v = 1;
        journal.generation = journal.generation.saturating_add(1);
        let seq = journal.generation;
        journal.records.push(PurgeRecord { seq, target });
        if journal.records.len() > PURGE_JOURNAL_MAX_RECORDS {
            let drop_n = journal.records.len() - PURGE_JOURNAL_MAX_RECORDS;
            journal.records.drain(0..drop_n);
        }
        let bytes = serde_json::to_vec(&journal)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.dir.purge_journal_path(), &bytes)?;
        Ok(seq)
    }

    /// Single `read_dir` scan over `events/` (plus optional `annotations/`) extracting
    /// `(file_len, mtime_secs)` directly from directory entries (`WIN32_FIND_DATA` on Windows ->
    /// zero per-file `stat` syscalls). When an annotation sidecar exists for a date, its size
    /// and mtime are deterministically folded in so any offline log or note invalidates `DailyCache`.
    fn scan_event_files_meta(&self) -> HashMap<NaiveDate, (u64, i64)> {
        let mut map = HashMap::new();
        if let Ok(rd) = fs::read_dir(self.dir.events_dir()) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else {
                    continue;
                };
                let Some(stem) = s.strip_suffix(".jsonl") else {
                    continue;
                };
                let Some(date) = parse_ymd_ascii(stem) else {
                    continue;
                };
                if let Ok(meta) = entry.metadata() {
                    let file_len = meta.len();
                    let mtime_secs = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs() as i64);
                    map.insert(date, (file_len, mtime_secs));
                }
            }
        }
        if let Ok(rd) = fs::read_dir(self.dir.annotations_dir()) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else {
                    continue;
                };
                let Some(stem) = s.strip_suffix(".jsonl") else {
                    continue;
                };
                let Some(date) = parse_ymd_ascii(stem) else {
                    continue;
                };
                if let Ok(meta) = entry.metadata() {
                    let ann_len = meta.len();
                    if ann_len == 0 {
                        continue;
                    }
                    let ann_mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs() as i64);
                    let entry_meta = map.entry(date).or_insert((0, 0));
                    *entry_meta = fold_annotation_file_meta(*entry_meta, ann_len, ann_mtime);
                }
            }
        }
        map
    }

    /// Compute the exact same `(file_len, mtime_secs)` pair as `scan_event_files_meta` for one date.
    fn day_file_meta(&self, date: NaiveDate) -> Option<(u64, i64)> {
        let mut combined: Option<(u64, i64)> = None;
        if let Ok(meta) = fs::metadata(self.dir.event_file_for(date)) {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            combined = Some((meta.len(), mtime));
        }
        if let Ok(meta) = fs::metadata(self.dir.annotation_file_for(date)) {
            let ann_len = meta.len();
            if ann_len > 0 {
                let ann_mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64);
                let cur = combined.unwrap_or((0, 0));
                combined = Some(fold_annotation_file_meta(cur, ann_len, ann_mtime));
            }
        }
        combined
    }

    /// Incrementally refresh the 20-week (or `window_days`) `DailyCache` keyed by
    /// `(file_len, mtime_secs, rules_hash)`. Warm loads perform zero JSONL parses (`< 8 ms`).
    pub fn refresh_daily_cache(
        &self,
        anchor: NaiveDate,
        window_days: u32,
        rules: &RuleEngine,
        cfg: &CollectorConfig,
    ) -> DailyCache {
        let (cache, _, _) = self.refresh_daily_cache_collecting(anchor, window_days, rules, cfg);
        cache
    }

    fn refresh_daily_cache_collecting(
        &self,
        anchor: NaiveDate,
        window_days: u32,
        rules: &RuleEngine,
        cfg: &CollectorConfig,
    ) -> (
        DailyCache,
        BTreeMap<NaiveDate, DaySummary>,
        HashMap<NaiveDate, (u64, i64)>,
    ) {
        let mut cache = self.load_daily_cache();
        let mut dirty = false;
        let cache_key = effective_cache_rules_key(rules, cfg);

        if cache.v != 2 || cache.rules_hash != cache_key.as_ref() {
            cache = DailyCache {
                v: 2,
                rules_hash: cache_key.into_owned(),
                days: BTreeMap::new(),
            };
            dirty = true;
        }

        let span = window_days.max(1) as i64;
        let start_date = anchor - Duration::days(span - 1);
        let period_cutoff = anchor - Duration::days(PERIOD_DETAIL_RETENTION_DAYS);
        let event_files = self.scan_event_files_meta();
        let mut computed_days: BTreeMap<NaiveDate, DaySummary> = BTreeMap::new();

        // Update or insert entries for existing event files inside `[start_date, anchor)`
        for (&d, &(file_len, mtime_secs)) in &event_files {
            if d < start_date || d >= anchor {
                continue;
            }
            let cache_hit = cache_day_get(&cache.days, d)
                .is_some_and(|e| e.file_len == file_len && e.mtime_secs == mtime_secs);

            if !cache_hit {
                let raw = self.read_day_segments(d).unwrap_or_default();
                let anns = self.read_day_annotations(d).unwrap_or_default();
                let summary = analyze_day_with_overrides(d, &raw, &anns, rules, cfg);
                let keep_detail = d >= period_cutoff;
                let entry = summarize_for_cache_inner(&summary, file_len, mtime_secs, keep_detail);
                cache.days.insert(format_ymd(d), entry);
                if keep_detail {
                    computed_days.insert(d, summary);
                }
                dirty = true;
            }
        }

        // Remove cache entries inside `[start_date, anchor)` whose event files were deleted,
        // prune entries older than 365 days, and strip aged `period_detail` beyond 62 days.
        let cutoff_str = format_ymd(anchor - Duration::days(365));
        let period_cutoff_str = format_ymd(period_cutoff);
        let start_str = format_ymd(start_date);
        let anchor_str = format_ymd(anchor);
        let before = cache.days.len();
        cache.days.retain(|k, entry| {
            if k.as_str() < cutoff_str.as_str() {
                return false;
            }
            if k.as_str() >= start_str.as_str() && k.as_str() < anchor_str.as_str() {
                if let Some(d) = parse_ymd_ascii(k) {
                    if !event_files.contains_key(&d) {
                        return false;
                    }
                }
            }
            if k.as_str() < period_cutoff_str.as_str() && entry.period_detail.is_some() {
                entry.period_detail = None;
                dirty = true;
            }
            true
        });
        if cache.days.len() != before {
            dirty = true;
        }

        if dirty {
            let _ = self.save_daily_cache(&cache);
        }
        (cache, computed_days, event_files)
    }

    /// List all calendar dates that currently have an `events/` or `annotations/` JSONL file,
    /// sorted ascending and deduplicated.
    pub fn list_event_dates(&self) -> Vec<NaiveDate> {
        let mut dates = Vec::new();
        for dir in [self.dir.events_dir(), self.dir.annotations_dir()] {
            let Ok(rd) = fs::read_dir(dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else {
                    continue;
                };
                if let Some(stem) = s.strip_suffix(".jsonl") {
                    if let Some(d) = parse_ymd_ascii(stem) {
                        dates.push(d);
                    }
                }
            }
        }
        dates.sort_unstable();
        dates.dedup();
        dates
    }

    /// Load lazy executable path cache (`cache/app_paths.json`, mapping lowercase exe basename -> full path).
    /// Filters out legacy poisoned entries where an unresolved UWP app recorded `ApplicationFrameHost.exe`.
    /// Returns an empty map if absent or malformed.
    pub fn load_app_paths(&self) -> BTreeMap<String, String> {
        let Ok(bytes) = fs::read(self.dir.app_paths_cache_path()) else {
            return BTreeMap::new();
        };
        let mut map: BTreeMap<String, String> = serde_json::from_slice(&bytes).unwrap_or_default();
        map.retain(|k, v| {
            let key = k.trim();
            let val = v.trim();
            !key.is_empty()
                && !val.is_empty()
                && (key.eq_ignore_ascii_case("applicationframehost.exe")
                    || !is_uwp_host_exe_path(val))
        });
        map
    }

    /// Lazily record an observed executable full path in `cache/app_paths.json`
    /// (`exe_basename` normalized to ASCII lowercase). Performs an atomic write ONLY
    /// when the entry is new or changed (`Ok(true)`), and zero disk I/O when unchanged (`Ok(false)`).
    pub fn record_app_path(&self, exe_basename: &str, full_path: &str) -> io::Result<bool> {
        let key = exe_basename.trim().to_ascii_lowercase();
        let val = full_path.trim();
        if key.is_empty()
            || val.is_empty()
            || (key != "applicationframehost.exe" && is_uwp_host_exe_path(val))
        {
            return Ok(false);
        }
        let mut map = self.load_app_paths();
        if map
            .get(&key)
            .is_some_and(|prev| prev.eq_ignore_ascii_case(val))
        {
            return Ok(false);
        }
        map.insert(key, val.to_string());
        let bytes = serde_json::to_vec_pretty(&map)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.dir.app_paths_cache_path(), &bytes)?;
        Ok(true)
    }

    /// Load salted dual-view executable path dictionary (`cache/app_path_dict.json`).
    /// Filters out legacy poisoned UWP `ApplicationFrameHost.exe` entries and returns
    /// `AppPathDict::default()` if absent or malformed.
    pub fn load_app_path_dict(&self) -> AppPathDict {
        let Ok(bytes) = fs::read(self.dir.app_path_dict_path()) else {
            return AppPathDict::default();
        };
        let mut dict: AppPathDict = serde_json::from_slice(&bytes).unwrap_or_default();
        dict.entries.retain(|_, entry| {
            let exe = entry.exe.trim();
            let path = entry.path.trim();
            !exe.is_empty()
                && !path.is_empty()
                && (exe.eq_ignore_ascii_case("applicationframehost.exe")
                    || !is_uwp_host_exe_path(path))
        });
        dict
    }

    /// Atomically persist `cache/app_path_dict.json`.
    pub fn save_app_path_dict(&self, dict: &AppPathDict) -> io::Result<()> {
        let path = self.dir.app_path_dict_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(dict)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&path, &bytes)
    }

    /// Load in-memory `PathIndex` combining `cache/app_path_dict.json` and legacy `cache/app_paths.json`.
    pub fn load_path_index(&self) -> PathIndex {
        let dict = self.load_app_path_dict();
        let legacy = self.load_app_paths();
        PathIndex::from_dict_and_legacy(&dict, &legacy)
    }

    /// Write-before-publish path dictionary recorder:
    /// - Returns `Ok(None)` on blank or poisoned UWP host paths.
    /// - Performs zero `fs::canonicalize` syscalls and zero disk writes when `(exe, full_path)` is
    ///   already recorded in `cache/app_path_dict.json`.
    /// - On newly observed paths, performs a one-time `fs::canonicalize` on local `A:\..Z:\` drives
    ///   (skipping UNC), atomically persists `cache/app_path_dict.json` FIRST, updates `cache/app_paths.json`,
    ///   and returns `Ok(Some((path_id, entry)))`.
    pub fn record_app_path_entry(
        &self,
        exe_basename: &str,
        full_path: &str,
    ) -> io::Result<Option<(PathId, AppPathDictEntry)>> {
        let exe_key = exe_basename.trim().to_ascii_lowercase();
        let norm_path = normalize_win_path_display(full_path);
        if exe_key.is_empty()
            || norm_path.is_empty()
            || (exe_key != "applicationframehost.exe" && is_uwp_host_exe_path(&norm_path))
        {
            return Ok(None);
        }
        let norm_key = norm_path.to_lowercase();
        let mut dict = self.load_app_path_dict();
        if dict.salt != [0, 0] {
            if let Some((&pid, existing)) = dict.entries.iter().find(|(_, e)| {
                e.exe.eq_ignore_ascii_case(&exe_key)
                    && normalize_win_path_key(&e.path) == norm_key
            }) {
                let entry_cloned = existing.clone();
                let _ = self.record_app_path(&exe_key, &norm_path);
                return Ok(Some((pid, entry_cloned)));
            }
        }

        let real = canonicalize_local_exe_path(&norm_path);
        let Some((pid, changed)) = dict.upsert_entry(&exe_key, &norm_path, real) else {
            return Ok(None);
        };
        if changed {
            self.save_app_path_dict(&dict)?;
        }
        let _ = self.record_app_path(&exe_key, &norm_path);
        Ok(dict.entries.get(&pid).cloned().map(|e| (pid, e)))
    }

    /// Populate `fallback_days` for any day in `[start_date, end_date]` not already covered by
    /// `skip_date`, existing `fallback_days`, or a valid `DailyCache` entry with `period_detail`.
    /// When `backfill_cache` is `Some((cache_mut, anchor_date, period_cutoff))`, lazily backfills
    /// legacy v1 cache entries inside `[period_cutoff, anchor_date)` and returns `true` if dirtied.
    #[allow(clippy::too_many_arguments)]
    fn fill_period_fallback_days(
        &self,
        start_date: NaiveDate,
        end_date: NaiveDate,
        skip_date: Option<NaiveDate>,
        cache: &mut DailyCache,
        cache_valid: bool,
        event_files: &HashMap<NaiveDate, (u64, i64)>,
        rules: &RuleEngine,
        cfg: &CollectorConfig,
        fallback_days: &mut BTreeMap<NaiveDate, DaySummary>,
        backfill_window: Option<(NaiveDate, NaiveDate)>,
    ) -> bool {
        let mut cache_backfilled = false;
        let mut cur = start_date;
        while cur <= end_date {
            if skip_date == Some(cur) || fallback_days.contains_key(&cur) {
                cur += Duration::days(1);
                continue;
            }
            let Some(&(file_len, mtime_secs)) = event_files.get(&cur) else {
                cur += Duration::days(1);
                continue;
            };
            let hit = cache_valid
                && cache_day_get(&cache.days, cur).is_some_and(|e| {
                    e.file_len == file_len
                        && e.mtime_secs == mtime_secs
                        && e.period_detail.is_some()
                });
            if !hit {
                let raw = self.read_day_segments(cur).unwrap_or_default();
                let anns = self.read_day_annotations(cur).unwrap_or_default();
                if !raw.is_empty() || !anns.is_empty() {
                    let summary = analyze_day_with_overrides(cur, &raw, &anns, rules, cfg);
                    if let Some((anchor_date, period_cutoff)) = backfill_window {
                        if cur < anchor_date && cur >= period_cutoff {
                            if let Some(entry) = cache.days.get_mut(&format_ymd(cur)) {
                                if entry.file_len == file_len && entry.mtime_secs == mtime_secs {
                                    entry.period_detail = Some(period_detail_from_day(&summary));
                                    cache_backfilled = true;
                                }
                            }
                        }
                    }
                    fallback_days.insert(cur, summary);
                }
            }
            cur += Duration::days(1);
        }
        cache_backfilled
    }

    fn lookup_period_day_view<'a>(
        d: NaiveDate,
        anchor_override: Option<(NaiveDate, &'a DaySummary)>,
        fallback_days: &'a BTreeMap<NaiveDate, DaySummary>,
        cache: &'a DailyCache,
        cache_valid: bool,
        event_files: &HashMap<NaiveDate, (u64, i64)>,
    ) -> Option<DayPeriodView<'a>> {
        if let Some((ad, day)) = anchor_override {
            if d == ad {
                return Some(DayPeriodView::from_day(day));
            }
        }
        if let Some(day) = fallback_days.get(&d) {
            return Some(DayPeriodView::from_day(day));
        }
        if cache_valid {
            if let Some(&(fl, mt)) = event_files.get(&d) {
                if let Some(entry) = cache_day_get(&cache.days, d) {
                    if entry.file_len == fl && entry.mtime_secs == mt {
                        if let Some(detail) = entry.period_detail.as_ref() {
                            return Some(DayPeriodView::from_cache(entry, detail));
                        }
                    }
                }
            }
        }
        None
    }

    fn load_prev_day_metrics(
        &self,
        prev_date: NaiveDate,
        cache: &DailyCache,
        cache_valid: bool,
        prev_file_meta: Option<(u64, i64)>,
        rules: &RuleEngine,
        cfg: &CollectorConfig,
    ) -> Option<(u32, u32)> {
        let (fl, mt) = prev_file_meta?;
        if cache_valid {
            if let Some(e) = cache_day_get(&cache.days, prev_date) {
                if e.file_len == fl && e.mtime_secs == mt {
                    return Some((e.active_secs, e.deep_focus_secs));
                }
            }
        }
        let prev_raw = self.read_day_segments(prev_date).ok()?;
        let prev_anns = self.read_day_annotations(prev_date).unwrap_or_default();
        if prev_raw.is_empty() && prev_anns.is_empty() {
            None
        } else {
            let ps = analyze_day_with_overrides(prev_date, &prev_raw, &prev_anns, rules, cfg);
            Some((ps.active_secs, ps.deep_focus_secs))
        }
    }

    /// Aggregate a calendar `Week` (Mon–Sun) or `Month` summary capped at `cap_today`,
    /// reusing warm `DailyCache` period breakdowns when valid and falling back to daily JSONL
    /// reads only on cache miss (reusing `anchor_day_override` for `anchor` when supplied).
    pub fn load_period_summary(
        &self,
        scope: PeriodScope,
        anchor: NaiveDate,
        cap_today: NaiveDate,
        rules: &RuleEngine,
        cfg: &CollectorConfig,
        anchor_day_override: Option<&crate::model::DaySummary>,
    ) -> PeriodSummary {
        let (start_date, end_date) = period_date_range(scope, anchor, cap_today);
        let mut cache = self.load_daily_cache();
        let cache_key = effective_cache_rules_key(rules, cfg);
        let cache_valid = cache.v == 2 && cache.rules_hash == cache_key.as_ref();
        let event_files = self.scan_event_files_meta();

        let mut fallback_days: BTreeMap<NaiveDate, DaySummary> = BTreeMap::new();
        self.fill_period_fallback_days(
            start_date,
            end_date,
            anchor_day_override.map(|_| anchor),
            &mut cache,
            cache_valid,
            &event_files,
            rules,
            cfg,
            &mut fallback_days,
            None,
        );

        let anchor_override = anchor_day_override.map(|d| (anchor, d));
        let mut summary = compute_period_summary_from_lookup(scope, anchor, cap_today, rules, |d| {
            Self::lookup_period_day_view(
                d,
                anchor_override,
                &fallback_days,
                &cache,
                cache_valid,
                &event_files,
            )
        });
        summary.prev_period_deep_secs = self.compute_prev_period_deep_secs(
            scope,
            start_date,
            end_date,
            &cache,
            cache_valid,
            &event_files,
            rules,
            cfg,
        );
        summary
    }

    /// Aggregate an arbitrary inclusive date range `[start_date, end_date]` (breaking
    /// calendar Week/Month boundaries), reusing warm `DailyCache` entries where valid,
    /// merging any in-flight `live_state.json` segment when its date falls inside the range,
    /// and overlaying manual `annotations/`.
    pub fn load_range_summary(
        &self,
        start_date: NaiveDate,
        end_date: NaiveDate,
        rules: &RuleEngine,
        cfg: &CollectorConfig,
    ) -> PeriodSummary {
        let (s, e) = if start_date <= end_date {
            (start_date, end_date)
        } else {
            (end_date, start_date)
        };
        let mut cache = self.load_daily_cache();
        let cache_key = effective_cache_rules_key(rules, cfg);
        let cache_valid = cache.v == 2 && cache.rules_hash == cache_key.as_ref();
        let event_files = self.scan_event_files_meta();
        let live = self.load_live_state();
        let live_date = live.as_ref().and_then(|lv| parse_ymd_ascii(&lv.date));

        let mut fallback_days: BTreeMap<NaiveDate, DaySummary> = BTreeMap::new();
        if let Some(ld) = live_date.filter(|&d| d >= s && d <= e) {
            let raw = self.read_day_raw_with_live(ld, live.as_ref()).unwrap_or_default();
            let anns = self.read_day_annotations(ld).unwrap_or_default();
            if !raw.is_empty() || !anns.is_empty() {
                fallback_days.insert(ld, analyze_day_with_overrides(ld, &raw, &anns, rules, cfg));
            }
        }
        self.fill_period_fallback_days(
            s,
            e,
            live_date,
            &mut cache,
            cache_valid,
            &event_files,
            rules,
            cfg,
            &mut fallback_days,
            None,
        );

        let mut summary =
            compute_range_summary_from_lookup(PeriodScope::Custom, s, e, s, e, e, rules, |d| {
                Self::lookup_period_day_view(
                    d,
                    None,
                    &fallback_days,
                    &cache,
                    cache_valid,
                    &event_files,
                )
            });
        summary.prev_period_deep_secs = self.compute_prev_period_deep_secs(
            PeriodScope::Custom,
            s,
            e,
            &cache,
            cache_valid,
            &event_files,
            rules,
            cfg,
        );
        summary
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_prev_period_deep_secs(
        &self,
        scope: PeriodScope,
        start_date: NaiveDate,
        end_date: NaiveDate,
        cache: &DailyCache,
        cache_valid: bool,
        event_files: &HashMap<NaiveDate, (u64, i64)>,
        rules: &RuleEngine,
        cfg: &CollectorConfig,
    ) -> Option<u32> {
        let (prev_start, prev_end) = prev_period_window(scope, start_date, end_date)?;
        let mut deep_sum = 0u32;
        let mut active_days = 0u32;
        let mut cur = prev_start;
        while cur <= prev_end {
            if let Some(&(fl, mt)) = event_files.get(&cur) {
                let cached = if cache_valid {
                    cache_day_get(&cache.days, cur)
                        .filter(|e| e.file_len == fl && e.mtime_secs == mt)
                } else {
                    None
                };
                if let Some(entry) = cached {
                    if entry.active_secs > 0 {
                        active_days += 1;
                        deep_sum = deep_sum.saturating_add(entry.deep_focus_secs);
                    }
                } else {
                    let raw = self.read_day_segments(cur).unwrap_or_default();
                    let anns = self.read_day_annotations(cur).unwrap_or_default();
                    if !raw.is_empty() || !anns.is_empty() {
                        let day = analyze_day_with_overrides(cur, &raw, &anns, rules, cfg);
                        if day.active_secs > 0 {
                            active_days += 1;
                            deep_sum = deep_sum.saturating_add(day.deep_focus_secs);
                        }
                    }
                }
            }
            cur += Duration::days(1);
        }
        (active_days > 0).then_some(deep_sum)
    }

    /// Load a single day's `DaySummary` (merging live state, `annotations/`, `focus_sessions`,
    /// and yesterday's `prev_day_delta_secs` / `prev_day_deep_secs`).
    pub fn load_day_summary(
        &self,
        date: NaiveDate,
        rules: &RuleEngine,
        cfg: &CollectorConfig,
    ) -> DaySummary {
        let live = self.load_live_state();
        let raw = self.read_day_raw_with_live(date, live.as_ref()).unwrap_or_default();
        let anns = self.read_day_annotations(date).unwrap_or_default();
        let mut day = analyze_day_with_overrides(date, &raw, &anns, rules, cfg);

        let prev_date = date - Duration::days(1);
        let cache = self.load_daily_cache();
        let cache_key = effective_cache_rules_key(rules, cfg);
        let cache_valid = cache.v == 2 && cache.rules_hash == cache_key.as_ref();
        let prev_meta = self.day_file_meta(prev_date);
        if let Some((pa, pd)) =
            self.load_prev_day_metrics(prev_date, &cache, cache_valid, prev_meta, rules, cfg)
        {
            if pa > 0 {
                day.prev_day_delta_secs = Some(day.active_secs as i32 - pa as i32);
                day.prev_day_deep_secs = Some(pd);
            }
        }
        day
    }

    /// Fallible variant of `load_effective_range_segments` accepting pre-built `engine` and `live`
    /// state and propagating I/O errors cleanly (used by CLI CSV export).
    pub fn try_load_effective_range_segments(
        &self,
        start: NaiveDate,
        end: NaiveDate,
        engine: &RuleEngine,
        live: Option<&LiveState>,
    ) -> io::Result<Vec<ActivitySegment>> {
        let (s, e) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        let mut out = Vec::new();
        let mut cur = s;
        while cur <= e {
            let raw = self.read_day_raw_with_live(cur, live)?;
            let anns = self.read_day_annotations(cur)?;
            if !raw.is_empty() || !anns.is_empty() {
                out.extend(effective_segments_with_overrides(cur, &raw, &anns, engine));
            }
            cur += Duration::days(1);
        }
        Ok(out)
    }

    /// Load effective classified segments across an inclusive date range `[start, end]`
    /// (with live-state merge, `annotations/` overlays, and rule classification) for CSV export.
    pub fn load_effective_range_segments(
        &self,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Vec<ActivitySegment> {
        let engine = self.load_rule_engine();
        let live = self.load_live_state();
        self.try_load_effective_range_segments(start, end, &engine, live.as_ref())
            .unwrap_or_default()
    }

    /// Build a multi-day single-project investment dossier (`window_days` ending at `anchor`),
    /// reading warm `DailyCache.period_detail` entries with zero JSONL parse on cache hits
    /// and scanning only existing `annotations/` files inside the window for historical notes.
    pub fn load_project_dossier(
        &self,
        project_name: &str,
        anchor: NaiveDate,
        window_days: u32,
        engine: &RuleEngine,
        cfg: &CollectorConfig,
    ) -> ProjectDossier {
        let span = window_days.max(1);
        let start_date = anchor - Duration::days(span as i64 - 1);
        let canon = resolve_dossier_canonical(engine, project_name);
        let mut dossier = ProjectDossier {
            project_name: canon.clone(),
            window_days: span,
            start_date: format_ymd(start_date),
            end_date: format_ymd(anchor),
            sensitive: engine.is_project_sensitive(&canon),
            ..ProjectDossier::default()
        };
        if canon.is_empty() {
            return dossier;
        }

        let cache = self.load_daily_cache();
        let cache_key = effective_cache_rules_key(engine, cfg);
        let cache_valid = cache.v == 2 && cache.rules_hash == cache_key.as_ref();
        let event_files = self.scan_event_files_meta();
        let live = self.load_live_state();
        let live_date = live.as_ref().and_then(|lv| parse_ymd_ascii(&lv.date));

        let matches_target = |raw: &str| -> bool {
            let t = raw.trim();
            !t.is_empty()
                && (t.eq_ignore_ascii_case(&canon)
                    || engine
                        .resolve_project_alias_ref(t)
                        .eq_ignore_ascii_case(&canon))
        };

        // App key -> (app_exe, display_name, total_secs)
        let mut app_totals: HashMap<String, (String, String, u32)> = HashMap::new();
        let mut daily_series = Vec::with_capacity(span as usize);
        let mut total_secs = 0u32;
        let mut deep_secs = 0u32;
        let mut active_days = 0u32;

        let mut cur = start_date;
        while cur <= anchor {
            let ds = format_ymd(cur);
            let mut day_total = 0u32;
            let mut day_deep = 0u32;

            let is_live_day = live_date == Some(cur);
            let mut parsed_day: Option<DaySummary> = None;

            if is_live_day {
                let raw = self.read_day_raw_with_live(cur, live.as_ref()).unwrap_or_default();
                let anns = self.read_day_annotations(cur).unwrap_or_default();
                if !raw.is_empty() || !anns.is_empty() {
                    parsed_day = Some(analyze_day_with_overrides(cur, &raw, &anns, engine, cfg));
                }
            } else if let Some(&(fl, mt)) = event_files.get(&cur) {
                let cache_entry = if cache_valid {
                    cache_day_get(&cache.days, cur)
                        .filter(|e| e.file_len == fl && e.mtime_secs == mt)
                } else {
                    None
                };

                if let Some(entry) = cache_entry {
                    if let Some(detail) = entry.period_detail.as_ref() {
                        let (dt, dd) = accumulate_dossier_day_parts(
                            &detail.projects,
                            &detail.apps,
                            &matches_target,
                            &mut app_totals,
                        );
                        day_total = dt;
                        day_deep = dd;
                    } else if entry.top_projects.iter().any(|(n, _)| matches_target(n)) {
                        // Outside 62-day period_detail window, but project appears in top_projects
                        let raw = self.read_day_segments(cur).unwrap_or_default();
                        let anns = self.read_day_annotations(cur).unwrap_or_default();
                        if !raw.is_empty() || !anns.is_empty() {
                            parsed_day =
                                Some(analyze_day_with_overrides(cur, &raw, &anns, engine, cfg));
                        }
                    }
                } else {
                    let raw = self.read_day_segments(cur).unwrap_or_default();
                    let anns = self.read_day_annotations(cur).unwrap_or_default();
                    if !raw.is_empty() || !anns.is_empty() {
                        parsed_day = Some(analyze_day_with_overrides(cur, &raw, &anns, engine, cfg));
                    }
                }
            }

            if let Some(ref day) = parsed_day {
                let (dt, dd) = accumulate_dossier_day_parts(
                    &day.projects,
                    &day.apps,
                    &matches_target,
                    &mut app_totals,
                );
                day_total = dt;
                day_deep = dd;
            }

            if day_total > 0 {
                active_days += 1;
                total_secs = total_secs.saturating_add(day_total);
                deep_secs = deep_secs.saturating_add(day_deep);
            }
            daily_series.push(ProjectDossierDay {
                date: ds,
                total_secs: day_total,
                deep_secs: day_deep,
            });
            cur += Duration::days(1);
        }

        // Scan only existing annotation files within `[start_date, anchor]` for project notes
        let mut ann_dates: Vec<NaiveDate> = Vec::new();
        if let Ok(rd) = fs::read_dir(self.dir.annotations_dir()) {
            for entry in rd.flatten() {
                if let Some(stem) = entry.file_name().to_str().and_then(|s| s.strip_suffix(".jsonl"))
                {
                    if let Some(d) = parse_ymd_ascii(stem) {
                        if d >= start_date && d <= anchor {
                            ann_dates.push(d);
                        }
                    }
                }
            }
        }
        ann_dates.sort_unstable();
        ann_dates.reverse(); // newest first

        let mut recent_notes: Vec<ProjectDossierNote> = Vec::new();
        for d in ann_dates {
            if recent_notes.len() >= 20 {
                break;
            }
            let Ok(anns) = self.read_day_annotations(d) else {
                continue;
            };
            let active_anns = resolve_offline_undos(&anns);
            let ds = format_ymd(d);
            let day_start = crate::merger::local_day_start_unix(d);
            let mut cached_eff_segs: Option<Vec<ActivitySegment>> = None;

            for ann in active_anns.iter().rev() {
                match ann {
                    DayAnnotation::OfflineActivity {
                        s,
                        e,
                        project,
                        note,
                        ..
                    } => {
                        let Some(note_text) = note.as_deref().map(str::trim).filter(|n| !n.is_empty())
                        else {
                            continue;
                        };
                        if project.as_deref().is_some_and(&matches_target) {
                            let s_sod = s.saturating_sub(day_start).clamp(0, 86_400) as u32;
                            let e_sod = e.saturating_sub(day_start).clamp(0, 86_400) as u32;
                            recent_notes.push(ProjectDossierNote {
                                date: ds.clone(),
                                start_sod: s_sod,
                                end_sod: e_sod,
                                note: note_text.to_string(),
                            });
                        }
                    }
                    DayAnnotation::SegmentOverride {
                        s,
                        e,
                        project,
                        note,
                        ..
                    } => {
                        let Some(note_text) = note.as_deref().map(str::trim).filter(|n| !n.is_empty())
                        else {
                            continue;
                        };
                        let belongs = if let Some(p) = project.as_deref() {
                            matches_target(p)
                        } else {
                            let eff = cached_eff_segs.get_or_insert_with(|| {
                                let raw =
                                    self.read_day_raw_with_live(d, live.as_ref()).unwrap_or_default();
                                effective_segments_with_overrides(d, &raw, &anns, engine)
                            });
                            eff.iter().any(|seg| {
                                seg.s < *e
                                    && seg.e > *s
                                    && seg.proj.as_deref().is_some_and(&matches_target)
                            })
                        };
                        if belongs {
                            let s_sod = s.saturating_sub(day_start).clamp(0, 86_400) as u32;
                            let e_sod = e.saturating_sub(day_start).clamp(0, 86_400) as u32;
                            recent_notes.push(ProjectDossierNote {
                                date: ds.clone(),
                                start_sod: s_sod,
                                end_sod: e_sod,
                                note: note_text.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
                if recent_notes.len() >= 20 {
                    break;
                }
            }
        }
        recent_notes.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.start_sod.cmp(&a.start_sod)));
        recent_notes.truncate(20);

        dossier.total_secs = total_secs;
        dossier.deep_secs = deep_secs;
        dossier.active_days = active_days;
        dossier.avg_active_day_secs = if active_days > 0 {
            total_secs / active_days
        } else {
            0
        };
        dossier.daily_series = daily_series;
        dossier.apps = finalize_dossier_apps(app_totals, total_secs);
        dossier.recent_notes = recent_notes;
        dossier
    }

    /// Convenience wrapper around `storage::preview_purge_app`.
    pub fn preview_purge_app(&self, app_exe: &str) -> PurgePreview {
        preview_purge_app(self, app_exe)
    }

    /// Convenience wrapper around `storage::preview_purge_before_days`.
    pub fn preview_purge_before_days(&self, keep_days: u32) -> PurgePreview {
        preview_purge_before_days(self, keep_days)
    }

    /// Convenience wrapper around `storage::list_recorded_apps`.
    pub fn list_recorded_apps(&self, limit: usize) -> Vec<(String, String, u32)> {
        list_recorded_apps(self, limit)
    }

    /// Convenience wrapper around `storage::search_history_in_range`.
    pub fn search_history_in_range(
        &self,
        query: &str,
        since: Option<NaiveDate>,
        until: Option<NaiveDate>,
        rules: &RulesConfig,
        privacy: bool,
    ) -> Vec<SearchHit> {
        search_history_in_range(self, query, since, until, rules, privacy)
    }

    /// Convenience wrapper around `storage::purge_date`.
    pub fn purge_date(&self, date: NaiveDate) -> io::Result<usize> {
        purge_date(self, date)
    }

    /// Convenience wrapper around `storage::purge_app`.
    pub fn purge_app(&self, app_exe: &str) -> io::Result<(usize, usize)> {
        purge_app(self, app_exe)
    }

    /// Convenience wrapper around `storage::purge_before_days`.
    pub fn purge_before_days(&self, keep_days: u32) -> io::Result<usize> {
        purge_before_days(self, keep_days)
    }

    /// Convenience wrapper around `storage::search_history`.
    pub fn search_history(
        &self,
        query: &str,
        days: u32,
        rules: &RulesConfig,
        privacy: bool,
    ) -> Vec<SearchHit> {
        search_history(self, query, days, rules, privacy)
    }

    /// Read raw day segments and merge any matching in-flight `live_state.json` segment
    /// WITHOUT reading or applying `annotations/` (use when caller passes annotations to
    /// `analyze_day_with_overrides` or `effective_segments_with_overrides` directly).
    pub fn read_day_raw_with_live(
        &self,
        date: NaiveDate,
        live: Option<&LiveState>,
    ) -> io::Result<Vec<ActivitySegment>> {
        let mut segments = self.read_day_segments(date)?;
        if let Some(cur) = live.and_then(|lv| lv.current_segment.as_ref()) {
            if cur.e > cur.s {
                for part in split_at_local_midnight(cur.clone()) {
                    if local_date_of_unix(part.s) == date {
                        if let Some(trimmed) = clip_live_part_against_committed(part, &segments) {
                            segments.push(trimmed);
                        }
                    }
                }
            }
        }
        Ok(segments)
    }

    /// Merge the in-flight segment before applying overrides, just like the dashboard.
    pub fn read_day_with_live(
        &self,
        date: NaiveDate,
        live: Option<&LiveState>,
    ) -> io::Result<Vec<ActivitySegment>> {
        let segments = self.read_day_raw_with_live(date, live)?;
        let annotations = self.read_day_annotations(date)?;
        Ok(apply_day_annotations(segments, &annotations))
    }

    /// Load a complete `DashboardSnapshot` for `date` (merging active `live_state.json`
    /// when viewing the live day and incrementally updating the 140-day cache when requested).
    pub fn load_dashboard_snapshot(
        &self,
        date: NaiveDate,
        include_rhythm: bool,
    ) -> DashboardSnapshot {
        self.load_dashboard_snapshot_anchored(date, Local::now().date_naive(), include_rhythm)
    }

    /// Deterministic variant of `load_dashboard_snapshot` accepting an explicit `cap_today`
    /// upper bound for Week/Month period rollups (used directly by clock-independent tests).
    pub fn load_dashboard_snapshot_anchored(
        &self,
        date: NaiveDate,
        cap_today: NaiveDate,
        include_rhythm: bool,
    ) -> DashboardSnapshot {
        let config = self.load_config();
        let rules_cfg = self.load_rules();
        let path_dict = self.load_app_path_dict();
        let app_paths = self.load_app_paths();
        let engine = build_rule_engine_with_path_dict(rules_cfg.clone(), &path_dict, &app_paths);
        let live = self.load_live_state();

        let date_str = format_ymd(date);
        let raw_segments = self.read_day_raw_with_live(date, live.as_ref()).unwrap_or_default();
        let annotations = self.read_day_annotations(date).unwrap_or_default();
        let mut day =
            analyze_day_with_overrides(date, &raw_segments, &annotations, &engine, &config.collector);

        let (mut cache, mut computed_days, event_files) = if include_rhythm {
            let (c, d, ef) =
                self.refresh_daily_cache_collecting(date, 140, &engine, &config.collector);
            (c, d, Some(ef))
        } else {
            (self.load_daily_cache(), BTreeMap::new(), None)
        };

        // Populate prev_day_delta_secs & prev_day_deep_secs vs yesterday (always validates file meta!)
        let prev_date = date - Duration::days(1);
        let cache_key = effective_cache_rules_key(&engine, &config.collector);
        let cache_valid = cache.v == 2 && cache.rules_hash == cache_key.as_ref();
        let prev_meta = match &event_files {
            Some(ef) => ef.get(&prev_date).copied(),
            None => self.day_file_meta(prev_date),
        };
        if let Some((pa, pd)) = self.load_prev_day_metrics(
            prev_date,
            &cache,
            cache_valid,
            prev_meta,
            &engine,
            &config.collector,
        ) {
            if pa > 0 {
                day.prev_day_delta_secs = Some(day.active_secs as i32 - pa as i32);
                day.prev_day_deep_secs = Some(pd);
            }
        }

        let rhythm = if include_rhythm {
            compute_rhythm_summary(date, &cache, &day, &config.collector)
        } else {
            crate::model::RhythmSummary {
                anchor_date: date_str.clone(),
                ..Default::default()
            }
        };

        let (period_week, period_month) = if include_rhythm {
            let (ws, we) = period_date_range(PeriodScope::Week, date, cap_today);
            let (ms, me) = period_date_range(PeriodScope::Month, date, cap_today);
            let union_start = ws.min(ms);
            let union_end = we.max(me);
            let period_cutoff = date - Duration::days(PERIOD_DETAIL_RETENTION_DAYS);

            if let Some(d) = live.as_ref().and_then(|lv| parse_ymd_ascii(&lv.date)) {
                if d != date && (union_start..=union_end).contains(&d) {
                    if let Ok(raw) = self.read_day_raw_with_live(d, live.as_ref()) {
                        let anns = self.read_day_annotations(d).unwrap_or_default();
                        computed_days.insert(
                            d,
                            analyze_day_with_overrides(d, &raw, &anns, &engine, &config.collector),
                        );
                    }
                }
            }

            let ef_map = event_files.as_ref().expect("include_rhythm populates event_files");
            // Populate any missing days in `union_start..=union_end` at most ONCE across Week + Month.
            let cache_backfilled = self.fill_period_fallback_days(
                union_start,
                union_end,
                Some(date),
                &mut cache,
                cache_valid,
                ef_map,
                &engine,
                &config.collector,
                &mut computed_days,
                Some((date, period_cutoff)),
            );
            if cache_backfilled {
                let _ = self.save_daily_cache(&cache);
            }

            let lookup = |d: NaiveDate| -> Option<DayPeriodView<'_>> {
                Self::lookup_period_day_view(
                    d,
                    Some((date, &day)),
                    &computed_days,
                    &cache,
                    cache_valid,
                    ef_map,
                )
            };

            let mut week = compute_period_summary_from_lookup(
                PeriodScope::Week,
                date,
                cap_today,
                &engine,
                lookup,
            );
            let mut month = compute_period_summary_from_lookup(
                PeriodScope::Month,
                date,
                cap_today,
                &engine,
                lookup,
            );
            week.prev_period_deep_secs = self.compute_prev_period_deep_secs(
                PeriodScope::Week,
                ws,
                we,
                &cache,
                cache_valid,
                ef_map,
                &engine,
                &config.collector,
            );
            month.prev_period_deep_secs = self.compute_prev_period_deep_secs(
                PeriodScope::Month,
                ms,
                me,
                &cache,
                cache_valid,
                ef_map,
                &engine,
                &config.collector,
            );
            (Some(week), Some(month))
        } else {
            (None, None)
        };

        let daemon_runtime = self.load_daemon_runtime();

        DashboardSnapshot {
            date: date_str,
            day,
            rhythm,
            rules: rules_cfg,
            config,
            live,
            is_demo: false,
            data_dir_display: self.dir.root.display().to_string(),
            period_week,
            period_month,
            period_custom: None,
            daemon_runtime,
            app_paths,
            app_path_dict: path_dict.entries,
            detected_library_dirs: Vec::new(),
        }
    }
}

const PURGE_JOURNAL_MAX_RECORDS: usize = 64;

/// Durable tombstone target recorded in `cache/purge_journal.json` whenever a mutating purge runs,
/// coordinating running collectors (in-process or across CLI/panel processes) so pre-purge
/// in-memory segments are dropped/truncated instead of being flushed back onto disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PurgeTarget {
    App { app: String, fence_unix: i64 },
    Date { date: String, fence_unix: i64 },
    Before { cutoff_unix: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeRecord {
    pub seq: u64,
    pub target: PurgeTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeJournal {
    pub v: u8,
    pub generation: u64,
    #[serde(default)]
    pub records: Vec<PurgeRecord>,
}

impl Default for PurgeJournal {
    fn default() -> Self {
        Self {
            v: 1,
            generation: 0,
            records: Vec::new(),
        }
    }
}

fn compute_purge_fence_unix(live: Option<&LiveState>, target_date: Option<NaiveDate>) -> i64 {
    let now_dt = Local::now();
    let real_today = now_dt.date_naive();
    let real_now_unix = now_dt.timestamp();
    let live_max_ts = live.map_or(0, |l| {
        l.updated_at
            .max(l.current_segment.as_ref().map_or(0, |s| s.e.max(s.s)))
    });

    if let Some(date) = target_date {
        let day_start = crate::merger::local_day_start_unix(date);
        let day_end = crate::merger::local_day_start_unix(date + Duration::days(1));
        let date_str = format_ymd(date);
        if live.is_some_and(|l| l.date == date_str) {
            if real_today == date {
                real_now_unix.max(live_max_ts).clamp(day_start, day_end)
            } else if live_max_ts > day_start {
                live_max_ts.clamp(day_start, day_end)
            } else {
                day_end
            }
        } else if real_today == date {
            real_now_unix.clamp(day_start, day_end)
        } else {
            day_end
        }
    } else {
        let real_today_str = format_ymd(real_today);
        if let Some(l) = live {
            if l.date == real_today_str {
                real_now_unix.max(live_max_ts)
            } else if live_max_ts > 0 {
                live_max_ts
            } else {
                real_now_unix
            }
        } else {
            real_now_unix
        }
    }
}

/// Subtract or advance `seg`'s time span against all ordered `records` in a `PurgeJournal`.
/// Returns zero or more surviving non-empty `ActivitySegment` pieces.
pub fn clip_segment_against_purge_records(
    seg: &ActivitySegment,
    records: &[PurgeRecord],
) -> Vec<ActivitySegment> {
    if seg.e <= seg.s {
        return Vec::new();
    }
    let mut spans = vec![(seg.s, seg.e)];
    for rec in records {
        match &rec.target {
            PurgeTarget::App { app, fence_unix } => {
                if seg.app.trim().eq_ignore_ascii_case(app) {
                    spans = spans
                        .into_iter()
                        .filter_map(|(s, e)| {
                            let ns = s.max(*fence_unix);
                            (e > ns).then_some((ns, e))
                        })
                        .collect();
                }
            }
            PurgeTarget::Before { cutoff_unix } => {
                spans = spans
                    .into_iter()
                    .filter_map(|(s, e)| {
                        let ns = s.max(*cutoff_unix);
                        (e > ns).then_some((ns, e))
                    })
                    .collect();
            }
            PurgeTarget::Date { date, fence_unix } => {
                if let Some(d) = parse_ymd_ascii(date) {
                    let ds = crate::merger::local_day_start_unix(d);
                    let de = crate::merger::local_day_start_unix(d + Duration::days(1));
                    let cut_end = (*fence_unix).clamp(ds, de);
                    if cut_end > ds {
                        spans = spans
                            .into_iter()
                            .flat_map(|sp| subtract_spans(sp, &[(ds, cut_end)]))
                            .collect();
                    }
                }
            }
        }
        if spans.is_empty() {
            break;
        }
    }
    spans
        .into_iter()
        .filter(|(ps, pe)| pe > ps)
        .map(|(ps, pe)| {
            let mut piece = seg.clone();
            piece.s = ps;
            piece.e = pe;
            piece
        })
        .collect()
}

/// Permanently delete all recorded event segments and manual annotations for `date`
/// (`events/YYYY-MM-DD.jsonl` and `annotations/YYYY-MM-DD.jsonl`) and invalidate its entry in
/// `cache/daily_summaries.json` (plus any matching live segment and recent away span).
/// Returns the number of valid segments and annotations removed.
pub fn purge_date(store: &DataStore, date: NaiveDate) -> io::Result<usize> {
    let path = store.dir().event_file_for(date);
    let date_str = date.format("%Y-%m-%d").to_string();
    let existing_live = store.load_live_state();
    let fence_unix = compute_purge_fence_unix(existing_live.as_ref(), Some(date));

    let mut removed = match store.read_day_segments(date) {
        Ok(segs) => segs.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    removed += match store.read_day_annotations(date) {
        Ok(anns) => anns.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };

    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let ann_path = store.dir().annotation_file_for(date);
    match fs::remove_file(&ann_path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    // Clear matching in-flight live segment (including cross-midnight spans) and recent away prompt
    // so they don't resurrect the purged day.
    if let Some(mut live) = existing_live {
        let day_start = crate::merger::local_day_start_unix(date);
        let day_end = crate::merger::local_day_start_unix(date + Duration::days(1));
        let mut live_dirty = false;

        if let Some(seg) = live.current_segment.clone() {
            let touches_day = if seg.e > seg.s {
                seg.s < day_end && seg.e > day_start
            } else {
                live.date == date_str || local_date_of_unix(seg.s) == date
            };
            if touches_day {
                let remaining = if seg.e > seg.s {
                    subtract_spans((seg.s, seg.e), &[(day_start, day_end)])
                } else {
                    Vec::new()
                };
                if let Some(&(ps, pe)) = remaining.last() {
                    let mut clipped = seg;
                    clipped.s = ps;
                    clipped.e = pe;
                    live.current_segment = Some(clipped);
                } else {
                    live.current_segment = None;
                }
                removed += 1;
                live_dirty = true;
            }
        }

        if live.date == date_str && clear_live_day_stats(&mut live) {
            live_dirty = true;
        }

        if live_dirty {
            store.save_live_state(&live)?;
        }
    }

    let mut cache = store.load_daily_cache();
    if cache.days.remove(&date_str).is_some() {
        store.save_daily_cache(&cache)?;
    }

    prune_orphan_path_caches(store)?;

    store.record_purge_target(PurgeTarget::Date {
        date: date_str,
        fence_unix,
    })?;

    Ok(removed)
}

fn clip_live_part_against_committed(
    mut part: ActivitySegment,
    existing: &[ActivitySegment],
) -> Option<ActivitySegment> {
    if part.e <= part.s {
        return None;
    }
    if existing.iter().any(|s| s.s >= part.s || s.e >= part.e) {
        return None;
    }
    if let Some(max_end) = existing.iter().filter(|s| s.e > part.s).map(|s| s.e).max() {
        part.s = part.s.max(max_end);
    }
    (part.e > part.s).then_some(part)
}

/// Return the calendar dates inside `live_state.json` that would be modified or cleared
/// by `purge` for the given target (`app`, `date`, or exclusive `cutoff`).
pub fn live_state_affected_dates(
    live: &LiveState,
    app: Option<&str>,
    date: Option<NaiveDate>,
    cutoff: Option<NaiveDate>,
) -> Vec<NaiveDate> {
    let mut dates = std::collections::BTreeSet::new();
    let live_date = parse_ymd_ascii(&live.date);

    if let Some(seg) = live.current_segment.as_ref() {
        let mut seg_dates = live_segment_dates(seg);
        if seg.e <= seg.s {
            if let Some(ld) = live_date {
                seg_dates.push(ld);
            }
        }
        if let Some(exe) = app {
            if seg.app.trim().eq_ignore_ascii_case(exe) {
                dates.extend(seg_dates);
            }
        } else {
            for d in seg_dates {
                if date == Some(d) || cutoff.is_some_and(|c| d < c) {
                    dates.insert(d);
                }
            }
        }
    }

    if app.is_none() && live_has_day_stats(live) {
        if let Some(ld) = live_date {
            if date == Some(ld) || cutoff.is_some_and(|c| ld < c) {
                dates.insert(ld);
            }
        }
    }

    dates.into_iter().collect()
}

fn live_has_day_stats(live: &LiveState) -> bool {
    live.today_active_secs > 0
        || live.today_deep_secs > 0
        || live.today_longest_deep_secs > 0
        || live.today_switches > 0
        || live.today_focus_score > 0
        || live.current_focus_streak_secs > 0
        || live.recent_away_span.is_some()
}

fn clear_live_day_stats(live: &mut LiveState) -> bool {
    if !live_has_day_stats(live) {
        return false;
    }
    live.today_active_secs = 0;
    live.today_deep_secs = 0;
    live.today_longest_deep_secs = 0;
    live.today_switches = 0;
    live.today_focus_score = 0;
    live.current_focus_streak_secs = 0;
    live.recent_away_span = None;
    true
}

fn live_segment_dates(seg: &ActivitySegment) -> Vec<NaiveDate> {
    if seg.e > seg.s {
        let mut dates: Vec<NaiveDate> = split_at_local_midnight(seg.clone())
            .into_iter()
            .map(|p| local_date_of_unix(p.s))
            .collect();
        dates.sort_unstable();
        dates.dedup();
        dates
    } else {
        vec![local_date_of_unix(seg.s)]
    }
}

fn subtract_spans(span: (i64, i64), cuts: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut pieces = vec![span];
    for &(cs, ce) in cuts {
        if ce <= cs {
            continue;
        }
        let mut next = Vec::with_capacity(pieces.len());
        for (ps, pe) in pieces {
            if pe <= cs || ps >= ce {
                next.push((ps, pe));
            } else {
                if ps < cs {
                    next.push((ps, cs));
                }
                if pe > ce {
                    next.push((ce, pe));
                }
            }
        }
        pieces = next;
        if pieces.is_empty() {
            break;
        }
    }
    pieces
}

/// Permanently remove all recorded segments belonging to `app_exe` (case-insensitive) across all
/// daily JSONL files and linked manual annotations (`OfflineActivity` for `__offline__` and
/// `SegmentOverride` spans overlapping purged segments), rewriting modified files atomically
/// and invalidating affected cache entries.
/// Returns `(files_modified, segments_removed)`.
pub fn purge_app(store: &DataStore, app_exe: &str) -> io::Result<(usize, usize)> {
    let needle = app_exe.trim();
    if needle.is_empty() {
        return Ok((0, 0));
    }
    let purging_offline = needle.eq_ignore_ascii_case(OFFLINE_APP_EXE);

    let dates = store.list_event_dates();
    let mut files_modified = 0usize;
    let mut segments_removed = 0usize;
    let mut cache = store.load_daily_cache();
    let mut cache_dirty = false;

    for d in dates {
        let segs = store.read_day_segments(d)?;
        let before = segs.len();
        let mut kept = Vec::with_capacity(before);
        let mut removed_spans: Vec<(i64, i64)> = Vec::new();
        for s in segs {
            if s.app.trim().eq_ignore_ascii_case(needle) {
                if s.e > s.s {
                    removed_spans.push((s.s, s.e));
                }
            } else {
                kept.push(s);
            }
        }
        let removed_segs_here = before.saturating_sub(kept.len());

        let anns = store.read_day_annotations(d)?;
        if purging_offline {
            for ann in resolve_offline_undos(&anns) {
                if let DayAnnotation::OfflineActivity { s, e, .. } = ann {
                    if e > s {
                        removed_spans.push((s, e));
                    }
                }
            }
        }

        let mut kept_anns: Vec<DayAnnotation> = Vec::with_capacity(anns.len());
        let mut removed_anns_here = 0usize;
        let mut anns_modified = false;
        if !anns.is_empty() {
            for ann in anns {
                match ann {
                    DayAnnotation::FocusSession { .. } => {
                        kept_anns.push(ann);
                    }
                    DayAnnotation::OfflineActivity { .. } | DayAnnotation::UndoOffline { .. } => {
                        if purging_offline {
                            removed_anns_here += 1;
                            anns_modified = true;
                        } else {
                            kept_anns.push(ann);
                        }
                    }
                    DayAnnotation::SegmentOverride {
                        v,
                        s,
                        e,
                        category,
                        category_id,
                        project,
                        note,
                        updated_at,
                    } => {
                        if removed_spans.is_empty() {
                            kept_anns.push(DayAnnotation::SegmentOverride {
                                v,
                                s,
                                e,
                                category,
                                category_id,
                                project,
                                note,
                                updated_at,
                            });
                        } else {
                            let pieces = subtract_spans((s, e), &removed_spans);
                            if pieces.len() == 1 && pieces[0] == (s, e) {
                                kept_anns.push(DayAnnotation::SegmentOverride {
                                    v,
                                    s,
                                    e,
                                    category,
                                    category_id,
                                    project,
                                    note,
                                    updated_at,
                                });
                            } else if pieces.is_empty() {
                                removed_anns_here += 1;
                                anns_modified = true;
                            } else {
                                anns_modified = true;
                                for (ps, pe) in pieces {
                                    kept_anns.push(DayAnnotation::SegmentOverride {
                                        v,
                                        s: ps,
                                        e: pe,
                                        category,
                                        category_id: category_id.clone(),
                                        project: project.clone(),
                                        note: note.clone(),
                                        updated_at,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        if removed_segs_here == 0 && !anns_modified {
            continue;
        }

        files_modified += 1;
        segments_removed += removed_segs_here + removed_anns_here;

        if removed_segs_here > 0 {
            let path = store.dir().event_file_for(d);
            if kept.is_empty() {
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            } else {
                let mut buf = Vec::with_capacity(kept.len() * 128);
                for seg in &kept {
                    serde_json::to_writer(&mut buf, seg)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    buf.push(b'\n');
                }
                write_atomic(&path, &buf)?;
            }
        }

        if anns_modified {
            let ann_path = store.dir().annotation_file_for(d);
            if kept_anns.is_empty() {
                match fs::remove_file(&ann_path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            } else {
                let mut buf = Vec::with_capacity(kept_anns.len() * 192);
                for ann in &kept_anns {
                    serde_json::to_writer(&mut buf, ann)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    buf.push(b'\n');
                }
                write_atomic(&ann_path, &buf)?;
            }
        }

        let ds = d.format("%Y-%m-%d").to_string();
        if cache.days.remove(&ds).is_some() {
            cache_dirty = true;
        }
    }

    // Clear matching in-flight live segment if present
    let existing_live = store.load_live_state();
    let fence_unix = compute_purge_fence_unix(existing_live.as_ref(), None);
    if let Some(mut live) = existing_live {
        let matches_live = live
            .current_segment
            .as_ref()
            .is_some_and(|s| s.app.trim().eq_ignore_ascii_case(needle));
        if matches_live {
            live.current_segment = None;
            segments_removed += 1;
            store.save_live_state(&live)?;
        }
    }

    if cache_dirty {
        store.save_daily_cache(&cache)?;
    }

    purge_app_from_path_caches(store, needle)?;

    store.record_purge_target(PurgeTarget::App {
        app: needle.to_ascii_lowercase(),
        fence_unix,
    })?;

    Ok((files_modified, segments_removed))
}

fn purge_app_from_path_caches(store: &DataStore, app_exe: &str) -> io::Result<()> {
    let needle = app_exe.trim();
    if needle.is_empty() {
        return Ok(());
    }
    let mut removed_legacy = false;
    if store.dir().app_paths_cache_path().exists() {
        let mut map = store.load_app_paths();
        let before = map.len();
        map.retain(|k, _| !k.trim().eq_ignore_ascii_case(needle));
        if map.len() != before {
            removed_legacy = true;
            let bytes = serde_json::to_vec_pretty(&map)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            write_atomic(&store.dir().app_paths_cache_path(), &bytes)?;
        }
    }

    let dict_exists = store.dir().app_path_dict_path().exists();
    if dict_exists || removed_legacy {
        let mut dict = store.load_app_path_dict();
        let before = dict.entries.len();
        dict.entries
            .retain(|_, entry| !entry.exe.trim().eq_ignore_ascii_case(needle));
        if dict.entries.len() != before || (dict_exists && removed_legacy) {
            dict.epoch = dict.epoch.saturating_add(1);
            store.save_app_path_dict(&dict)?;
        }
    }
    Ok(())
}

/// Prune orphan `app_paths.json` and `app_path_dict.json` entries after date or retention purges
/// whenever zero surviving event segments (or live segments) reference them, bumping `dict.epoch`.
fn prune_orphan_path_caches(store: &DataStore) -> io::Result<()> {
    let has_app_paths = store.dir().app_paths_cache_path().exists();
    let has_dict = store.dir().app_path_dict_path().exists();
    if !has_app_paths && !has_dict {
        return Ok(());
    }

    let mut referenced_pids: HashSet<PathId> = HashSet::new();
    let mut referenced_exes: HashSet<String> = HashSet::new();
    let mut exes_with_none_pid: HashSet<String> = HashSet::new();

    let mut note_seg = |s: &ActivitySegment| {
        if s.state.is_away() {
            return;
        }
        let exe = s.app.trim().to_ascii_lowercase();
        if exe.is_empty() || exe == "__system__" || exe == OFFLINE_APP_EXE {
            return;
        }
        referenced_exes.insert(exe.clone());
        match s.path_id {
            Some(pid) => {
                referenced_pids.insert(pid);
            }
            None => {
                exes_with_none_pid.insert(exe);
            }
        }
    };

    for d in store.list_event_dates() {
        if let Ok(segs) = store.read_day_segments(d) {
            for s in &segs {
                note_seg(s);
            }
        }
    }
    if let Some(live) = store.load_live_state() {
        if let Some(ref cur) = live.current_segment {
            note_seg(cur);
        }
    }

    let mut surviving_dict: Option<AppPathDict> = None;
    let mut dict_pruned = false;
    if has_dict {
        let mut dict = store.load_app_path_dict();
        let before = dict.entries.len();
        dict.entries.retain(|pid, entry| {
            let exe_lower = entry.exe.trim().to_ascii_lowercase();
            referenced_pids.contains(pid) || exes_with_none_pid.contains(&exe_lower)
        });
        dict_pruned = dict.entries.len() != before;
        surviving_dict = Some(dict);
    }

    let mut pruned_legacy = false;
    if has_app_paths {
        let map = store.load_app_paths();
        let mut changed = false;
        let mut next_map = BTreeMap::new();
        for (k, val) in map {
            let exe_lower = k.trim().to_ascii_lowercase();
            if !referenced_exes.contains(&exe_lower) {
                changed = true;
                continue;
            }
            if let Some(ref dict) = surviving_dict {
                let mut surviving_for_exe = dict
                    .entries
                    .values()
                    .filter(|e| e.exe.trim().eq_ignore_ascii_case(&exe_lower));
                if let Some(first_surviving) = surviving_for_exe.next() {
                    let val_key = normalize_win_path_key(&val);
                    let still_valid = normalize_win_path_key(&first_surviving.path) == val_key
                        || surviving_for_exe.any(|e| normalize_win_path_key(&e.path) == val_key);
                    if !still_valid {
                        changed = true;
                        next_map.insert(k, first_surviving.path.clone());
                        continue;
                    }
                }
            }
            next_map.insert(k, val);
        }
        if changed {
            pruned_legacy = true;
            let bytes = serde_json::to_vec_pretty(&next_map)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            write_atomic(&store.dir().app_paths_cache_path(), &bytes)?;
        }
    }

    if let Some(mut dict) = surviving_dict {
        if dict_pruned || pruned_legacy {
            dict.epoch = dict.epoch.saturating_add(1);
            store.save_app_path_dict(&dict)?;
        }
    }

    Ok(())
}

/// Permanently delete daily JSONL logs strictly older than `keep_days` calendar days
/// relative to today (`Local::now().date_naive()`), and prune stale cache entries.
/// Returns the number of daily files removed.
pub fn purge_before_days(store: &DataStore, keep_days: u32) -> io::Result<usize> {
    let cutoff = Local::now().date_naive() - Duration::days(keep_days as i64);
    purge_before_date(store, cutoff)
}

/// Permanently delete daily JSONL logs strictly before `cutoff_exclusive` (`date < cutoff_exclusive`)
/// and prune corresponding `cache/daily_summaries.json` entries and stale `live_state.json` data.
/// Returns the number of affected calendar days removed/cleared.
pub fn purge_before_date(store: &DataStore, cutoff_exclusive: NaiveDate) -> io::Result<usize> {
    let mut removed_days = std::collections::BTreeSet::new();
    let cutoff = crate::merger::local_day_start_unix(cutoff_exclusive);
    if let Some(mut live) = store.load_live_state() {
        let affected_live_dates = live_state_affected_dates(&live, None, None, Some(cutoff_exclusive));
        let live_date = parse_ymd_ascii(&live.date).filter(|&d| d < cutoff_exclusive);
        let old_segment = live.current_segment.as_ref().is_some_and(|s| s.s < cutoff);
        let mut live_dirty = false;

        if live_date.is_some() && clear_live_day_stats(&mut live) {
            live_dirty = true;
        }
        if old_segment {
            if let Some(seg) = &mut live.current_segment {
                seg.s = seg.s.max(cutoff);
                if seg.e <= seg.s {
                    live.current_segment = None;
                }
                live_dirty = true;
            }
        }
        if live_dirty {
            removed_days.extend(affected_live_dates);
            store.save_live_state(&live)?;
        }
    }
    let mut cache = store.load_daily_cache();
    let mut cache_dirty = false;

    for d in store.list_event_dates() {
        if d >= cutoff_exclusive {
            continue;
        }
        let path = store.dir().event_file_for(d);
        let mut removed_day = false;
        match fs::remove_file(&path) {
            Ok(()) => {
                removed_day = true;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let ann_path = store.dir().annotation_file_for(d);
        match fs::remove_file(&ann_path) {
            Ok(()) => {
                removed_day = true;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if removed_day {
            removed_days.insert(d);
        }
        let ds = d.format("%Y-%m-%d").to_string();
        if cache.days.remove(&ds).is_some() {
            cache_dirty = true;
        }
    }

    let cutoff_str = cutoff_exclusive.format("%Y-%m-%d").to_string();
    let cache_before = cache.days.len();
    cache.days.retain(|k, _| k.as_str() >= cutoff_str.as_str());
    if cache.days.len() != cache_before {
        cache_dirty = true;
    }

    if cache_dirty {
        store.save_daily_cache(&cache)?;
    }

    prune_orphan_path_caches(store)?;

    store.record_purge_target(PurgeTarget::Before {
        cutoff_unix: cutoff,
    })?;

    Ok(removed_days.len())
}

/// Extract aggregated focus sprint metrics (`FocusSessionSummary`) from a day's annotations.
/// Deduplicates non-empty identical session IDs (last-write-wins) and sorts chronologically.
pub fn extract_focus_sessions(annotations: &[DayAnnotation]) -> FocusSessionSummary {
    let mut records: Vec<FocusSessionRecord> = Vec::new();
    for ann in annotations {
        if let DayAnnotation::FocusSession {
            id,
            s,
            e,
            planned_secs,
            actual_secs,
            distractions,
            completed,
            project,
            ..
        } = ann
        {
            if *e <= *s {
                continue;
            }
            let rec = FocusSessionRecord {
                id: id.clone(),
                start_unix: *s,
                end_unix: *e,
                planned_secs: *planned_secs,
                actual_secs: *actual_secs,
                distractions: *distractions,
                completed: *completed,
                project: project
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_string),
            };
            if !rec.id.is_empty() {
                if let Some(slot) = records.iter_mut().find(|r| r.id == rec.id) {
                    *slot = rec;
                    continue;
                }
            }
            records.push(rec);
        }
    }
    records.sort_by(|a, b| a.start_unix.cmp(&b.start_unix).then_with(|| a.end_unix.cmp(&b.end_unix)));

    let mut summary = FocusSessionSummary::default();
    for r in &records {
        if r.completed {
            summary.completed_rounds = summary.completed_rounds.saturating_add(1);
        } else {
            summary.aborted_rounds = summary.aborted_rounds.saturating_add(1);
        }
        summary.total_planned_secs = summary.total_planned_secs.saturating_add(r.planned_secs);
        summary.total_actual_secs = summary.total_actual_secs.saturating_add(r.actual_secs);
        summary.total_distractions = summary.total_distractions.saturating_add(r.distractions);
    }
    summary.sessions = records;
    summary
}

/// Compute the equal-length previous comparison window for `Week`, `Month`, or `Custom` periods.
pub(crate) fn prev_period_window(
    scope: PeriodScope,
    start_date: NaiveDate,
    end_date: NaiveDate,
) -> Option<(NaiveDate, NaiveDate)> {
    if end_date < start_date {
        return None;
    }
    match scope {
        PeriodScope::Day => None,
        PeriodScope::Week => Some((start_date - Duration::days(7), end_date - Duration::days(7))),
        PeriodScope::Month => {
            let (py, pm) = if start_date.month() == 1 {
                (start_date.year() - 1, 12)
            } else {
                (start_date.year(), start_date.month() - 1)
            };
            let prev_first = NaiveDate::from_ymd_opt(py, pm, 1)?;
            let prev_last = NaiveDate::from_ymd_opt(start_date.year(), start_date.month(), 1)?
                - Duration::days(1);
            let elapsed = (end_date - start_date).num_days().max(0);
            let prev_end = (prev_first + Duration::days(elapsed)).min(prev_last);
            Some((prev_first, prev_end))
        }
        PeriodScope::Custom => {
            let span = (end_date - start_date).num_days().max(0) + 1;
            Some((start_date - Duration::days(span), start_date - Duration::days(1)))
        }
    }
}

#[inline]
fn fold_annotation_file_meta(cur: (u64, i64), ann_len: u64, ann_mtime: i64) -> (u64, i64) {
    (
        cur.0
            .wrapping_add(ann_len.wrapping_mul(1_000_003))
            .wrapping_add(1),
        cur.1
            .max(ann_mtime)
            .wrapping_add(ann_len.min(u32::MAX as u64) as i64),
    )
}

pub(crate) fn resolve_dossier_canonical(engine: &RuleEngine, project_name: &str) -> String {
    let r = engine.resolve_project_alias(project_name);
    if r.trim().is_empty() {
        project_name.trim().to_string()
    } else {
        r
    }
}

pub(crate) fn accumulate_dossier_day_parts<F: Fn(&str) -> bool>(
    projects: &[ProjectBreakdown],
    apps: &[AppBreakdown],
    matches_target: &F,
    app_totals: &mut HashMap<String, (String, String, u32)>,
) -> (u32, u32) {
    let mut day_total = 0u32;
    let mut day_deep = 0u32;
    for p in projects {
        if matches_target(&p.name) {
            day_total = day_total.saturating_add(p.total_secs);
            day_deep = day_deep.saturating_add(p.deep_secs);
        }
    }
    if day_total > 0 {
        collect_dossier_apps(apps, matches_target, app_totals);
    }
    (day_total, day_deep)
}

pub(crate) fn finalize_dossier_apps(
    app_totals: HashMap<String, (String, String, u32)>,
    total_secs: u32,
) -> Vec<ProjectDossierApp> {
    let mut apps: Vec<ProjectDossierApp> = app_totals
        .into_values()
        .map(|(app_exe, display_name, secs)| ProjectDossierApp {
            app_exe,
            display_name,
            total_secs: secs,
            share_pct: deep_ratio_pct(secs, total_secs),
        })
        .collect();
    apps.sort_unstable_by(|a, b| {
        b.total_secs
            .cmp(&a.total_secs)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    apps.truncate(12);
    apps
}

fn collect_dossier_apps<F: Fn(&str) -> bool>(
    apps: &[AppBreakdown],
    matches_target: &F,
    out: &mut HashMap<String, (String, String, u32)>,
) {
    for a in apps {
        let mut proj_secs = 0u32;
        if !a.project_usage.is_empty() {
            for (proj, &(secs, _)) in &a.project_usage {
                if matches_target(proj) {
                    proj_secs = proj_secs.saturating_add(secs);
                }
            }
        } else if a.project.as_deref().is_some_and(matches_target) {
            proj_secs = a.total_secs;
        }
        if proj_secs == 0 {
            continue;
        }
        let key = match a.domain.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            Some(dom) => format!("{}::{}", a.app_exe.to_ascii_lowercase(), dom.to_ascii_lowercase()),
            None => a.app_exe.to_ascii_lowercase(),
        };
        out.entry(key)
            .and_modify(|(_, _, secs)| *secs = secs.saturating_add(proj_secs))
            .or_insert_with(|| (a.app_exe.clone(), a.display_name.clone(), proj_secs));
    }
}

/// Read-only dry-run impact preview for `purge_app(store, app_exe)`.
pub fn preview_purge_app(store: &DataStore, app_exe: &str) -> PurgePreview {
    let needle = app_exe.trim();
    if needle.is_empty() {
        return PurgePreview::default();
    }
    let purging_offline = needle.eq_ignore_ascii_case(OFFLINE_APP_EXE);
    let mut preview = PurgePreview::default();

    for d in store.list_event_dates() {
        let mut day_segs = 0usize;
        if let Ok(segs) = store.read_day_segments(d) {
            for s in segs {
                if s.app.trim().eq_ignore_ascii_case(needle) {
                    day_segs += 1;
                    preview.total_secs = preview.total_secs.saturating_add(s.duration_secs());
                }
            }
        }
        if purging_offline {
            if let Ok(anns) = store.read_day_annotations(d) {
                for ann in resolve_offline_undos(&anns) {
                    if let DayAnnotation::OfflineActivity { s, e, .. } = ann {
                        if e > s {
                            day_segs += 1;
                            preview.total_secs = preview
                                .total_secs
                                .saturating_add((e - s).clamp(0, u32::MAX as i64) as u32);
                        }
                    }
                }
            }
        }
        if day_segs > 0 {
            preview.files += 1;
            preview.segments += day_segs;
        }
    }

    if let Some(live) = store.load_live_state() {
        if let Some(seg) = live.current_segment {
            if seg.app.trim().eq_ignore_ascii_case(needle) {
                preview.segments += 1;
                preview.total_secs = preview.total_secs.saturating_add(seg.duration_secs());
            }
        }
    }

    preview
}

/// Read-only dry-run impact preview for `purge_before_days(store, keep_days)`.
/// Returns an empty preview when `keep_days == 0` (retention disabled / keep forever).
pub fn preview_purge_before_days(store: &DataStore, keep_days: u32) -> PurgePreview {
    if keep_days == 0 {
        return PurgePreview::default();
    }
    let cutoff = Local::now().date_naive() - Duration::days(keep_days as i64);
    preview_purge_before_date(store, cutoff)
}

/// Deterministic dry-run impact preview for `purge_before_date(store, cutoff_exclusive)`.
pub fn preview_purge_before_date(store: &DataStore, cutoff_exclusive: NaiveDate) -> PurgePreview {
    let mut preview = PurgePreview::default();
    for d in store.list_event_dates() {
        if d >= cutoff_exclusive {
            continue;
        }
        preview.files += 1;
        if let Ok(segs) = store.read_day_segments(d) {
            preview.segments += segs.len();
            for s in segs {
                if !s.state.is_away() {
                    preview.total_secs = preview.total_secs.saturating_add(s.duration_secs());
                }
            }
        }
        if let Ok(anns) = store.read_day_annotations(d) {
            for ann in resolve_offline_undos(&anns) {
                if let DayAnnotation::OfflineActivity { s, e, .. } = ann {
                    if e > s {
                        preview.segments += 1;
                        preview.total_secs = preview
                            .total_secs
                            .saturating_add((e - s).clamp(0, u32::MAX as i64) as u32);
                    }
                }
            }
        }
    }
    preview
}

/// Return recorded applications across stored history sorted by total active duration descending,
/// as `(app_exe, display_name, total_secs)`. Excludes away/system markers and self-tracking apps.
pub fn list_recorded_apps(store: &DataStore, limit: usize) -> Vec<(String, String, u32)> {
    let cache = store.load_daily_cache();
    let event_files = store.scan_event_files_meta();
    let mut totals: HashMap<String, (String, String, u32)> = HashMap::new();

    for d in store.list_event_dates() {
        let used_cache = event_files.get(&d).is_some_and(|&(fl, mt)| {
            if cache.v != 2 {
                return false;
            }
            let Some(entry) = cache_day_get(&cache.days, d) else {
                return false;
            };
            if entry.file_len != fl || entry.mtime_secs != mt {
                return false;
            }
            let Some(detail) = entry.period_detail.as_ref() else {
                return false;
            };
            for app in &detail.apps {
                if app.total_secs == 0
                    || app.app_exe.eq_ignore_ascii_case("__system__")
                    || app.app_exe.eq_ignore_ascii_case("daydial.exe")
                    || app.app_exe.eq_ignore_ascii_case("trace.exe")
                {
                    continue;
                }
                let key = app.app_exe.trim().to_ascii_lowercase();
                let base_name = app
                    .display_name
                    .split_once(" · ")
                    .map_or(app.display_name.as_str(), |(l, _)| l)
                    .trim();
                totals
                    .entry(key)
                    .and_modify(|(_, _, secs)| *secs = secs.saturating_add(app.total_secs))
                    .or_insert_with(|| {
                        (
                            app.app_exe.clone(),
                            if base_name.is_empty() {
                                app.app_exe.clone()
                            } else {
                                base_name.to_string()
                            },
                            app.total_secs,
                        )
                    });
            }
            true
        });

        if !used_cache {
            if let Ok(segs) = store.read_day_segments_effective(d) {
                for s in segs {
                    if s.e <= s.s
                        || s.state.is_away()
                        || s.app.eq_ignore_ascii_case("__system__")
                        || s.app.eq_ignore_ascii_case("daydial.exe")
                        || s.app.eq_ignore_ascii_case("trace.exe")
                    {
                        continue;
                    }
                    let dur = s.duration_secs();
                    let key = s.app.trim().to_ascii_lowercase();
                    let base_name = if s.app.eq_ignore_ascii_case(OFFLINE_APP_EXE) {
                        "离线活动"
                    } else if !s.name.trim().is_empty() {
                        s.name.trim()
                    } else {
                        s.app.trim()
                    };
                    totals
                        .entry(key)
                        .and_modify(|(_, _, secs)| *secs = secs.saturating_add(dur))
                        .or_insert_with(|| (s.app.clone(), base_name.to_string(), dur));
                }
            }
        }
    }

    let mut rows: Vec<(String, String, u32)> = totals.into_values().collect();
    rows.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    if limit > 0 {
        rows.truncate(limit);
    }
    rows
}

/// Fast case-insensitive history search across local daily JSONL logs within the past `days` days
/// (pass `days == 0` to search all stored history). Strictly redacts projects, domains, and window
/// titles when `privacy == true`. Results are sorted newest-first (`end_unix` descending).
pub fn search_history(
    store: &DataStore,
    query: &str,
    days: u32,
    rules: &RulesConfig,
    privacy: bool,
) -> Vec<SearchHit> {
    search_history_anchored(store, query, Local::now().date_naive(), days, rules, privacy)
}

/// Deterministic anchor-injected history search helper (ideal for CLI & unit testing).
pub fn search_history_anchored(
    store: &DataStore,
    query: &str,
    anchor: NaiveDate,
    days: u32,
    rules: &RulesConfig,
    privacy: bool,
) -> Vec<SearchHit> {
    let since = if days == 0 {
        None
    } else {
        Some(anchor - Duration::days((days as i64).saturating_sub(1)))
    };
    search_history_in_range(store, query, since, Some(anchor), rules, privacy)
}

pub(crate) struct QueryMatcher {
    q_lower: String,
    q_is_ascii: bool,
}

impl QueryMatcher {
    pub(crate) fn new(query: &str) -> Option<Self> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        let q_lower = trimmed.to_lowercase();
        let q_is_ascii = q_lower.is_ascii();
        Some(Self { q_lower, q_is_ascii })
    }

    #[inline]
    pub(crate) fn matches(&self, hay: &str) -> bool {
        if self.q_is_ascii {
            contains_ascii_ci_prelowered(hay.as_bytes(), self.q_lower.as_bytes())
        } else {
            hay.to_lowercase().contains(&self.q_lower)
        }
    }
}

pub(crate) fn match_and_redact_search_segment(
    seg: ActivitySegment,
    date_str: &str,
    matcher: &QueryMatcher,
    engine: &RuleEngine,
    redactor: &mut Redactor,
    privacy: bool,
) -> Option<SearchHit> {
    if seg.e <= seg.s || seg.state.is_away() || engine.is_ignored_app(&seg.app) {
        return None;
    }
    let cls = engine.classify_borrowed(&seg);
    if cls.category.is_idle() {
        return None;
    }

    let cheap_matched = matcher.matches(&seg.app)
        || matcher.matches(&seg.name)
        || matcher.matches(&seg.title)
        || seg.note.as_deref().is_some_and(|n| matcher.matches(n))
        || cls.project.is_some_and(|p| matcher.matches(p))
        || matcher.matches(cls.category.label_zh())
        || matcher.matches(cls.category.label_en());

    let (matched, eff_domain_opt, display_name_opt) = if cheap_matched {
        (true, None, None)
    } else {
        let eff_dom = effective_browser_domain(&seg);
        if eff_dom.is_some_and(|d| matcher.matches(d)) {
            (true, eff_dom.map(str::to_string), None)
        } else {
            let disp = friendly_app_with_site(&seg);
            if matcher.matches(&disp) {
                (true, eff_dom.map(str::to_string), Some(disp))
            } else {
                (false, None, None)
            }
        }
    };
    if !matched {
        return None;
    }

    let eff_domain = eff_domain_opt.or_else(|| effective_browser_domain(&seg).map(str::to_string));
    let display_name = display_name_opt.unwrap_or_else(|| friendly_app_with_site(&seg));
    let project_owned = cls.project.map(str::to_string);
    let duration_secs = seg.duration_secs();
    let is_manual = seg.manual;

    let (out_display, out_domain, out_project, out_title, out_note) = if privacy {
        let d_name = redactor.app_display_name(&display_name, eff_domain.as_deref());
        let dom = eff_domain.as_deref().map(|dom| redactor.domain(dom));
        let proj = project_owned.as_deref().map(|p| redactor.project(p));
        let title = redactor.title(&seg.title, cls.category);
        let note = seg
            .note
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .map(|n| redactor.note(n));
        (d_name, dom, proj, title, note)
    } else {
        let note = seg.note.filter(|n| !n.trim().is_empty());
        (display_name, eff_domain, project_owned, seg.title, note)
    };

    Some(SearchHit {
        date: date_str.to_string(),
        start_unix: seg.s,
        end_unix: seg.e,
        duration_secs,
        app: seg.app,
        display_name: out_display,
        domain: out_domain,
        project: out_project,
        title: out_title,
        note: out_note,
        is_manual,
    })
}

pub(crate) fn sort_search_hits(hits: &mut [SearchHit]) {
    hits.sort_unstable_by(|a, b| {
        b.end_unix
            .cmp(&a.end_unix)
            .then_with(|| b.start_unix.cmp(&a.start_unix))
    });
}

/// Fast case-insensitive history search across an arbitrary inclusive date range `[since, until]`
/// (either bound may be `None` for open-ended history). Includes offline activities and manual
/// segment notes, and strictly redacts projects, domains, titles, and notes when `privacy == true`.
pub fn search_history_in_range(
    store: &DataStore,
    query: &str,
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    rules: &RulesConfig,
    privacy: bool,
) -> Vec<SearchHit> {
    let Some(matcher) = QueryMatcher::new(query) else {
        return Vec::new();
    };

    let engine = store.build_rule_engine(rules.clone());
    let mut redactor = Redactor::new(privacy, LanguageMode::Auto);
    if privacy {
        let cfg_projects: Vec<&str> = rules.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(cfg_projects);
    }

    let (eff_since, eff_until) = match (since, until) {
        (Some(a), Some(b)) if a > b => (Some(b), Some(a)),
        other => other,
    };

    let live = store.load_live_state();
    let mut available = store.list_event_dates();
    if let Some(d) = live.as_ref().and_then(|lv| parse_ymd_ascii(&lv.date)) {
        if let Err(i) = available.binary_search(&d) {
            available.insert(i, d);
        }
    }
    let mut dates: Vec<NaiveDate> = available
        .into_iter()
        .filter(|d| eff_since.is_none_or(|s| *d >= s) && eff_until.is_none_or(|u| *d <= u))
        .collect();
    dates.reverse(); // newest first

    let mut hits = Vec::new();
    for d in dates {
        let Ok(raw) = store.read_day_raw_with_live(d, live.as_ref()) else {
            continue;
        };
        let anns = store.read_day_annotations(d).unwrap_or_default();
        let ds = format_ymd(d);
        for seg in effective_segments_with_overrides(d, &raw, &anns, &engine) {
            if let Some(hit) = match_and_redact_search_segment(
                seg,
                &ds,
                &matcher,
                &engine,
                &mut redactor,
                privacy,
            ) {
                hits.push(hit);
            }
        }
    }

    sort_search_hits(&mut hits);
    hits
}

/// Overlay append-only `DayAnnotation` records onto raw day segments without mutating raw logs:
/// - `OfflineActivity` carves out any overlapped raw intervals (preventing double-counting over
///   AFK/Idle or active spans) and inserts a `manual: true` segment (`app = "__offline__"`).
/// - `SegmentOverride` applies last-write-wins per-segment category override and/or text note
///   to any non-away segment overlapping `[s, e)` (splitting partially overlapped segments cleanly).
pub fn apply_day_annotations(
    raw: Vec<ActivitySegment>,
    annotations: &[DayAnnotation],
) -> Vec<ActivitySegment> {
    if annotations.is_empty() {
        return raw;
    }

    let mut segs = raw;
    let resolved;
    let annotations = if annotations.iter().any(|a| matches!(a, DayAnnotation::UndoOffline { .. })) {
        resolved = resolve_offline_undos(annotations);
        resolved.as_slice()
    } else {
        annotations
    };

    for ann in annotations {
        match ann {
            DayAnnotation::UndoOffline { .. } | DayAnnotation::FocusSession { .. } => continue,
            DayAnnotation::OfflineActivity {
                s,
                e,
                title,
                category,
                category_id,
                project,
                note,
                ..
            } => {
                if *e <= *s {
                    continue;
                }
                let mut carved = Vec::with_capacity(segs.len() + 2);
                for seg in segs {
                    if seg.e <= *s || seg.s >= *e {
                        carved.push(seg);
                    } else {
                        if seg.s < *s {
                            let mut left = seg.clone();
                            left.e = *s;
                            if left.e > left.s {
                                carved.push(left);
                            }
                        }
                        if seg.e > *e {
                            let mut right = seg;
                            right.s = *e;
                            if right.e > right.s {
                                carved.push(right);
                            }
                        }
                    }
                }
                let resolved_cat = Some(*category);
                let resolved_cat_id = category_id
                    .clone()
                    .filter(|c| !c.trim().is_empty())
                    .or_else(|| Some(category.builtin_id().to_string()));
                let clean_title = title.trim();
                carved.push(ActivitySegment {
                    v: ActivitySegment::SCHEMA_VERSION,
                    s: *s,
                    e: *e,
                    app: OFFLINE_APP_EXE.to_string(),
                    name: "离线活动".to_string(),
                    title: if clean_title.is_empty() {
                        "离线活动".to_string()
                    } else {
                        clean_title.to_string()
                    },
                    proj: project
                        .as_deref()
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(str::to_string),
                    dom: None,
                    src: None,
                    cat: resolved_cat,
                    cat_id: resolved_cat_id,
                    note: note
                        .as_deref()
                        .map(str::trim)
                        .filter(|n| !n.is_empty())
                        .map(str::to_string),
                    manual: true,
                    state: SegmentState::Active,
                    path_id: None,
                });
                segs = carved;
            }
            DayAnnotation::SegmentOverride {
                s,
                e,
                category,
                category_id,
                project,
                note,
                ..
            } => {
                if *e <= *s {
                    continue;
                }
                let has_cat_override = category.is_some()
                    || category_id
                        .as_deref()
                        .is_some_and(|c| !c.trim().is_empty());
                let resolved_cat = category.or_else(|| {
                    category_id
                        .as_deref()
                        .and_then(Category::from_builtin_id)
                });
                let resolved_cat_id = category_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .or_else(|| resolved_cat.map(|c| c.builtin_id().to_string()));

                let mut updated = Vec::with_capacity(segs.len());
                for mut seg in segs {
                    if seg.state.is_away() || seg.e <= *s || seg.s >= *e {
                        updated.push(seg);
                        continue;
                    }
                    // Split off non-overlapping prefix / suffix so only `[s, e)` gets overridden
                    if seg.s < *s {
                        let mut left = seg.clone();
                        left.e = *s;
                        updated.push(left);
                        seg.s = *s;
                    }
                    let tail = if seg.e > *e {
                        let mut right = seg.clone();
                        right.s = *e;
                        seg.e = *e;
                        Some(right)
                    } else {
                        None
                    };

                    if has_cat_override {
                        seg.cat = resolved_cat;
                        seg.cat_id = resolved_cat_id.clone();
                    }
                    if let Some(raw_proj) = project.as_deref() {
                        let trimmed = raw_proj.trim();
                        seg.proj = if trimmed.is_empty() {
                            Some(String::new())
                        } else {
                            Some(trimmed.to_string())
                        };
                    }
                    if let Some(raw_note) = note.as_deref() {
                        let trimmed = raw_note.trim();
                        seg.note = if trimmed.is_empty() {
                            None
                        } else {
                            Some(trimmed.to_string())
                        };
                    }
                    updated.push(seg);
                    if let Some(right) = tail {
                        updated.push(right);
                    }
                }
                segs = updated;
            }
        }
    }

    segs.sort_by(|a, b| a.s.cmp(&b.s).then_with(|| a.e.cmp(&b.e)));
    segs
}

// Resolve the journal in order. Slice only the targeted manual entry and any notes
// applied to its uncovered span, never clipping newer overlapping OfflineActivity entries
// or notes belonging to those newer entries.
pub(crate) fn resolve_offline_undos(entries: &[DayAnnotation]) -> Vec<DayAnnotation> {
    let mut active = Vec::new();
    for entry in entries {
        let DayAnnotation::UndoOffline { s, e, id, .. } = entry else {
            active.push(entry.clone());
            continue;
        };
        if e <= s {
            continue;
        }
        let Some(index) = active.iter().rposition(|a| {
            matches!(
                a,
                DayAnnotation::OfflineActivity {
                    id: key,
                    s: start,
                    e: end,
                    ..
                } if key == id && start <= s && end >= e
            )
        }) else {
            continue;
        };
        let tail = active.split_off(index);
        let mut newer_offline_spans: Vec<(i64, i64)> = Vec::new();
        for (offset, old) in tail.into_iter().enumerate() {
            if offset == 0 {
                for (start, end) in subtract_spans(old.span(), &[(*s, *e)]) {
                    let mut part = old.clone();
                    if let DayAnnotation::OfflineActivity { s, e, .. } = &mut part {
                        *s = start;
                        *e = end;
                    }
                    active.push(part);
                }
                continue;
            }
            match old {
                DayAnnotation::OfflineActivity { s: ns, e: ne, .. } => {
                    if ne > ns {
                        newer_offline_spans.push((ns, ne));
                    }
                    active.push(old);
                }
                DayAnnotation::SegmentOverride { .. } => {
                    let uncovered_cuts = subtract_spans((*s, *e), &newer_offline_spans);
                    for (start, end) in subtract_spans(old.span(), &uncovered_cuts) {
                        let mut part = old.clone();
                        if let DayAnnotation::SegmentOverride { s, e, .. } = &mut part {
                            *s = start;
                            *e = end;
                        }
                        active.push(part);
                    }
                }
                DayAnnotation::FocusSession { .. } => {
                    active.push(old);
                }
                DayAnnotation::UndoOffline { .. } => {}
            }
        }
    }
    active
}

fn parse_jsonl_lines<T, F>(bytes: &[u8], cap_hint: usize, keep: F) -> (Vec<T>, usize)
where
    T: serde::de::DeserializeOwned,
    F: Fn(&T) -> bool,
{
    let mut out = Vec::with_capacity(cap_hint);
    let mut start = 0usize;
    let mut consumed = 0usize;

    for nl in memchr_iter(b'\n', bytes) {
        let mut line = &bytes[start..nl];
        if line.ends_with(b"\r") {
            line = &line[..line.len() - 1];
        }
        if !line.is_empty() {
            if let Ok(item) = serde_json::from_slice::<T>(line) {
                if keep(&item) {
                    out.push(item);
                }
            }
        }
        start = nl + 1;
        consumed = start;
    }

    (out, consumed)
}

fn parse_annotation_complete_lines(bytes: &[u8]) -> Vec<DayAnnotation> {
    parse_jsonl_lines(bytes, 0, |ann: &DayAnnotation| {
        let (s, e) = ann.span();
        e > s
    })
    .0
}

/// Parse all complete `\n`-terminated JSONL lines using `memchr`.
/// Returns `(parsed_segments, bytes_consumed_up_to_last_newline)`.
fn parse_jsonl_complete_lines(bytes: &[u8]) -> (Vec<ActivitySegment>, usize) {
    parse_jsonl_lines(bytes, (bytes.len() / 160).min(8192), |seg: &ActivitySegment| {
        seg.e > seg.s
    })
}

fn load_json_with_backup<T, F>(path: &Path, default_fn: F) -> T
where
    T: serde::de::DeserializeOwned,
    F: FnOnce() -> T,
{
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(_) => return default_fn(),
    };
    match serde_json::from_slice::<T>(&bytes) {
        Ok(val) => val,
        Err(_) => {
            // Back up broken user JSON so we never silently destroy it
            let mut backup = path.as_os_str().to_os_string();
            backup.push(".corrupt.bak");
            let _ = fs::copy(path, PathBuf::from(backup));
            default_fn()
        }
    }
}

pub(crate) fn sibling_temp_path(dest: &Path, fallback_name: &str) -> PathBuf {
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(fallback_name);
    dest.with_file_name(format!(".{fname}.{pid}.{seq}.tmp"))
}

pub(crate) fn rename_atomic_with_retry(tmp_path: &Path, dest: &Path) -> io::Result<()> {
    let mut last_err = None;
    for attempt in 0..4u32 {
        match fs::rename(tmp_path, dest) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(StdDuration::from_millis(3 * (attempt as u64 + 1)));
            }
        }
    }
    let _ = fs::remove_file(tmp_path);
    Err(last_err.unwrap_or_else(|| io::Error::other("atomic rename failed")))
}

/// Atomic sibling-temp-file + rename write (with transient Windows sharing-violation retry).
pub fn write_atomic(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp_path = sibling_temp_path(dest, "daydial");

    {
        let mut f = match File::create(&tmp_path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                File::create(&tmp_path)?
            }
            Err(e) => return Err(e),
        };
        f.write_all(bytes)?;
        f.flush()?;
    }

    rename_atomic_with_retry(&tmp_path, dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analytics::analyze_day;
    use crate::merger::local_day_start_unix;
    use crate::model::{AfkState, Category, SegmentState, ThemeMode};
    use crate::testutil::TempDirGuard;

    fn make_seg(s: i64, e: i64, app: &str, proj: Option<&str>) -> ActivitySegment {
        ActivitySegment {
            v: 1,
            s,
            e,
            app: app.into(),
            name: app.into(),
            title: "work.rs".into(),
            proj: proj.map(Into::into),
            dom: None,
            src: None,
            cat: Some(Category::Engineering),
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        }
    }

    #[test]
    fn data_dir_resolution_priority_override_portable_localappdata() {
        let tmp = TempDirGuard::new("resolve");
        let exe_dir = tmp.path().join("bin");
        fs::create_dir_all(&exe_dir).unwrap();
        let local_app = tmp.path().join("localappdata");

        // 1. Default -> %LOCALAPPDATA%\DayDial
        let d_default = DataDir::resolve_with_env(None, false, Some(exe_dir.clone()), Some(local_app.clone()));
        assert_eq!(d_default.root, local_app.join("DayDial"));
        assert!(!d_default.is_portable);

        // 2. Portable marker file (`daydial.portable`, plus legacy `trace.portable`) -> <exe_dir>\data
        fs::write(exe_dir.join("daydial.portable"), b"").unwrap();
        let d_port = DataDir::resolve_with_env(None, false, Some(exe_dir.clone()), Some(local_app.clone()));
        assert_eq!(d_port.root, exe_dir.join("data"));
        assert!(d_port.is_portable);
        let _ = fs::remove_file(exe_dir.join("daydial.portable"));
        fs::write(exe_dir.join("trace.portable"), b"").unwrap();
        let d_legacy = DataDir::resolve_with_env(None, false, Some(exe_dir.clone()), Some(local_app.clone()));
        assert_eq!(d_legacy.root, exe_dir.join("data"));
        assert!(d_legacy.is_portable);

        // 3. CLI override wins over everything
        let custom = tmp.path().join("custom-data");
        let d_ovr = DataDir::resolve_with_env(Some(custom.clone()), false, Some(exe_dir), Some(local_app));
        assert_eq!(d_ovr.root, custom);
    }

    #[test]
    fn config_rules_roundtrip_and_corrupt_backup_recovery() {
        let tmp = TempDirGuard::new("cfg");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));

        let mut cfg = AppConfig::default();
        cfg.theme = ThemeMode::Obsidian;
        cfg.privacy_mode = true;
        store.save_config(&cfg).unwrap();
        assert_eq!(store.load_config(), cfg);

        // Corrupt config.json -> recovers default & writes .corrupt.bak
        fs::write(store.dir().config_path(), b"{ not valid json !!!").unwrap();
        let recovered = store.load_config();
        assert_eq!(recovered, AppConfig::default());
        assert!(store.dir().root.join("config.json.corrupt.bak").exists());

        // Missing rules.json -> curated builtins
        let rules = store.load_rules();
        assert!(rules.rules.len() >= 20);
        store.save_rules(&rules).unwrap();
        assert_eq!(store.load_rules().rules.len(), rules.rules.len());
    }

    #[test]
    fn config_autostart_reconciles_with_authoritative_os_state() {
        let tmp = TempDirGuard::new("cfg_autostart");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));

        // 1. Fresh directory + OS autostart OFF -> does not spuriously create config.json
        let cfg = store.load_config_synced(false);
        assert!(!cfg.autostart);
        assert!(!store.dir().config_path().exists());

        // 2. Fresh directory + OS autostart ON (e.g. Inno Setup wrote HKCU Run) -> persists true
        let cfg = store.load_config_synced(true);
        assert!(cfg.autostart);
        assert!(store.dir().config_path().exists());
        assert!(store.load_config().autostart);

        // 3. Existing config.json with autostart=false + OS autostart ON -> reconciles & preserves fields
        let mut drifted = AppConfig::default();
        drifted.theme = ThemeMode::Obsidian;
        drifted.privacy_mode = true;
        drifted.autostart = false;
        store.save_config(&drifted).unwrap();

        let synced_on = store.load_config_synced(true);
        assert!(synced_on.autostart);
        assert_eq!(synced_on.theme, ThemeMode::Obsidian);
        assert!(synced_on.privacy_mode);
        assert!(store.load_config().autostart);

        // 4. Already in sync -> reconcile_autostart reports false (no redundant write)
        let mut already = store.load_config();
        assert!(!already.reconcile_autostart(true));

        // 5. OS autostart disabled externally (e.g. Task Manager) -> reconciles back to false
        let synced_off = store.load_config_synced(false);
        assert!(!synced_off.autostart);
        assert_eq!(synced_off.theme, ThemeMode::Obsidian);
        assert!(synced_off.privacy_mode);
        assert!(!store.load_config().autostart);
    }

    #[test]
    fn jsonl_skips_corrupt_and_partial_lines_and_supports_incremental_tail() {
        let tmp = TempDirGuard::new("jsonl");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let date = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let d0 = local_day_start_unix(date);

        let s1 = make_seg(d0 + 3600, d0 + 5400, "Code.exe", Some("trace"));
        let s2 = make_seg(d0 + 5400, d0 + 7200, "WindowsTerminal.exe", Some("trace"));
        store.append_segments(&[s1.clone()]).unwrap();

        // Inject a corrupt line + valid line + partial torn line lacking '\n'
        let path = store.dir().event_file_for(date);
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{{corrupt_line_missing_fields").unwrap();
        writeln!(f, "{}", serde_json::to_string(&s2).unwrap()).unwrap();
        write!(f, "{{\"v\":1,\"s\":123,\"e\":456,\"app\":\"torn").unwrap();
        f.flush().unwrap();

        let segs = store.read_day_segments(date).unwrap();
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0], s1);
        assert_eq!(segs[1], s2);

        // Incremental offset read stops before torn line!
        let (batch1, off1) = store.read_day_segments_from_offset(date, 0).unwrap();
        assert_eq!(batch1.len(), 2);
        let (batch2, off2) = store.read_day_segments_from_offset(date, off1).unwrap();
        assert!(batch2.is_empty());
        assert_eq!(off1, off2);
    }

    #[test]
    fn historical_week_reports_search_and_csv_include_live_only_day_once() {
        use crate::analytics::{build_period_card, effective_segments};
        use crate::report::{generate_snapshot_report, export_period_json};
        use crate::model::{ReportScope, ReportVerbosity};
        let tmp = TempDirGuard::new("weekly-live");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let mon = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let tue = mon + Duration::days(1);
        let t = local_day_start_unix(tue) + 23 * 3600;
        let seg = make_seg(t, t + 1800, "Code.exe", Some("night-project"));
        store.ensure_dirs().unwrap();
        store.save_live_state(&LiveState {
            current_segment: Some(seg.clone()), date: format_ymd(tue), ..Default::default()
        }).unwrap();
        let snap = store.load_dashboard_snapshot_anchored(mon, tue, true);
        let week = snap.period_week.as_ref().unwrap();
        assert_eq!(week.active_secs, 1800);
        assert_eq!(snap.day.active_secs, 0);
        let card = build_period_card(week, &snap.rules, false);
        assert_eq!(card.period_bars.len(), 2);
        assert_eq!(card.activity_columns()[1].1, 1800);
        assert_eq!(card.top_projects[0].0, "night-project");
        let day = store.load_dashboard_snapshot_anchored(tue, tue, true);
        let single = crate::analytics::build_focus_card_data(&day.day, &day.rhythm, ReportScope::Daily, false);
        assert_eq!(single.hour_window(), (8, 24));
        let mut mask = Redactor::new(true, LanguageMode::Zh);
        let md = generate_snapshot_report(&snap, ReportScope::Weekly, ReportVerbosity::Detailed, &mut mask, LanguageMode::Zh);
        assert!(md.contains("2026-11-30") && md.contains("2026-12-01"));
        assert!(!md.contains("night-project"));
        assert!(!export_period_json(week, &mut mask).contains("night-project"));
        assert_eq!(store.search_history_in_range("night-project", Some(mon), Some(tue), &snap.rules, false).len(), 1);
        store.append_segments(&[seg]).unwrap();
        let rows = store.read_day_with_live(tue, snap.live.as_ref()).unwrap();
        let engine = RuleEngine::from_config(snap.rules.clone());
        let effective = effective_segments(tue, &rows, &engine);
        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].duration_secs(), 1800);
    }

    #[test]
    fn recovery_deduplicates_valid_unterminated_tail_and_respects_purge_cutoff() {
        let tmp = TempDirGuard::new("valid-tail");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let date = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let t = local_day_start_unix(date);
        let seg = make_seg(t, t + 600, "Code.exe", None);
        let live = LiveState {
            date: format_ymd(date), current_segment: Some(seg.clone()), ..Default::default()
        };
        store.ensure_dirs().unwrap();
        fs::write(store.dir().event_file_for(date), serde_json::to_vec(&seg).unwrap()).unwrap();
        store.save_live_state(&live).unwrap();
        assert!(store.salvage_live_state().unwrap().is_none());
        assert_eq!(store.read_day_segments(date).unwrap(), vec![seg]);
        store.save_live_state(&live).unwrap();
        purge_before_date(&store, date + Duration::days(1)).unwrap();
        assert!(store.salvage_live_state().unwrap().is_none());
        assert!(store.read_day_segments(date).unwrap().is_empty());
    }

    #[test]
    fn recovery_separates_a_torn_tail_before_clearing_checkpoint() {
        let tmp = TempDirGuard::new("torn-recovery");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let date = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let t = local_day_start_unix(date) + 3600;
        let seg = make_seg(t, t + 1800, "Code.exe", Some("sample"));
        store.ensure_dirs().unwrap();
        fs::write(store.dir().event_file_for(date), b"{\"v\":1,").unwrap();
        store.save_live_state(&LiveState {
            current_segment: Some(seg.clone()), date: format_ymd(date), ..Default::default()
        }).unwrap();
        store.salvage_live_state().unwrap();
        assert_eq!(store.read_day_segments(date).unwrap(), vec![seg]);
        assert!(store.load_live_state().unwrap().current_segment.is_none());
    }

    #[test]
    fn live_state_crash_salvage_appends_once_and_never_duplicates() {
        let tmp = TempDirGuard::new("salvage");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let date = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let d0 = local_day_start_unix(date);

        let s1 = make_seg(d0 + 3600, d0 + 4800, "Code.exe", Some("trace"));
        store.append_segments(&[s1.clone()]).unwrap();

        // Unsaved live segment after crash
        let unsaved = make_seg(d0 + 4800, d0 + 6600, "Code.exe", Some("trace"));
        let live = LiveState {
            v: 1,
            pid: 9999,
            updated_at: d0 + 6600,
            date: "2026-12-01".into(),
            afk_state: AfkState::Active,
            tracking_paused: false,
            current_segment: Some(unsaved.clone()),
            ..LiveState::default()
        };
        store.save_live_state(&live).unwrap();

        // First salvage recovers it!
        let salvaged = store.salvage_live_state().unwrap();
        assert_eq!(salvaged, Some(unsaved.clone()));
        assert_eq!(store.read_day_segments(date).unwrap().len(), 2);

        // Second salvage is a clean no-op!
        assert_eq!(store.salvage_live_state().unwrap(), None);
        assert_eq!(store.read_day_segments(date).unwrap().len(), 2);
    }

    #[test]
    fn incremental_daily_cache_hits_on_unchanged_and_invalidates_on_rules_or_file_change() {
        let tmp = TempDirGuard::new("cache");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let anchor = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let yest = anchor - Duration::days(1);
        let y0 = local_day_start_unix(yest);

        store
            .append_segments(&[make_seg(y0 + 36000, y0 + 39600, "Code.exe", Some("trace"))])
            .unwrap();

        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        // Cold build populates cache
        let c1 = store.refresh_daily_cache(anchor, 140, &engine, &cfg);
        assert_eq!(c1.rules_hash, engine.rules_hash());
        assert_eq!(c1.days["2026-11-30"].active_secs, 3600);

        // Append more activity to yesterday -> file_len changes -> auto-recomputed!
        store
            .append_segments(&[make_seg(y0 + 39600, y0 + 41400, "Code.exe", Some("trace"))])
            .unwrap();
        let c2 = store.refresh_daily_cache(anchor, 140, &engine, &cfg);
        assert_eq!(c2.days["2026-11-30"].active_secs, 5400);

        // Mutate rules -> rules_hash changes -> cache invalidated & recomputed!
        let mut rcfg = engine.config().clone();
        rcfg.rules
            .iter_mut()
            .find(|r| r.id == "builtin-wechat")
            .unwrap()
            .mark_distraction = Some(false);
        let engine2 = RuleEngine::from_config(rcfg);
        let c3 = store.refresh_daily_cache(anchor, 140, &engine2, &cfg);
        assert_eq!(c3.rules_hash, engine2.rules_hash());
        assert_eq!(c3.days["2026-11-30"].active_secs, 5400);
    }

    #[test]
    fn load_dashboard_snapshot_merges_live_state_and_computes_prev_day_delta() {
        let tmp = TempDirGuard::new("snapshot");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let yest = today - Duration::days(1);
        let t0 = local_day_start_unix(today);
        let y0 = local_day_start_unix(yest);

        // Yesterday: 1h active
        store
            .append_segments(&[make_seg(y0 + 36000, y0 + 39600, "Code.exe", Some("trace"))])
            .unwrap();
        // Today persisted: 1h active + live in-flight: 30m active => 1.5h (+30m vs yesterday)
        store
            .append_segments(&[make_seg(t0 + 36000, t0 + 39600, "Code.exe", Some("trace"))])
            .unwrap();
        let live = LiveState {
            v: 1,
            pid: 1234,
            updated_at: t0 + 41400,
            date: "2026-12-01".into(),
            afk_state: AfkState::Active,
            tracking_paused: false,
            current_segment: Some(make_seg(t0 + 39600, t0 + 41400, "Code.exe", Some("trace"))),
            ..LiveState::default()
        };
        store.save_live_state(&live).unwrap();

        let snap = store.load_dashboard_snapshot(today, true);
        assert_eq!(snap.date, "2026-12-01");
        assert_eq!(snap.day.active_secs, 5400);
        assert_eq!(snap.day.prev_day_delta_secs, Some(1800));
        assert_eq!(snap.rhythm.heatmap.len(), 140);
        assert_eq!(store.list_event_dates(), vec![yest, today]);
    }

    #[test]
    fn saving_updated_project_or_github_rule_invalidates_cache_and_reclassifies_snapshot() {
        let tmp = TempDirGuard::new("reclassify");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let yest = today - Duration::days(1);
        let t0 = local_day_start_unix(today);
        let y0 = local_day_start_unix(yest);

        let gh_today = ActivitySegment {
            v: 1,
            s: t0 + 36_000,
            e: t0 + 39_600,
            app: "msedge.exe".into(),
            name: "Edge".into(),
            title: "time-trace · GitHub".into(),
            proj: Some("time-trace".into()),
            dom: Some("github.com".into()),
            src: None,
            cat: Some(Category::Engineering),
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        };
        let gh_yest = ActivitySegment {
            s: y0 + 36_000,
            e: y0 + 39_600,
            ..gh_today.clone()
        };
        store.append_segments(&[gh_yest, gh_today]).unwrap();

        let snap1 = store.load_dashboard_snapshot(today, true);
        assert_eq!(snap1.day.apps[0].category, Category::Engineering);
        assert_eq!(
            store.load_daily_cache().days["2026-11-30"]
                .category_secs
                .get(&Category::Engineering),
            Some(&3600)
        );

        // Save updated rules.json changing ProjectMeta("time-trace") -> DesignWriting
        let mut rules = store.load_rules();
        rules.projects.push(crate::model::ProjectMeta {
            name: "time-trace".into(),
            category: Category::DesignWriting,
            category_id: Some("design_writing".into()),
            sensitive: false,
            aliases: vec![],
        });
        store.save_rules(&rules).unwrap();

        let snap2 = store.load_dashboard_snapshot(today, true);
        assert_eq!(snap2.day.apps[0].category, Category::DesignWriting);
        assert_eq!(snap2.day.projects[0].category, Category::DesignWriting);
        assert_eq!(snap2.day.timeline[0].category, Category::DesignWriting);
        assert_eq!(
            store.load_daily_cache().days["2026-11-30"]
                .category_secs
                .get(&Category::DesignWriting),
            Some(&3600)
        );
    }

    #[test]
    fn legacy_rules_json_without_categories_auto_upgrades_cleanly() {
        let tmp = TempDirGuard::new("legacy-rules");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        store.ensure_dirs().unwrap();

        let legacy_json = r#"{
          "v": 1,
          "rules": [
            {
              "id": "user-legacy-1",
              "priority": 1000,
              "enabled": true,
              "builtin": false,
              "match_app": ["LegacyApp.exe"],
              "match_domain": [],
              "match_title_contains": [],
              "assign_category": "engineering"
            }
          ],
          "projects": [
            {
              "name": "legacy-proj",
              "category": "design_writing",
              "sensitive": false,
              "aliases": []
            }
          ],
          "project_aliases": {},
          "ignore_apps": ["LockApp.exe"]
        }"#;
        fs::write(store.dir().rules_path(), legacy_json).unwrap();

        let loaded = store.load_rules();
        assert_eq!(loaded.categories.len(), 7);
        assert!(loaded.categories.iter().any(|c| c.id == "engineering"));
        assert!(loaded.categories.iter().any(|c| c.id == "games_play"));
        assert!(loaded.categories.iter().any(|c| c.id == "uncategorized"));
        assert_eq!(loaded.rules.len(), 1);
        assert_eq!(loaded.rules[0].id, "user-legacy-1");
        assert_eq!(loaded.rules[0].category_id, None);
        assert_eq!(loaded.projects.len(), 1);
        assert_eq!(loaded.projects[0].name, "legacy-proj");
    }

    #[test]
    fn legacy_config_json_deserializes_with_default_title_recording_and_2h_goal() {
        let tmp = TempDirGuard::new("legacy-cfg");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        store.ensure_dirs().unwrap();

        let legacy_cfg = r#"{
          "v": 1,
          "theme": "obsidian",
          "privacy_mode": false,
          "collector": {
            "debounce_ms": 1500,
            "idle_timeout_secs": 300
          }
        }"#;
        fs::write(store.dir().config_path(), legacy_cfg).unwrap();

        let loaded = store.load_config();
        assert_eq!(loaded.theme, ThemeMode::Obsidian);
        assert!(loaded.collector.record_window_titles);
        assert_eq!(loaded.collector.daily_deep_goal_secs, 7_200);
    }

    #[test]
    fn purge_date_app_and_before_days_rewrite_atomically_and_invalidate_cache() {
        let tmp = TempDirGuard::new("purge");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));

        let d_old = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
        let d_mid = NaiveDate::from_ymd_opt(2026, 11, 29).unwrap();
        let d_cur = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();

        let o0 = local_day_start_unix(d_old);
        let m0 = local_day_start_unix(d_mid);
        let c0 = local_day_start_unix(d_cur);

        // d_old: Code only; d_mid: WeChat only; d_cur: Code + WeChat + live WeChat
        store
            .append_segments(&[
                make_seg(o0 + 36_000, o0 + 39_600, "Code.exe", Some("trace")),
                make_seg(m0 + 36_000, m0 + 37_200, "WeChat.exe", None),
                make_seg(c0 + 36_000, c0 + 39_600, "Code.exe", Some("trace")),
                make_seg(c0 + 39_600, c0 + 40_200, "WeChat.exe", None),
            ])
            .unwrap();

        let live = LiveState {
            v: 1,
            pid: 42,
            updated_at: c0 + 40_800,
            date: "2026-12-01".into(),
            afk_state: AfkState::Active,
            tracking_paused: false,
            current_segment: Some(make_seg(c0 + 40_200, c0 + 40_800, "WeChat.exe", None)),
            ..LiveState::default()
        };
        store.save_live_state(&live).unwrap();

        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();
        let _ = store.refresh_daily_cache(d_cur, 140, &engine, &cfg);
        assert!(store.load_daily_cache().days.contains_key("2026-11-29"));
        assert!(store.load_daily_cache().days.contains_key("2026-09-01"));

        // 1. purge_app("wechat.exe") removes WeChat across all days + live_state + invalidates cache
        let (files_mod, segs_rem) = purge_app(&store, "wechat.exe").unwrap();
        assert_eq!(files_mod, 2); // d_mid removed completely, d_cur rewritten atomically
        assert_eq!(segs_rem, 3); // 1 in d_mid + 1 in d_cur + 1 in live_state
        assert!(!store.dir().event_file_for(d_mid).exists());
        let cur_remaining = store.read_day_segments(d_cur).unwrap();
        assert_eq!(cur_remaining.len(), 1);
        assert_eq!(cur_remaining[0].app, "Code.exe");
        assert!(store.load_live_state().unwrap().current_segment.is_none());
        assert!(!store.load_daily_cache().days.contains_key("2026-11-29"));

        // 2. purge_before_date removes d_old (< 2026-11-01) but keeps d_cur
        let files_removed =
            purge_before_date(&store, NaiveDate::from_ymd_opt(2026, 11, 1).unwrap()).unwrap();
        assert_eq!(files_removed, 1);
        assert!(!store.dir().event_file_for(d_old).exists());
        assert!(!store.load_daily_cache().days.contains_key("2026-09-01"));
        assert!(store.dir().event_file_for(d_cur).exists());

        // 3. purge_date removes d_cur cleanly
        let rem_cur = purge_date(&store, d_cur).unwrap();
        assert_eq!(rem_cur, 1);
        assert!(!store.dir().event_file_for(d_cur).exists());
        assert_eq!(purge_date(&store, d_cur).unwrap(), 0);
    }

    #[test]
    fn search_history_matches_across_days_and_strictly_redacts_in_privacy_mode() {
        let tmp = TempDirGuard::new("search");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let d_old = NaiveDate::from_ymd_opt(2026, 10, 1).unwrap();
        let d1 = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();

        let seg_old = ActivitySegment {
            v: 1,
            s: local_day_start_unix(d_old) + 36_000,
            e: local_day_start_unix(d_old) + 39_600,
            app: "Code.exe".into(),
            name: "VS Code".into(),
            title: "secret-payroll.rs - acme-secret".into(),
            proj: Some("acme-secret".into()),
            dom: None,
            src: None,
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        };
        let seg_d1 = ActivitySegment {
            v: 1,
            s: local_day_start_unix(d1) + 36_000,
            e: local_day_start_unix(d1) + 38_400,
            app: "msedge.exe".into(),
            name: "Edge".into(),
            title: "Q4 Confidential Spec - internal.acme.dev".into(),
            proj: Some("acme-secret".into()),
            dom: Some("internal.acme.dev".into()),
            src: None,
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        };
        let seg_d2 = ActivitySegment {
            v: 1,
            s: local_day_start_unix(d2) + 40_000,
            e: local_day_start_unix(d2) + 43_600,
            app: "Code.exe".into(),
            name: "VS Code".into(),
            title: "payroll_calc.rs - acme-secret".into(),
            proj: Some("acme-secret".into()),
            dom: None,
            src: None,
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        };
        let seg_ignored = ActivitySegment {
            v: 1,
            s: local_day_start_unix(d2) + 44_000,
            e: local_day_start_unix(d2) + 44_600,
            app: "trace.exe".into(),
            name: "Trace".into(),
            title: "acme-secret self view".into(),
            proj: Some("acme-secret".into()),
            dom: None,
            src: None,
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        };
        store
            .append_segments(&[seg_old, seg_d1, seg_d2, seg_ignored])
            .unwrap();

        let rules = default_rules_config();

        // Last 7 days from 2026-12-01 finds d2 & d1 (newest first), skips d_old & ignored trace.exe!
        let hits = search_history_anchored(&store, "ACME-SECRET", d2, 7, &rules, false);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].date, "2026-12-01");
        assert_eq!(hits[0].project.as_deref(), Some("acme-secret"));
        assert_eq!(hits[1].date, "2026-11-30");
        assert_eq!(hits[1].domain.as_deref(), Some("internal.acme.dev"));

        // days == 0 searches all stored history -> includes d_old
        let all_hits = search_history_anchored(&store, "acme-secret", d2, 0, &rules, false);
        assert_eq!(all_hits.len(), 3);

        // Privacy mode leaks ZERO original project name, domain, or window title!
        let priv_hits = search_history_anchored(&store, "acme-secret", d2, 7, &rules, true);
        assert_eq!(priv_hits.len(), 2);
        let serialized = serde_json::to_string(&priv_hits).unwrap().to_lowercase();
        for secret in ["acme-secret", "internal.acme.dev", "payroll_calc", "confidential spec"] {
            assert!(!serialized.contains(secret), "SearchHit leaked `{secret}` in privacy mode!");
        }
        assert_eq!(priv_hits[0].project.as_deref(), Some("项目 A"));
        assert_eq!(priv_hits[1].domain.as_deref(), Some("site-01"));
    }

    #[test]
    fn app_paths_cache_records_lazily_and_populates_snapshot() {
        let tmp = TempDirGuard::new("app-paths");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let t0 = local_day_start_unix(today);

        assert!(store.load_app_paths().is_empty());

        let vs_path = r"C:\Users\dev\AppData\Local\Programs\Microsoft VS Code\Code.exe";
        assert!(store.record_app_path("Code.exe", vs_path).unwrap());
        // Repeat with different casing is a no-op (zero rewrite)
        assert!(!store.record_app_path("CODE.EXE", vs_path).unwrap());
        // Updated path writes and returns true
        let vs_path2 = r"D:\Tools\VSCode\Code.exe";
        assert!(store.record_app_path("Code.exe", vs_path2).unwrap());

        let loaded = store.load_app_paths();
        assert_eq!(loaded.get("code.exe").map(String::as_str), Some(vs_path2));

        // Verify load_dashboard_snapshot populates app_paths + period_week + period_month
        store
            .append_segments(&[make_seg(t0 + 36_000, t0 + 39_600, "Code.exe", Some("trace"))])
            .unwrap();
        let snap = store.load_dashboard_snapshot(today, true);
        assert_eq!(
            snap.app_paths.get("code.exe").map(String::as_str),
            Some(vs_path2)
        );

        // Unresolved UWP apps must never persist or expose `ApplicationFrameHost.exe`
        assert!(!store
            .record_app_path(
                "calculatorapp.exe",
                r"C:\Windows\System32\ApplicationFrameHost.exe",
            )
            .unwrap());
        let poisoned = r#"{"calculatorapp.exe":"C:\\Windows\\System32\\ApplicationFrameHost.exe","code.exe":"D:\\Tools\\VSCode\\Code.exe"}"#;
        std::fs::write(store.dir().app_paths_cache_path(), poisoned).unwrap();
        let cleaned = store.load_app_paths();
        assert!(!cleaned.contains_key("calculatorapp.exe"));
        assert_eq!(cleaned.get("code.exe").map(String::as_str), Some(vs_path2));
        let week = snap.period_week.as_ref().expect("snapshot period_week");
        assert_eq!(week.scope, PeriodScope::Week);
        assert_eq!(week.active_secs, 3600);
        let month = snap.period_month.as_ref().expect("snapshot period_month");
        assert_eq!(month.scope, PeriodScope::Month);
        assert_eq!(month.active_secs, 3600);
    }

    #[test]
    fn warm_period_detail_cache_matches_cold_jsonl_and_backfills_legacy_entries() {
        let tmp = TempDirGuard::new("period-detail-cache");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let rules_cfg = default_rules_config();
        store.save_rules(&rules_cfg).unwrap();

        let anchor = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap(); // Thu
        let d_mon = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap(); // Mon (in Week, prev Month)
        let d_tue = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();  // Tue (in Week & Month)
        let d_wed = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();  // Wed (in Week & Month)

        let mk = |d: NaiveDate, s_off: i64, e_off: i64, app: &str, name: &str, proj: Option<&str>, dom: Option<&str>, state: SegmentState| {
            let d0 = local_day_start_unix(d);
            ActivitySegment {
                v: 1,
                s: d0 + s_off,
                e: d0 + e_off,
                app: app.into(),
                name: name.into(),
                title: format!("{name} work"),
                proj: proj.map(Into::into),
                dom: dom.map(Into::into),
                src: dom.map(|_| crate::model::DomainSource::Title),
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state,
                path_id: None,
            }
        };

        store
            .append_segments(&[
                mk(d_mon, 36_000, 39_600, "Code.exe", "VS Code", Some("daydial"), None, SegmentState::Active),
                mk(d_mon, 39_600, 40_200, "WeChat.exe", "微信", None, None, SegmentState::Active),
                mk(d_tue, 32_400, 36_900, "Code.exe", "VS Code", Some("daydial"), None, SegmentState::Active),
                mk(d_tue, 36_900, 38_100, "msedge.exe", "Edge", None, Some("github.com"), SegmentState::Active),
                mk(d_tue, 38_100, 39_000, "__system__", "锁屏", None, None, SegmentState::Locked),
                mk(d_wed, 36_000, 39_000, "Code.exe", "VS Code", Some("alpha"), None, SegmentState::Active),
                mk(d_wed, 39_000, 40_800, "wemeetapp.exe", "腾讯会议", None, None, SegmentState::PassiveMedia),
                mk(anchor, 36_000, 38_400, "Code.exe", "VS Code", Some("daydial"), None, SegmentState::Active),
            ])
            .unwrap();

        // Build ground-truth cold PeriodSummary directly from raw JSONL files
        let engine = RuleEngine::from_config(rules_cfg.clone());
        let cfg = CollectorConfig::default();
        let mut raw_days = BTreeMap::new();
        for d in [d_mon, d_tue, d_wed, anchor] {
            let segs = store.read_day_segments(d).unwrap();
            raw_days.insert(d, analyze_day(d, &segs, &engine, &cfg));
        }
        let expected_week = crate::analytics::compute_period_summary(
            PeriodScope::Week,
            anchor,
            anchor,
            &raw_days,
            &engine,
        );
        let expected_month = crate::analytics::compute_period_summary(
            PeriodScope::Month,
            anchor,
            anchor,
            &raw_days,
            &engine,
        );

        // 1. Cold open populates cache with `period_detail` and matches ground truth bit-for-bit
        let snap_cold = store.load_dashboard_snapshot_anchored(anchor, anchor, true);
        assert_eq!(snap_cold.period_week.as_ref().unwrap(), &expected_week);
        assert_eq!(snap_cold.period_month.as_ref().unwrap(), &expected_month);

        let cache1 = store.load_daily_cache();
        assert!(cache1.days.get("2026-12-01").and_then(|e| e.period_detail.as_ref()).is_some());
        assert!(cache1.days.get("2026-12-02").and_then(|e| e.period_detail.as_ref()).is_some());

        // 2. Warm open reads from `DailyPeriodCache` and matches ground truth bit-for-bit
        let snap_warm = store.load_dashboard_snapshot_anchored(anchor, anchor, true);
        assert_eq!(snap_warm.period_week.as_ref().unwrap(), &expected_week);
        assert_eq!(snap_warm.period_month.as_ref().unwrap(), &expected_month);

        // 3. Legacy v1 cache without `period_detail`: falls back to JSONL AND lazily backfills cache
        let mut legacy_cache = store.load_daily_cache();
        for entry in legacy_cache.days.values_mut() {
            entry.period_detail = None;
        }
        store.save_daily_cache(&legacy_cache).unwrap();

        let snap_legacy = store.load_dashboard_snapshot_anchored(anchor, anchor, true);
        assert_eq!(snap_legacy.period_week.as_ref().unwrap(), &expected_week);
        assert_eq!(snap_legacy.period_month.as_ref().unwrap(), &expected_month);

        let backfilled = store.load_daily_cache();
        assert!(
            backfilled.days.get("2026-12-01").and_then(|e| e.period_detail.as_ref()).is_some(),
            "legacy v1 cache entry should be lazily backfilled with period_detail"
        );

        // 4. Editing a past day's JSONL invalidates `period_detail` and updates rollups immediately
        store
            .append_segments(&[mk(
                d_tue,
                40_000,
                41_800,
                "Code.exe",
                "VS Code",
                Some("beta"),
                None,
                SegmentState::Active,
            )])
            .unwrap();
        let snap_after_edit = store.load_dashboard_snapshot_anchored(anchor, anchor, true);
        let month_after = snap_after_edit.period_month.as_ref().unwrap();
        assert_eq!(month_after.active_secs, expected_month.active_secs + 1800);
        assert!(month_after.projects.iter().any(|p| p.name == "beta" && p.total_secs == 1800));
    }

    #[test]
    fn append_only_annotations_carve_afk_override_segments_invalidate_cache_and_redact_search() {
        let tmp = TempDirGuard::new("annotations");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let d1 = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let s1 = local_day_start_unix(d1);
        let s2 = local_day_start_unix(d2);

        // Raw collector logs: d1 has 30m Code + 60m Away + 30m WeChat; d2 has 30m Code
        let raw_away = ActivitySegment {
            v: 1,
            s: s1 + 37_800,
            e: s1 + 41_400,
            app: "__system__".into(),
            name: "System".into(),
            title: String::new(),
            proj: None,
            dom: None,
            src: None,
            cat: Some(Category::IdleAfk),
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Idle,
            path_id: None,
        };
        store
            .append_segments(&[
                make_seg(s1 + 36_000, s1 + 37_800, "Code.exe", Some("daydial")),
                raw_away,
                make_seg(s1 + 41_400, s1 + 43_200, "WeChat.exe", None),
                make_seg(s2 + 36_000, s2 + 37_800, "Code.exe", Some("daydial")),
            ])
            .unwrap();

        // Warm cache before annotations
        let snap0 = store.load_dashboard_snapshot_anchored(d2, d2, true);
        assert_eq!(snap0.period_week.as_ref().unwrap().active_secs, 5400);

        // 1. Append an OfflineActivity covering middle 30m of the 60m Away span on d1
        store
            .append_day_annotation(
                d1,
                &DayAnnotation::OfflineActivity {
                    v: 1,
                    id: "off-test-1".into(),
                    s: s1 + 38_400,
                    e: s1 + 40_200,
                    title: "客户架构评审会".into(),
                    category: Category::MediaMeeting,
                    category_id: Some("media_meeting".into()),
                    project: Some("daydial".into()),
                    note: Some("秘密客户合同预算".into()),
                    created_at: s1 + 40_500,
                },
            )
            .unwrap();

        // 2. Append a SegmentOverride turning the WeChat span into Engineering + adding a note
        store
            .append_day_annotation(
                d1,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: s1 + 41_400,
                    e: s1 + 43_200,
                    category: Some(Category::Engineering),
                    category_id: Some("engineering".into()),
                    project: None,
                    note: Some("线上故障排查沟通".into()),
                    updated_at: s1 + 43_500,
                },
            )
            .unwrap();

        // Raw event file MUST stay completely untouched (3 raw segments on d1)
        assert_eq!(store.read_day_segments(d1).unwrap().len(), 3);

        // Effective segments on d1: Code + 10m Away + 30m Offline + 20m Away + overridden WeChat
        let eff = store.read_day_segments_effective(d1).unwrap();
        assert_eq!(eff.len(), 5);
        assert!(eff.iter().any(|x| x.manual && x.title == "客户架构评审会"));
        let wc = eff.iter().find(|x| x.app == "WeChat.exe").unwrap();
        assert_eq!(wc.cat_id.as_deref(), Some("engineering"));
        assert_eq!(wc.note.as_deref(), Some("线上故障排查沟通"));

        // Cache invalidation: snapshot & load_range_summary reflect +1800s immediately!
        let snap1 = store.load_dashboard_snapshot_anchored(d2, d2, true);
        assert_eq!(snap1.period_week.as_ref().unwrap().active_secs, 7200);

        let rules_cfg = store.load_rules();
        let engine = RuleEngine::from_config(rules_cfg.clone());
        let range = store.load_range_summary(d1, d2, &engine, &CollectorConfig::default());
        assert_eq!(range.scope, PeriodScope::Custom);
        assert_eq!(range.active_secs, 7200);
        assert_eq!(range.days_count, 2);

        // Search finds offline activity by note AND strictly redacts in privacy mode
        let hits = search_history_in_range(&store, "故障排查", Some(d1), Some(d2), &rules_cfg, false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].note.as_deref(), Some("线上故障排查沟通"));

        let priv_hits =
            search_history_in_range(&store, "合同预算", Some(d1), Some(d2), &rules_cfg, true);
        assert_eq!(priv_hits.len(), 1);
        assert!(priv_hits[0].is_manual);
        let json = serde_json::to_string(&priv_hits).unwrap();
        assert!(!json.contains("合同预算"));
        assert!(!json.contains("客户架构评审会"));
        assert_eq!(priv_hits[0].note.as_deref(), Some("已脱敏备注"));

        let logged = eff.iter().find(|x| x.manual).unwrap();
        store.undo_offline(d1, logged.s, logged.e).unwrap();
        assert!(store.undo_offline(d1, logged.s, logged.e).is_err());
        assert_eq!(store.read_day_segments_effective(d1).unwrap().len(), 3);
        assert_eq!(store.read_day_segments(d1).unwrap().len(), 3);
        assert_eq!(store.load_dashboard_snapshot_anchored(d2, d2, true)
            .period_week.unwrap().active_secs, 5400);

        // purge_date removes annotation sidecar too
        store.purge_date(d1).unwrap();
        assert!(!store.dir().annotation_file_for(d1).exists());
    }

    #[test]
    fn purge_date_and_purge_app_clean_annotations_and_recent_away_span() {
        let tmp = TempDirGuard::new("purge_ann");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let d_only_ann = NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        let d_mix = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let s_only = local_day_start_unix(d_only_ann);
        let s_mix = local_day_start_unix(d_mix);

        // 1. Date with ONLY annotations (no events/ file) + live recent_away_span
        store
            .append_day_annotation(
                d_only_ann,
                &DayAnnotation::OfflineActivity {
                    v: 1,
                    id: "off-only-1".into(),
                    s: s_only + 36_000,
                    e: s_only + 37_800,
                    title: "纯离线评审".into(),
                    category: Category::MediaMeeting,
                    category_id: Some("media_meeting".into()),
                    project: None,
                    note: None,
                    created_at: s_only + 38_000,
                },
            )
            .unwrap();
        store
            .save_live_state(&LiveState {
                v: 1,
                pid: 99,
                updated_at: s_only + 39_000,
                date: "2026-11-28".into(),
                afk_state: AfkState::Active,
                tracking_paused: false,
                current_segment: None,
                recent_away_span: Some((s_only + 36_000, s_only + 37_800)),
                ..LiveState::default()
            })
            .unwrap();

        let removed_only = purge_date(&store, d_only_ann).unwrap();
        assert_eq!(removed_only, 1, "annotation-only day must report removed count");
        assert!(!store.dir().annotation_file_for(d_only_ann).exists());
        assert_eq!(store.load_live_state().unwrap().recent_away_span, None);

        // 2. purge_app cleans linked SegmentOverride notes & OfflineActivity cleanly
        store
            .append_segments(&[
                make_seg(s_mix + 36_000, s_mix + 39_600, "Code.exe", Some("daydial")),
                make_seg(s_mix + 39_600, s_mix + 41_400, "WeChat.exe", None),
            ])
            .unwrap();
        store
            .append_day_annotation(
                d_mix,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: s_mix + 36_000,
                    e: s_mix + 39_600,
                    category: None,
                    category_id: None,
                    project: None,
                    note: Some("keep-code-note".into()),
                    updated_at: s_mix + 39_700,
                },
            )
            .unwrap();
        store
            .append_day_annotation(
                d_mix,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: s_mix + 39_600,
                    e: s_mix + 41_400,
                    category: Some(Category::Engineering),
                    category_id: Some("engineering".into()),
                    project: None,
                    note: Some("secret-wechat-note".into()),
                    updated_at: s_mix + 41_500,
                },
            )
            .unwrap();
        store
            .append_day_annotation(
                d_mix,
                &DayAnnotation::OfflineActivity {
                    v: 1,
                    id: "off-mix-1".into(),
                    s: s_mix + 43_200,
                    e: s_mix + 45_000,
                    title: "线下白板".into(),
                    category: Category::DesignWriting,
                    category_id: Some("design_writing".into()),
                    project: Some("daydial".into()),
                    note: None,
                    created_at: s_mix + 45_100,
                },
            )
            .unwrap();
        store
            .append_day_annotation(
                d_mix,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: s_mix + 43_200,
                    e: s_mix + 45_000,
                    category: None,
                    category_id: None,
                    project: None,
                    note: Some("offline-followup-note".into()),
                    updated_at: s_mix + 45_200,
                },
            )
            .unwrap();

        // Purging WeChat.exe removes its raw segment AND its SegmentOverride note, preserving Code + offline
        let (f_wc, n_wc) = purge_app(&store, "WeChat.exe").unwrap();
        assert_eq!(f_wc, 1);
        assert_eq!(n_wc, 2); // 1 raw segment + 1 SegmentOverride
        let anns_after_wc = store.read_day_annotations(d_mix).unwrap();
        let anns_json = serde_json::to_string(&anns_after_wc).unwrap();
        assert!(!anns_json.contains("secret-wechat-note"));
        assert!(anns_json.contains("keep-code-note"));
        assert!(anns_json.contains("off-mix-1"));

        // Purging __offline__ removes OfflineActivity AND its attached SegmentOverride note
        let (f_off, n_off) = purge_app(&store, OFFLINE_APP_EXE).unwrap();
        assert_eq!(f_off, 1);
        assert_eq!(n_off, 2); // 1 OfflineActivity + 1 attached SegmentOverride
        let anns_after_off = store.read_day_annotations(d_mix).unwrap();
        assert_eq!(anns_after_off.len(), 1);
        let anns_json2 = serde_json::to_string(&anns_after_off).unwrap();
        assert!(anns_json2.contains("keep-code-note"));
        assert!(!anns_json2.contains("offline-followup-note"));
    }

    #[test]
    fn crash_between_midnight_appends_recovers_only_missing_piece() {
        let tmp = TempDirGuard::new("partial-midnight");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let day = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let t = local_day_start_unix(day);
        let seg = make_seg(t - 60, t + 120, "Code.exe", None);
        let mut first = seg.clone();
        first.e = t;
        store.append_segments(&[first]).unwrap();
        store.save_live_state(&LiveState {
            date: format_ymd(day), current_segment: Some(seg), ..Default::default()
        }).unwrap();
        assert!(store.salvage_live_state().unwrap().is_some());
        assert!(store.salvage_live_state().unwrap().is_none());
        assert_eq!(store.read_day_segments(day - Duration::days(1)).unwrap().len(), 1);
        assert_eq!(store.read_day_segments(day).unwrap()[0].duration_secs(), 120);
    }

    #[test]
    fn salvage_live_state_dedupes_cross_midnight_segment_and_clears_stale_live() {
        let dir = TempDirGuard::new("salvage_cross_midnight");
        let store = DataStore::new(DataDir::resolve(Some(dir.path()), false));
        store.ensure_dirs().unwrap();

        let d1 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let d2_mid = local_day_start_unix(d2);

        // Segment started 5 minutes before local midnight (on d1) and ran into d2
        let cross_seg = make_seg(d2_mid - 300, d2_mid + 300, "Code.exe", Some("daydial"));

        // Already persisted across d1 & d2 before shutdown, while live_state.json kept stale d2 date
        store.append_segments(std::slice::from_ref(&cross_seg)).unwrap();
        assert_eq!(store.read_day_segments(d1).unwrap().len(), 1);
        assert_eq!(store.read_day_segments(d2).unwrap().len(), 1);

        let live = LiveState {
            date: "2026-12-11".into(),
            current_segment: Some(cross_seg),
            ..LiveState::default()
        };
        store.save_live_state(&live).unwrap();

        // Must recognize d1 already contains `seg.s`, avoid duplicating, and clear stale `current_segment`
        assert_eq!(store.salvage_live_state().unwrap(), None);
        assert_eq!(store.read_day_segments(d1).unwrap().len(), 1);
        assert_eq!(store.read_day_segments(d2).unwrap().len(), 1);
        assert!(store.load_live_state().unwrap().current_segment.is_none());
    }

    #[test]
    fn daily_cache_invalidates_when_deep_focus_thresholds_change() {
        let dir = TempDirGuard::new("cache_deep_thresholds");
        let store = DataStore::new(DataDir::resolve(Some(dir.path()), false));
        store.ensure_dirs().unwrap();

        let d1 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let anchor = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let s1 = local_day_start_unix(d1) + 36_000;
        // 20m continuous Code.exe: below default 25m (1500s), above custom 15m (900s)
        let seg = make_seg(s1, s1 + 1_200, "Code.exe", Some("daydial"));
        store.append_segments(&[seg]).unwrap();

        let engine = RuleEngine::with_builtins();
        let default_cfg = CollectorConfig::default();
        let c1 = store.refresh_daily_cache(anchor, 7, &engine, &default_cfg);
        assert_eq!(c1.rules_hash, engine.rules_hash(), "default thresholds preserve legacy rules_hash key");
        assert_eq!(c1.days["2026-12-10"].deep_focus_secs, 0);

        let mut custom_cfg = CollectorConfig::default();
        custom_cfg.deep_focus_min_secs = 900;
        let c2 = store.refresh_daily_cache(anchor, 7, &engine, &custom_cfg);
        assert_ne!(c2.rules_hash, c1.rules_hash);
        assert_eq!(c2.days["2026-12-10"].deep_focus_secs, 1_200);

        let period = store.load_period_summary(
            PeriodScope::Week,
            anchor,
            anchor,
            &engine,
            &custom_cfg,
            None,
        );
        assert_eq!(period.deep_focus_secs, 1_200);

        custom_cfg.deep_focus_grace_secs = 180;
        let c3 = store.refresh_daily_cache(anchor, 7, &engine, &custom_cfg);
        assert_ne!(c3.rules_hash, c2.rules_hash);
    }

    #[test]
    fn salvage_live_state_avoids_overlapping_duplicate_and_clips_partial_tail() {
        let dir = TempDirGuard::new("salvage_overlap_dedupe");
        let store = DataStore::open(DataDir::resolve(Some(dir.path()), false));
        let day = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let d0 = local_day_start_unix(day);

        // Already committed [10:00, 10:30]
        let committed = make_seg(d0 + 36_000, d0 + 37_800, "Code.exe", Some("daydial"));
        store.append_segments(&[committed]).unwrap();

        // 1. Completely covered checkpoint [10:10, 10:30] (earlier committed start < live start)
        let covered = make_seg(d0 + 36_600, d0 + 37_800, "Code.exe", Some("daydial"));
        store
            .save_live_state(&LiveState {
                date: format_ymd(day),
                current_segment: Some(covered),
                ..LiveState::default()
            })
            .unwrap();
        assert_eq!(store.salvage_live_state().unwrap(), None);
        assert_eq!(store.read_day_segments(day).unwrap().len(), 1);
        assert!(store.load_live_state().unwrap().current_segment.is_none());

        // 2. Partially overlapping checkpoint [10:20, 10:45] -> recover only [10:30, 10:45]
        let partial = make_seg(d0 + 37_200, d0 + 38_700, "Code.exe", Some("daydial"));
        store
            .save_live_state(&LiveState {
                date: format_ymd(day),
                current_segment: Some(partial),
                ..LiveState::default()
            })
            .unwrap();
        assert!(store.salvage_live_state().unwrap().is_some());
        let segs = store.read_day_segments(day).unwrap();
        assert_eq!(segs.len(), 2);
        assert_eq!((segs[1].s, segs[1].e), (d0 + 37_800, d0 + 38_700));
    }

    #[test]
    fn purge_date_and_before_handle_live_only_and_cross_midnight_checkpoints() {
        let dir = TempDirGuard::new("purge_live_only");
        let store = DataStore::open(DataDir::resolve(Some(dir.path()), false));
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let d2_mid = local_day_start_unix(d2);

        // Live-only checkpoint crossing midnight (d1 23:50 .. d2 00:10), with zero JSONL files
        let cross = make_seg(d2_mid - 600, d2_mid + 600, "Code.exe", Some("daydial"));
        store
            .save_live_state(&LiveState {
                date: format_ymd(d2),
                current_segment: Some(cross),
                today_active_secs: 600,
                ..LiveState::default()
            })
            .unwrap();

        // Purging d1 must clip the d1 portion from live_state while keeping d2 intact
        let removed_d1 = purge_date(&store, d1).unwrap();
        assert_eq!(removed_d1, 1);
        let live_after_d1 = store.load_live_state().unwrap();
        let kept = live_after_d1.current_segment.expect("d2 portion kept");
        assert_eq!((kept.s, kept.e), (d2_mid, d2_mid + 600));

        // Live-only old record on d1 (no JSONL file): purge_before_date(d2) must report 1 day cleared
        store
            .save_live_state(&LiveState {
                date: format_ymd(d1),
                current_segment: Some(make_seg(d2_mid - 600, d2_mid - 120, "Code.exe", None)),
                today_active_secs: 480,
                ..LiveState::default()
            })
            .unwrap();
        assert_eq!(purge_before_date(&store, d2).unwrap(), 1);
        let cleared = store.load_live_state().unwrap();
        assert!(cleared.current_segment.is_none());
        assert_eq!(cleared.today_active_secs, 0);
        // Second call is a clean no-op (0 affected days)
        assert_eq!(purge_before_date(&store, d2).unwrap(), 0);
    }

    #[test]
    fn undo_offline_protects_newer_overlapping_entries_and_purge_preserves_restored_app_notes() {
        let dir = TempDirGuard::new("undo_nested_offline");
        let store = DataStore::open(DataDir::resolve(Some(dir.path()), false));
        let day = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(day);

        // Underlying Code.exe segment [10:00, 11:00]
        store
            .append_segments(&[make_seg(d0 + 36_000, d0 + 39_600, "Code.exe", Some("daydial"))])
            .unwrap();

        // Invalid e <= s undo must fail with InvalidInput
        assert_eq!(
            store.undo_offline(day, d0 + 36_000, d0 + 36_000).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );

        // O1 [10:00, 11:00] + nested newer O2 [10:20, 10:40] + note on O2
        store
            .append_day_annotation(
                day,
                &DayAnnotation::OfflineActivity {
                    v: 1,
                    id: "off-outer".into(),
                    s: d0 + 36_000,
                    e: d0 + 39_600,
                    title: "Outer".into(),
                    category: Category::MediaMeeting,
                    category_id: Some("media_meeting".into()),
                    project: None,
                    note: None,
                    created_at: d0 + 39_601,
                },
            )
            .unwrap();
        store
            .append_day_annotation(
                day,
                &DayAnnotation::OfflineActivity {
                    v: 1,
                    id: "off-inner".into(),
                    s: d0 + 37_200,
                    e: d0 + 38_400,
                    title: "Inner".into(),
                    category: Category::DesignWriting,
                    category_id: Some("design_writing".into()),
                    project: None,
                    note: None,
                    created_at: d0 + 39_602,
                },
            )
            .unwrap();
        store
            .append_day_annotation(
                day,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: d0 + 37_200,
                    e: d0 + 38_400,
                    category: None,
                    category_id: None,
                    project: None,
                    note: Some("inner-note".into()),
                    updated_at: d0 + 39_603,
                },
            )
            .unwrap();

        // Stale undo targeting full O1 span must be rejected because O2 overlaps it
        assert_eq!(
            store.undo_offline(day, d0 + 36_000, d0 + 39_600).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        // Even if a legacy journal contains UndoOffline for off-outer spanning [10:00, 11:00],
        // resolve_offline_undos must preserve newer O2 and its note untouched.
        let mut legacy = store.read_day_annotations(day).unwrap();
        legacy.push(DayAnnotation::UndoOffline {
            v: 1,
            s: d0 + 36_000,
            e: d0 + 39_600,
            id: "off-outer".into(),
        });
        let resolved = resolve_offline_undos(&legacy);
        let eff = apply_day_annotations(store.read_day_segments(day).unwrap(), &resolved);
        let inner = eff.iter().find(|s| s.title == "Inner").expect("newer O2 preserved");
        assert_eq!((inner.s, inner.e), (d0 + 37_200, d0 + 38_400));
        assert_eq!(inner.note.as_deref(), Some("inner-note"));

        // Separate day: undo O1, add note to restored Code.exe, then purge __offline__ -> Code note survives
        let day2 = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let d2 = local_day_start_unix(day2);
        store
            .append_segments(&[make_seg(d2 + 36_000, d2 + 39_600, "Code.exe", Some("daydial"))])
            .unwrap();
        store
            .append_day_annotation(
                day2,
                &DayAnnotation::OfflineActivity {
                    v: 1,
                    id: "off-temp".into(),
                    s: d2 + 36_000,
                    e: d2 + 39_600,
                    title: "Mistake".into(),
                    category: Category::MediaMeeting,
                    category_id: Some("media_meeting".into()),
                    project: None,
                    note: None,
                    created_at: d2 + 39_601,
                },
            )
            .unwrap();
        store.undo_offline(day2, d2 + 36_000, d2 + 39_600).unwrap();
        store
            .append_day_annotation(
                day2,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: d2 + 36_000,
                    e: d2 + 39_600,
                    category: None,
                    category_id: None,
                    project: None,
                    note: Some("real-code-note".into()),
                    updated_at: d2 + 39_602,
                },
            )
            .unwrap();
        purge_app(&store, OFFLINE_APP_EXE).unwrap();
        let after_segs = store.read_day_segments_effective(day2).unwrap();
        assert_eq!(after_segs.len(), 1);
        assert_eq!(after_segs[0].note.as_deref(), Some("real-code-note"));
    }

    #[test]
    fn daemon_runtime_focus_sessions_and_edit_offline_roundtrip() {
        let tmp = TempDirGuard::new("runtime_focus_edit");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let date = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(date);

        // 1. DaemonRuntimeState atomic roundtrip + snapshot attachment
        assert!(store.load_daemon_runtime().is_none());
        let rt = DaemonRuntimeState {
            pid: 9001,
            updated_at: d0 + 40_000,
            timer_phase: crate::model::FocusTimerPhase::Paused,
            timer_ends_at_unix: None,
            timer_remaining_secs: 900,
            timer_total_secs: 1500,
            timer_distractions: 1,
            hotkey_warning: Some("Ctrl+Alt+F 已被其他程序占用".into()),
        };
        store.save_daemon_runtime(&rt).unwrap();
        assert_eq!(store.load_daemon_runtime(), Some(rt.clone()));

        // 2. FocusSession persists & is excluded from active_secs (zero double-counting) and survives purge_app
        store
            .append_segments(&[make_seg(d0 + 36_000, d0 + 39_600, "Code.exe", Some("daydial"))])
            .unwrap();
        store
            .append_focus_session(
                date,
                &FocusSessionRecord {
                    id: "fs-round-1".into(),
                    start_unix: d0 + 36_000,
                    end_unix: d0 + 37_500,
                    planned_secs: 1500,
                    actual_secs: 1500,
                    distractions: 0,
                    completed: true,
                    project: Some("daydial".into()),
                },
            )
            .unwrap();

        let snap = store.load_dashboard_snapshot_anchored(date, date, true);
        assert_eq!(snap.daemon_runtime, Some(rt));
        assert_eq!(snap.day.active_secs, 3600);
        assert_eq!(snap.day.focus_sessions.completed_rounds, 1);
        assert_eq!(snap.day.focus_sessions.total_planned_secs, 1500);

        // Purging Code.exe must NOT delete FocusSession records
        purge_app(&store, "Code.exe").unwrap();
        let remaining_anns = store.read_day_annotations(date).unwrap();
        assert_eq!(extract_focus_sessions(&remaining_anns).completed_rounds, 1);

        // 3. Offline activity creation & non-destructive edit_offline
        store
            .append_day_annotation(
                date,
                &DayAnnotation::OfflineActivity {
                    v: 1,
                    id: "off-1".into(),
                    s: d0 + 50_400,
                    e: d0 + 52_200,
                    title: "Initial Standup".into(),
                    category: Category::MediaMeeting,
                    category_id: Some("media_meeting".into()),
                    project: Some("daydial".into()),
                    note: Some("old note".into()),
                    created_at: d0 + 52_201,
                },
            )
            .unwrap();

        // Edit offline activity: move & extend span + update title/category/note
        let edited = store
            .edit_offline(
                date,
                d0 + 50_400,
                d0 + 52_200,
                DayAnnotation::OfflineActivity {
                    v: 1,
                    id: "off-1-v2".into(),
                    s: d0 + 54_000,
                    e: d0 + 56_700, // moved & extended to 45m
                    title: "Updated Architecture Review".into(),
                    category: Category::DesignWriting,
                    category_id: Some("design_writing".into()),
                    project: Some("daydial".into()),
                    note: Some("updated note".into()),
                    created_at: d0 + 56_800,
                },
            )
            .unwrap();
        assert!(edited);

        // Editing the old moved-away span a second time returns Ok(false)
        let edited_again = store
            .edit_offline(
                date,
                d0 + 50_400,
                d0 + 52_200,
                DayAnnotation::OfflineActivity {
                    v: 1,
                    id: "off-1-v3".into(),
                    s: d0 + 50_400,
                    e: d0 + 52_200,
                    title: "Stale".into(),
                    category: Category::DesignWriting,
                    category_id: None,
                    project: None,
                    note: None,
                    created_at: d0 + 56_900,
                },
            )
            .unwrap();
        assert!(!edited_again);

        let eff = store.read_day_segments_effective(date).unwrap();
        let manual: Vec<_> = eff.iter().filter(|s| s.manual).collect();
        assert_eq!(manual.len(), 1);
        assert_eq!((manual[0].s, manual[0].e), (d0 + 54_000, d0 + 56_700));
        assert_eq!(manual[0].title, "Updated Architecture Review");
        assert_eq!(manual[0].duration_secs(), 2700);
        assert_eq!(manual[0].cat, Some(Category::DesignWriting));
        assert_eq!(manual[0].note.as_deref(), Some("updated note"));
    }

    #[test]
    fn edit_offline_inherits_effective_note_when_none_and_clears_on_empty() {
        let tmp = TempDirGuard::new("edit_offline_note");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let date = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(date);
        let offline = |id: &str, s: i64, e: i64, title: &str, note: Option<&str>| {
            DayAnnotation::OfflineActivity {
                v: 1,
                id: id.into(),
                s,
                e,
                title: title.into(),
                category: Category::MediaMeeting,
                category_id: Some("media_meeting".into()),
                project: None,
                note: note.map(Into::into),
                created_at: e + 1,
            }
        };
        let manual_note = |store: &DataStore| {
            store
                .read_day_segments_effective(date)
                .unwrap()
                .into_iter()
                .find(|s| s.manual)
                .and_then(|s| s.note)
        };

        // 1. Original OfflineActivity.note survives an edit that sends `note: None`
        store
            .append_day_annotation(date, &offline("a", d0 + 36_000, d0 + 37_800, "Call", Some("agenda")))
            .unwrap();
        assert!(store
            .edit_offline(date, d0 + 36_000, d0 + 37_800, offline("a2", d0 + 36_000, d0 + 38_700, "Call v2", None))
            .unwrap());
        assert_eq!(manual_note(&store).as_deref(), Some("agenda"));

        // 2. A later SegmentOverride note on the span wins over the original note
        store
            .append_day_annotation(
                date,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: d0 + 36_000,
                    e: d0 + 38_700,
                    category: None,
                    category_id: None,
                    project: None,
                    note: Some("follow-up decided".into()),
                    updated_at: d0 + 38_800,
                },
            )
            .unwrap();
        assert!(store
            .edit_offline(date, d0 + 36_000, d0 + 38_700, offline("a3", d0 + 39_600, d0 + 41_400, "Call v3", None))
            .unwrap());
        assert_eq!(manual_note(&store).as_deref(), Some("follow-up decided"));

        // 3. Explicit `Some("")` clears the note
        assert!(store
            .edit_offline(date, d0 + 39_600, d0 + 41_400, offline("a4", d0 + 39_600, d0 + 41_400, "Call v4", Some("")))
            .unwrap());
        assert_eq!(manual_note(&store), None);

        // 4. If a SegmentOverride explicitly cleared an earlier note (`Some("")`),
        //    a subsequent edit with `note: None` must NOT resurrect the deleted note.
        store
            .append_day_annotation(date, &offline("b", d0 + 43_200, d0 + 45_000, "Review", Some("draft note")))
            .unwrap();
        store
            .append_day_annotation(
                date,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: d0 + 43_200,
                    e: d0 + 45_000,
                    category: None,
                    category_id: None,
                    project: None,
                    note: Some(String::new()),
                    updated_at: d0 + 45_100,
                },
            )
            .unwrap();
        assert!(store
            .edit_offline(date, d0 + 43_200, d0 + 45_000, offline("b2", d0 + 43_200, d0 + 45_900, "Review v2", None))
            .unwrap());
        let b2_note = store
            .read_day_segments_effective(date)
            .unwrap()
            .into_iter()
            .find(|s| s.manual && s.title == "Review v2")
            .and_then(|s| s.note);
        assert_eq!(b2_note, None);
    }

    #[test]
    fn project_dossier_purge_preview_recorded_apps_and_prev_deep_comparisons() {
        let tmp = TempDirGuard::new("dossier_preview");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let engine = RuleEngine::with_builtins();
        let cfg = CollectorConfig::default();

        let d1 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let d3 = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();

        let t1 = local_day_start_unix(d1);
        let t2 = local_day_start_unix(d2);
        let t3 = local_day_start_unix(d3);

        // Day 1: 30m deep on daydial (Code.exe) + 15m WeChat
        store
            .append_segments(&[
                make_seg(t1 + 36_000, t1 + 37_800, "Code.exe", Some("daydial")),
                make_seg(t1 + 40_000, t1 + 40_900, "WeChat.exe", None),
            ])
            .unwrap();
        // Day 2: 40m deep on daydial (Code.exe)
        store
            .append_segments(&[make_seg(t2 + 36_000, t2 + 38_400, "Code.exe", Some("daydial"))])
            .unwrap();
        // Day 3: 50m deep on daydial (Code.exe + Terminal) + a project note
        store
            .append_segments(&[
                make_seg(t3 + 36_000, t3 + 38_400, "Code.exe", Some("daydial")),
                make_seg(t3 + 38_400, t3 + 39_000, "WindowsTerminal.exe", Some("daydial")),
            ])
            .unwrap();
        store
            .append_day_annotation(
                d3,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: t3 + 36_000,
                    e: t3 + 38_400,
                    category: None,
                    category_id: None,
                    project: None,
                    note: Some("Shipped Wave 1 core ABI".into()),
                    updated_at: t3 + 39_100,
                },
            )
            .unwrap();

        // Snapshot fills prev_day_deep_secs (2400s from d2)
        let snap = store.load_dashboard_snapshot_anchored(d3, d3, true);
        assert_eq!(snap.day.prev_day_deep_secs, Some(2400));
        assert_eq!(snap.day.deep_focus_secs, 3000);

        // Multi-day ProjectDossier over 7 days
        let dossier = store.load_project_dossier("daydial", d3, 7, &engine, &cfg);
        assert_eq!(dossier.project_name, "daydial");
        assert_eq!(dossier.window_days, 7);
        assert_eq!(dossier.daily_series.len(), 7);
        assert_eq!(dossier.active_days, 3);
        assert_eq!(dossier.total_secs, 1800 + 2400 + 3000);
        assert_eq!(dossier.deep_secs, 1800 + 2400 + 3000);
        assert_eq!(dossier.apps.len(), 2);
        assert_eq!(dossier.apps[0].app_exe, "Code.exe");
        assert_eq!(dossier.recent_notes.len(), 1);
        assert_eq!(dossier.recent_notes[0].note, "Shipped Wave 1 core ABI");

        // Purge previews are strictly read-only and accurate
        let app_prev = preview_purge_app(&store, "WeChat.exe");
        assert_eq!(app_prev.files, 1);
        assert_eq!(app_prev.segments, 1);
        assert_eq!(app_prev.total_secs, 900);

        let ret_prev = preview_purge_before_date(&store, d2);
        assert_eq!(ret_prev.files, 1);
        assert_eq!(ret_prev.segments, 2);
        assert_eq!(ret_prev.total_secs, 1800 + 900);
        assert_eq!(preview_purge_before_days(&store, 0), PurgePreview::default());

        // Recorded apps sorted descending
        let apps = list_recorded_apps(&store, 10);
        assert_eq!(apps[0].0, "Code.exe");
        assert_eq!(apps[0].2, 1800 + 2400 + 2400);

        // Effective range segments spans all 3 days
        let range_segs = store.load_effective_range_segments(d1, d3);
        assert_eq!(range_segs.len(), 5);
    }

    #[test]
    fn path_dict_dual_view_cache_invalidation_and_purge_orphan_pruning() {
        use crate::model::MatchRule;

        let tmp = TempDirGuard::new("path-dict-lifecycle");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let cfg = CollectorConfig::default();

        let d1 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let t1 = local_day_start_unix(d1);
        let t2 = local_day_start_unix(d2);

        // 1. `record_app_path_entry` creates `cache/app_path_dict.json` with non-zero salt & epoch 1;
        //    repeated recording of same `(exe, path)` performs zero rewrite.
        let (pid_work, entry_work) = store
            .record_app_path_entry("python.exe", r"D:\Work\venv\Scripts\python.exe")
            .unwrap()
            .expect("recorded python work venv");
        let dict1 = store.load_app_path_dict();
        assert_ne!(dict1.salt, [0, 0]);
        assert_eq!(dict1.epoch, 1);
        assert_eq!(entry_work.exe, "python.exe");

        let (pid_work_again, _) = store
            .record_app_path_entry("PYTHON.EXE", "d:/work/venv/scripts/python.exe")
            .unwrap()
            .unwrap();
        assert_eq!(pid_work_again, pid_work);
        assert_eq!(store.load_app_path_dict().epoch, 1, "idempotent repeat must not bump epoch");

        // 2. Cache key stays unchanged when `!has_path_selectors()`, and invalidates automatically
        //    when `has_path_selectors()` is true and a second `python.exe` path flips Choice 2A
        //    unambiguous fallback to ambiguous!
        let plain_rules = default_rules_config();
        let plain_eng1 = store.build_rule_engine(plain_rules.clone());
        let plain_key1 = effective_cache_rules_key(&plain_eng1, &cfg).into_owned();

        let mut path_rules = default_rules_config();
        path_rules.rules.push(MatchRule {
            id: "r-py-work".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_app: vec!["python.exe".into()],
            match_path: vec![r"D:\Work".into()],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("WorkML".into()),
            ..MatchRule::default()
        });
        store.save_rules(&path_rules).unwrap();

        // Seed legacy segment (`path_id: None`) on d1 and warm DailyCache while python.exe is unambiguous (1 path)
        let legacy_py_seg = ActivitySegment {
            path_id: None,
            ..make_seg(t1 + 36_000, t1 + 37_800, "python.exe", None)
        };
        store.append_segments(&[legacy_py_seg]).unwrap();
        let eng_before = store.load_rule_engine();
        let key_before = effective_cache_rules_key(&eng_before, &cfg).into_owned();
        let snap_unambiguous = store.load_dashboard_snapshot_anchored(d1, d2, false);
        assert_eq!(
            snap_unambiguous
                .day
                .projects
                .first()
                .map(|p| p.name.as_str()),
            Some("WorkML"),
            "Choice 2A: unambiguous 1-path python.exe must attribute legacy segment"
        );

        // Now record a SECOND python.exe path + a SecretTool.exe on d2!
        let (pid_side, _) = store
            .record_app_path_entry("python.exe", r"D:\Side\venv\Scripts\python.exe")
            .unwrap()
            .unwrap();
        let (pid_secret, _) = store
            .record_app_path_entry("SecretTool.exe", r"D:\Secret\SecretTool.exe")
            .unwrap()
            .unwrap();
        assert_ne!(pid_side, pid_work);

        let plain_eng2 = store.build_rule_engine(plain_rules);
        assert_eq!(
            effective_cache_rules_key(&plain_eng2, &cfg).as_ref(),
            plain_key1,
            "rules without path selectors must NOT churn DailyCache when app_path_dict grows"
        );
        let eng_after = store.load_rule_engine();
        let key_after = effective_cache_rules_key(&eng_after, &cfg).into_owned();
        assert_ne!(
            key_before, key_after,
            "path-selector rules must invalidate DailyCache when epoch / unambiguous map changes"
        );
        let snap_ambiguous = store.load_dashboard_snapshot_anchored(d1, d2, false);
        assert!(
            snap_ambiguous.day.projects.is_empty(),
            "Choice 2A: second python.exe path must invalidate cached WorkML attribution on legacy segment"
        );

        // 3. Replace d1 with explicit `Some(pid_work)` and add d2 with `Some(pid_side)` + `Some(pid_secret)`,
        //    then verify `purge_app`, `purge_date`, and `purge_before_date` prune orphan path entries!
        purge_date(&store, d1).unwrap();
        let mut s_d1 = make_seg(t1 + 38_000, t1 + 39_800, "python.exe", None);
        s_d1.path_id = Some(pid_work);
        let mut s_d2_py = make_seg(t2 + 36_000, t2 + 37_800, "python.exe", None);
        s_d2_py.path_id = Some(pid_side);
        let mut s_d2_sec = make_seg(t2 + 38_000, t2 + 39_000, "SecretTool.exe", None);
        s_d2_sec.path_id = Some(pid_secret);

        // Re-record paths (since d1 purge pruned unreferenced paths!) and append explicit-pid segments
        let (pid_work, _) = store
            .record_app_path_entry("python.exe", r"D:\Work\venv\Scripts\python.exe")
            .unwrap()
            .unwrap();
        let (pid_side, _) = store
            .record_app_path_entry("python.exe", r"D:\Side\venv\Scripts\python.exe")
            .unwrap()
            .unwrap();
        let (pid_secret, _) = store
            .record_app_path_entry("SecretTool.exe", r"D:\Secret\SecretTool.exe")
            .unwrap()
            .unwrap();
        s_d1.path_id = Some(pid_work);
        s_d2_py.path_id = Some(pid_side);
        s_d2_sec.path_id = Some(pid_secret);
        store.append_segments(&[s_d1, s_d2_py, s_d2_sec]).unwrap();

        // 3a. `purge_app("SecretTool.exe")` removes `SecretTool.exe` from BOTH `app_paths.json` and `app_path_dict.json`!
        let epoch_pre_app = store.load_app_path_dict().epoch;
        purge_app(&store, "SecretTool.exe").unwrap();
        let dict_after_app = store.load_app_path_dict();
        assert!(!dict_after_app.entries.contains_key(&pid_secret));
        assert!(dict_after_app.epoch > epoch_pre_app);
        assert!(!store.load_app_paths().contains_key("secrettool.exe"));

        // 3b. `purge_date(d2)` prunes `pid_side` (`D:\Side\...`) while retaining `pid_work` (`D:\Work\...`)
        //     and refreshes `app_paths.json` so `D:\Side` never lingers!
        let epoch_pre_d2 = dict_after_app.epoch;
        purge_date(&store, d2).unwrap();
        let dict_after_d2 = store.load_app_path_dict();
        assert!(dict_after_d2.entries.contains_key(&pid_work));
        assert!(
            !dict_after_d2.entries.contains_key(&pid_side),
            "purge_date must prune unreferenced PathId for multi-venv exe"
        );
        assert!(dict_after_d2.epoch > epoch_pre_d2);
        assert_eq!(
            store.load_app_paths().get("python.exe").map(String::as_str),
            Some(r"D:\Work\venv\Scripts\python.exe")
        );

        // 3c. `purge_before_date(d2)` prunes `d1`, removing the last `python.exe` path too!
        purge_before_date(&store, d2).unwrap();
        assert!(store.load_app_path_dict().entries.is_empty());
        assert!(store.load_app_paths().is_empty());
    }

    #[test]
    fn fast_snapshot_validates_prev_day_cache_meta_and_shared_builders_work() {
        let tmp = TempDirGuard::new("fast-prev-cache-meta");
        let store = DataStore::open(DataDir::resolve(Some(tmp.path()), false));
        let today = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        let yest = today - Duration::days(1);
        let t0 = local_day_start_unix(today);
        let y0 = local_day_start_unix(yest);

        store
            .append_segments(&[
                make_seg(y0 + 36_000, y0 + 39_600, "Code.exe", Some("daydial")), // 1h yesterday
                make_seg(t0 + 36_000, t0 + 43_200, "Code.exe", Some("daydial")), // 2h today
            ])
            .unwrap();

        // Warm cache via `include_rhythm = true`
        let snap1 = store.load_dashboard_snapshot_anchored(today, today, true);
        assert_eq!(snap1.day.prev_day_delta_secs, Some(3600));
        assert_eq!(snap1.day.prev_day_deep_secs, Some(3600));

        // Append another 1h to yesterday AFTER cache was written, then load with `include_rhythm = false`
        store
            .append_segments(&[make_seg(y0 + 39_600, y0 + 43_200, "Code.exe", Some("daydial"))])
            .unwrap();
        let snap2 = store.load_dashboard_snapshot_anchored(today, today, false);
        assert_eq!(
            snap2.day.prev_day_delta_secs,
            Some(0),
            "include_rhythm=false must detect modified yesterday file instead of serving stale cache"
        );
        assert_eq!(snap2.day.prev_day_deep_secs, Some(7200));

        // `build_rule_engine_from_snapshot` & `try_load_effective_range_segments` match store output
        let engine_from_snap = build_rule_engine_from_snapshot(&snap2, snap2.rules.clone());
        let range_segs = store
            .try_load_effective_range_segments(yest, today, &engine_from_snap, None)
            .unwrap();
        assert_eq!(range_segs.len(), 3);
        assert!(crate::model::is_default_ignored_app("DAYDIAL.EXE"));
        assert!(crate::model::is_default_ignored_app("trace.exe"));
        assert!(!crate::model::is_default_ignored_app("Code.exe"));
    }
}
