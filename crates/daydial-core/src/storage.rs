//! Data directory resolution, shared append-only JSONL event log,
//! atomic JSON persistence (`config.json`, `rules.json`, `live_state.json`),
//! crash-salvage recovery, and `(file_len, mtime_secs, rules_hash)` daily summary cache.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration as StdDuration, UNIX_EPOCH};

use chrono::{Duration, Local, NaiveDate};
use memchr::memchr_iter;

use crate::analytics::{
    analyze_day, compute_period_summary_from_lookup, compute_range_summary_from_lookup,
    compute_rhythm_summary, effective_browser_domain, format_ymd, friendly_app_with_site,
    period_date_range, period_detail_from_day, summarize_for_cache_inner, DayPeriodView, YmdBuf,
};
use crate::merger::{local_date_of_unix, next_local_midnight_unix, split_at_local_midnight};
use crate::model::{
    ActivitySegment, AppConfig, Category, CollectorConfig, DailyCache, DashboardSnapshot,
    DayAnnotation, DaySummary, LanguageMode, LiveState, PeriodScope, PeriodSummary, RulesConfig,
    SearchHit, SegmentState, OFFLINE_APP_EXE,
};
use crate::privacy::Redactor;
use crate::rules::{
    contains_ascii_ci_prelowered, default_rules_config, ensure_builtin_categories, RuleEngine,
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

/// Effective cache key combining `rules.rules_hash()` with deep-focus threshold settings.
/// Keeps the exact legacy `rules_hash()` string for default thresholds (1500s / 90s) so
/// existing on-disk `daily_summaries.json` caches remain warm across upgrades.
fn effective_cache_rules_key<'a>(rules: &'a RuleEngine, cfg: &CollectorConfig) -> Cow<'a, str> {
    let base = rules.rules_hash();
    if cfg.deep_focus_min_secs == 1500 && cfg.deep_focus_grace_secs == 90 {
        Cow::Borrowed(base)
    } else {
        Cow::Owned(format!(
            "{base}:df{}:gr{}",
            cfg.deep_focus_min_secs, cfg.deep_focus_grace_secs
        ))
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

    pub fn cache_path(&self) -> PathBuf {
        self.root.join("cache").join("daily_summaries.json")
    }

    pub fn app_paths_cache_path(&self) -> PathBuf {
        self.root.join("cache").join("app_paths.json")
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
            let _ = self.save_live_state(&live);
            return Ok(None);
        }

        // `append_segments` writes `seg`'s first piece into `local_date_of_unix(seg.s)`.
        // Check that day (and `live.date` if different after a midnight rollover) so an
        // already-persisted cross-midnight segment is never duplicated on restart.
        let primary_date = local_date_of_unix(seg.s);
        let existing_primary = self.read_day_segments(primary_date)?;
        let mut already_persisted = existing_primary
            .iter()
            .map(|s| s.s)
            .max()
            .is_some_and(|last_s| seg.s <= last_s);

        if !already_persisted {
            let live_date = parse_ymd_ascii(&live.date)
                .or_else(|| NaiveDate::parse_from_str(&live.date, "%Y-%m-%d").ok());
            if let Some(d) = live_date.filter(|&d| d != primary_date) {
                let existing_live = self.read_day_segments(d)?;
                already_persisted = existing_live
                    .iter()
                    .map(|s| s.s)
                    .max()
                    .is_some_and(|last_s| seg.s <= last_s);
            }
        }

        if already_persisted {
            live.current_segment = None;
            let _ = self.save_live_state(&live);
            return Ok(None);
        }

        self.append_segments(std::slice::from_ref(&seg))?;
        live.current_segment = None;
        let _ = self.save_live_state(&live);
        Ok(Some(seg))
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

    fn append_raw_bytes_to_day(&self, date: NaiveDate, bytes: &[u8]) -> io::Result<()> {
        let path = self.dir.event_file_for(date);
        let mut file = match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(self.dir.events_dir())?;
                OpenOptions::new().create(true).append(true).open(&path)?
            }
            Err(e) => return Err(e),
        };
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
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
        let mut file = match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(self.dir.annotations_dir())?;
                OpenOptions::new().create(true).append(true).open(&path)?
            }
            Err(e) => return Err(e),
        };
        file.write_all(&buf)?;
        file.flush()?;
        Ok(())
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
                v: 1,
                ..DailyCache::default()
            };
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|_| DailyCache {
            v: 1,
            ..DailyCache::default()
        })
    }

    /// Atomically persist `cache/daily_summaries.json`.
    pub fn save_daily_cache(&self, cache: &DailyCache) -> io::Result<()> {
        let bytes = serde_json::to_vec(cache)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic(&self.dir.cache_path(), &bytes)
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
                    entry_meta.0 = entry_meta
                        .0
                        .wrapping_add(ann_len.wrapping_mul(1_000_003))
                        .wrapping_add(1);
                    entry_meta.1 = entry_meta
                        .1
                        .max(ann_mtime)
                        .wrapping_add(ann_len.min(u32::MAX as u64) as i64);
                }
            }
        }
        map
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

        if cache.v != 1 || cache.rules_hash != cache_key.as_ref() {
            cache = DailyCache {
                v: 1,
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
            let ymd_buf = YmdBuf::from_date(d);
            let ds_fallback;
            let ds_ref: &str = match &ymd_buf {
                Some(b) => b.as_str(),
                None => {
                    ds_fallback = d.format("%Y-%m-%d").to_string();
                    &ds_fallback
                }
            };
            let cache_hit = cache
                .days
                .get(ds_ref)
                .is_some_and(|e| e.file_len == file_len && e.mtime_secs == mtime_secs);

            if !cache_hit {
                let segs = self.read_day_segments_effective(d).unwrap_or_default();
                let summary = analyze_day(d, &segs, rules, cfg);
                let keep_detail = d >= period_cutoff;
                let entry = summarize_for_cache_inner(&summary, file_len, mtime_secs, keep_detail);
                cache.days.insert(ds_ref.to_string(), entry);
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
        let cache = self.load_daily_cache();
        let cache_key = effective_cache_rules_key(rules, cfg);
        let cache_valid = cache.v == 1 && cache.rules_hash == cache_key.as_ref();
        let event_files = self.scan_event_files_meta();

        let mut fallback_days: BTreeMap<NaiveDate, DaySummary> = BTreeMap::new();
        let mut cur = start_date;
        while cur <= end_date {
            if cur == anchor && anchor_day_override.is_some() {
                cur += Duration::days(1);
                continue;
            }
            let Some(&(file_len, mtime_secs)) = event_files.get(&cur) else {
                cur += Duration::days(1);
                continue;
            };
            let hit = cache_valid
                && YmdBuf::from_date(cur)
                    .and_then(|b| cache.days.get(b.as_str()))
                    .is_some_and(|e| {
                        e.file_len == file_len
                            && e.mtime_secs == mtime_secs
                            && e.period_detail.is_some()
                    });
            if !hit {
                if let Ok(segs) = self.read_day_segments_effective(cur) {
                    if !segs.is_empty() {
                        fallback_days.insert(cur, analyze_day(cur, &segs, rules, cfg));
                    }
                }
            }
            cur += Duration::days(1);
        }

        compute_period_summary_from_lookup(scope, anchor, cap_today, rules, |d| {
            if d == anchor {
                if let Some(day) = anchor_day_override {
                    return Some(DayPeriodView::from_day(day));
                }
            }
            if let Some(day) = fallback_days.get(&d) {
                return Some(DayPeriodView::from_day(day));
            }
            if cache_valid {
                if let Some(entry) = YmdBuf::from_date(d).and_then(|b| cache.days.get(b.as_str())) {
                    if let Some(detail) = entry.period_detail.as_ref() {
                        if event_files
                            .get(&d)
                            .is_some_and(|&(fl, mt)| entry.file_len == fl && entry.mtime_secs == mt)
                        {
                            return Some(DayPeriodView::from_cache(entry, detail));
                        }
                    }
                }
            }
            None
        })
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
        let cache = self.load_daily_cache();
        let cache_key = effective_cache_rules_key(rules, cfg);
        let cache_valid = cache.v == 1 && cache.rules_hash == cache_key.as_ref();
        let event_files = self.scan_event_files_meta();
        let live = self.load_live_state();
        let live_date = live
            .as_ref()
            .and_then(|lv| parse_ymd_ascii(&lv.date));

        let mut fallback_days: BTreeMap<NaiveDate, DaySummary> = BTreeMap::new();
        let mut cur = s;
        while cur <= e {
            let is_live_day = live_date == Some(cur);
            if is_live_day {
                let mut segs = self.read_day_segments(cur).unwrap_or_default();
                if let Some(ref lv) = live {
                    if let Some(ref cseg) = lv.current_segment {
                        if cseg.e > cseg.s && !segs.iter().any(|x| x.s >= cseg.s) {
                            segs.push(cseg.clone());
                        }
                    }
                }
                let anns = self.read_day_annotations(cur).unwrap_or_default();
                if !anns.is_empty() {
                    segs = apply_day_annotations(segs, &anns);
                }
                if !segs.is_empty() {
                    fallback_days.insert(cur, analyze_day(cur, &segs, rules, cfg));
                }
                cur += Duration::days(1);
                continue;
            }

            let Some(&(file_len, mtime_secs)) = event_files.get(&cur) else {
                cur += Duration::days(1);
                continue;
            };
            let hit = cache_valid
                && YmdBuf::from_date(cur)
                    .and_then(|b| cache.days.get(b.as_str()))
                    .is_some_and(|entry| {
                        entry.file_len == file_len
                            && entry.mtime_secs == mtime_secs
                            && entry.period_detail.is_some()
                    });
            if !hit {
                if let Ok(segs) = self.read_day_segments_effective(cur) {
                    if !segs.is_empty() {
                        fallback_days.insert(cur, analyze_day(cur, &segs, rules, cfg));
                    }
                }
            }
            cur += Duration::days(1);
        }

        compute_range_summary_from_lookup(PeriodScope::Custom, s, e, s, e, e, rules, |d| {
            if let Some(day) = fallback_days.get(&d) {
                return Some(DayPeriodView::from_day(day));
            }
            if cache_valid {
                if let Some(entry) = YmdBuf::from_date(d).and_then(|b| cache.days.get(b.as_str())) {
                    if let Some(detail) = entry.period_detail.as_ref() {
                        if event_files
                            .get(&d)
                            .is_some_and(|&(fl, mt)| entry.file_len == fl && entry.mtime_secs == mt)
                        {
                            return Some(DayPeriodView::from_cache(entry, detail));
                        }
                    }
                }
            }
            None
        })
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
        let engine = RuleEngine::from_config(rules_cfg.clone());
        let live = self.load_live_state();

        let date_str = format_ymd(date);
        let mut segments = self.read_day_segments(date).unwrap_or_default();

        // Merge in-flight live segment if it belongs to `date` and isn't already persisted
        if let Some(ref lv) = live {
            if lv.date == date_str {
                if let Some(ref cur) = lv.current_segment {
                    if cur.e > cur.s {
                        let already = segments.iter().any(|s| s.s >= cur.s);
                        if !already {
                            segments.push(cur.clone());
                        }
                    }
                }
            }
        }

        let annotations = self.read_day_annotations(date).unwrap_or_default();
        if !annotations.is_empty() {
            segments = apply_day_annotations(segments, &annotations);
        }

        let mut day = analyze_day(date, &segments, &engine, &config.collector);

        let (mut cache, mut computed_days, event_files) = if include_rhythm {
            let (c, d, ef) =
                self.refresh_daily_cache_collecting(date, 140, &engine, &config.collector);
            (c, d, Some(ef))
        } else {
            (self.load_daily_cache(), BTreeMap::new(), None)
        };

        // Populate prev_day_delta_secs vs yesterday
        let prev_date = date - Duration::days(1);
        let cache_key = effective_cache_rules_key(&engine, &config.collector);
        let prev_active = if cache.rules_hash == cache_key.as_ref() {
            YmdBuf::from_date(prev_date)
                .and_then(|b| cache.days.get(b.as_str()))
                .or_else(|| cache.days.get(&format_ymd(prev_date)))
                .map(|e| e.active_secs)
        } else {
            None
        }
        .or_else(|| {
            if let Some(ref ef) = event_files {
                if !ef.contains_key(&prev_date) {
                    return None;
                }
            }
            let prev_segs = self.read_day_segments_effective(prev_date).ok()?;
            if prev_segs.is_empty() {
                None
            } else {
                Some(analyze_day(prev_date, &prev_segs, &engine, &config.collector).active_secs)
            }
        });
        if let Some(pa) = prev_active {
            if pa > 0 {
                day.prev_day_delta_secs = Some(day.active_secs as i32 - pa as i32);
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
            let ef = event_files.as_ref();
            let mut cache_backfilled = false;

            // Populate any missing days in `union_start..=union_end` at most ONCE across Week + Month.
            let mut cur = union_start;
            while cur <= union_end {
                if cur == date || computed_days.contains_key(&cur) {
                    cur += Duration::days(1);
                    continue;
                }
                let file_meta = ef.and_then(|m| m.get(&cur).copied());
                let Some((file_len, mtime_secs)) = file_meta else {
                    cur += Duration::days(1);
                    continue;
                };
                let ymd_buf = YmdBuf::from_date(cur);
                let ds_ref = ymd_buf.as_ref().map(YmdBuf::as_str);
                let cache_has_detail = ds_ref
                    .and_then(|k| cache.days.get(k))
                    .is_some_and(|e| {
                        e.file_len == file_len
                            && e.mtime_secs == mtime_secs
                            && e.period_detail.is_some()
                    });
                if !cache_has_detail {
                    if let Ok(segs) = self.read_day_segments_effective(cur) {
                        if !segs.is_empty() {
                            let summary = analyze_day(cur, &segs, &engine, &config.collector);
                            // Lazily backfill legacy v1 cache entries inside retention window
                            if cur < date && cur >= period_cutoff {
                                if let Some(k) = ds_ref {
                                    if let Some(entry) = cache.days.get_mut(k) {
                                        if entry.file_len == file_len
                                            && entry.mtime_secs == mtime_secs
                                        {
                                            entry.period_detail =
                                                Some(period_detail_from_day(&summary));
                                            cache_backfilled = true;
                                        }
                                    }
                                }
                            }
                            computed_days.insert(cur, summary);
                        }
                    }
                }
                cur += Duration::days(1);
            }

            if cache_backfilled {
                let _ = self.save_daily_cache(&cache);
            }

            let lookup = |d: NaiveDate| -> Option<DayPeriodView<'_>> {
                if d == date {
                    return Some(DayPeriodView::from_day(&day));
                }
                if let Some(comp) = computed_days.get(&d) {
                    return Some(DayPeriodView::from_day(comp));
                }
                if let Some((fl, mt)) = ef.and_then(|m| m.get(&d).copied()) {
                    if let Some(entry) =
                        YmdBuf::from_date(d).and_then(|b| cache.days.get(b.as_str()))
                    {
                        if entry.file_len == fl && entry.mtime_secs == mt {
                            if let Some(detail) = entry.period_detail.as_ref() {
                                return Some(DayPeriodView::from_cache(entry, detail));
                            }
                        }
                    }
                }
                None
            };

            (
                Some(compute_period_summary_from_lookup(
                    PeriodScope::Week,
                    date,
                    cap_today,
                    &engine,
                    lookup,
                )),
                Some(compute_period_summary_from_lookup(
                    PeriodScope::Month,
                    date,
                    cap_today,
                    &engine,
                    lookup,
                )),
            )
        } else {
            (None, None)
        };

        let app_paths = self.load_app_paths();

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
            app_paths,
        }
    }
}

