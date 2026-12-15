//! Pure-Rust zero-dependency Store-only ZIP local data backup exporter.
//!
//! Produces standard PKWARE ZIP archives (compression method 0 / Stored,
//! IEEE 802.3 CRC-32, UTF-8 filename flag `0x0800`, DOS timestamps) written
//! atomically via sibling temp file + rename.
//!
//! Includes `manifest.json`, `config.json`, `rules.json`, `events/*.jsonl`,
//! and `annotations/*.jsonl` while excluding rebuildable `cache/` and ephemeral
//! runtime files (`live_state.json`, `daemon_runtime.json`, `crash.log*`).

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration as StdDuration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Local, Timelike};
use serde::Serialize;

use crate::model::BackupStats;
use crate::storage::DataStore;

const ZIP_LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_VERSION_20: u16 = 20;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_METHOD_STORE: u16 = 0;

static BACKUP_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut j = 0;
        while j < 8 {
            if (c & 1) != 0 {
                c = 0xedb8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            j += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// Compute standard IEEE 802.3 CRC-32 checksum (`0xEDB88320` reflected polynomial).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        let idx = ((crc ^ u32::from(b)) & 0xff) as usize;
        crc = CRC32_TABLE[idx] ^ (crc >> 8);
    }
    !crc
}

fn system_time_to_dos(ts: SystemTime) -> (u16, u16) {
    let dt: DateTime<Local> = DateTime::from(ts);
    let year = (dt.year() - 1980).clamp(0, 127) as u16;
    let month = dt.month().clamp(1, 12) as u16;
    let day = dt.day().clamp(1, 31) as u16;
    let hour = dt.hour().min(23) as u16;
    let minute = dt.minute().min(59) as u16;
    let sec2 = (dt.second().min(59) / 2) as u16;
    let dos_time = (hour << 11) | (minute << 5) | sec2;
    let dos_date = (year << 9) | (month << 5) | day;
    (dos_time, dos_date)
}

#[derive(Debug, Serialize)]
struct BackupManifest {
    schema_version: u8,
    app: &'static str,
    created_at_unix: i64,
    created_at_local: String,
    file_count: usize,
    event_days: usize,
    annotation_days: usize,
}

struct CentralEntry {
    archive_name: String,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    size: u32,
    local_header_offset: u32,
}

fn optional_regular_file(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn collect_jsonl_entries(dir: &Path, prefix: &str) -> io::Result<Vec<(String, PathBuf)>> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    collect_jsonl_entries_iter(
        rd.map(|res| {
            let entry = res?;
            Ok((entry.file_name(), entry.path()))
        }),
        prefix,
    )
}

fn collect_jsonl_entries_iter<I>(
    entries: I,
    prefix: &str,
) -> io::Result<Vec<(String, PathBuf)>>
where
    I: IntoIterator<Item = io::Result<(std::ffi::OsString, PathBuf)>>,
{
    let mut items = Vec::new();
    for entry_res in entries {
        let (name_os, path) = entry_res?;
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !name.ends_with(".jsonl") || name.starts_with('.') {
            continue;
        }
        match fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {
                items.push((format!("{prefix}/{name}"), path));
            }
            Ok(_) => continue,
            Err(e) => return Err(e),
        }
    }
    items.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(items)
}

fn write_zip_entry<W: Write>(
    writer: &mut W,
    offset: &mut u64,
    central: &mut Vec<CentralEntry>,
    archive_name: &str,
    data: &[u8],
    mtime: SystemTime,
) -> io::Result<()> {
    let name_bytes = archive_name.as_bytes();
    let name_len = u16::try_from(name_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "zip entry name too long"))?;
    let size = u32::try_from(data.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "zip entry exceeds 4 GiB limit"))?;
    let local_offset = u32::try_from(*offset)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "zip archive exceeds 4 GiB limit"))?;

    let (dos_time, dos_date) = system_time_to_dos(mtime);
    let crc = crc32_ieee(data);

    // Local File Header (30 bytes + filename)
    writer.write_all(&ZIP_LOCAL_HEADER_SIG.to_le_bytes())?;
    writer.write_all(&ZIP_VERSION_20.to_le_bytes())?;
    writer.write_all(&ZIP_FLAG_UTF8.to_le_bytes())?;
    writer.write_all(&ZIP_METHOD_STORE.to_le_bytes())?;
    writer.write_all(&dos_time.to_le_bytes())?;
    writer.write_all(&dos_date.to_le_bytes())?;
    writer.write_all(&crc.to_le_bytes())?;
    writer.write_all(&size.to_le_bytes())?;
    writer.write_all(&size.to_le_bytes())?;
    writer.write_all(&name_len.to_le_bytes())?;
    writer.write_all(&0u16.to_le_bytes())?;
    writer.write_all(name_bytes)?;
    writer.write_all(data)?;

    *offset = offset
        .checked_add(30 + name_bytes.len() as u64 + data.len() as u64)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "zip size overflow"))?;

    central.push(CentralEntry {
        archive_name: archive_name.to_string(),
        dos_time,
        dos_date,
        crc32: crc,
        size,
        local_header_offset: local_offset,
    });
    Ok(())
}

/// Package all durable user data from `store` into a standard Store-only ZIP at `out_path`.
///
/// Archives `manifest.json`, `config.json`, `rules.json`, `events/*.jsonl`, and
/// `annotations/*.jsonl` while excluding rebuildable `cache/` and transient runtime state.
/// Collects the source file list up front and writes atomically via a sibling temp file,
/// preventing recursion even if `out_path` is placed inside `<data_dir>`.
pub fn create_backup_zip(store: &DataStore, out_path: &Path) -> io::Result<BackupStats> {
    let dir = store.dir();

    // 1. Collect immutable source snapshot list before opening output file
    let mut source_files: Vec<(String, PathBuf)> = Vec::new();
    let cfg_path = dir.config_path();
    if optional_regular_file(&cfg_path)? {
        source_files.push(("config.json".to_string(), cfg_path));
    }
    let rules_path = dir.rules_path();
    if optional_regular_file(&rules_path)? {
        source_files.push(("rules.json".to_string(), rules_path));
    }
    let event_files = collect_jsonl_entries(&dir.events_dir(), "events")?;
    let event_days = event_files.len();
    source_files.extend(event_files);

    let annotation_files = collect_jsonl_entries(&dir.annotations_dir(), "annotations")?;
    let annotation_days = annotation_files.len();
    source_files.extend(annotation_files);

    let file_count = source_files.len() + 1; // +1 for `manifest.json`
    if file_count > u16::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many files for ZIP32 archive",
        ));
    }

    let now_sys = SystemTime::now();
    let now_unix = now_sys
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let now_local = DateTime::<Local>::from(now_sys)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    let manifest = BackupManifest {
        schema_version: 1,
        app: "DayDial",
        created_at_unix: now_unix,
        created_at_local: now_local,
        file_count,
        event_days,
        annotation_days,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    // 2. Write archive atomically to sibling temp file
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let pid = std::process::id();
    let seq = BACKUP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("daydial-backup.zip");
    let tmp_path = out_path.with_file_name(format!(".{fname}.{pid}.{seq}.tmp"));

    let write_res: io::Result<u64> = (|| {
        let file = File::create(&tmp_path)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let mut offset: u64 = 0;
        let mut central: Vec<CentralEntry> = Vec::with_capacity(file_count);

        write_zip_entry(
            &mut writer,
            &mut offset,
            &mut central,
            "manifest.json",
            &manifest_bytes,
            now_sys,
        )?;

        for (archive_name, src_path) in &source_files {
            let bytes = fs::read(src_path)?;
            let mtime = fs::metadata(src_path)
                .and_then(|m| m.modified())
                .unwrap_or(now_sys);
            write_zip_entry(
                &mut writer,
                &mut offset,
                &mut central,
                archive_name,
                &bytes,
                mtime,
            )?;
        }

        let cd_offset = u32::try_from(offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "zip archive exceeds 4 GiB"))?;
        let cd_start = offset;

        for entry in &central {
            let name_bytes = entry.archive_name.as_bytes();
            let name_len = name_bytes.len() as u16;
            writer.write_all(&ZIP_CENTRAL_DIR_SIG.to_le_bytes())?;
            writer.write_all(&ZIP_VERSION_20.to_le_bytes())?;
            writer.write_all(&ZIP_VERSION_20.to_le_bytes())?;
            writer.write_all(&ZIP_FLAG_UTF8.to_le_bytes())?;
            writer.write_all(&ZIP_METHOD_STORE.to_le_bytes())?;
            writer.write_all(&entry.dos_time.to_le_bytes())?;
            writer.write_all(&entry.dos_date.to_le_bytes())?;
            writer.write_all(&entry.crc32.to_le_bytes())?;
            writer.write_all(&entry.size.to_le_bytes())?;
            writer.write_all(&entry.size.to_le_bytes())?;
            writer.write_all(&name_len.to_le_bytes())?;
            writer.write_all(&0u16.to_le_bytes())?; // extra len
            writer.write_all(&0u16.to_le_bytes())?; // comment len
            writer.write_all(&0u16.to_le_bytes())?; // disk start
            writer.write_all(&0u16.to_le_bytes())?; // internal attrs
            writer.write_all(&0u32.to_le_bytes())?; // external attrs
            writer.write_all(&entry.local_header_offset.to_le_bytes())?;
            writer.write_all(name_bytes)?;
            offset = offset
                .checked_add(46 + name_bytes.len() as u64)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "zip size overflow"))?;
        }

        let cd_size = u32::try_from(offset - cd_start)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "zip central dir overflow"))?;
        let entry_count = central.len() as u16;

        // End of Central Directory Record (22 bytes)
        writer.write_all(&ZIP_EOCD_SIG.to_le_bytes())?;
        writer.write_all(&0u16.to_le_bytes())?;
        writer.write_all(&0u16.to_le_bytes())?;
        writer.write_all(&entry_count.to_le_bytes())?;
        writer.write_all(&entry_count.to_le_bytes())?;
        writer.write_all(&cd_size.to_le_bytes())?;
        writer.write_all(&cd_offset.to_le_bytes())?;
        writer.write_all(&0u16.to_le_bytes())?;
        offset += 22;

        writer.flush()?;
        Ok(offset)
    })();

    let total_bytes = match write_res {
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
    };

    let mut last_err = None;
    for attempt in 0..4u32 {
        match fs::rename(&tmp_path, out_path) {
            Ok(()) => {
                return Ok(BackupStats {
                    file_count,
                    total_bytes,
                    event_days,
                    annotation_days,
                });
            }
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(StdDuration::from_millis(3 * (attempt as u64 + 1)));
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    Err(last_err.unwrap_or_else(|| io::Error::other("atomic backup rename failed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use chrono::NaiveDate;

    use crate::merger::local_day_start_unix;
    use crate::model::{
        ActivitySegment, AppConfig, Category, DaemonRuntimeState, DayAnnotation, LiveState,
        SegmentState,
    };
    use crate::rules::default_rules_config;
    use crate::storage::DataDir;

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = BACKUP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "daydial-backup-test-{}-{}-{}",
                label,
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Minimal independent Store-only ZIP reader for unit-test roundtrip verification.
    fn parse_store_zip(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
        let rd_u16 = |off: usize| u16::from_le_bytes([bytes[off], bytes[off + 1]]);
        let rd_u32 = |off: usize| {
            u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
        };

        assert!(bytes.len() >= 22);
        let eocd = bytes.len() - 22;
        assert_eq!(rd_u32(eocd), ZIP_EOCD_SIG, "EOCD signature mismatch");
        let count = rd_u16(eocd + 10) as usize;
        let cd_size = rd_u32(eocd + 12) as usize;
        let cd_off = rd_u32(eocd + 16) as usize;
        assert_eq!(cd_off + cd_size, eocd);

        let mut entries = BTreeMap::new();
        let mut pos = cd_off;
        for _ in 0..count {
            assert_eq!(rd_u32(pos), ZIP_CENTRAL_DIR_SIG, "CD signature mismatch");
            let flags = rd_u16(pos + 8);
            assert_eq!(flags & ZIP_FLAG_UTF8, ZIP_FLAG_UTF8, "UTF-8 flag missing");
            assert_eq!(rd_u16(pos + 10), ZIP_METHOD_STORE, "method must be Store (0)");
            let cd_crc = rd_u32(pos + 16);
            let cd_csize = rd_u32(pos + 20) as usize;
            let cd_usize = rd_u32(pos + 24) as usize;
            assert_eq!(cd_csize, cd_usize);
            let name_len = rd_u16(pos + 28) as usize;
            let extra_len = rd_u16(pos + 30) as usize;
            let comment_len = rd_u16(pos + 32) as usize;
            let lfh_off = rd_u32(pos + 42) as usize;
            let name = std::str::from_utf8(&bytes[pos + 46..pos + 46 + name_len])
                .unwrap()
                .to_string();

            // Verify corresponding Local File Header & payload
            assert_eq!(rd_u32(lfh_off), ZIP_LOCAL_HEADER_SIG, "LFH signature mismatch");
            assert_eq!(rd_u16(lfh_off + 6) & ZIP_FLAG_UTF8, ZIP_FLAG_UTF8);
            assert_eq!(rd_u16(lfh_off + 8), ZIP_METHOD_STORE);
            let lfh_crc = rd_u32(lfh_off + 14);
            let lfh_size = rd_u32(lfh_off + 18) as usize;
            let lfh_name_len = rd_u16(lfh_off + 26) as usize;
            let lfh_extra_len = rd_u16(lfh_off + 28) as usize;
            assert_eq!(lfh_crc, cd_crc);
            assert_eq!(lfh_size, cd_usize);
            assert_eq!(lfh_name_len, name_len);
            let data_start = lfh_off + 30 + lfh_name_len + lfh_extra_len;
            let payload = bytes[data_start..data_start + lfh_size].to_vec();
            assert_eq!(crc32_ieee(&payload), cd_crc, "CRC32 mismatch for {name}");
            entries.insert(name, payload);

            pos += 46 + name_len + extra_len + comment_len;
        }
        assert_eq!(pos, eocd);
        entries
    }

    #[test]
    fn crc32_ieee_matches_standard_check_vector() {
        assert_eq!(crc32_ieee(b""), 0x0000_0000);
        assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn create_backup_zip_packs_durable_files_excludes_runtime_and_cache_and_verifies_crc() {
        let tmp = TempDirGuard::new("full");
        let store = DataStore::open(DataDir::resolve(Some(tmp.0.clone()), false));
        store.ensure_dirs().unwrap();

        let cfg = AppConfig::default();
        store.save_config(&cfg).unwrap();
        let rules = default_rules_config();
        store.save_rules(&rules).unwrap();

        let date = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(date);
        store
            .append_segments(&[ActivitySegment {
                v: 1,
                s: d0 + 3600,
                e: d0 + 5400,
                app: "Code.exe".into(),
                name: "VS Code".into(),
                title: "backup.rs - daydial".into(),
                proj: Some("daydial".into()),
                dom: None,
                src: None,
                cat: Some(Category::Engineering),
                cat_id: Some("engineering".into()),
                note: None,
                manual: false,
                state: SegmentState::Active,
                path_id: None,
            }])
            .unwrap();
        store
            .append_day_annotation(
                date,
                &DayAnnotation::FocusSession {
                    v: 1,
                    id: "fs-1".into(),
                    s: d0 + 3600,
                    e: d0 + 5100,
                    planned_secs: 1500,
                    actual_secs: 1500,
                    distractions: 0,
                    completed: true,
                    project: Some("daydial".into()),
                },
            )
            .unwrap();

        // Populate excluded ephemeral & cache files
        store.save_live_state(&LiveState::default()).unwrap();
        store
            .save_daemon_runtime(&DaemonRuntimeState::default())
            .unwrap();
        fs::write(store.dir().cache_path(), b"{\"v\":2}").unwrap();
        fs::write(store.dir().root.join("crash.log"), b"panic info").unwrap();

        // Place output ZIP directly inside data_dir to verify zero self-inclusion
        let out_zip = store.dir().root.join("daydial-backup-2026-12-12.zip");
        let stats = create_backup_zip(&store, &out_zip).unwrap();

        assert_eq!(stats.event_days, 1);
        assert_eq!(stats.annotation_days, 1);
        assert_eq!(stats.file_count, 5); // manifest + config + rules + 1 event + 1 annotation

        let zip_bytes = fs::read(&out_zip).unwrap();
        assert_eq!(stats.total_bytes, zip_bytes.len() as u64);
        assert_eq!(&zip_bytes[0..4], b"PK\x03\x04");

        let parsed = parse_store_zip(&zip_bytes);
        assert_eq!(parsed.len(), 5);
        assert!(parsed.contains_key("manifest.json"));
        assert_eq!(
            parsed["config.json"],
            fs::read(store.dir().config_path()).unwrap()
        );
        assert_eq!(
            parsed["rules.json"],
            fs::read(store.dir().rules_path()).unwrap()
        );
        assert_eq!(
            parsed["events/2026-12-12.jsonl"],
            fs::read(store.dir().event_file_for(date)).unwrap()
        );
        assert_eq!(
            parsed["annotations/2026-12-12.jsonl"],
            fs::read(store.dir().annotation_file_for(date)).unwrap()
        );

        // Verify excluded artifacts are absent
        for excluded in [
            "cache/daily_summaries.json",
            "live_state.json",
            "daemon_runtime.json",
            "crash.log",
            "daydial-backup-2026-12-12.zip",
        ] {
            assert!(
                !parsed.contains_key(excluded),
                "excluded file `{excluded}` must not be archived"
            );
        }

        // Manifest JSON is valid and reflects counts
        let manifest: serde_json::Value = serde_json::from_slice(&parsed["manifest.json"]).unwrap();
        assert_eq!(manifest["app"], "DayDial");
        assert_eq!(manifest["event_days"], 1);
        assert_eq!(manifest["annotation_days"], 1);
        assert_eq!(manifest["file_count"], 5);
    }

    #[test]
    fn create_backup_zip_tolerates_missing_optional_subdirs_and_propagates_io_errors() {
        // 1. Missing optional `events/` and `annotations/` directories (`NotFound`) succeed cleanly
        let tmp_opt = TempDirGuard::new("missing_optional_subdirs");
        let store_opt = DataStore::new(DataDir::resolve(Some(tmp_opt.0.clone()), false));
        store_opt.save_config(&AppConfig::default()).unwrap();
        assert!(!store_opt.dir().events_dir().exists());
        assert!(!store_opt.dir().annotations_dir().exists());

        let out_opt = tmp_opt.0.join("minimal-backup.zip");
        let stats = create_backup_zip(&store_opt, &out_opt).unwrap();
        assert_eq!(stats.event_days, 0);
        assert_eq!(stats.annotation_days, 0);
        assert_eq!(stats.file_count, 2); // manifest.json + config.json

        // 2. Non-NotFound `fs::read_dir` error on `events` (e.g. non-directory / unreadable handle)
        //    must propagate `Err` instead of silently archiving 0 event days!
        let tmp_bad = TempDirGuard::new("corrupt_events_dir");
        let store_bad = DataStore::new(DataDir::resolve(Some(tmp_bad.0.clone()), false));
        store_bad.save_config(&AppConfig::default()).unwrap();
        fs::write(store_bad.dir().events_dir(), b"not a directory").unwrap();

        let out_bad = tmp_bad.0.join("must-not-exist.zip");
        let err = create_backup_zip(&store_bad, &out_bad)
            .expect_err("read_dir failure on events path must propagate instead of omitting data");
        assert_ne!(err.kind(), io::ErrorKind::NotFound);
        assert!(!out_bad.exists(), "failed backup must not leave an archive");

        // 3. Mid-stream directory entry enumeration `io::Error` (e.g. PermissionDenied) must propagate
        //    instead of being swallowed by `.flatten()`
        let valid_file = tmp_opt.0.join("2026-12-12.jsonl");
        fs::write(&valid_file, b"{}\n").unwrap();
        let entry_err = collect_jsonl_entries_iter(
            vec![
                Ok((std::ffi::OsString::from("2026-12-12.jsonl"), valid_file)),
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "simulated directory entry ACL failure",
                )),
            ],
            "events",
        )
        .expect_err("mid-iteration DirEntry error must propagate");
        assert_eq!(entry_err.kind(), io::ErrorKind::PermissionDenied);

        // 4. Unreadable/exclusively-locked `.jsonl` file on Windows must propagate read error & clean up `.tmp`
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            let tmp_lock = TempDirGuard::new("locked_event_file");
            let store_lock = DataStore::open(DataDir::resolve(Some(tmp_lock.0.clone()), false));
            store_lock.ensure_dirs().unwrap();
            let date = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
            let ev_file = store_lock.dir().event_file_for(date);
            fs::write(&ev_file, b"{}\n").unwrap();

            let _exclusive_guard = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&ev_file)
                .unwrap();

            let out_locked = tmp_lock.0.join("locked-fail.zip");
            assert!(
                create_backup_zip(&store_lock, &out_locked).is_err(),
                "exclusively locked event file must fail backup rather than silently omitting it"
            );
            assert!(!out_locked.exists());
        }
    }
}