/// Permanently delete all recorded event segments and manual annotations for `date`
/// (`events/YYYY-MM-DD.jsonl` and `annotations/YYYY-MM-DD.jsonl`) and invalidate its entry in
/// `cache/daily_summaries.json` (plus any matching live segment and recent away span).
/// Returns the number of valid segments and annotations removed.
pub fn purge_date(store: &DataStore, date: NaiveDate) -> io::Result<usize> {
    let path = store.dir().event_file_for(date);
    let date_str = date.format("%Y-%m-%d").to_string();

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

    // Clear matching in-flight live segment and recent away prompt so they don't resurrect the purged day
    if let Some(mut live) = store.load_live_state() {
        if live.date == date_str {
            if live.current_segment.take().is_some() {
                removed += 1;
            }
            live.today_active_secs = 0;
            live.today_deep_secs = 0;
            live.today_longest_deep_secs = 0;
            live.today_switches = 0;
            live.today_focus_score = 0;
            live.recent_away_span = None;
            let _ = store.save_live_state(&live);
        }
    }

    let mut cache = store.load_daily_cache();
    if cache.days.remove(&date_str).is_some() {
        let _ = store.save_daily_cache(&cache);
    }

    Ok(removed)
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
            for ann in &anns {
                if let DayAnnotation::OfflineActivity { s, e, .. } = ann {
                    if *e > *s {
                        removed_spans.push((*s, *e));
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
                    DayAnnotation::OfflineActivity { .. } => {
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
    if let Some(mut live) = store.load_live_state() {
        let matches_live = live
            .current_segment
            .as_ref()
            .is_some_and(|s| s.app.trim().eq_ignore_ascii_case(needle));
        if matches_live {
            live.current_segment = None;
            segments_removed += 1;
            let _ = store.save_live_state(&live);
        }
    }

    if cache_dirty {
        let _ = store.save_daily_cache(&cache);
    }

    Ok((files_modified, segments_removed))
}

/// Permanently delete daily JSONL logs strictly older than `keep_days` calendar days
/// relative to today (`Local::now().date_naive()`), and prune stale cache entries.
/// Returns the number of daily files removed.
pub fn purge_before_days(store: &DataStore, keep_days: u32) -> io::Result<usize> {
    let cutoff = Local::now().date_naive() - Duration::days(keep_days as i64);
    purge_before_date(store, cutoff)
}

/// Permanently delete daily JSONL logs strictly before `cutoff_exclusive` (`date < cutoff_exclusive`)
/// and prune corresponding `cache/daily_summaries.json` entries. Returns the number of daily files removed.
pub fn purge_before_date(store: &DataStore, cutoff_exclusive: NaiveDate) -> io::Result<usize> {
    let mut removed_files = 0usize;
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
            removed_files += 1;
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
        let _ = store.save_daily_cache(&cache);
    }

    Ok(removed_files)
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
    let q_trim = query.trim();
    if q_trim.is_empty() {
        return Vec::new();
    }
    let q_lower = q_trim.to_lowercase();
    let q_is_ascii = q_lower.is_ascii();
    let q_bytes = q_lower.as_bytes();
    let matches_q = |hay: &str| -> bool {
        if q_is_ascii {
            contains_ascii_ci_prelowered(hay.as_bytes(), q_bytes)
        } else {
            hay.to_lowercase().contains(&q_lower)
        }
    };

    let engine = RuleEngine::from_config(rules.clone());
    let mut redactor = Redactor::new(privacy, LanguageMode::Auto);
    if privacy {
        let cfg_projects: Vec<&str> = rules.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(cfg_projects);
    }

    let (eff_since, eff_until) = match (since, until) {
        (Some(a), Some(b)) if a > b => (Some(b), Some(a)),
        other => other,
    };

    let mut dates: Vec<NaiveDate> = store
        .list_event_dates()
        .into_iter()
        .filter(|d| eff_since.is_none_or(|s| *d >= s) && eff_until.is_none_or(|u| *d <= u))
        .collect();
    dates.reverse(); // newest first

    let mut hits = Vec::new();
    for d in dates {
        let Ok(segs) = store.read_day_segments_effective(d) else {
            continue;
        };
        let ds = format_ymd(d);
        for seg in segs {
            if seg.e <= seg.s || seg.state.is_away() || engine.is_ignored_app(&seg.app) {
                continue;
            }
            let cls = engine.classify_borrowed(&seg);
            if cls.category.is_idle() {
                continue;
            }

            let cheap_matched = matches_q(&seg.app)
                || matches_q(&seg.name)
                || matches_q(&seg.title)
                || seg.note.as_deref().is_some_and(matches_q)
                || cls.project.is_some_and(matches_q)
                || matches_q(cls.category.label_zh())
                || matches_q(cls.category.label_en());

            let (matched, eff_domain_opt, display_name_opt) = if cheap_matched {
                (true, None, None)
            } else {
                let eff_dom = effective_browser_domain(&seg);
                if eff_dom.is_some_and(matches_q) {
                    (true, eff_dom.map(str::to_string), None)
                } else {
                    let disp = friendly_app_with_site(&seg);
                    if matches_q(&disp) {
                        (true, eff_dom.map(str::to_string), Some(disp))
                    } else {
                        (false, None, None)
                    }
                }
            };

            if !matched {
                continue;
            }

            let eff_domain =
                eff_domain_opt.or_else(|| effective_browser_domain(&seg).map(str::to_string));
            let display_name =
                display_name_opt.unwrap_or_else(|| friendly_app_with_site(&seg));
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
                let note = seg
                    .note
                    .filter(|n| !n.trim().is_empty());
                (display_name, eff_domain, project_owned, seg.title, note)
            };

            hits.push(SearchHit {
                date: ds.clone(),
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
            });
        }
    }

    hits.sort_unstable_by(|a, b| {
        b.end_unix
            .cmp(&a.end_unix)
            .then_with(|| b.start_unix.cmp(&a.start_unix))
    });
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

    for ann in annotations {
        match ann {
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
                            None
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

fn parse_annotation_complete_lines(bytes: &[u8]) -> Vec<DayAnnotation> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for nl in memchr_iter(b'\n', bytes) {
        let mut line = &bytes[start..nl];
        if line.ends_with(b"\r") {
            line = &line[..line.len() - 1];
        }
        if !line.is_empty() {
            if let Ok(ann) = serde_json::from_slice::<DayAnnotation>(line) {
                let (s, e) = ann.span();
                if e > s {
                    out.push(ann);
                }
            }
        }
        start = nl + 1;
    }
    out
}

/// Parse all complete `\n`-terminated JSONL lines using `memchr`.
/// Returns `(parsed_segments, bytes_consumed_up_to_last_newline)`.
fn parse_jsonl_complete_lines(bytes: &[u8]) -> (Vec<ActivitySegment>, usize) {
    let mut out = Vec::with_capacity((bytes.len() / 160).min(8192));
    let mut start = 0usize;
    let mut consumed = 0usize;

    for nl in memchr_iter(b'\n', bytes) {
        let mut line = &bytes[start..nl];
        if line.ends_with(b"\r") {
            line = &line[..line.len() - 1];
        }
        if !line.is_empty() {
            if let Ok(seg) = serde_json::from_slice::<ActivitySegment>(line) {
                if seg.e > seg.s {
                    out.push(seg);
                }
            }
        }
        start = nl + 1;
        consumed = start;
    }

    (out, consumed)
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

/// Atomic sibling-temp-file + rename write (with transient Windows sharing-violation retry).
pub fn write_atomic(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("daydial");
    let tmp_path = dest.with_file_name(format!(".{fname}.{pid}.{seq}.tmp"));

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

    let mut last_err = None;
    for attempt in 0..4u32 {
        match fs::rename(&tmp_path, dest) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(StdDuration::from_millis(3 * (attempt as u64 + 1)));
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    Err(last_err.unwrap_or_else(|| io::Error::other("atomic rename failed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merger::local_day_start_unix;
    use crate::model::{AfkState, Category, SegmentState, ThemeMode};

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "daydial-core-test-{}-{}-{}",
                label,
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> PathBuf {
            self.0.clone()
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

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

        let mut engine = RuleEngine::with_builtins();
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
        engine.toggle_rule_distraction("builtin-wechat");
        let c3 = store.refresh_daily_cache(anchor, 140, &engine, &cfg);
        assert_eq!(c3.rules_hash, engine.rules_hash());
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
        assert_eq!(loaded.categories.len(), 6);
        assert!(loaded.categories.iter().any(|c| c.id == "engineering"));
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
}
