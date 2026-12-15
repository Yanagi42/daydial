//! Zero-regex priority rule engine, `*` wildcard glob matcher, cross-app
//! `project_aliases` unification, built-in Windows ruleset, live CRUD helpers,
//! and deterministic FNV-1a `rules_hash`.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, Hasher};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::mini_regex::MiniRegex;
use crate::model::{
    ActivitySegment, AppPathDict, AppPathDictEntry, Category, CategoryDef, ClassifiedSegment,
    FocusGroup, FocusRole, GroupMembership, MatchRule, PathId, ProjectMeta, RuleSelector,
    RulesConfig, SegmentState, SelectorRef, CATEGORY_COLOR_KEYS, MAX_ENABLED_FOCUS_GROUPS,
};

// ============================================================================
// Salted 53-bit SipHash-2-4 `PathId` & Dual-View `PathIndex`
// ============================================================================

/// Pure-Rust RFC SipHash-2-4 (`c = 2, d = 4`) keyed by 128-bit `(k0, k1)`.
pub fn siphash24(k0: u64, k1: u64, data: &[u8]) -> u64 {
    let mut v0 = 0x736f_6d65_7073_6575u64 ^ k0;
    let mut v1 = 0x646f_7261_6e64_6f6du64 ^ k1;
    let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0;
    let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;

    macro_rules! sipround {
        () => {
            v0 = v0.wrapping_add(v1);
            v1 = v1.rotate_left(13);
            v1 ^= v0;
            v0 = v0.rotate_left(32);
            v2 = v2.wrapping_add(v3);
            v3 = v3.rotate_left(16);
            v3 ^= v2;
            v0 = v0.wrapping_add(v3);
            v3 = v3.rotate_left(21);
            v3 ^= v0;
            v2 = v2.wrapping_add(v1);
            v1 = v1.rotate_left(17);
            v1 ^= v2;
            v2 = v2.rotate_left(32);
        };
    }

    let chunks = data.chunks_exact(8);
    let rem = chunks.remainder();
    for chunk in chunks {
        let m = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        v3 ^= m;
        sipround!();
        sipround!();
        v0 ^= m;
    }

    let mut last = ((data.len() & 0xff) as u64) << 56;
    for (i, &b) in rem.iter().enumerate() {
        last |= (b as u64) << (i * 8);
    }
    v3 ^= last;
    sipround!();
    sipround!();
    v0 ^= last;

    v2 ^= 0xff;
    sipround!();
    sipround!();
    sipround!();
    sipround!();
    v0 ^ v1 ^ v2 ^ v3
}

/// Generate a fresh non-zero 128-bit local salt using OS-seeded `std::collections::hash_map::RandomState`.
pub fn generate_random_salt() -> [u64; 2] {
    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let pid = u64::from(std::process::id());

    let mut h0 = std::collections::hash_map::RandomState::new().build_hasher();
    h0.write_u128(now_nanos);
    h0.write_u64(pid ^ 0x9e37_79b9_7f4a_7c15);
    let mut s0 = h0.finish();

    let mut h1 = std::collections::hash_map::RandomState::new().build_hasher();
    h1.write_u128(now_nanos.rotate_left(64));
    h1.write_u64(pid.wrapping_mul(0xbf58_476d_1ce4_e5b9) ^ s0);
    let mut s1 = h1.finish();

    if s0 == 0 && s1 == 0 {
        s0 = 0x736f_6d65_7073_6575;
        s1 = 0x646f_7261_6e64_6f6d;
    }
    [s0, s1]
}

/// Strip Win32 verbatim `\\?\UNC\` / `\\?\` / `\??\` prefixes and normalize `/` to `\`.
pub fn normalize_win_path_display(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    let bytes = t.as_bytes();
    let (is_verbatim_unc, stripped) = if bytes.len() >= 8
        && (bytes[0] == b'\\' || bytes[0] == b'/')
        && (bytes[1] == b'\\' || bytes[1] == b'/')
        && bytes[2] == b'?'
        && (bytes[3] == b'\\' || bytes[3] == b'/')
        && bytes[4..7].eq_ignore_ascii_case(b"unc")
        && (bytes[7] == b'\\' || bytes[7] == b'/')
    {
        (true, &t[8..])
    } else if bytes.len() >= 4
        && ((bytes[0] == b'\\' || bytes[0] == b'/')
            && ((bytes[1] == b'\\' || bytes[1] == b'/') || bytes[1] == b'?')
            && bytes[2] == b'?'
            && (bytes[3] == b'\\' || bytes[3] == b'/'))
    {
        (false, &t[4..])
    } else {
        (false, t)
    };

    let mut out = String::with_capacity(stripped.len() + 2);
    if is_verbatim_unc {
        out.push_str("\\\\");
    } else if stripped.len() >= 2
        && matches!(stripped.as_bytes()[0], b'\\' | b'/')
        && matches!(stripped.as_bytes()[1], b'\\' | b'/')
    {
        out.push_str("\\\\");
    }

    let body = if is_verbatim_unc {
        stripped.trim_start_matches(['\\', '/'])
    } else if out == "\\\\" {
        stripped[2..].trim_start_matches(['\\', '/'])
    } else {
        stripped
    };

    let mut prev_sep = false;
    for ch in body.chars() {
        if ch == '\\' || ch == '/' {
            if !prev_sep {
                out.push('\\');
                prev_sep = true;
            }
        } else {
            out.push(ch);
            prev_sep = false;
        }
    }

    // Preserve `C:\` root trailing slash while stripping non-root trailing `\`.
    if out.len() > 3 && out.ends_with('\\') {
        out.pop();
    }
    out
}

/// Canonical case-folded path identity key for deduplicating Windows paths.
pub fn normalize_win_path_key(raw: &str) -> String {
    normalize_win_path_display(raw).to_lowercase()
}

/// True when `raw` starts with a local Windows drive letter root (`A:\`..`Z:\` or `A:/`..`Z:/`),
/// excluding UNC network paths (`\\server\share`) so `fs::canonicalize` never blocks on SMB.
#[inline]
pub fn is_local_drive_win_path(raw: &str) -> bool {
    let norm = normalize_win_path_display(raw);
    let b = norm.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// Deterministically compute a salted 53-bit `PathId` over `(exe_lower, norm_path_key)`.
pub fn compute_salted_path_id(salt: [u64; 2], exe_basename: &str, full_path: &str) -> PathId {
    let exe_key = exe_basename.trim().to_ascii_lowercase();
    let path_key = normalize_win_path_key(full_path);
    let mut buf = Vec::with_capacity(exe_key.len() + 1 + path_key.len());
    buf.extend_from_slice(exe_key.as_bytes());
    buf.push(0xff);
    buf.extend_from_slice(path_key.as_bytes());
    let h = siphash24(salt[0], salt[1], &buf);
    PathId::from_hash64(h)
}

impl AppPathDict {
    /// Insert or look up `(exe_basename, full_path, real_path)` in this dictionary.
    /// Returns `Some((path_id, mutated))` where `mutated == true` when a new entry (or new `real`
    /// view / newly initialized salt) was added and `self.epoch` was bumped.
    pub fn upsert_entry(
        &mut self,
        exe_basename: &str,
        full_path: &str,
        real_path: Option<String>,
    ) -> Option<(PathId, bool)> {
        let exe_clean = exe_basename.trim().to_ascii_lowercase();
        let norm_path = normalize_win_path_display(full_path);
        if exe_clean.is_empty() || norm_path.is_empty() {
            return None;
        }
        if self.v == 0 {
            self.v = 1;
        }
        let mut salt_initialized = false;
        if self.salt == [0, 0] {
            self.salt = generate_random_salt();
            salt_initialized = true;
        }

        let norm_key = norm_path.to_lowercase();
        let clean_real = real_path
            .map(|r| normalize_win_path_display(&r))
            .filter(|r| !r.is_empty() && r.to_lowercase() != norm_key);

        let mut candidate = compute_salted_path_id(self.salt, &exe_clean, &norm_path);
        for _ in 0..64 {
            if let Some(existing) = self.entries.get_mut(&candidate) {
                if existing.exe.eq_ignore_ascii_case(&exe_clean)
                    && normalize_win_path_key(&existing.path) == norm_key
                {
                    if existing.real.is_none() && clean_real.is_some() {
                        existing.real = clean_real;
                        self.epoch = self.epoch.saturating_add(1);
                        return Some((candidate, true));
                    }
                    return Some((candidate, salt_initialized));
                }
                let next_raw = (candidate.get() % PathId::MAX_RAW) + 1;
                candidate = PathId::new(next_raw)?;
            } else {
                self.entries.insert(
                    candidate,
                    AppPathDictEntry {
                        exe: exe_clean,
                        path: norm_path,
                        real: clean_real,
                    },
                );
                self.epoch = self.epoch.saturating_add(1);
                return Some((candidate, true));
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathRoot {
    Drive(u8),
    Unc { server: String, share: String },
    Unrooted,
}

/// Pre-parsed Windows path representation supporting zero-syscall component matching and `/` regex matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedWinPath {
    root: PathRoot,
    /// Lowercased path components after `root` (with `.` and lexical `..` resolved when literal).
    components: Vec<String>,
    /// Forward-slash normalized full path (`D:/Work/venv/Scripts/python.exe`).
    slash_full: String,
    /// Forward-slash normalized parent directory (`D:/Work/venv/Scripts`).
    slash_parent: String,
}

impl NormalizedWinPath {
    pub fn parse(raw: &str) -> Option<Self> {
        let disp = normalize_win_path_display(raw);
        if disp.is_empty() {
            return None;
        }
        let b = disp.as_bytes();
        let (root, rest) = if b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b.len() == 2 || b[2] == b'\\')
        {
            let tail = if b.len() > 2 { &disp[3..] } else { "" };
            (PathRoot::Drive(b[0].to_ascii_lowercase()), tail)
        } else if disp.starts_with("\\\\") {
            let after = &disp[2..];
            let mut iter = after.split('\\').filter(|s| !s.is_empty());
            let server = iter.next()?.to_lowercase();
            let share = iter.next().unwrap_or("").to_lowercase();
            let consumed_prefix = {
                let mut parts = after.splitn(3, '\\');
                let _ = parts.next();
                let _ = parts.next();
                parts.next().unwrap_or("")
            };
            (PathRoot::Unc { server, share }, consumed_prefix)
        } else {
            (PathRoot::Unrooted, disp.as_str())
        };

        let mut components: Vec<String> = Vec::new();
        for part in rest.split('\\') {
            let p = part.trim();
            if p.is_empty() || p == "." {
                continue;
            }
            if p == ".." && !components.is_empty() && components.last().is_some_and(|c| c != "..") {
                components.pop();
                continue;
            }
            components.push(p.to_lowercase());
        }

        let slash_full = disp.replace('\\', "/");
        let slash_parent = match slash_full.rfind('/') {
            Some(idx) if idx > 0 => slash_full[..idx].to_string(),
            _ => slash_full.clone(),
        };

        Some(Self {
            root,
            components,
            slash_full,
            slash_parent,
        })
    }
}

/// Dual-view indexed executable path (`path` + optional `fs::canonicalize` `real` target).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedPath {
    pub primary: NormalizedWinPath,
    pub real: Option<NormalizedWinPath>,
}

impl IndexedPath {
    pub fn from_entry(path: &str, real: Option<&str>) -> Option<Self> {
        let primary = NormalizedWinPath::parse(path)?;
        let real_parsed = real
            .and_then(NormalizedWinPath::parse)
            .filter(|r| *r != primary);
        Some(Self {
            primary,
            real: real_parsed,
        })
    }
}

/// In-memory O(1) lookup table resolving `ActivitySegment.path_id` and Choice 2A unambiguous
/// 1:1 legacy `exe_basename` fallbacks without disk I/O during classification.
#[derive(Debug, Clone, Default)]
pub struct PathIndex {
    epoch: u64,
    by_id: HashMap<PathId, (String, IndexedPath)>,
    /// Lowercased `exe_basename` -> `Some((canonical_path_key, IndexedPath))` when unambiguous (1 distinct path),
    /// or `None` when ambiguous (`>= 2` distinct paths exist on this machine).
    unambiguous_by_exe: HashMap<String, Option<(String, IndexedPath)>>,
    unambiguous_fingerprint: u64,
}

impl PathIndex {
    pub fn from_dict(dict: &AppPathDict) -> Self {
        Self::from_dict_and_legacy(dict, &BTreeMap::new())
    }

    pub fn from_dict_and_legacy(
        dict: &AppPathDict,
        legacy_app_paths: &BTreeMap<String, String>,
    ) -> Self {
        let mut idx = Self {
            epoch: dict.epoch,
            by_id: HashMap::with_capacity(dict.entries.len()),
            unambiguous_by_exe: HashMap::new(),
            unambiguous_fingerprint: 0,
        };
        for (&pid, entry) in &dict.entries {
            idx.insert_raw_mapping(Some(pid), &entry.exe, &entry.path, entry.real.as_deref());
        }
        for (exe, path) in legacy_app_paths {
            let exe_trim = exe.trim();
            let path_trim = path.trim();
            if exe_trim.is_empty() || path_trim.is_empty() {
                continue;
            }
            idx.insert_raw_mapping(None, exe_trim, path_trim, None);
        }
        idx.recompute_fingerprint();
        idx
    }

    #[inline]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[inline]
    pub fn unambiguous_fingerprint(&self) -> u64 {
        self.unambiguous_fingerprint
    }

    pub fn upsert_entry(&mut self, pid: PathId, entry: &AppPathDictEntry, epoch: u64) {
        self.epoch = epoch;
        self.insert_raw_mapping(Some(pid), &entry.exe, &entry.path, entry.real.as_deref());
        self.recompute_fingerprint();
    }

    pub fn purge_exe(&mut self, exe: &str, epoch: u64) {
        let needle = exe.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return;
        }
        self.epoch = epoch;
        self.unambiguous_by_exe.remove(&needle);
        self.by_id.retain(|_, (entry_exe, _)| entry_exe != &needle);
        self.recompute_fingerprint();
    }

    fn insert_raw_mapping(
        &mut self,
        pid: Option<PathId>,
        exe: &str,
        path: &str,
        real: Option<&str>,
    ) {
        let exe_key = exe.trim().to_ascii_lowercase();
        if exe_key.is_empty() {
            return;
        }
        let Some(indexed) = IndexedPath::from_entry(path, real) else {
            return;
        };
        if let Some(id) = pid {
            self.by_id.insert(id, (exe_key.clone(), indexed.clone()));
        }
        let path_key = normalize_win_path_key(path);
        match self.unambiguous_by_exe.get_mut(&exe_key) {
            None => {
                self.unambiguous_by_exe
                    .insert(exe_key, Some((path_key, indexed)));
            }
            Some(Some((existing_key, existing_idx))) => {
                if *existing_key != path_key {
                    // Choice 2A: >= 2 distinct paths for the same exe_basename -> mark ambiguous!
                    self.unambiguous_by_exe.insert(exe_key, None);
                } else if existing_idx.real.is_none() && indexed.real.is_some() {
                    existing_idx.real = indexed.real;
                }
            }
            Some(None) => {}
        }
    }

    fn recompute_fingerprint(&mut self) {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0100_0000_01b3;
        let mut keys: Vec<(&str, Option<&str>)> = self
            .unambiguous_by_exe
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_ref().map(|(pk, _)| pk.as_str())))
            .collect();
        keys.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let mut h = FNV_OFFSET;
        for (exe, opt_path) in keys {
            for &b in exe.as_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(FNV_PRIME);
            }
            h ^= 0x1f;
            h = h.wrapping_mul(FNV_PRIME);
            match opt_path {
                Some(pk) => {
                    h ^= 1;
                    h = h.wrapping_mul(FNV_PRIME);
                    for &b in pk.as_bytes() {
                        h ^= u64::from(b);
                        h = h.wrapping_mul(FNV_PRIME);
                    }
                }
                None => {
                    h ^= 2; // explicitly ambiguous marker
                    h = h.wrapping_mul(FNV_PRIME);
                }
            }
            h ^= 0x1e;
            h = h.wrapping_mul(FNV_PRIME);
        }
        self.unambiguous_fingerprint = h;
    }

    /// Resolve effective `IndexedPath` for `seg`:
    /// - `seg.path_id == Some(pid)` -> strict dictionary lookup (`None` if absent, zero cross-binding).
    /// - `seg.path_id == None` -> Choice 2A unambiguous 1:1 fallback ONLY when `seg.app` has
    ///   strictly 1 known distinct path on this machine (`None` if `0` or `>= 2` paths exist).
    #[inline]
    pub fn resolve_segment<'a>(&'a self, seg: &ActivitySegment) -> Option<&'a IndexedPath> {
        if let Some(pid) = seg.path_id {
            return self.by_id.get(&pid).map(|(_, idx)| idx);
        }
        if self.unambiguous_by_exe.is_empty() {
            return None;
        }
        let app_trim = seg.app.trim();
        if app_trim.is_empty() || app_trim == "__offline__" || app_trim == "__system__" {
            return None;
        }
        let lookup = if app_trim.bytes().all(|b| !b.is_ascii_uppercase()) {
            self.unambiguous_by_exe.get(app_trim)
        } else {
            self.unambiguous_by_exe.get(&app_trim.to_ascii_lowercase())
        };
        lookup.and_then(|opt| opt.as_ref().map(|(_, idx)| idx))
    }
}

/// Returns the regex body if `pat` starts with `re:` (case-insensitive prefix).
#[inline]
pub fn strip_regex_prefix(pat: &str) -> Option<&str> {
    let t = pat.trim();
    if t.len() >= 3 && t.as_bytes()[..3].eq_ignore_ascii_case(b"re:") {
        Some(&t[3..])
    } else {
        None
    }
}

/// Validates a rule pattern (plain/glob always succeeds if non-empty; `re:...` validates
/// syntax and ReDoS complexity limits via `MiniRegex::compile`).
pub fn validate_rule_pattern(pat: &str) -> Result<(), String> {
    let trimmed = pat.trim();
    if trimmed.is_empty() {
        return Err("规则匹配条件不能为空".to_string());
    }
    if let Some(body) = strip_regex_prefix(trimmed) {
        MiniRegex::compile(body).map(|_| ()).map_err(|e| e.to_string())
    } else {
        Ok(())
    }
}

/// Case-insensitive wildcard matcher supporting `*` (0+ chars) and `?` (1 char).
/// Zero regex, zero heap allocation, O(N*M) worst-case, O(N) typical.
pub fn wildcard_match_ci(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return wildcard_match_bytes_ci(pattern.as_bytes(), text.as_bytes());
    }
    let p: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    wildcard_match_slice(&p, &t)
}

fn wildcard_match_bytes_ci(p: &[u8], t: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn wildcard_match_slice(p: &[char], t: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Zero-allocation SIMD-accelerated case-insensitive ASCII substring search.
/// `needle_lower` MUST be pure ASCII lowercase. Safe to run on arbitrary UTF-8 `haystack`
/// because multi-byte UTF-8 bytes are all `>= 0x80` and never collide with ASCII `0x00..=0x7F`.
#[inline]
pub(crate) fn contains_ascii_ci_prelowered(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if nlen > haystack.len() {
        return false;
    }
    let first_lo = needle_lower[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let max_start = haystack.len() - nlen;
    let search_slice = &haystack[..=max_start];
    let mut offset = 0usize;
    while offset <= max_start {
        let found = if first_lo == first_hi {
            memchr::memchr(first_lo, &search_slice[offset..])
        } else {
            memchr::memchr2(first_lo, first_hi, &search_slice[offset..])
        };
        let Some(rel) = found else {
            return false;
        };
        let idx = offset + rel;
        if haystack[idx + 1..idx + nlen].eq_ignore_ascii_case(&needle_lower[1..]) {
            return true;
        }
        offset = idx + 1;
    }
    false
}

/// Zero-allocation case-insensitive suffix check (ASCII case folding, exact match on non-ASCII bytes).
#[inline]
fn ends_with_ascii_ci(haystack: &str, suffix: &str) -> bool {
    let hb = haystack.as_bytes();
    let sb = suffix.as_bytes();
    hb.len() >= sb.len() && hb[hb.len() - sb.len()..].eq_ignore_ascii_case(sb)
}

/// Zero-allocation case-insensitive prefix check (ASCII case folding, exact match on non-ASCII bytes).
#[inline]
fn starts_with_ascii_ci(haystack: &str, prefix: &str) -> bool {
    let hb = haystack.as_bytes();
    let pb = prefix.as_bytes();
    hb.len() >= pb.len() && hb[..pb.len()].eq_ignore_ascii_case(pb)
}

/// Case-insensitive substring search (fast zero-alloc path for ASCII needles).
pub fn contains_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.is_ascii() {
        let nb = needle.as_bytes();
        let mut stack_buf = [0u8; 64];
        if nb.len() <= stack_buf.len() {
            for (dst, &src) in stack_buf.iter_mut().zip(nb.iter()) {
                *dst = src.to_ascii_lowercase();
            }
            return contains_ascii_ci_prelowered(haystack.as_bytes(), &stack_buf[..nb.len()]);
        }
        let lower = needle.to_ascii_lowercase();
        return contains_ascii_ci_prelowered(haystack.as_bytes(), lower.as_bytes());
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// Zero-alloc fast-path domain normalization (`Cow::Borrowed` when already lowercase & no `www.`).
#[inline]
pub(crate) fn normalize_domain_cow(raw: &str) -> Cow<'_, str> {
    let trimmed = raw.trim().trim_end_matches('.');
    if trimmed.bytes().all(|b| !b.is_ascii_uppercase()) {
        Cow::Borrowed(trimmed.strip_prefix("www.").unwrap_or(trimmed))
    } else {
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("www.") {
            Cow::Owned(rest.to_string())
        } else {
            Cow::Owned(lower)
        }
    }
}

/// Normalize domain string (trim, lowercase, strip leading `www.`).
pub fn normalize_domain(raw: &str) -> String {
    normalize_domain_cow(raw).into_owned()
}

/// Match a single `match_app` pattern against `app_exe` and friendly `app_name`.
/// Supports virtual cross-browser `@browser`, exact match, `*`/`?` wildcards, and linear-time `re:<regex>`.
pub fn match_app_pattern(pattern: &str, app_exe: &str, app_name: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
    }
    if pat.eq_ignore_ascii_case("@browser") {
        return is_browser_exe_ci(app_exe);
    }
    if let Some(re_body) = strip_regex_prefix(pat) {
        return MiniRegex::compile(re_body)
            .is_ok_and(|re| re.is_match(app_exe) || re.is_match(app_name));
    }
    if pat.contains('*') || pat.contains('?') {
        return wildcard_match_ci(pat, app_exe) || wildcard_match_ci(pat, app_name);
    }
    if app_exe.eq_ignore_ascii_case(pat) || app_name.eq_ignore_ascii_case(pat) {
        return true;
    }
    // Allow matching exe basename without `.exe` suffix (e.g. "Code" matches "Code.exe")
    if let Some(stem) = strip_exe_suffix(app_exe) {
        if stem.eq_ignore_ascii_case(pat) {
            return true;
        }
    }
    false
}

fn strip_exe_suffix(exe: &str) -> Option<&str> {
    if exe.len() > 4 && exe.as_bytes()[exe.len() - 4..].eq_ignore_ascii_case(b".exe") {
        Some(&exe[..exe.len() - 4])
    } else {
        None
    }
}

/// Match a single `match_domain` pattern against an extracted hostname.
/// - `re:<regex>`: linear-time regex match against normalized or raw hostname.
/// - Without wildcards: matches exact host or any subdomain (`github.com` matches `docs.github.com`).
/// - With `*`/`?`: wildcard glob match (`*.github.com` matches `gist.github.com`).
pub fn match_domain_pattern(pattern: &str, domain: &str) -> bool {
    let pat_raw = pattern.trim();
    if pat_raw.is_empty() || domain.is_empty() {
        return false;
    }
    let dom = normalize_domain_cow(domain);
    if let Some(re_body) = strip_regex_prefix(pat_raw) {
        return MiniRegex::compile(re_body)
            .is_ok_and(|re| re.is_match(&dom) || re.is_match(domain.trim()));
    }
    let pat = pat_raw.trim_end_matches('.');
    if pat.is_empty() {
        return false;
    }
    if pat.contains('*') || pat.contains('?') {
        return wildcard_match_ci(pat, &dom) || wildcard_match_ci(pat, domain.trim());
    }
    let pat_norm = normalize_domain_cow(pat);
    domain_matches_exact_or_sub(&dom, &pat_norm)
}

#[inline]
fn domain_matches_exact_or_sub(dom_norm: &str, pat_norm: &str) -> bool {
    if dom_norm == pat_norm {
        return true;
    }
    if dom_norm.len() > pat_norm.len() + 1 && dom_norm.ends_with(pat_norm) {
        let dot_pos = dom_norm.len() - pat_norm.len() - 1;
        return dom_norm.as_bytes()[dot_pos] == b'.';
    }
    false
}

/// Match a `match_title_contains` pattern against a window title.
/// Supports substring, `*`/`?` wildcards, and linear-time `re:<regex>`.
pub fn match_title_pattern(pattern: &str, title: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
    }
    if let Some(re_body) = strip_regex_prefix(pat) {
        return MiniRegex::compile(re_body).is_ok_and(|re| re.is_match(title));
    }
    if pat.contains('*') || pat.contains('?') {
        wildcard_match_ci(pat, title)
    } else {
        contains_ci(title, pat)
    }
}

/// Case-insensitive check for known browser executables (mirrors `daydial_collector::title::is_browser_exe`).
#[inline]
pub fn is_browser_exe_ci(exe: &str) -> bool {
    exe.eq_ignore_ascii_case("msedge.exe")
        || exe.eq_ignore_ascii_case("chrome.exe")
        || exe.eq_ignore_ascii_case("firefox.exe")
        || exe.eq_ignore_ascii_case("brave.exe")
        || exe.eq_ignore_ascii_case("arc.exe")
        || exe.eq_ignore_ascii_case("vivaldi.exe")
        || exe.eq_ignore_ascii_case("opera.exe")
        || exe.eq_ignore_ascii_case("zen.exe")
        || exe.eq_ignore_ascii_case("chromium.exe")
        || exe.eq_ignore_ascii_case("waterfox.exe")
        || exe.eq_ignore_ascii_case("floorp.exe")
        || exe.eq_ignore_ascii_case("librewolf.exe")
        || exe.eq_ignore_ascii_case("thorium.exe")
}

/// Infer a canonical domain from a window title when `seg.dom` is `None`
/// (e.g., Browser UIA OFF or unusual page title format). Zero-regex, zero-allocation scan.
pub fn infer_domain_from_title(title: &str) -> Option<&'static str> {
    let t = title.trim();
    if t.is_empty() {
        return None;
    }
    let tb = t.as_bytes();
    if contains_ascii_ci_prelowered(tb, b"github")
        || starts_with_ascii_ci(t, "your repositories")
    {
        return Some("github.com");
    }
    if contains_ascii_ci_prelowered(tb, b"linux.do")
        || contains_ascii_ci_prelowered(tb, b"linux do")
    {
        return Some("linux.do");
    }
    if contains_ascii_ci_prelowered(tb, b"gitlab") {
        return Some("gitlab.com");
    }
    if contains_ascii_ci_prelowered(tb, b"docs.rs") {
        return Some("docs.rs");
    }
    if contains_ascii_ci_prelowered(tb, b"developer.mozilla.org")
        || contains_ascii_ci_prelowered(tb, b"mdn web docs")
    {
        return Some("developer.mozilla.org");
    }
    if contains_ascii_ci_prelowered(tb, b"learn.microsoft.com")
        || contains_ascii_ci_prelowered(tb, b"microsoft learn")
    {
        return Some("learn.microsoft.com");
    }
    if contains_ascii_ci_prelowered(tb, b"stackoverflow.com")
        || contains_ascii_ci_prelowered(tb, b"stack overflow")
    {
        return Some("stackoverflow.com");
    }
    if contains_ascii_ci_prelowered(tb, b"chatgpt") {
        return Some("chatgpt.com");
    }
    if contains_ascii_ci_prelowered(tb, b"claude.ai")
        || ends_with_ascii_ci(t, " - claude")
        || ends_with_ascii_ci(t, " · claude")
        || t.eq_ignore_ascii_case("claude")
    {
        return Some("claude.ai");
    }
    if contains_ascii_ci_prelowered(tb, b"gemini.google.com")
        || contains_ascii_ci_prelowered(tb, b"google gemini")
        || ends_with_ascii_ci(t, " - gemini")
        || t.eq_ignore_ascii_case("gemini")
    {
        return Some("gemini.google.com");
    }
    if contains_ascii_ci_prelowered(tb, b"bilibili") || t.contains("哔哩哔哩") {
        return Some("bilibili.com");
    }
    if contains_ascii_ci_prelowered(tb, b"youtube") {
        return Some("youtube.com");
    }
    if contains_ascii_ci_prelowered(tb, b"zhihu.com") || t.contains("知乎") {
        return Some("zhihu.com");
    }
    if contains_ascii_ci_prelowered(tb, b"figma.com") {
        return Some("figma.com");
    }
    if contains_ascii_ci_prelowered(tb, b"notion.so")
        || contains_ascii_ci_prelowered(tb, b"notion.site")
    {
        return Some("notion.so");
    }
    if t.contains("中国知网") || contains_ascii_ci_word_prelowered(tb, b"cnki") {
        return Some("cnki.net");
    }
    if contains_ascii_ci_prelowered(tb, b"google scholar")
        || contains_ascii_ci_prelowered(tb, b"scholar.google.")
        || t.contains("谷歌学术")
    {
        return Some("scholar.google.com");
    }
    if contains_ascii_ci_prelowered(tb, b"arxiv:")
        || contains_ascii_ci_prelowered(tb, b"arxiv.org")
        || ends_with_ascii_ci(t, " - arxiv")
        || ends_with_ascii_ci(t, " | arxiv")
        || contains_ascii_ci_prelowered(tb, b" - arxiv - ")
        || t.eq_ignore_ascii_case("arxiv")
    {
        return Some("arxiv.org");
    }
    if contains_ascii_ci_prelowered(tb, b"overleaf") {
        return Some("overleaf.com");
    }
    if contains_ascii_ci_prelowered(tb, b"dribbble") {
        return Some("dribbble.com");
    }
    if contains_ascii_ci_prelowered(tb, b"kimi.ai")
        || contains_ascii_ci_prelowered(tb, b"kimi.moonshot.cn")
        || ends_with_ascii_ci(t, " - kimi")
        || contains_ascii_ci_prelowered(tb, b" - kimi - ")
        || t.eq_ignore_ascii_case("kimi")
    {
        return Some("kimi.moonshot.cn");
    }
    if contains_ascii_ci_prelowered(tb, b"doubao.com")
        || t.contains(" - 豆包")
        || t == "豆包"
    {
        return Some("doubao.com");
    }
    if contains_ascii_ci_prelowered(tb, b"localhost:") {
        return Some("localhost");
    }
    if contains_ascii_ci_prelowered(tb, b"127.0.0.1:") {
        return Some("127.0.0.1");
    }
    None
}

fn clean_domain_literal(pattern: &str) -> Option<String> {
    let clean = pattern
        .trim()
        .trim_start_matches("*.")
        .trim_start_matches('*')
        .trim_end_matches('*')
        .trim_end_matches('.');
    if clean.len() < 4 || !clean.contains('.') {
        return None;
    }
    Some(clean.to_lowercase())
}

/// Zero-allocation SIMD-accelerated case-insensitive ASCII word-boundary search.
/// `needle_lower` MUST be pure ASCII lowercase. Boundaries require non-ASCII-alphanumeric
/// neighbors (`!left.is_ascii_alphanumeric() && !right.is_ascii_alphanumeric()`), which
/// rejects substring collisions like `"log"` in `"catalog"` while naturally matching
/// mixed CJK/ASCII titles like `"DayDial专注..."`, `"【开源】DayDial:"`, and `"daydial-launch-posts"`.
#[inline]
pub(crate) fn contains_ascii_ci_word_prelowered(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let nlen = needle_lower.len();
    if nlen == 0 || nlen > haystack.len() {
        return false;
    }
    let first_lo = needle_lower[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let max_start = haystack.len() - nlen;
    let search_slice = &haystack[..=max_start];
    let mut start = 0usize;
    while start <= max_start {
        let found = if first_lo == first_hi {
            memchr::memchr(first_lo, &search_slice[start..])
        } else {
            memchr::memchr2(first_lo, first_hi, &search_slice[start..])
        };
        let Some(rel) = found else {
            return false;
        };
        let idx = start + rel;
        let end = idx + nlen;
        if haystack[idx + 1..end].eq_ignore_ascii_case(&needle_lower[1..]) {
            let left_ok = idx == 0 || !haystack[idx - 1].is_ascii_alphanumeric();
            let right_ok = end == haystack.len() || !haystack[end].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        start = idx + 1;
    }
    false
}

#[inline]
fn title_contains_domain_literal_ascii(title_bytes: &[u8], needle_lower: &[u8]) -> bool {
    contains_ascii_ci_word_prelowered(title_bytes, needle_lower)
}

/// Rule classification metadata returned without cloning `ActivitySegment`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentClassification {
    pub category: Category,
    pub category_id: Option<String>,
    pub focus_role: FocusRole,
    pub project: Option<String>,
    pub is_distraction: bool,
    pub groups: GroupMembership,
}

/// Zero-allocation borrowed classification metadata used on hot analytics & search paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BorrowedClassification<'a> {
    pub category: Category,
    pub category_id: &'a str,
    pub focus_role: FocusRole,
    pub project: Option<&'a str>,
    pub is_distraction: bool,
    pub groups: GroupMembership,
}

#[derive(Debug, Clone)]
enum CompiledAppPattern {
    AnyBrowser,
    Exact(String),
    Glob(String),
    Regex(MiniRegex),
}

impl CompiledAppPattern {
    fn compile(raw: &str, allow_virtual_browser: bool) -> Option<Self> {
        let pat = raw.trim();
        if pat.is_empty() {
            return None;
        }
        if pat.eq_ignore_ascii_case("@browser") {
            return allow_virtual_browser.then_some(Self::AnyBrowser);
        }
        if let Some(re_body) = strip_regex_prefix(pat) {
            return MiniRegex::compile(re_body).ok().map(Self::Regex);
        }
        if pat.contains('*') || pat.contains('?') {
            Some(Self::Glob(pat.to_string()))
        } else {
            Some(Self::Exact(pat.to_string()))
        }
    }

    #[inline]
    fn matches(&self, app_exe: &str, app_stem: Option<&str>, app_name: &str) -> bool {
        match self {
            Self::AnyBrowser => is_browser_exe_ci(app_exe),
            Self::Exact(pat) => {
                app_exe.eq_ignore_ascii_case(pat)
                    || app_name.eq_ignore_ascii_case(pat)
                    || app_stem.is_some_and(|s| s.eq_ignore_ascii_case(pat))
            }
            Self::Glob(pat) => wildcard_match_ci(pat, app_exe) || wildcard_match_ci(pat, app_name),
            Self::Regex(re) => re.is_match(app_exe) || re.is_match(app_name),
        }
    }
}

#[derive(Debug, Clone)]
enum CompiledDomainPattern {
    ExactOrSub {
        norm: String,
        literal_lower: Option<String>,
    },
    Glob {
        pat_lower: String,
        literal_lower: Option<String>,
    },
    Regex(MiniRegex),
}

impl CompiledDomainPattern {
    fn compile(raw: &str) -> Option<Self> {
        let pat_raw = raw.trim();
        if pat_raw.is_empty() {
            return None;
        }
        if let Some(re_body) = strip_regex_prefix(pat_raw) {
            return MiniRegex::compile(re_body).ok().map(Self::Regex);
        }
        let pat = pat_raw.trim_end_matches('.');
        if pat.is_empty() {
            return None;
        }
        let literal_lower = clean_domain_literal(pat);
        if pat.contains('*') || pat.contains('?') {
            Some(Self::Glob {
                pat_lower: pat.to_ascii_lowercase(),
                literal_lower,
            })
        } else {
            Some(Self::ExactOrSub {
                norm: normalize_domain(pat),
                literal_lower,
            })
        }
    }

    #[inline]
    fn matches_domain(&self, dom_norm: &str, dom_raw_trimmed: &str) -> bool {
        match self {
            Self::ExactOrSub { norm, .. } => domain_matches_exact_or_sub(dom_norm, norm),
            Self::Glob { pat_lower, .. } => {
                wildcard_match_ci(pat_lower, dom_norm)
                    || wildcard_match_ci(pat_lower, dom_raw_trimmed)
            }
            Self::Regex(re) => re.is_match(dom_norm) || re.is_match(dom_raw_trimmed),
        }
    }

    #[inline]
    fn literal_lower(&self) -> Option<&str> {
        match self {
            Self::ExactOrSub { literal_lower, .. } | Self::Glob { literal_lower, .. } => {
                literal_lower.as_deref()
            }
            Self::Regex(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
enum CompiledTitlePattern {
    AsciiSub(String),
    UnicodeSub(String),
    Glob(String),
    Regex(MiniRegex),
}

impl CompiledTitlePattern {
    fn compile(raw: &str) -> Option<Self> {
        let pat = raw.trim();
        if pat.is_empty() {
            return None;
        }
        if let Some(re_body) = strip_regex_prefix(pat) {
            return MiniRegex::compile(re_body).ok().map(Self::Regex);
        }
        if pat.contains('*') || pat.contains('?') {
            Some(Self::Glob(pat.to_string()))
        } else if pat.is_ascii() {
            Some(Self::AsciiSub(pat.to_ascii_lowercase()))
        } else {
            Some(Self::UnicodeSub(pat.to_lowercase()))
        }
    }

    #[inline]
    fn matches_str(&self, hay: &str, hay_lower_cache: &mut Option<String>, is_title: bool) -> bool {
        match self {
            Self::AsciiSub(needle) => {
                contains_ascii_ci_prelowered(hay.as_bytes(), needle.as_bytes())
            }
            Self::UnicodeSub(needle) => {
                if is_title {
                    let lower = hay_lower_cache.get_or_insert_with(|| hay.to_lowercase());
                    lower.contains(needle.as_str())
                } else {
                    hay.to_lowercase().contains(needle.as_str())
                }
            }
            Self::Glob(pat) => wildcard_match_ci(pat, hay),
            Self::Regex(re) => re.is_match(hay),
        }
    }
}

#[inline]
fn component_has_exe_ext(comp_lower: &str) -> bool {
    comp_lower.ends_with(".exe")
        || comp_lower.ends_with(".com")
        || comp_lower.ends_with(".bat")
        || comp_lower.ends_with(".cmd")
        || comp_lower.ends_with(".scr")
}

#[inline]
fn path_component_matches(pat_comp_lower: &str, target_comp_lower: &str) -> bool {
    if pat_comp_lower.contains('*') || pat_comp_lower.contains('?') {
        wildcard_match_ci(pat_comp_lower, target_comp_lower)
    } else {
        pat_comp_lower == target_comp_lower
    }
}

#[inline]
fn path_root_matches(pat_root: &PathRoot, target_root: &PathRoot) -> bool {
    match (pat_root, target_root) {
        (PathRoot::Drive(a), PathRoot::Drive(b)) => a == b,
        (
            PathRoot::Unc {
                server: ps,
                share: psh,
            },
            PathRoot::Unc {
                server: ts,
                share: tsh,
            },
        ) => !psh.is_empty() && path_component_matches(ps, ts) && path_component_matches(psh, tsh),
        _ => false,
    }
}

#[derive(Debug, Clone)]
enum InnerPathPattern {
    Components {
        root: PathRoot,
        comps: Vec<String>,
        targets_file: bool,
    },
    Regex(MiniRegex),
}

impl InnerPathPattern {
    fn compile(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(re_body) = strip_regex_prefix(trimmed) {
            return MiniRegex::compile(re_body).ok().map(Self::Regex);
        }
        let parsed = NormalizedWinPath::parse(trimmed)?;
        if matches!(parsed.root, PathRoot::Unrooted) && parsed.components.is_empty() {
            return None;
        }
        if matches!(parsed.root, PathRoot::Unc { ref share, .. } if share.is_empty()) {
            return None;
        }
        let targets_file = parsed
            .components
            .last()
            .is_some_and(|last| component_has_exe_ext(last));
        Some(Self::Components {
            root: parsed.root,
            comps: parsed.components,
            targets_file,
        })
    }

    #[inline]
    fn matches_single(&self, target: &NormalizedWinPath) -> bool {
        match self {
            Self::Regex(re) => {
                re.is_match(&target.slash_full) || re.is_match(&target.slash_parent)
            }
            Self::Components {
                root,
                comps,
                targets_file,
            } => {
                let all = &target.components;
                if *targets_file {
                    match root {
                        PathRoot::Unrooted => {
                            if comps.is_empty() || all.len() < comps.len() {
                                return false;
                            }
                            let tail = &all[all.len() - comps.len()..];
                            comps
                                .iter()
                                .zip(tail.iter())
                                .all(|(p, t)| path_component_matches(p, t))
                        }
                        _ => {
                            path_root_matches(root, &target.root)
                                && all.len() == comps.len()
                                && comps
                                    .iter()
                                    .zip(all.iter())
                                    .all(|(p, t)| path_component_matches(p, t))
                        }
                    }
                } else {
                    // Target executable paths always end in the `.exe` filename; directory patterns
                    // match strictly against the parent directory component chain.
                    let parent_len = if all
                        .last()
                        .is_some_and(|last| component_has_exe_ext(last))
                    {
                        all.len().saturating_sub(1)
                    } else {
                        all.len()
                    };
                    let parent = &all[..parent_len];
                    match root {
                        PathRoot::Unrooted => {
                            if comps.is_empty() || parent.len() < comps.len() {
                                return false;
                            }
                            parent.windows(comps.len()).any(|win| {
                                comps
                                    .iter()
                                    .zip(win.iter())
                                    .all(|(p, t)| path_component_matches(p, t))
                            })
                        }
                        _ => {
                            path_root_matches(root, &target.root)
                                && parent.len() >= comps.len()
                                && comps
                                    .iter()
                                    .zip(parent[..comps.len()].iter())
                                    .all(|(p, t)| path_component_matches(p, t))
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct CompiledPathPattern {
    primary: InnerPathPattern,
    canonical_alias: Option<InnerPathPattern>,
}

impl CompiledPathPattern {
    fn compile(raw: &str, aliases: &BTreeMap<String, String>) -> Option<Self> {
        let primary = InnerPathPattern::compile(raw)?;
        let canonical_alias = if strip_regex_prefix(raw).is_none() && !aliases.is_empty() {
            let key = normalize_win_path_key(raw);
            if let Some(exact) = aliases.get(&key) {
                InnerPathPattern::compile(exact)
            } else {
                aliases
                    .iter()
                    .filter_map(|(ak, av)| {
                        let tail = key.strip_prefix(ak.as_str())?;
                        if tail.starts_with('\\') {
                            Some((ak.len(), format!("{}{tail}", av.trim_end_matches('\\'))))
                        } else {
                            None
                        }
                    })
                    .max_by_key(|(len, _)| *len)
                    .and_then(|(_, rewritten)| InnerPathPattern::compile(&rewritten))
            }
        } else {
            None
        };
        Some(Self {
            primary,
            canonical_alias,
        })
    }

    #[inline]
    fn matches(&self, target: &IndexedPath) -> bool {
        let matches_inner = |pat: &InnerPathPattern| -> bool {
            pat.matches_single(&target.primary)
                || target
                    .real
                    .as_ref()
                    .is_some_and(|real_view| pat.matches_single(real_view))
        };
        matches_inner(&self.primary)
            || self
                .canonical_alias
                .as_ref()
                .is_some_and(matches_inner)
    }
}

/// Pure component-wise path matcher helper (rooted prefix, UNC share boundary, unrooted
/// contiguous directory segment subsequence, per-component `*`/`?` glob that never crosses `\`,
/// and `re:<regex>` on `/`-normalized paths).
pub fn match_path_pattern(pattern: &str, full_exe_path: &str) -> bool {
    let Some(pat) = InnerPathPattern::compile(pattern) else {
        return false;
    };
    let Some(target) = NormalizedWinPath::parse(full_exe_path) else {
        return false;
    };
    pat.matches_single(&target)
}

struct ClassifyContext<'a> {
    seg: &'a ActivitySegment,
    path_index: &'a PathIndex,
    app_stem: Option<&'a str>,
    effective_dom: Option<Option<(Cow<'a, str>, &'a str)>>,
    resolved_path: Option<Option<&'a IndexedPath>>,
    title_has_dot: Option<bool>,
    title_lower: Option<String>,
}

impl<'a> ClassifyContext<'a> {
    #[inline]
    fn new(seg: &'a ActivitySegment, path_index: &'a PathIndex) -> Self {
        Self {
            seg,
            path_index,
            app_stem: strip_exe_suffix(&seg.app),
            effective_dom: None,
            resolved_path: None,
            title_has_dot: None,
            title_lower: None,
        }
    }

    #[inline]
    fn effective_domain(&mut self) -> Option<(&str, &str)> {
        let entry = self.effective_dom.get_or_insert_with(|| {
            if let Some(d) = self.seg.dom.as_deref() {
                let trimmed = d.trim();
                if !trimmed.is_empty() {
                    return Some((normalize_domain_cow(trimmed), trimmed));
                }
            }
            if is_browser_exe_ci(&self.seg.app) {
                infer_domain_from_title(&self.seg.title)
                    .map(|inferred| (Cow::Borrowed(inferred), inferred))
            } else {
                None
            }
        });
        entry.as_ref().map(|(norm, raw)| (norm.as_ref(), *raw))
    }

    #[inline]
    fn effective_path(&mut self) -> Option<&'a IndexedPath> {
        *self
            .resolved_path
            .get_or_insert_with(|| self.path_index.resolve_segment(self.seg))
    }

    #[inline]
    fn title_has_dot(&mut self) -> bool {
        *self
            .title_has_dot
            .get_or_insert_with(|| memchr::memchr(b'.', self.seg.title.as_bytes()).is_some())
    }
}

/// Unified precompiled 8-axis selector shared between `MatchRule` and `FocusGroup`.
#[derive(Debug, Clone)]
struct CompiledSelector {
    poisoned: bool,
    has_app: bool,
    has_dom: bool,
    has_title: bool,
    has_path: bool,
    has_exclude_path: bool,
    positive_axes: u8,
    has_exclusions: bool,
    app_patterns: Vec<CompiledAppPattern>,
    dom_patterns: Vec<CompiledDomainPattern>,
    title_patterns: Vec<CompiledTitlePattern>,
    path_patterns: Vec<CompiledPathPattern>,
    exclude_app_patterns: Vec<CompiledAppPattern>,
    exclude_dom_patterns: Vec<CompiledDomainPattern>,
    exclude_title_patterns: Vec<CompiledTitlePattern>,
    exclude_path_patterns: Vec<CompiledPathPattern>,
}

impl CompiledSelector {
    fn compile(sel: SelectorRef<'_>, path_aliases: &BTreeMap<String, String>) -> Self {
        let has_app = !sel.match_app.is_empty();
        let has_dom = !sel.match_domain.is_empty();
        let has_title = !sel.match_title_contains.is_empty();
        let has_path = !sel.match_path.is_empty();
        let has_exclude_path = !sel.exclude_path.is_empty();
        let positive_axes = sel.positive_axis_count();
        let has_exclusions = sel.has_any_exclusion();

        let app_patterns: Vec<CompiledAppPattern> = sel
            .match_app
            .iter()
            .filter_map(|p| CompiledAppPattern::compile(p, true))
            .collect();
        let dom_patterns: Vec<CompiledDomainPattern> = sel
            .match_domain
            .iter()
            .filter_map(|p| CompiledDomainPattern::compile(p))
            .collect();
        let title_patterns: Vec<CompiledTitlePattern> = sel
            .match_title_contains
            .iter()
            .filter_map(|p| CompiledTitlePattern::compile(p))
            .collect();
        let path_patterns: Vec<CompiledPathPattern> = sel
            .match_path
            .iter()
            .filter_map(|p| CompiledPathPattern::compile(p, path_aliases))
            .collect();

        let exclude_app_patterns: Vec<CompiledAppPattern> = sel
            .exclude_app
            .iter()
            .filter_map(|p| CompiledAppPattern::compile(p, true))
            .collect();
        let exclude_dom_patterns: Vec<CompiledDomainPattern> = sel
            .exclude_domain
            .iter()
            .filter_map(|p| CompiledDomainPattern::compile(p))
            .collect();
        let exclude_title_patterns: Vec<CompiledTitlePattern> = sel
            .exclude_title_contains
            .iter()
            .filter_map(|p| CompiledTitlePattern::compile(p))
            .collect();
        let exclude_path_patterns: Vec<CompiledPathPattern> = sel
            .exclude_path
            .iter()
            .filter_map(|p| CompiledPathPattern::compile(p, path_aliases))
            .collect();

        // Fail-closed: empty/exclusion-only selectors, positive axes with 0 valid patterns,
        // or ANY malformed exclusion pattern (e.g. broken regex in hand-edited JSON) poison the selector.
        let poisoned = positive_axes == 0
            || (has_app && app_patterns.is_empty())
            || (has_dom && dom_patterns.is_empty())
            || (has_title && title_patterns.is_empty())
            || (has_path && path_patterns.is_empty())
            || exclude_app_patterns.len() != sel.exclude_app.len()
            || exclude_dom_patterns.len() != sel.exclude_domain.len()
            || exclude_title_patterns.len() != sel.exclude_title_contains.len()
            || exclude_path_patterns.len() != sel.exclude_path.len();

        Self {
            poisoned,
            has_app,
            has_dom,
            has_title,
            has_path,
            has_exclude_path,
            positive_axes,
            has_exclusions,
            app_patterns,
            dom_patterns,
            title_patterns,
            path_patterns,
            exclude_app_patterns,
            exclude_dom_patterns,
            exclude_title_patterns,
            exclude_path_patterns,
        }
    }

    #[inline]
    fn matches(&self, ctx: &mut ClassifyContext<'_>) -> bool {
        if self.poisoned || (!self.has_app && !self.has_dom && !self.has_title && !self.has_path) {
            return false;
        }
        if self.has_app
            && !self
                .app_patterns
                .iter()
                .any(|p| p.matches(&ctx.seg.app, ctx.app_stem, &ctx.seg.name))
        {
            return false;
        }
        // Fail-closed on unknown path whenever selector touches `match_path` OR `exclude_path`.
        if self.has_path || self.has_exclude_path {
            let Some(indexed_path) = ctx.effective_path() else {
                return false;
            };
            if self.has_path && !self.path_patterns.iter().any(|p| p.matches(indexed_path)) {
                return false;
            }
            if self.has_exclude_path
                && self
                    .exclude_path_patterns
                    .iter()
                    .any(|p| p.matches(indexed_path))
            {
                return false;
            }
        }
        if self.has_dom && !dom_patterns_match(&self.dom_patterns, ctx) {
            return false;
        }
        if self.has_title {
            let title_ok = self.title_patterns.iter().any(|p| {
                p.matches_str(&ctx.seg.title, &mut ctx.title_lower, true)
                    || ctx
                        .seg
                        .dom
                        .as_deref()
                        .is_some_and(|d| p.matches_str(d, &mut ctx.title_lower, false))
            });
            if !title_ok {
                return false;
            }
        }
        if !self.exclude_app_patterns.is_empty()
            && self
                .exclude_app_patterns
                .iter()
                .any(|p| p.matches(&ctx.seg.app, ctx.app_stem, &ctx.seg.name))
        {
            return false;
        }
        if !self.exclude_dom_patterns.is_empty()
            && dom_patterns_match(&self.exclude_dom_patterns, ctx)
        {
            return false;
        }
        if !self.exclude_title_patterns.is_empty()
            && self.exclude_title_patterns.iter().any(|p| {
                p.matches_str(&ctx.seg.title, &mut ctx.title_lower, true)
                    || ctx
                        .seg
                        .dom
                        .as_deref()
                        .is_some_and(|d| p.matches_str(d, &mut ctx.title_lower, false))
            })
        {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone)]
struct CompiledFocusGroup {
    bit: u32,
    members: Vec<CompiledSelector>,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    rule: MatchRule,
    /// True when this is a built-in rule whose classification or match parameters
    /// have been edited by the user away from factory defaults.
    modified_builtin: bool,
    selector: CompiledSelector,
    has_assign_project: bool,
    /// Precomputed `effective_rule_distraction` against the rule's own resolved category.
    matched_is_distraction: bool,
}

fn dom_patterns_match(patterns: &[CompiledDomainPattern], ctx: &mut ClassifyContext<'_>) -> bool {
    if let Some((dom_norm, dom_raw)) = ctx.effective_domain() {
        patterns.iter().any(|p| p.matches_domain(dom_norm, dom_raw))
    } else if ctx.title_has_dot() {
        let title_bytes = ctx.seg.title.as_bytes();
        patterns.iter().any(|p| {
            let Some(lit) = p.literal_lower() else {
                return false;
            };
            if lit.is_ascii() {
                title_contains_domain_literal_ascii(title_bytes, lit.as_bytes())
            } else {
                let hay = ctx
                    .title_lower
                    .get_or_insert_with(|| ctx.seg.title.to_lowercase());
                let mut start = 0usize;
                while let Some(rel) = hay[start..].find(lit) {
                    let idx = start + rel;
                    let end = idx + lit.len();
                    let left_ok = idx == 0 || !hay.as_bytes()[idx - 1].is_ascii_alphanumeric();
                    let right_ok = end == hay.len() || !hay.as_bytes()[end].is_ascii_alphanumeric();
                    if left_ok && right_ok {
                        return true;
                    }
                    start = idx + hay[idx..].chars().next().map_or(1, char::len_utf8);
                }
                false
            }
        })
    } else {
        false
    }
}

impl CompiledRule {
    fn tier(&self) -> u8 {
        if !self.rule.builtin {
            3 // Custom user rule: highest priority
        } else if self.modified_builtin {
            2 // User-edited built-in rule: beats untouched built-ins and ProjectMeta
        } else {
            1 // Factory built-in rule
        }
    }

    #[inline]
    fn has_title_or_dom(&self) -> bool {
        self.selector.has_title || self.selector.has_dom
    }

    #[inline]
    fn matches(&self, ctx: &mut ClassifyContext<'_>) -> bool {
        self.selector.matches(ctx)
    }
}

/// Compiled high-speed rule, focus-group, path-index & project alias engine.
#[derive(Debug, Clone)]
pub struct RuleEngine {
    config: RulesConfig,
    compiled: Vec<CompiledRule>,
    /// True if at least one enabled `CompiledRule` carries a non-empty `assign_project`.
    has_any_project_rule: bool,
    compiled_focus_groups: Vec<CompiledFocusGroup>,
    /// Explicitly disabled rules plus deleted factory built-in rules, consulted ONLY on the
    /// unmatched fallback path so collector-stamped `seg.cat` hints never resurrect rules the
    /// user deliberately disabled or deleted.
    suppressed_rules: Vec<CompiledRule>,
    /// True when the source `RulesConfig` represents an initialized rules/categories catalog
    /// (as loaded from disk or edited in UI) rather than a bare `RulesConfig::default()`.
    suppress_missing_builtins: bool,
    compiled_ignore_apps: Vec<CompiledAppPattern>,
    /// Lowercased alias -> canonical project name.
    alias_lookup: HashMap<String, String>,
    /// Ordered list of `(alias_lower, canonical_name, is_ascii)` for title fallback matching (longest first, >= 3 chars).
    title_aliases: Vec<(String, String, bool)>,
    /// Lowercased canonical project name -> `ProjectMeta`.
    project_meta_lookup: HashMap<String, ProjectMeta>,
    path_index: PathIndex,
    /// One-time `fs::canonicalize` map (`norm_rule_path_key -> canonical_display_path`) populated at load.
    rule_path_aliases: BTreeMap<String, String>,
    rule_path_aliases_hash: u64,
    hash: String,
}

impl RuleEngine {
    pub fn from_config(config: RulesConfig) -> Self {
        Self::from_config_with_paths(config, PathIndex::default(), BTreeMap::new())
    }

    pub fn from_config_with_paths(
        mut config: RulesConfig,
        path_index: PathIndex,
        rule_path_aliases: BTreeMap<String, String>,
    ) -> Self {
        let suppress_missing_builtins = !config.rules.is_empty() || !config.categories.is_empty();
        ensure_builtin_categories(&mut config);
        let mut engine = Self {
            config,
            compiled: Vec::new(),
            has_any_project_rule: false,
            compiled_focus_groups: Vec::new(),
            suppressed_rules: Vec::new(),
            suppress_missing_builtins,
            compiled_ignore_apps: Vec::new(),
            alias_lookup: HashMap::new(),
            title_aliases: Vec::new(),
            project_meta_lookup: HashMap::new(),
            path_index,
            rule_path_aliases,
            rule_path_aliases_hash: 0,
            hash: String::new(),
        };
        engine.rebuild_indices();
        engine
    }

    pub fn with_builtins() -> Self {
        Self::from_config(default_rules_config())
    }

    pub fn config(&self) -> &RulesConfig {
        &self.config
    }

    pub fn rules_hash(&self) -> &str {
        &self.hash
    }

    pub fn path_index(&self) -> &PathIndex {
        &self.path_index
    }

    pub fn path_index_mut(&mut self) -> &mut PathIndex {
        &mut self.path_index
    }

    pub fn set_path_index(&mut self, path_index: PathIndex) {
        self.path_index = path_index;
    }

    #[inline]
    pub fn has_path_selectors(&self) -> bool {
        self.config.has_path_selectors()
    }

    /// Optional suffix mixed into `effective_cache_rules_key` ONLY when `has_path_selectors()` is true,
    /// combining `(canonical alias hash, PathIndex.epoch, unambiguous exe map hash)`.
    pub fn path_cache_key_suffix(&self) -> Option<String> {
        if !self.has_path_selectors() {
            return None;
        }
        Some(format!(
            ":pa{:016x}:pe{}:pu{:016x}",
            self.rule_path_aliases_hash,
            self.path_index.epoch(),
            self.path_index.unambiguous_fingerprint()
        ))
    }

    pub fn is_ignored_app(&self, app_exe: &str) -> bool {
        // Defense-in-depth: never let DayDial (or legacy Trace) self-tracking pollute focus metrics
        let trimmed = app_exe.trim();
        if trimmed.eq_ignore_ascii_case("daydial.exe") || trimmed.eq_ignore_ascii_case("trace.exe") {
            return true;
        }
        let stem = strip_exe_suffix(app_exe);
        self.compiled_ignore_apps
            .iter()
            .any(|p| p.matches(app_exe, stem, app_exe))
    }

    pub fn is_project_sensitive(&self, project: &str) -> bool {
        self.project_meta(project).is_some_and(|m| m.sensitive)
    }

    pub fn project_meta(&self, project: &str) -> Option<&ProjectMeta> {
        if self.project_meta_lookup.is_empty() {
            return None;
        }
        let canonical = self.resolve_project_alias_ref(project);
        if canonical.is_empty() {
            return None;
        }
        if canonical.is_ascii() && canonical.bytes().all(|b| !b.is_ascii_uppercase()) {
            self.project_meta_lookup.get(canonical)
        } else {
            self.project_meta_lookup.get(&canonical.to_lowercase())
        }
    }

    /// Borrow-based project alias resolution (zero allocation on fast path).
    #[inline]
    pub(crate) fn resolve_project_alias_ref<'a>(&'a self, raw: &'a str) -> &'a str {
        let trimmed = raw.trim();
        if trimmed.is_empty() || self.alias_lookup.is_empty() {
            return trimmed;
        }
        if trimmed.is_ascii() && trimmed.bytes().all(|b| !b.is_ascii_uppercase()) {
            if let Some(canonical) = self.alias_lookup.get(trimmed) {
                return canonical.as_str();
            }
            return trimmed;
        }
        let key = trimmed.to_lowercase();
        if let Some(canonical) = self.alias_lookup.get(&key) {
            return canonical.as_str();
        }
        trimmed
    }

    /// Resolve a raw project hint through `project_aliases` and `ProjectMeta.aliases`.
    pub fn resolve_project_alias(&self, raw: &str) -> String {
        self.resolve_project_alias_ref(raw).to_string()
    }

    /// Resolve a `CategoryDef` from this engine's `RulesConfig` (supports custom & built-in IDs).
    pub fn resolve_category(&self, cat: Category, cat_id: Option<&str>) -> CategoryDef {
        resolve_category(&self.config, cat, cat_id)
    }

    /// Zero-allocation category lookup returning `(id, focus_role)` borrowed from `self.config` or static.
    #[inline]
    fn resolve_category_meta(&self, cat: Category, cat_id: Option<&str>) -> (&str, FocusRole) {
        resolve_category_meta(&self.config, cat, cat_id)
    }

    #[inline]
    fn evaluate_focus_groups(&self, ctx: &mut ClassifyContext<'_>) -> GroupMembership {
        if self.compiled_focus_groups.is_empty() {
            return GroupMembership::NONE;
        }
        let mut members = 0u32;
        for g in &self.compiled_focus_groups {
            if g.members.iter().any(|s| s.matches(ctx)) {
                members |= g.bit;
            }
        }
        GroupMembership { members }
    }

    /// Zero-allocation classification returning borrowed references into `self` and `seg`.
    pub(crate) fn classify_borrowed<'a>(&'a self, seg: &'a ActivitySegment) -> BorrowedClassification<'a> {
        if seg.state.is_away() {
            return BorrowedClassification {
                category: Category::IdleAfk,
                category_id: Category::IdleAfk.builtin_id(),
                focus_role: FocusRole::Neutral,
                project: None,
                is_distraction: false,
                groups: GroupMembership::NONE,
            };
        }

        // Sentinel: `Some("")` means a per-segment `SegmentOverride` explicitly cleared project
        // ownership — skip rule `assign_project`, raw hint, and title alias inference.
        let proj_explicitly_cleared = seg.proj.as_deref() == Some("");
        let mut ctx = ClassifyContext::new(seg, &self.path_index);

        // 0. Per-segment explicit override or manual offline activity (`cat_id` or `manual`)
        //    takes top precedence over app/domain rules so single-segment edits never mutate rules,
        //    while still evaluating `FocusGroup` membership!
        let explicit_seg_cat_id = seg.cat_id.as_deref().filter(|s| !s.trim().is_empty());
        if explicit_seg_cat_id.is_some() || seg.manual {
            let groups = self.evaluate_focus_groups(&mut ctx);
            let raw_project: Option<&'a str> = if proj_explicitly_cleared {
                None
            } else {
                seg.proj
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| self.infer_project_from_title_ref(&seg.title, &mut ctx.title_lower))
            };
            let project = raw_project.map(|p| self.resolve_project_alias_ref(p));
            let base_cat = seg.cat.unwrap_or(Category::Uncategorized);
            let (cat_def_id, cat_focus_role) =
                self.resolve_category_meta(base_cat, explicit_seg_cat_id);
            let category = Category::from_builtin_id(cat_def_id).unwrap_or(base_cat);
            let is_distraction = cat_focus_role == FocusRole::Distraction;
            return BorrowedClassification {
                category,
                category_id: cat_def_id,
                focus_role: cat_focus_role,
                project,
                is_distraction,
                groups,
            };
        }

        let matched_idx = self.compiled.iter().position(|r| r.matches(&mut ctx));
        let matched = matched_idx.map(|i| &self.compiled[i]);

        // 1. Resolve raw project candidate: winning rule's `assign_project` > fallthrough to first
        //    matching lower-priority rule with `assign_project: Some(_)` > segment hint > title alias.
        let raw_project: Option<&'a str> = if proj_explicitly_cleared {
            None
        } else {
            let rule_project = match (matched_idx, matched) {
                (Some(idx), Some(m)) => m
                    .rule
                    .assign_project
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        if !self.has_any_project_rule {
                            return None;
                        }
                        self.compiled[idx + 1..]
                            .iter()
                            .filter(|r| r.has_assign_project)
                            .find(|r| r.matches(&mut ctx))
                            .and_then(|r| r.rule.assign_project.as_deref())
                            .filter(|s| !s.trim().is_empty())
                    }),
                _ => None,
            };
            rule_project
                .or_else(|| seg.proj.as_deref().filter(|s| !s.trim().is_empty()))
                .or_else(|| self.infer_project_from_title_ref(&seg.title, &mut ctx.title_lower))
        };

        let project = raw_project.map(|p| self.resolve_project_alias_ref(p));

        // 2. Resolve `(category, category_id)` with transparent precedence:
        //    (1) Custom user rule (`!builtin`)
        //    (2) User-modified built-in rule (`builtin && modified_builtin`)
        //    (3) Explicit `ProjectMeta` override (for non-meeting, non-distraction unmodified built-ins)
        //    (4) Unmodified built-in rule (Meeting state stays MediaMeeting unless overridden by user)
        //    (5) Fallback (`PassiveMedia`/`Meeting` -> `MediaMeeting`, else `seg.cat`, else `Uncategorized`)
        let explicit_user_rule = matched.is_some_and(|m| !m.rule.builtin || m.modified_builtin);
        let project_override = if explicit_user_rule
            || (matched.is_some() && seg.state == SegmentState::Meeting)
            || (matched.is_none() && seg.state.is_passive_or_meeting())
        {
            None
        } else {
            project.and_then(|p| self.project_meta(p)).and_then(|m| {
                let has_custom = m
                    .category_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty());
                if has_custom || m.category != Category::Uncategorized {
                    Some((m.category, m.category_id.as_deref()))
                } else {
                    None
                }
            })
        };

        let (raw_cat, raw_cat_id): (Category, Option<&str>) = if let Some(m) = matched {
            if explicit_user_rule {
                (m.rule.assign_category, m.rule.category_id.as_deref())
            } else if seg.state == SegmentState::Meeting {
                (Category::MediaMeeting, Some(Category::MediaMeeting.builtin_id()))
            } else if let Some((proj_cat, proj_cat_id)) = project_override {
                if !m.matched_is_distraction {
                    (proj_cat, proj_cat_id)
                } else {
                    (m.rule.assign_category, m.rule.category_id.as_deref())
                }
            } else {
                (m.rule.assign_category, m.rule.category_id.as_deref())
            }
        } else if seg.state.is_passive_or_meeting() {
            (Category::MediaMeeting, Some(Category::MediaMeeting.builtin_id()))
        } else if let Some((proj_cat, proj_cat_id)) = project_override {
            (proj_cat, proj_cat_id)
        } else {
            let fallback_cat = seg.cat.unwrap_or(Category::Uncategorized);
            let fallback_suppressed = fallback_cat != Category::Uncategorized
                && (self.is_category_hidden(fallback_cat.builtin_id())
                    || (!self.suppressed_rules.is_empty()
                        && self.suppressed_rules.iter().any(|r| r.matches(&mut ctx))));
            if fallback_suppressed {
                (Category::Uncategorized, None)
            } else {
                (fallback_cat, None)
            }
        };

        let (cat_def_id, cat_focus_role) = self.resolve_category_meta(raw_cat, raw_cat_id);
        let category = Category::from_builtin_id(cat_def_id).unwrap_or(raw_cat);

        // 3. Focus role & distraction flag
        let is_distraction = if seg.state == SegmentState::Meeting {
            matched
                .and_then(|m| {
                    if !m.rule.builtin || m.modified_builtin {
                        m.rule.mark_distraction
                    } else {
                        None
                    }
                })
                .unwrap_or(false)
        } else if let Some(m) = matched {
            effective_rule_distraction_role(&m.rule, m.modified_builtin, cat_focus_role)
        } else {
            cat_focus_role == FocusRole::Distraction
        };

        let focus_role = if is_distraction {
            FocusRole::Distraction
        } else if cat_focus_role == FocusRole::Distraction {
            FocusRole::Neutral
        } else {
            cat_focus_role
        };

        let groups = self.evaluate_focus_groups(&mut ctx);

        BorrowedClassification {
            category,
            category_id: cat_def_id,
            focus_role,
            project,
            is_distraction,
            groups,
        }
    }

    /// Classify a single `ActivitySegment` without cloning the segment itself.
    pub fn classify_meta(&self, seg: &ActivitySegment) -> SegmentClassification {
        let b = self.classify_borrowed(seg);
        SegmentClassification {
            category: b.category,
            category_id: Some(b.category_id.to_string()),
            focus_role: b.focus_role,
            project: b.project.map(str::to_string),
            is_distraction: b.is_distraction,
            groups: b.groups,
        }
    }

    /// Classify a single `ActivitySegment` non-destructively using priority rules,
    /// `ProjectMeta` overrides, and custom/built-in `CategoryDef` registry.
    pub fn classify(&self, seg: &ActivitySegment) -> ClassifiedSegment {
        let meta = self.classify_meta(seg);
        ClassifiedSegment {
            segment: seg.clone(),
            category: meta.category,
            category_id: meta.category_id,
            focus_role: meta.focus_role,
            project: meta.project,
            is_distraction: meta.is_distraction,
            groups: meta.groups,
        }
    }

    /// Re-classify an entire slice of segments immediately (non-destructive).
    pub fn classify_all(&self, segments: &[ActivitySegment]) -> Vec<ClassifiedSegment> {
        segments.iter().map(|s| self.classify(s)).collect()
    }

    // ------------------------------------------------------------------------
    // Instant Rule & Project CRUD Helpers (for View 3 live editing)
    // ------------------------------------------------------------------------

    /// Insert a new rule or update an existing rule with matching `id`, recompiling & rehashing.
    pub fn upsert_rule(&mut self, rule: MatchRule) {
        if let Some(slot) = self.config.rules.iter_mut().find(|r| r.id == rule.id) {
            *slot = rule;
        } else {
            self.config.rules.push(rule);
        }
        self.rebuild_indices();
    }

    /// Remove a rule by `id`. Returns `true` if a rule was removed.
    pub fn remove_rule(&mut self, rule_id: &str) -> bool {
        let before = self.config.rules.len();
        self.config.rules.retain(|r| r.id != rule_id);
        let removed = self.config.rules.len() != before;
        if removed {
            self.suppress_missing_builtins = true;
            self.rebuild_indices();
        }
        removed
    }

    /// Toggle `enabled` flag on a rule by `id`.
    pub fn toggle_rule_enabled(&mut self, rule_id: &str) -> bool {
        if let Some(r) = self.config.rules.iter_mut().find(|r| r.id == rule_id) {
            r.enabled = !r.enabled;
            self.rebuild_indices();
            true
        } else {
            false
        }
    }

    /// Toggle `mark_distraction` on a rule by `id`.
    pub fn toggle_rule_distraction(&mut self, rule_id: &str) -> bool {
        let Some(idx) = self.config.rules.iter().position(|r| r.id == rule_id) else {
            return false;
        };
        let cur = rule_effective_distraction(&self.config, &self.config.rules[idx]);
        self.config.rules[idx].mark_distraction = Some(!cur);
        self.rebuild_indices();
        true
    }

    /// Reassign a rule's `assign_category` by `id` (syncs `category_id` to built-in ID).
    pub fn set_rule_category(&mut self, rule_id: &str, category: Category) -> bool {
        if let Some(r) = self.config.rules.iter_mut().find(|r| r.id == rule_id) {
            r.assign_category = category;
            r.category_id = Some(category.builtin_id().to_string());
            self.rebuild_indices();
            true
        } else {
            false
        }
    }

    /// Reassign a rule to any built-in or custom category ID.
    pub fn set_rule_category_id(
        &mut self,
        rule_id: &str,
        target_cat: Category,
        target_cat_id: Option<&str>,
    ) -> bool {
        let resolved = resolve_category(&self.config, target_cat, target_cat_id);
        if let Some(r) = self.config.rules.iter_mut().find(|r| r.id == rule_id) {
            r.assign_category = Category::from_builtin_id(&resolved.id).unwrap_or(target_cat);
            r.category_id = Some(resolved.id);
            self.rebuild_indices();
            true
        } else {
            false
        }
    }

    /// Restore a modified built-in rule back to its factory default definition.
    pub fn reset_builtin_rule(&mut self, rule_id: &str) -> bool {
        let factory = factory_builtin_by_id(rule_id);
        let Some(orig) = factory else {
            return false;
        };
        self.upsert_rule(orig);
        true
    }

    /// Insert or update project metadata (category, sensitivity, aliases).
    pub fn upsert_project_meta(&mut self, meta: ProjectMeta) {
        if let Some(slot) = self
            .config
            .projects
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(&meta.name))
        {
            *slot = meta;
        } else {
            self.config.projects.push(meta);
        }
        self.rebuild_indices();
    }

    /// Register an alias mapping to a canonical project name.
    pub fn add_project_alias(&mut self, canonical: impl Into<String>, alias: impl Into<String>) {
        let canonical = canonical.into();
        let alias = alias.into();
        let entry = self.config.project_aliases.entry(canonical).or_default();
        if !entry.iter().any(|a| a.eq_ignore_ascii_case(&alias)) {
            entry.push(alias);
        }
        self.rebuild_indices();
    }

    /// Add an application executable basename to `ignore_apps` (case-insensitive deduplication)
    /// and immediately refresh `rules_hash`. Returns `true` if newly added.
    pub fn add_ignored_app(&mut self, exe: &str) -> bool {
        if add_ignored_app(&mut self.config, exe) {
            self.rebuild_indices();
            true
        } else {
            false
        }
    }

    /// Remove an application executable basename from `ignore_apps` (case-insensitive)
    /// and immediately refresh `rules_hash`. Returns `true` if removed.
    pub fn remove_ignored_app(&mut self, exe: &str) -> bool {
        if remove_ignored_app(&mut self.config, exe) {
            self.rebuild_indices();
            true
        } else {
            false
        }
    }

    /// Infer a canonical project name from `title`, checking configured `rules.json`
    /// project/alias tables first and falling back to caller-supplied `extra_aliases`
    /// (`(alias_lower, canonical_name, is_ascii)`, longest first).
    pub fn infer_project_from_title_with_extra<'a>(
        &'a self,
        title: &str,
        extra_aliases: &'a [(String, String, bool)],
    ) -> Option<&'a str> {
        if title.is_empty() || (self.title_aliases.is_empty() && extra_aliases.is_empty()) {
            return None;
        }
        let mut title_lower = None;
        if let Some(hit) = self.infer_project_from_title_ref(title, &mut title_lower) {
            return Some(hit);
        }
        let tb = title.as_bytes();
        for (alias_lower, canonical, is_ascii) in extra_aliases {
            if alias_lower.is_empty() {
                continue;
            }
            let matched = if *is_ascii {
                if alias_lower.bytes().all(|b| !b.is_ascii_uppercase()) {
                    contains_ascii_ci_word_prelowered(tb, alias_lower.as_bytes())
                } else {
                    let lower = alias_lower.to_ascii_lowercase();
                    contains_ascii_ci_word_prelowered(tb, lower.as_bytes())
                }
            } else {
                let lower = title_lower.get_or_insert_with(|| title.to_lowercase());
                if alias_lower.chars().any(|c| c.is_uppercase()) {
                    lower.contains(&alias_lower.to_lowercase())
                } else {
                    lower.contains(alias_lower.as_str())
                }
            };
            if matched {
                return Some(self.resolve_project_alias_ref(canonical.as_str()));
            }
        }
        None
    }

    fn infer_project_from_title_ref(
        &self,
        title: &str,
        title_lower_cache: &mut Option<String>,
    ) -> Option<&str> {
        if title.is_empty() || self.title_aliases.is_empty() {
            return None;
        }
        let tb = title.as_bytes();
        for (alias_lower, canonical, is_ascii) in &self.title_aliases {
            if *is_ascii {
                if contains_ascii_ci_word_prelowered(tb, alias_lower.as_bytes()) {
                    return Some(canonical.as_str());
                }
            } else {
                let lower = title_lower_cache.get_or_insert_with(|| title.to_lowercase());
                if lower.contains(alias_lower.as_str()) {
                    return Some(canonical.as_str());
                }
            }
        }
        None
    }

    fn is_category_hidden(&self, cat_id: &str) -> bool {
        self.config
            .categories
            .iter()
            .any(|c| c.hidden && c.id.eq_ignore_ascii_case(cat_id))
    }

    fn compile_rule_entry(
        &self,
        rule: MatchRule,
        factory_defaults: &HashMap<String, MatchRule>,
    ) -> CompiledRule {
        let modified_builtin = rule.builtin
            && factory_defaults
                .get(rule.id.as_str())
                .is_some_and(|orig| !rules_semantically_equal(&rule, orig));
        let selector = CompiledSelector::compile(rule.as_selector_ref(), &self.rule_path_aliases);
        let has_assign_project = rule
            .assign_project
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let (_, role) = resolve_category_meta(
            &self.config,
            rule.assign_category,
            rule.category_id.as_deref(),
        );
        let matched_is_distraction =
            effective_rule_distraction_role(&rule, modified_builtin, role);
        CompiledRule {
            rule,
            modified_builtin,
            selector,
            has_assign_project,
            matched_is_distraction,
        }
    }

    fn rebuild_indices(&mut self) {
        // 1. Compile and sort enabled rules deterministically:
        //    tier desc (custom user > modified built-in > factory built-in)
        //    -> priority desc
        //    -> (has_title || has_dom) desc
        //    -> positive_axes desc
        //    -> has_exclusions desc
        //    -> id asc
        let factory_defaults = all_known_factory_builtins();
        let mut compiled: Vec<CompiledRule> = self
            .config
            .rules
            .iter()
            .filter(|r| r.enabled)
            .cloned()
            .map(|rule| self.compile_rule_entry(rule, factory_defaults))
            .collect();
        compiled.sort_unstable_by(|a, b| {
            b.tier()
                .cmp(&a.tier())
                .then_with(|| b.rule.priority.cmp(&a.rule.priority))
                .then_with(|| b.has_title_or_dom().cmp(&a.has_title_or_dom()))
                .then_with(|| b.selector.positive_axes.cmp(&a.selector.positive_axes))
                .then_with(|| b.selector.has_exclusions.cmp(&a.selector.has_exclusions))
                .then_with(|| a.rule.id.cmp(&b.rule.id))
        });
        self.has_any_project_rule = compiled.iter().any(|r| r.has_assign_project);
        self.compiled = compiled;

        // 1a. Compile up to 32 enabled FocusGroups into bitmask positions `0..32`.
        let mut compiled_groups = Vec::new();
        for (slot_idx, group) in self
            .config
            .focus_groups
            .iter()
            .filter(|g| g.enabled)
            .take(MAX_ENABLED_FOCUS_GROUPS)
            .enumerate()
        {
            let bit = 1u32 << (slot_idx as u32);
            let members: Vec<CompiledSelector> = group
                .members
                .iter()
                .map(|s| CompiledSelector::compile(s.as_selector_ref(), &self.rule_path_aliases))
                .filter(|s| !s.poisoned)
                .collect();
            if !members.is_empty() {
                compiled_groups.push(CompiledFocusGroup { bit, members });
            }
        }
        self.compiled_focus_groups = compiled_groups;

        // 1b. Compile explicitly disabled rules & deleted factory built-ins so collector
        //     `seg.cat` hints never silently resurrect rules the user disabled or deleted.
        let mut suppressed: Vec<CompiledRule> = self
            .config
            .rules
            .iter()
            .filter(|r| !r.enabled)
            .cloned()
            .map(|rule| self.compile_rule_entry(rule, factory_defaults))
            .collect();
        if self.suppress_missing_builtins {
            let present_map: HashMap<&str, &MatchRule> = self
                .config
                .rules
                .iter()
                .map(|r| (r.id.as_str(), r))
                .collect();
            for def in default_builtin_rules() {
                let should_suppress_factory = match present_map.get(def.id.as_str()) {
                    None => true,
                    // If the user edited/narrowed an enabled built-in rule in place, suppress
                    // the factory definition on the unmatched fallback path so collector-stamped
                    // `seg.cat` never resurrects the old broader category.
                    Some(cur) => !rules_semantically_equal(cur, &def),
                };
                if should_suppress_factory {
                    suppressed.push(self.compile_rule_entry(def, factory_defaults));
                }
            }
        }
        self.suppressed_rules = suppressed;

        // `ignore_apps` strictly disables `@browser` (`allow_virtual_browser = false`) so users
        // can never accidentally wipe out tracking of all browsers.
        self.compiled_ignore_apps = self
            .config
            .ignore_apps
            .iter()
            .filter_map(|p| CompiledAppPattern::compile(p, false))
            .collect();

        // 2. Build project alias & metadata maps
        self.alias_lookup.clear();
        self.title_aliases.clear();
        self.project_meta_lookup.clear();

        for (canonical, aliases) in &self.config.project_aliases {
            let canon_trim = canonical.trim();
            if canon_trim.is_empty() {
                continue;
            }
            let canon_lower = canon_trim.to_lowercase();
            let canon_ascii = canon_lower.is_ascii();
            self.alias_lookup
                .insert(canon_lower.clone(), canon_trim.to_string());
            if canon_lower.chars().count() >= 3 {
                self.title_aliases
                    .push((canon_lower, canon_trim.to_string(), canon_ascii));
            }
            for alias in aliases {
                let a = alias.trim();
                if !a.is_empty() {
                    let al = a.to_lowercase();
                    let al_ascii = al.is_ascii();
                    self.alias_lookup.insert(al.clone(), canon_trim.to_string());
                    if al.chars().count() >= 3 {
                        self.title_aliases
                            .push((al, canon_trim.to_string(), al_ascii));
                    }
                }
            }
        }

        for meta in &self.config.projects {
            let canon_trim = meta.name.trim();
            if canon_trim.is_empty() {
                continue;
            }
            let canon_lower = canon_trim.to_lowercase();
            let canon_ascii = canon_lower.is_ascii();
            self.project_meta_lookup
                .insert(canon_lower.clone(), meta.clone());
            self.alias_lookup
                .entry(canon_lower.clone())
                .or_insert_with(|| canon_trim.to_string());
            if canon_lower.chars().count() >= 3 {
                self.title_aliases
                    .push((canon_lower, canon_trim.to_string(), canon_ascii));
            }
            for alias in &meta.aliases {
                let a = alias.trim();
                if !a.is_empty() {
                    let al = a.to_lowercase();
                    let al_ascii = al.is_ascii();
                    self.alias_lookup
                        .entry(al.clone())
                        .or_insert_with(|| canon_trim.to_string());
                    if al.chars().count() >= 3 {
                        self.title_aliases
                            .push((al, canon_trim.to_string(), al_ascii));
                    }
                }
            }
        }

        // Longest aliases first so "daydial-ui" matches before "daydial"
        self.title_aliases
            .sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        self.title_aliases.dedup_by(|a, b| a.0 == b.0);

        // 3. Recompute deterministic FNV-1a 64-bit rules hash & canonical alias hash
        self.rule_path_aliases_hash = compute_path_aliases_hash(&self.rule_path_aliases);
        self.hash = compute_rules_hash(&self.config);
    }
}

fn compute_path_aliases_hash(aliases: &BTreeMap<String, String>) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut h = FNV_OFFSET;
    for (k, v) in aliases {
        for &b in k.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        h ^= 0x1f;
        h = h.wrapping_mul(FNV_PRIME);
        for &b in v.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        h ^= 0x1e;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Compute a deterministic 64-bit FNV-1a hex hash over a `RulesConfig` (zero deep clones).
pub fn compute_rules_hash(cfg: &RulesConfig) -> String {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;

    #[inline]
    fn feed(h: &mut u64, bytes: &[u8]) {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(FNV_PRIME);
        }
    }
    #[inline]
    fn feed_str(h: &mut u64, s: &str) {
        feed(h, &(s.len() as u32).to_le_bytes());
        feed(h, s.as_bytes());
        feed(h, &[0x1f]);
    }
    #[inline]
    fn feed_vec(h: &mut u64, list: &[String]) {
        feed(h, &(list.len() as u32).to_le_bytes());
        for s in list {
            feed_str(h, s);
        }
        feed(h, &[0x1e]);
    }
    #[inline]
    fn cmp_ascii_ci(a: &str, b: &str) -> std::cmp::Ordering {
        for (ba, bb) in a.bytes().zip(b.bytes()) {
            let ord = ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        a.len().cmp(&b.len())
    }

    let mut h = FNV_OFFSET;
    // Domain-separate v0.4+ cross-app discovered-project attribution & legacy PassiveMedia healing
    // so pre-v0.4 `cache/daily_summaries.json` rollups automatically rebuild once on upgrade.
    feed(&mut h, b"analytics-v0.4-proj-pm:");
    feed(&mut h, &[cfg.v]);

    // Hash all category definitions (names, short_names, color_keys, focus_roles, builtins)
    let mut cats_sorted: Vec<&CategoryDef> = cfg.categories.iter().collect();
    cats_sorted.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    feed(&mut h, &(cats_sorted.len() as u32).to_le_bytes());
    for c in cats_sorted {
        feed_str(&mut h, &c.id);
        feed_str(&mut h, &c.name);
        feed_str(&mut h, &c.short_name);
        feed_str(&mut h, &c.color_key);
        let role_tag = match c.focus_role {
            FocusRole::Deep => 1u8,
            FocusRole::Neutral => 2u8,
            FocusRole::Distraction => 3u8,
        };
        feed(&mut h, &[role_tag, c.builtin as u8, c.hidden as u8]);
    }

    let mut rules_sorted: Vec<&MatchRule> = cfg.rules.iter().collect();
    rules_sorted.sort_unstable_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.builtin.cmp(&b.builtin))
            .then_with(|| a.id.cmp(&b.id))
    });
    feed(&mut h, &(rules_sorted.len() as u32).to_le_bytes());
    for r in rules_sorted {
        feed_str(&mut h, &r.id);
        feed(&mut h, &r.priority.to_le_bytes());
        feed(&mut h, &[r.enabled as u8, r.builtin as u8]);
        feed_vec(&mut h, &r.match_app);
        feed_vec(&mut h, &r.match_domain);
        feed_vec(&mut h, &r.match_title_contains);
        if !r.match_path.is_empty() || !r.exclude_path.is_empty() {
            feed(&mut h, &[0x1c]);
            feed_vec(&mut h, &r.match_path);
            feed_vec(&mut h, &r.exclude_path);
        }
        if !r.exclude_app.is_empty()
            || !r.exclude_domain.is_empty()
            || !r.exclude_title_contains.is_empty()
        {
            feed(&mut h, &[0x1d]);
            feed_vec(&mut h, &r.exclude_app);
            feed_vec(&mut h, &r.exclude_domain);
            feed_vec(&mut h, &r.exclude_title_contains);
        }
        feed_str(&mut h, r.assign_category.id());
        match &r.category_id {
            Some(cid) => {
                feed(&mut h, &[1]);
                feed_str(&mut h, cid);
            }
            None => feed(&mut h, &[0]),
        }
        match &r.assign_project {
            Some(p) => {
                feed(&mut h, &[1]);
                feed_str(&mut h, p);
            }
            None => feed(&mut h, &[0]),
        }
        match r.mark_distraction {
            Some(true) => feed(&mut h, &[2]),
            Some(false) => feed(&mut h, &[1]),
            None => feed(&mut h, &[0]),
        }
    }

    let mut projects_sorted: Vec<&ProjectMeta> = cfg.projects.iter().collect();
    projects_sorted.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    feed(&mut h, &(projects_sorted.len() as u32).to_le_bytes());
    for p in projects_sorted {
        feed_str(&mut h, &p.name);
        feed_str(&mut h, p.category.id());
        match &p.category_id {
            Some(cid) => {
                feed(&mut h, &[1]);
                feed_str(&mut h, cid);
            }
            None => feed(&mut h, &[0]),
        }
        feed(&mut h, &[p.sensitive as u8]);
        feed_vec(&mut h, &p.aliases);
    }

    feed(&mut h, &(cfg.project_aliases.len() as u32).to_le_bytes());
    for (k, v) in &cfg.project_aliases {
        feed_str(&mut h, k);
        feed_vec(&mut h, v);
    }

    let mut ignored: Vec<&str> = cfg.ignore_apps.iter().map(String::as_str).collect();
    ignored.sort_unstable_by(|a, b| cmp_ascii_ci(a, b).then_with(|| a.cmp(b)));
    feed(&mut h, &(ignored.len() as u32).to_le_bytes());
    for s in ignored {
        feed_str(&mut h, s);
    }
    feed(&mut h, &[0x1e]);

    if !cfg.focus_groups.is_empty() {
        feed(&mut h, b"fg-v2:");
        feed(&mut h, &(cfg.focus_groups.len() as u32).to_le_bytes());
        let feed_sel = |h: &mut u64, sel: &RuleSelector| {
            feed_vec(h, &sel.match_app);
            feed_vec(h, &sel.match_domain);
            feed_vec(h, &sel.match_title_contains);
            feed_vec(h, &sel.match_path);
            feed_vec(h, &sel.exclude_app);
            feed_vec(h, &sel.exclude_domain);
            feed_vec(h, &sel.exclude_title_contains);
            feed_vec(h, &sel.exclude_path);
        };
        for g in &cfg.focus_groups {
            feed_str(&mut h, &g.id);
            feed_str(&mut h, &g.name);
            feed(&mut h, &[g.enabled as u8]);
            feed(&mut h, &(g.members.len() as u32).to_le_bytes());
            for s in &g.members {
                feed_sel(&mut h, s);
            }
        }
    }

    format!("{h:016x}")
}

/// Create or update a project entry in `rules.projects` and synchronize `rules.project_aliases`.
/// Rejects blank project names; trims and deduplicates aliases (case-insensitively, excluding self).
pub fn upsert_project(
    rules: &mut RulesConfig,
    name: &str,
    category: Category,
    category_id: Option<String>,
    sensitive: bool,
    aliases: Vec<String>,
) -> Result<(), &'static str> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("项目名称不能为空");
    }
    ensure_builtin_categories(rules);
    let resolved = resolve_category(rules, category, category_id.as_deref());
    let eff_cat = Category::from_builtin_id(&resolved.id).unwrap_or(category);
    let eff_cat_id = Some(resolved.id);

    let mut clean_aliases: Vec<String> = Vec::with_capacity(aliases.len());
    for raw in aliases {
        let a = raw.trim();
        if a.is_empty() || a.eq_ignore_ascii_case(clean_name) {
            continue;
        }
        if !clean_aliases.iter().any(|x| x.eq_ignore_ascii_case(a)) {
            clean_aliases.push(a.to_string());
        }
    }

    let mut old_name: Option<String> = None;
    if let Some(slot) = rules
        .projects
        .iter_mut()
        .find(|p| p.name.trim().eq_ignore_ascii_case(clean_name))
    {
        old_name = Some(slot.name.clone());
        slot.name = clean_name.to_string();
        slot.category = eff_cat;
        slot.category_id = eff_cat_id;
        slot.sensitive = sensitive;
        slot.aliases = clean_aliases.clone();
    } else {
        rules.projects.push(ProjectMeta {
            name: clean_name.to_string(),
            category: eff_cat,
            category_id: eff_cat_id,
            sensitive,
            aliases: clean_aliases.clone(),
        });
    }

    // Keep `project_aliases` map synchronized with `ProjectMeta.aliases`.
    let keys_to_remove: Vec<String> = rules
        .project_aliases
        .keys()
        .filter(|k| {
            k.trim().eq_ignore_ascii_case(clean_name)
                || old_name
                    .as_deref()
                    .is_some_and(|old| k.trim().eq_ignore_ascii_case(old))
        })
        .cloned()
        .collect();
    for k in keys_to_remove {
        rules.project_aliases.remove(&k);
    }
    if !clean_aliases.is_empty() {
        rules
            .project_aliases
            .insert(clean_name.to_string(), clean_aliases);
    }
    Ok(())
}

/// Merge `source` project (and all its aliases) into `target` project:
/// - Rejects blank names or case-insensitive self-merge (`source == target`).
/// - Consolidates `source` + its aliases into `target`'s `ProjectMeta.aliases` and `project_aliases`.
/// - Propagates sensitivity (`target.sensitive |= source.sensitive`).
/// - Rewrites any `MatchRule.assign_project` referencing `source` (or its aliases) to `target`.
/// - Removes `source` from `rules.projects` and `rules.project_aliases`, invalidating `compute_rules_hash`.
pub fn merge_projects(
    rules: &mut RulesConfig,
    source: &str,
    target: &str,
) -> Result<(), &'static str> {
    let src_trim = source.trim();
    let dst_trim = target.trim();
    if src_trim.is_empty() || dst_trim.is_empty() {
        return Err("源项目与目标项目名称均不能为空");
    }
    if src_trim.eq_ignore_ascii_case(dst_trim) {
        return Err("不能将项目合并到自身");
    }
    ensure_builtin_categories(rules);

    // 1. Collect source metadata & aliases
    let src_meta = rules
        .projects
        .iter()
        .find(|p| p.name.trim().eq_ignore_ascii_case(src_trim))
        .cloned();
    let src_canon = src_meta
        .as_ref()
        .map(|m| m.name.trim().to_string())
        .unwrap_or_else(|| src_trim.to_string());
    let src_sensitive = src_meta.as_ref().is_some_and(|m| m.sensitive);

    let mut absorbed: Vec<String> = vec![src_canon.clone()];
    if !src_trim.eq_ignore_ascii_case(&src_canon) {
        absorbed.push(src_trim.to_string());
    }
    if let Some(ref m) = src_meta {
        absorbed.extend(m.aliases.iter().cloned());
    }

    let src_map_keys: Vec<String> = rules
        .project_aliases
        .keys()
        .filter(|k| {
            k.trim().eq_ignore_ascii_case(src_trim) || k.trim().eq_ignore_ascii_case(&src_canon)
        })
        .cloned()
        .collect();
    for k in src_map_keys {
        if let Some(vals) = rules.project_aliases.remove(&k) {
            absorbed.extend(vals);
        }
    }

    // 2. Locate or initialize target project metadata
    let dst_existing_idx = rules
        .projects
        .iter()
        .position(|p| p.name.trim().eq_ignore_ascii_case(dst_trim));
    let dst_canon = dst_existing_idx
        .map(|i| rules.projects[i].name.trim().to_string())
        .unwrap_or_else(|| dst_trim.to_string());

    let mut combined_aliases: Vec<String> = Vec::new();
    let mut push_alias = |raw: &str| {
        let a = raw.trim();
        if a.is_empty() || a.eq_ignore_ascii_case(&dst_canon) {
            return;
        }
        if !combined_aliases.iter().any(|x| x.eq_ignore_ascii_case(a)) {
            combined_aliases.push(a.to_string());
        }
    };

    if let Some(idx) = dst_existing_idx {
        for a in &rules.projects[idx].aliases {
            push_alias(a);
        }
    }
    let dst_map_keys: Vec<String> = rules
        .project_aliases
        .keys()
        .filter(|k| {
            k.trim().eq_ignore_ascii_case(dst_trim) || k.trim().eq_ignore_ascii_case(&dst_canon)
        })
        .cloned()
        .collect();
    for k in dst_map_keys {
        if let Some(vals) = rules.project_aliases.remove(&k) {
            for a in vals {
                push_alias(&a);
            }
        }
    }
    for a in &absorbed {
        push_alias(a);
    }

    if let Some(idx) = dst_existing_idx {
        rules.projects[idx].sensitive |= src_sensitive;
        rules.projects[idx].aliases = combined_aliases.clone();
    } else {
        let (cat, cat_id) = match src_meta {
            Some(ref m) => (m.category, m.category_id.clone()),
            None => (
                Category::Engineering,
                Some(Category::Engineering.builtin_id().to_string()),
            ),
        };
        rules.projects.push(ProjectMeta {
            name: dst_canon.clone(),
            category: cat,
            category_id: cat_id,
            sensitive: src_sensitive,
            aliases: combined_aliases.clone(),
        });
    }

    // 3. Remove source from `rules.projects` and strip stale source aliases from unrelated entries
    rules.projects.retain(|p| {
        !(p.name.trim().eq_ignore_ascii_case(src_trim)
            || p.name.trim().eq_ignore_ascii_case(&src_canon))
    });
    for p in &mut rules.projects {
        if !p.name.trim().eq_ignore_ascii_case(&dst_canon) {
            p.aliases
                .retain(|a| !absorbed.iter().any(|ab| a.trim().eq_ignore_ascii_case(ab)));
        }
    }
    for (k, vals) in &mut rules.project_aliases {
        if !k.trim().eq_ignore_ascii_case(&dst_canon) {
            vals.retain(|a| !absorbed.iter().any(|ab| a.trim().eq_ignore_ascii_case(ab)));
        }
    }
    rules
        .project_aliases
        .insert(dst_canon.clone(), combined_aliases);

    // 4. Rewrite any rule `assign_project` pointing to source (or its aliases) to target
    for rule in &mut rules.rules {
        if let Some(ref assigned) = rule.assign_project {
            let trimmed = assigned.trim();
            if absorbed.iter().any(|ab| trimmed.eq_ignore_ascii_case(ab)) {
                rule.assign_project = Some(dst_canon.clone());
            }
        }
    }

    Ok(())
}

/// Add an application executable basename to `rules.ignore_apps` (case-insensitive deduplication).
/// Reflected automatically in `compute_rules_hash(&rules)`. Returns `true` if newly added.
pub fn add_ignored_app(rules: &mut RulesConfig, exe: &str) -> bool {
    let clean = exe.trim();
    if clean.is_empty() {
        return false;
    }
    if rules
        .ignore_apps
        .iter()
        .any(|existing| existing.trim().eq_ignore_ascii_case(clean))
    {
        return false;
    }
    rules.ignore_apps.push(clean.to_string());
    true
}

/// Remove an application executable basename from `rules.ignore_apps` (case-insensitive).
/// Reflected automatically in `compute_rules_hash(&rules)`. Returns `true` if removed.
pub fn remove_ignored_app(rules: &mut RulesConfig, exe: &str) -> bool {
    let clean = exe.trim();
    if clean.is_empty() {
        return false;
    }
    let before = rules.ignore_apps.len();
    rules
        .ignore_apps
        .retain(|existing| !existing.trim().eq_ignore_ascii_case(clean));
    rules.ignore_apps.len() != before
}

// ============================================================================
// Category Registry, CRUD & One-Click Quick-Assign
// ============================================================================

/// Default 7 built-in active categories (aligned with Swiss dual-theme swatches).
pub fn default_categories() -> Vec<CategoryDef> {
    vec![
        CategoryDef {
            id: "engineering".into(),
            name: "工程与代码".into(),
            short_name: "工程".into(),
            color_key: "steel".into(),
            focus_role: FocusRole::Deep,
            builtin: true,
            hidden: false,
        },
        CategoryDef {
            id: "design_writing".into(),
            name: "设计与写作".into(),
            short_name: "设计".into(),
            color_key: "amber".into(),
            focus_role: FocusRole::Deep,
            builtin: true,
            hidden: false,
        },
        CategoryDef {
            id: "research_web".into(),
            name: "调研与浏览".into(),
            short_name: "调研".into(),
            color_key: "violet".into(),
            focus_role: FocusRole::Neutral,
            builtin: true,
            hidden: false,
        },
        CategoryDef {
            id: "comms_chat".into(),
            name: "沟通与消息".into(),
            short_name: "沟通".into(),
            color_key: "coral".into(),
            focus_role: FocusRole::Distraction,
            builtin: true,
            hidden: false,
        },
        CategoryDef {
            id: "media_meeting".into(),
            name: "会议与影音".into(),
            short_name: "会议".into(),
            color_key: "slate".into(),
            focus_role: FocusRole::Neutral,
            builtin: true,
            hidden: false,
        },
        CategoryDef {
            id: "games_play".into(),
            name: "游戏与娱乐".into(),
            short_name: "游戏".into(),
            color_key: "rose".into(),
            focus_role: FocusRole::Distraction,
            builtin: true,
            hidden: false,
        },
        CategoryDef {
            id: "uncategorized".into(),
            name: "未分类".into(),
            short_name: "其他".into(),
            color_key: "muted".into(),
            focus_role: FocusRole::Neutral,
            builtin: true,
            hidden: false,
        },
    ]
}

/// Ensure all 7 built-in categories exist in `rules.categories` without losing user edits
/// or custom categories (automatically upgrades legacy `v0.4.1` `rules.json` files lacking
/// `categories` or `games_play`, inserting missing built-ins right before `uncategorized`,
/// and backfills `Antigravity.exe` ONLY on unmodified legacy `builtin-ai-editors` rules).
pub fn ensure_builtin_categories(rules: &mut RulesConfig) {
    for rule in &mut rules.rules {
        if rule.builtin && rule.enabled && rule.id.eq_ignore_ascii_case("builtin-ai-editors") {
            let is_exact_legacy_list = rule.match_app.len() == 4
                && ["Cursor.exe", "Windsurf.exe", "Zed.exe", "Trae.exe"]
                    .iter()
                    .all(|legacy| {
                        rule.match_app
                            .iter()
                            .any(|a| a.trim().eq_ignore_ascii_case(legacy))
                    })
                && rule.exclude_app.is_empty();
            if is_exact_legacy_list {
                rule.match_app.push("Antigravity.exe".to_string());
            }
        }
    }
    let defaults = default_categories();
    if rules.categories.is_empty() {
        rules.categories = defaults;
        return;
    }
    for def in defaults {
        let exists = rules
            .categories
            .iter()
            .any(|c| c.id.eq_ignore_ascii_case(&def.id));
        if !exists {
            if !def.id.eq_ignore_ascii_case("uncategorized") {
                if let Some(pos) = rules
                    .categories
                    .iter()
                    .position(|c| c.id.eq_ignore_ascii_case("uncategorized"))
                {
                    rules.categories.insert(pos, def);
                    continue;
                }
            }
            rules.categories.push(def);
        }
    }
}

#[inline]
const fn builtin_default_focus_role(cat: Category) -> FocusRole {
    match cat {
        Category::DeepFocus | Category::Engineering | Category::DesignWriting => FocusRole::Deep,
        Category::CommsChat => FocusRole::Distraction,
        Category::ResearchWeb
        | Category::MediaMeeting
        | Category::Uncategorized
        | Category::IdleAfk => FocusRole::Neutral,
    }
}

/// Zero-allocation category lookup returning `(id, focus_role)` borrowed from `rules.categories`
/// or static fallback.
#[inline]
fn resolve_category_meta<'a>(
    rules: &'a RulesConfig,
    cat: Category,
    cat_id: Option<&str>,
) -> (&'a str, FocusRole) {
    if let Some(id) = cat_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = rules
            .categories
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(id))
        {
            return (&found.id, found.focus_role);
        }
        if id.eq_ignore_ascii_case("games_play") {
            return ("games_play", FocusRole::Distraction);
        }
        if let Some(builtin_cat) = Category::from_builtin_id(id) {
            return (
                builtin_cat.builtin_id(),
                builtin_default_focus_role(builtin_cat),
            );
        }
    }
    if let Some(found) = rules
        .categories
        .iter()
        .find(|c| c.id.eq_ignore_ascii_case(cat.builtin_id()))
    {
        return (&found.id, found.focus_role);
    }
    (cat.builtin_id(), builtin_default_focus_role(cat))
}

/// Resolve a `CategoryDef` from `rules.categories` by `cat_id` (custom or built-in) or `cat`,
/// falling back cleanly to the built-in definition if absent.
pub fn resolve_category<'a>(
    rules: &'a RulesConfig,
    cat: Category,
    cat_id: Option<&str>,
) -> CategoryDef {
    if let Some(id) = cat_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = rules
            .categories
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(id))
        {
            return found.clone();
        }
        if id.eq_ignore_ascii_case("games_play") {
            return CategoryDef {
                id: "games_play".into(),
                name: "游戏与娱乐".into(),
                short_name: "游戏".into(),
                color_key: "rose".into(),
                focus_role: FocusRole::Distraction,
                builtin: true,
                hidden: false,
            };
        }
        if let Some(builtin_cat) = Category::from_builtin_id(id) {
            return builtin_category_fallback(builtin_cat);
        }
    }
    if let Some(found) = rules
        .categories
        .iter()
        .find(|c| c.id.eq_ignore_ascii_case(cat.builtin_id()))
    {
        return found.clone();
    }
    builtin_category_fallback(cat)
}

fn builtin_category_fallback(cat: Category) -> CategoryDef {
    if let Some(def) = default_categories()
        .into_iter()
        .find(|c| c.id == cat.builtin_id())
    {
        return def;
    }
    match cat {
        Category::DeepFocus => CategoryDef {
            id: "deep_focus".into(),
            name: "深度专注".into(),
            short_name: "深度".into(),
            color_key: "emerald".into(),
            focus_role: FocusRole::Deep,
            builtin: true,
            hidden: false,
        },
        Category::IdleAfk => CategoryDef {
            id: "idle_afk".into(),
            name: "离开 / 锁屏".into(),
            short_name: "离开".into(),
            color_key: "muted".into(),
            focus_role: FocusRole::Neutral,
            builtin: true,
            hidden: false,
        },
        other => CategoryDef {
            id: other.builtin_id().into(),
            name: other.label_zh().into(),
            short_name: other.short_zh().into(),
            color_key: "muted".into(),
            focus_role: FocusRole::Neutral,
            builtin: true,
            hidden: false,
        },
    }
}

/// Derive a crisp 2–4 char compact pill label from a display category name.
pub fn derive_short_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "其他".into();
    }
    if trimmed.chars().count() <= 4 {
        return trimmed.to_string();
    }
    // Prefer segment before separator (`与`, `&`, `/`, `·`, ` `) if >= 2 chars
    for sep in ['与', '&', '/', '·', ' ', '-'] {
        if let Some((head, _)) = trimmed.split_once(sep) {
            let h = head.trim();
            let cnt = h.chars().count();
            if (2..=4).contains(&cnt) {
                return h.to_string();
            }
        }
    }
    trimmed.chars().take(4).collect()
}

fn sanitize_color_key(raw: &str) -> String {
    let key = raw.trim().to_ascii_lowercase();
    if key == "muted" || CATEGORY_COLOR_KEYS.contains(&key.as_str()) {
        key
    } else {
        "emerald".to_string()
    }
}

fn fnv1a_32_hex(s: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for &b in s.as_bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

fn slugify_ascii(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 24 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

/// Create a new user custom category with a unique stable `id` (`"cat-..."`) and
/// auto-derived compact `short_name`, inserted right before `"uncategorized"`.
pub fn create_custom_category(
    rules: &mut RulesConfig,
    name: &str,
    color_key: &str,
    focus_role: FocusRole,
) -> CategoryDef {
    ensure_builtin_categories(rules);
    let clean_name = {
        let t = name.trim();
        if t.is_empty() {
            "自定义分类".to_string()
        } else {
            t.chars().take(24).collect()
        }
    };
    let short_name = derive_short_name(&clean_name);
    let clean_color = sanitize_color_key(color_key);

    let slug = slugify_ascii(&clean_name);
    let base_id = if !slug.is_empty() {
        format!("cat-{slug}")
    } else {
        format!("cat-{}", fnv1a_32_hex(&clean_name))
    };

    let mut id = base_id.clone();
    let mut suffix = 2u32;
    while rules
        .categories
        .iter()
        .any(|c| c.id.eq_ignore_ascii_case(&id))
    {
        id = format!("{base_id}-{suffix}");
        suffix += 1;
    }

    let def = CategoryDef {
        id,
        name: clean_name,
        short_name,
        color_key: clean_color,
        focus_role,
        builtin: false,
        hidden: false,
    };

    if let Some(pos) = rules
        .categories
        .iter()
        .position(|c| c.id.eq_ignore_ascii_case("uncategorized"))
    {
        rules.categories.insert(pos, def.clone());
    } else {
        rules.categories.push(def.clone());
    }
    def
}

/// Update display name, swatch `color_key`, and `focus_role` for ANY category (custom OR built-in).
pub fn update_category(
    rules: &mut RulesConfig,
    id: &str,
    name: &str,
    color_key: &str,
    focus_role: FocusRole,
) -> bool {
    ensure_builtin_categories(rules);
    let Some(slot) = rules
        .categories
        .iter_mut()
        .find(|c| c.id.eq_ignore_ascii_case(id))
    else {
        return false;
    };
    let trimmed = name.trim();
    if !trimmed.is_empty() {
        let clamped_name: String = trimmed.chars().take(24).collect();
        if clamped_name != slot.name {
            slot.name = clamped_name;
            slot.short_name = derive_short_name(&slot.name);
        }
    }
    slot.color_key = sanitize_color_key(color_key);
    let role_changed = slot.focus_role != focus_role;
    slot.focus_role = focus_role;
    let target_id = slot.id.clone();

    if role_changed {
        // Keep quick-assign rules bound to this category synced with its updated FocusRole
        let is_dist = focus_role == FocusRole::Distraction;
        for rule in &mut rules.rules {
            if rule.id.starts_with("user-quick-")
                && rule
                    .category_id
                    .as_deref()
                    .is_some_and(|cid| cid.eq_ignore_ascii_case(&target_id))
            {
                rule.mark_distraction = Some(is_dist);
            }
        }
    }
    true
}

/// Delete a user custom category (strictly refuses built-in categories).
/// Resets any rules or projects referencing it cleanly to `Uncategorized` (`category_id = None`).
pub fn delete_custom_category(rules: &mut RulesConfig, id: &str) -> bool {
    let Some(pos) = rules
        .categories
        .iter()
        .position(|c| c.id.eq_ignore_ascii_case(id))
    else {
        return false;
    };
    if rules.categories[pos].builtin {
        return false;
    }
    let removed_id = rules.categories.remove(pos).id;

    for rule in &mut rules.rules {
        if rule
            .category_id
            .as_deref()
            .is_some_and(|cid| cid.eq_ignore_ascii_case(&removed_id))
        {
            rule.category_id = None;
            rule.assign_category = Category::Uncategorized;
            if rule.id.starts_with("user-quick-") {
                rule.mark_distraction = Some(false);
            }
        }
    }
    for proj in &mut rules.projects {
        if proj
            .category_id
            .as_deref()
            .is_some_and(|cid| cid.eq_ignore_ascii_case(&removed_id))
        {
            proj.category_id = None;
            proj.category = Category::Uncategorized;
        }
    }
    true
}

/// Hide or unhide an unused built-in category (strictly refuses `"uncategorized"` and custom
/// categories, which use `delete_custom_category`). Historical records still resolve cleanly.
pub fn set_builtin_category_hidden(rules: &mut RulesConfig, id: &str, hidden: bool) -> bool {
    ensure_builtin_categories(rules);
    if id.eq_ignore_ascii_case("uncategorized") {
        return false;
    }
    let Some(slot) = rules
        .categories
        .iter_mut()
        .find(|c| c.id.eq_ignore_ascii_case(id) && c.builtin)
    else {
        return false;
    };
    if slot.hidden == hidden {
        return false;
    }
    slot.hidden = hidden;
    true
}

/// Restore a built-in category's name, swatch color, focus role, and visibility to factory defaults,
/// keeping `user-quick-*` distraction flags synchronized if `focus_role` changed.
pub fn reset_builtin_category(rules: &mut RulesConfig, id: &str) -> bool {
    let Some(orig) = default_categories()
        .into_iter()
        .find(|c| c.id.eq_ignore_ascii_case(id))
    else {
        return false;
    };
    let orig_id = orig.id.clone();
    let orig_role = orig.focus_role;
    let role_changed = if let Some(slot) = rules
        .categories
        .iter_mut()
        .find(|c| c.id.eq_ignore_ascii_case(&orig_id))
    {
        let changed = slot.focus_role != orig_role;
        *slot = orig;
        changed
    } else {
        rules.categories.push(orig);
        false
    };
    if role_changed {
        let is_dist = orig_role == FocusRole::Distraction;
        for rule in &mut rules.rules {
            if rule.id.starts_with("user-quick-")
                && rule
                    .category_id
                    .as_deref()
                    .is_some_and(|cid| cid.eq_ignore_ascii_case(&orig_id))
            {
                rule.mark_distraction = Some(is_dist);
            }
        }
    }
    true
}

/// Restore all missing or user-modified factory built-in rules without touching custom user rules.
/// Returns the number of built-in rules restored or reset.
pub fn restore_default_builtin_rules(rules: &mut RulesConfig) -> usize {
    let mut restored = 0usize;
    let factory = default_builtin_rules();
    for orig in factory {
        if let Some(slot) = rules.rules.iter_mut().find(|r| r.id == orig.id) {
            if !slot.builtin || !rules_semantically_equal(slot, &orig) {
                *slot = orig;
                restored += 1;
            }
        } else {
            rules.rules.push(orig);
            restored += 1;
        }
    }
    restored
}

/// Enable or disable all built-in rules in one pass without modifying custom user rules.
/// Returns the number of built-in rules whose `enabled` state changed.
pub fn set_all_builtin_rules_enabled(rules: &mut RulesConfig, enabled: bool) -> usize {
    let mut changed = 0usize;
    for r in &mut rules.rules {
        if r.builtin && r.enabled != enabled {
            r.enabled = enabled;
            changed += 1;
        }
    }
    changed
}

/// Remove all built-in rules while keeping every custom user rule intact.
/// Ensures `categories` is populated so `RuleEngine` suppresses collector-stamped `seg.cat`
/// fallback for all deleted built-ins until the user chooses to restore them.
pub fn clear_all_builtin_rules(rules: &mut RulesConfig) -> usize {
    ensure_builtin_categories(rules);
    let before = rules.rules.len();
    rules.rules.retain(|r| !r.builtin);
    before.saturating_sub(rules.rules.len())
}

/// Returns `true` when any built-in factory rule has been deleted or modified from defaults.
pub fn has_deleted_or_modified_builtin_rules(rules: &RulesConfig) -> bool {
    for orig in default_builtin_rules() {
        match rules.rules.iter().find(|r| r.id == orig.id) {
            Some(cur) if cur.builtin && rules_semantically_equal(cur, &orig) => {}
            _ => return true,
        }
    }
    false
}

/// Returns `true` when `rule` is a built-in rule modified away from its factory definition
/// (covering both current `default_builtin_rules()` and legacy `builtin-title-*` rules).
pub fn is_builtin_rule_modified_from_factory(rule: &MatchRule) -> bool {
    if !rule.builtin {
        return false;
    }
    all_known_factory_builtins()
        .get(rule.id.as_str())
        .is_some_and(|orig| !rules_semantically_equal(rule, orig))
}

/// Look up the factory default for a current or legacy built-in rule ID.
pub fn factory_builtin_rule_by_id(rule_id: &str) -> Option<MatchRule> {
    factory_builtin_by_id(rule_id)
}

/// Single-source-of-truth effective distraction status for a rule under `rules.categories`
/// (matches `RuleEngine` evaluation even after the user edits a built-in category's `FocusRole`).
pub fn rule_effective_distraction(rules: &RulesConfig, rule: &MatchRule) -> bool {
    let modified = is_builtin_rule_modified_from_factory(rule);
    let (_, role) = resolve_category_meta(rules, rule.assign_category, rule.category_id.as_deref());
    effective_rule_distraction_role(rule, modified, role)
}

impl MatchRule {
    /// True iff this is a custom user rule matching ONLY a single domain (with zero app, title,
    /// path, or exclusion clauses). Guards `quick_assign_app_category` from clobbering compound rules.
    pub fn is_plain_domain_rule(&self, norm_dom: &str) -> bool {
        !self.builtin
            && self.match_app.is_empty()
            && self.match_title_contains.is_empty()
            && self.match_path.is_empty()
            && !self.has_any_exclusion()
            && self.match_domain.len() == 1
            && normalize_domain(&self.match_domain[0]) == norm_dom
    }

    /// True iff this is a custom user rule matching ONLY a single executable (with zero domain,
    /// title, path, or exclusion clauses). Guards `quick_assign_app_category` from clobbering folder rules.
    pub fn is_plain_app_rule(&self, exe: &str) -> bool {
        !self.builtin
            && self.match_domain.is_empty()
            && self.match_title_contains.is_empty()
            && self.match_path.is_empty()
            && !self.has_any_exclusion()
            && self.match_app.len() == 1
            && self.match_app[0].trim().eq_ignore_ascii_case(exe)
    }

    /// True iff this is a zero-code custom directory rule matching ONLY folder pattern(s)
    /// (zero app, domain, title, exclusion, regex, or `.exe` file clauses).
    pub fn is_plain_folder_rule(&self) -> bool {
        !self.builtin
            && !self.match_path.is_empty()
            && self.match_app.is_empty()
            && self.match_domain.is_empty()
            && self.match_title_contains.is_empty()
            && !self.has_any_exclusion()
            && self.match_path.iter().all(|p| {
                strip_regex_prefix(p).is_none()
                    && !NormalizedWinPath::parse(p)
                        .and_then(|np| np.components.last().cloned())
                        .is_some_and(|last| component_has_exe_ext(&last))
            })
    }
}

/// Default priority ladder for newly created user rules in View 3:
/// - `1200` for multi-axis compound rules (e.g. `app:python.exe dir:D:\Side`, `app:Feishu.exe title:云文档`)
///   or exact `.exe` file paths (`path:D:\Tools\foo.exe`), beating Today quick-assign (`1100`).
/// - `1000` for single-axis manual rules or broad directories (`dir:D:\SteamLibrary\...`),
///   allowing Today quick-assign (`1100`) on a single app inside that directory to override cleanly.
pub fn suggested_user_rule_priority(sel: SelectorRef<'_>) -> i32 {
    let has_exe_file_path = sel.match_path.iter().any(|p| {
        strip_regex_prefix(p).is_none()
            && NormalizedWinPath::parse(p)
                .and_then(|np| np.components.last().cloned())
                .is_some_and(|last| component_has_exe_ext(&last))
    });
    if sel.positive_axis_count() >= 2 || has_exe_file_path {
        1200
    } else {
        1000
    }
}

/// Build an opaque FNV-1a 32-bit user rule ID (`user-rule-<hex8>`) that never leaks directory
/// paths, Windows usernames, or private document titles into `rules.json` or snapshots.
pub fn build_opaque_rule_id(seed: &str, existing: &[MatchRule]) -> String {
    let base = format!("user-rule-{}", fnv1a_32_hex(seed.trim()));
    if !existing.iter().any(|r| r.id.eq_ignore_ascii_case(&base)) {
        return base;
    }
    let mut suffix = 2u32;
    loop {
        let cand = format!("{base}-{suffix}");
        if !existing.iter().any(|r| r.id.eq_ignore_ascii_case(&cand)) {
            return cand;
        }
        suffix += 1;
    }
}

/// Build an opaque FNV-1a 32-bit focus group ID (`fg-<hex8>`).
pub fn build_focus_group_id(seed: &str, existing: &[FocusGroup]) -> String {
    let base = format!("fg-{}", fnv1a_32_hex(seed.trim()));
    if !existing.iter().any(|g| g.id.eq_ignore_ascii_case(&base)) {
        return base;
    }
    let mut suffix = 2u32;
    loop {
        let cand = format!("{base}-{suffix}");
        if !existing.iter().any(|g| g.id.eq_ignore_ascii_case(&cand)) {
            return cand;
        }
        suffix += 1;
    }
}

/// Insert or update a `FocusGroup`, enforcing the `MAX_ENABLED_FOCUS_GROUPS` (`32`) active cap
/// explicitly rather than silently truncating excess groups.
pub fn upsert_focus_group(
    rules: &mut RulesConfig,
    group: FocusGroup,
) -> Result<(), &'static str> {
    if group.name.trim().is_empty() {
        return Err("专注组合名称不能为空");
    }
    let existing_idx = rules.focus_groups.iter().position(|g| g.id == group.id);
    if group.enabled {
        let other_enabled = rules
            .focus_groups
            .iter()
            .enumerate()
            .filter(|(i, g)| g.enabled && Some(*i) != existing_idx)
            .count();
        if other_enabled >= MAX_ENABLED_FOCUS_GROUPS {
            return Err("最多同时启用 32 个专注组合");
        }
    }
    if let Some(idx) = existing_idx {
        rules.focus_groups[idx] = group;
    } else {
        rules.focus_groups.push(group);
    }
    Ok(())
}

/// Toggle or set `enabled` on an existing `FocusGroup`, enforcing the 32-enabled cap.
pub fn set_focus_group_enabled(
    rules: &mut RulesConfig,
    group_id: &str,
    enabled: bool,
) -> Result<bool, &'static str> {
    let Some(idx) = rules.focus_groups.iter().position(|g| g.id == group_id) else {
        return Ok(false);
    };
    if rules.focus_groups[idx].enabled == enabled {
        return Ok(false);
    }
    if enabled {
        let other_enabled = rules
            .focus_groups
            .iter()
            .enumerate()
            .filter(|(i, g)| g.enabled && *i != idx)
            .count();
        if other_enabled >= MAX_ENABLED_FOCUS_GROUPS {
            return Err("最多同时启用 32 个专注组合");
        }
    }
    rules.focus_groups[idx].enabled = enabled;
    Ok(true)
}

/// Remove a `FocusGroup` by `id`. Returns `true` if removed.
pub fn remove_focus_group(rules: &mut RulesConfig, group_id: &str) -> bool {
    let before = rules.focus_groups.len();
    rules.focus_groups.retain(|g| g.id != group_id);
    rules.focus_groups.len() != before
}

/// True if `full_path` (an executable path or directory path) points to a core Windows OS
/// directory (`C:\Windows\...`) or an overly broad shared OS/install root (`C:\`,
/// `C:\Program Files`, `C:\Program Files\WindowsApps`, `C:\Users\<user>\AppData\Local`, etc.)
/// unsuitable for user folder-rule suggestions. Specific app subfolders such as
/// `C:\Program Files\Zotero` or `C:\Users\alice\AppData\Local\Obsidian` return `false`.
pub fn is_system_os_directory(full_path: &str) -> bool {
    let Some(np) = NormalizedWinPath::parse(full_path) else {
        return false;
    };
    if !matches!(np.root, PathRoot::Drive(_)) {
        return false;
    }
    let dir_comps: &[String] = if np
        .components
        .last()
        .is_some_and(|last| component_has_exe_ext(last))
    {
        &np.components[..np.components.len().saturating_sub(1)]
    } else {
        &np.components[..]
    };
    if dir_comps.is_empty() {
        return true;
    }
    let c0 = dir_comps[0].as_str();
    if matches!(
        c0,
        "windows" | "$recycle.bin" | "system volume information" | "recovery"
    ) {
        return true;
    }
    if dir_comps.len() == 1
        && matches!(
            c0,
            "program files" | "program files (x86)" | "programdata" | "users"
        )
    {
        return true;
    }
    if dir_comps.len() == 2
        && matches!(c0, "program files" | "program files (x86)")
        && dir_comps[1] == "windowsapps"
    {
        return true;
    }
    if c0 == "users" {
        if dir_comps.len() == 2 {
            return true;
        }
        if dir_comps.len() == 3 && dir_comps[2] == "appdata" {
            return true;
        }
        if dir_comps.len() == 4
            && dir_comps[2] == "appdata"
            && matches!(dir_comps[3].as_str(), "local" | "roaming" | "locallow")
        {
            return true;
        }
        if dir_comps.len() == 5
            && dir_comps[2] == "appdata"
            && dir_comps[3] == "local"
            && dir_comps[4] == "programs"
        {
            return true;
        }
    }
    false
}

/// Smart update-proof install folder folding for UI drafts and chips (never mutates `AppPathDict`):
/// - **MSIX / Store**: `...\WindowsApps\<Name>_<Ver>_<Arch>_<ResId>_<PubId>\...`
///   -> `<Prefix>\WindowsApps\<Name>_*_<PubId>`
/// - **Scoop**: `...\apps\<pkg>\current\...` or `...\apps\<pkg>\<ver>\...`
///   -> `<Prefix>\apps\<pkg>`
/// - **Squirrel / Electron**: `...\<App>\app-<digits...>\...`
///   -> `<Prefix>\<App>`
/// - **Standard `.exe` path**: parent directory containing the executable.
pub fn fold_install_folder_for_rule(full_exe_or_dir_path: &str) -> Option<String> {
    let disp = normalize_win_path_display(full_exe_or_dir_path);
    if disp.is_empty() {
        return None;
    }
    let (prefix, rest) = if disp.len() >= 3
        && disp.as_bytes()[0].is_ascii_alphabetic()
        && disp.as_bytes()[1] == b':'
        && disp.as_bytes()[2] == b'\\'
    {
        (&disp[..2], &disp[3..])
    } else if let Some(after_unc) = disp.strip_prefix("\\\\") {
        let mut sp = after_unc.splitn(3, '\\');
        let srv = sp.next()?;
        let shr = sp.next()?;
        if srv.is_empty() || shr.is_empty() {
            return None;
        }
        let root_len = 2 + srv.len() + 1 + shr.len();
        (&disp[..root_len], sp.next().unwrap_or(""))
    } else {
        ("", disp.as_str())
    };

    let raw_segs: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
    let dir_segs: &[&str] = if raw_segs
        .last()
        .is_some_and(|last| component_has_exe_ext(&last.to_ascii_lowercase()))
    {
        &raw_segs[..raw_segs.len().saturating_sub(1)]
    } else {
        &raw_segs[..]
    };

    let join_with_prefix = |segs: &[&str], extra_tail: Option<&str>| -> String {
        let mut out = String::new();
        if !prefix.is_empty() {
            out.push_str(prefix);
            if segs.is_empty() && extra_tail.is_none() {
                if prefix.ends_with(':') {
                    out.push('\\');
                }
                return out;
            }
        }
        for s in segs {
            if !out.is_empty() && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(s);
        }
        if let Some(tail) = extra_tail {
            if !out.is_empty() && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(tail);
        }
        out
    };

    // 1. MSIX: `...\WindowsApps\<Name>_<Ver>_<Arch>_<ResId>_<PubId>\...`
    if let Some(wa_idx) = dir_segs
        .iter()
        .position(|s| s.eq_ignore_ascii_case("WindowsApps"))
    {
        if let Some(&pkg_seg) = dir_segs.get(wa_idx + 1) {
            let parts: Vec<&str> = pkg_seg.split('_').collect();
            if parts.len() >= 4 {
                let name = parts[0];
                let pub_id = parts[parts.len() - 1];
                if !name.is_empty()
                    && pub_id.len() >= 10
                    && pub_id.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    let folded_pkg = format!("{name}_*_{pub_id}");
                    return Some(join_with_prefix(&dir_segs[..=wa_idx], Some(&folded_pkg)));
                }
            }
        }
    }

    // 2. Scoop: `...\apps\<pkg>\current\...` or `...\apps\<pkg>\<digit-ver>\...`
    for i in 0..dir_segs.len() {
        if dir_segs[i].eq_ignore_ascii_case("apps") && i + 2 < dir_segs.len() {
            let ver_seg = dir_segs[i + 2];
            let looks_like_scoop_ver = ver_seg.eq_ignore_ascii_case("current")
                || ver_seg
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit() || ((c == 'v' || c == 'V') && ver_seg.len() > 1));
            if looks_like_scoop_ver && !dir_segs[i + 1].is_empty() {
                return Some(join_with_prefix(&dir_segs[..=i + 1], None));
            }
        }
    }

    // 3. Squirrel / Electron: `...\<App>\app-<digit...>\...`
    for i in 1..dir_segs.len() {
        let seg_lower = dir_segs[i].to_ascii_lowercase();
        if let Some(ver_rest) = seg_lower.strip_prefix("app-") {
            if ver_rest.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                return Some(join_with_prefix(&dir_segs[..i], None));
            }
        }
    }

    if dir_segs.is_empty() && prefix.is_empty() {
        return None;
    }
    Some(join_with_prefix(dir_segs, None))
}

// ============================================================================
// Library-Root Resolution, Multi-App Common Parent Grouping & 1-Click Folder CRUD
// ============================================================================

/// One selectable folder scope level (library root, shared parent folder, or app install folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderScopeOption {
    /// Exact `match_path` pattern stored in `MatchRule.match_path` (e.g. `"steamapps\\common"`, `"D:\\Tools"`).
    pub pattern: String,
    /// Friendly Chinese title (e.g. `"Steam 游戏库"`, `"Scoop 软件库"`, `"D:\\Tools"`).
    pub label_zh: String,
    /// Friendly English title (e.g. `"Steam Library"`, `"Scoop Apps"`, `"D:\\Tools"`).
    pub label_en: String,
    /// Compact pill/breadcrumb chip text in Chinese (e.g. `"Steam 游戏库"`, `"上级 D:\\Tools"`).
    pub chip_zh: String,
    /// Compact pill/breadcrumb chip text in English.
    pub chip_en: String,
    /// Recommended built-in category ID when recognized (`Some("games_play")` for game libraries, etc.).
    pub recommended_category_id: Option<String>,
    /// True when this level represents a recognized multi-app software or game library root.
    pub is_library_root: bool,
    /// True when this level represents a game library (`[一键归入「游戏与娱乐」]` CTA).
    pub is_game_library: bool,
}

impl FolderScopeOption {
    #[inline]
    pub fn label(&self, is_en: bool) -> &str {
        if is_en {
            &self.label_en
        } else {
            &self.label_zh
        }
    }

    #[inline]
    pub fn chip(&self, is_en: bool) -> &str {
        if is_en {
            &self.chip_en
        } else {
            &self.chip_zh
        }
    }
}

/// Visual presentation metadata for an active plain folder rule in `已生效的目录归类`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRulePresentation {
    pub title_zh: String,
    pub title_en: String,
    pub subtitle_zh: String,
    pub subtitle_en: String,
    pub is_game_library: bool,
    /// Optional 1-click level adjustments `(chip_zh, chip_en, new_pattern)`.
    pub level_alternatives: Vec<(String, String, String)>,
}

impl FolderRulePresentation {
    #[inline]
    pub fn title(&self, is_en: bool) -> &str {
        if is_en {
            &self.title_en
        } else {
            &self.title_zh
        }
    }

    #[inline]
    pub fn subtitle(&self, is_en: bool) -> &str {
        if is_en {
            &self.subtitle_en
        } else {
            &self.subtitle_zh
        }
    }
}

/// One unconfigured software/game library or multi-app common parent folder surfaced in `目录归类`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedFolderCandidate {
    pub pattern: String,
    pub title_zh: String,
    pub title_en: String,
    pub path_hint_zh: String,
    pub path_hint_en: String,
    pub recommended_category_id: Option<String>,
    pub is_library_root: bool,
    pub is_game_library: bool,
    pub matched_app_count: usize,
    pub sample_apps: Vec<String>,
}

impl DetectedFolderCandidate {
    #[inline]
    pub fn title(&self, is_en: bool) -> &str {
        if is_en {
            &self.title_en
        } else {
            &self.title_zh
        }
    }

    #[inline]
    pub fn path_hint(&self, is_en: bool) -> &str {
        if is_en {
            &self.path_hint_en
        } else {
            &self.path_hint_zh
        }
    }
}

fn split_win_prefix_and_dir_segs(full_exe_or_dir_path: &str) -> Option<(String, Vec<String>)> {
    let disp = normalize_win_path_display(full_exe_or_dir_path);
    if disp.is_empty() {
        return None;
    }
    let (prefix, rest) = if disp.len() >= 3
        && disp.as_bytes()[0].is_ascii_alphabetic()
        && disp.as_bytes()[1] == b':'
        && disp.as_bytes()[2] == b'\\'
    {
        (disp[..2].to_string(), &disp[3..])
    } else if disp.len() == 2
        && disp.as_bytes()[0].is_ascii_alphabetic()
        && disp.as_bytes()[1] == b':'
    {
        (disp.clone(), "")
    } else if let Some(after_unc) = disp.strip_prefix("\\\\") {
        let mut sp = after_unc.splitn(3, '\\');
        let srv = sp.next()?;
        let shr = sp.next()?;
        if srv.is_empty() || shr.is_empty() {
            return None;
        }
        let root_len = 2 + srv.len() + 1 + shr.len();
        (disp[..root_len].to_string(), sp.next().unwrap_or(""))
    } else {
        (String::new(), disp.as_str())
    };

    let raw_segs: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
    let dir_slice: &[&str] = if raw_segs
        .last()
        .is_some_and(|last| component_has_exe_ext(&last.to_ascii_lowercase()))
    {
        &raw_segs[..raw_segs.len().saturating_sub(1)]
    } else {
        &raw_segs[..]
    };
    let mut dir_segs: Vec<String> = dir_slice.iter().map(|s| (*s).to_string()).collect();

    // Fold Squirrel `app-<digit...>` versioned directories so hierarchy levels stay update-proof.
    for i in 1..dir_segs.len() {
        let seg_lower = dir_segs[i].to_ascii_lowercase();
        if let Some(ver_rest) = seg_lower.strip_prefix("app-") {
            if ver_rest.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                dir_segs.truncate(i);
                break;
            }
        }
    }
    Some((prefix, dir_segs))
}

fn join_win_prefix_and_segs(prefix: &str, segs: &[String]) -> String {
    let mut out = String::new();
    if !prefix.is_empty() {
        out.push_str(prefix);
        if segs.is_empty() {
            if prefix.ends_with(':') {
                out.push('\\');
            }
            return out;
        }
    }
    for s in segs {
        if !out.is_empty() && !out.ends_with('\\') {
            out.push('\\');
        }
        out.push_str(s);
    }
    out
}

fn push_unique_scope_opt(out: &mut Vec<FolderScopeOption>, opt: FolderScopeOption) {
    let key = normalize_win_path_key(&opt.pattern);
    if !key.is_empty() && !out.iter().any(|e| normalize_win_path_key(&e.pattern) == key) {
        out.push(opt);
    }
}

/// Resolves ordered folder-classification options for an executable or directory path:
/// - **Known multi-app game libraries** (`Steam` -> cross-drive `steamapps\common`, `Epic Games`,
///   `XboxGames`, `GOG Galaxy\Games`, `GOG Games`, `WeGameApps`, `Ubisoft Game Launcher\games`,
///   `EA Games`, `Battle.net`, `<Drive>:\Games` / `Game` / `游戏`): `[0]` lifts to the library root
///   (never the single-game leaf folder!) with `recommended_category_id = Some("games_play")`,
///   followed by narrower drive/single-title options when present.
/// - **Tool & suite libraries** (`JetBrains`, `Adobe`, `scoop\apps`, MSIX `WindowsApps\<Name>_*_<PubId>`,
///   Squirrel `<App>`): lifts to suite/library root + single-package option.
/// - **Generic multi-level paths** (`D:\Tools\Media\mpv\mpv.exe`): returns ordered non-system
///   ancestor levels from outermost non-system parent (`D:\Tools`) down to leaf (`D:\Tools\Media\mpv`),
///   strictly excluding OS/system roots (`C:\`, `C:\Windows`, `C:\Program Files`, `%USERPROFILE%`,
///   `%LOCALAPPDATA%`, `%APPDATA%`, `%LOCALAPPDATA%\Programs`).
pub fn suggest_folder_hierarchy_for_path(full_exe_or_dir_path: &str) -> Vec<FolderScopeOption> {
    let Some((prefix, dir_segs)) = split_win_prefix_and_dir_segs(full_exe_or_dir_path) else {
        return Vec::new();
    };
    if dir_segs.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<FolderScopeOption> = Vec::new();

    // 1. Steam (`...\steamapps\common\...` -> cross-drive unrooted `steamapps\common` primary!)
    if let Some(sa_idx) = (0..dir_segs.len().saturating_sub(1)).find(|&i| {
        dir_segs[i].eq_ignore_ascii_case("steamapps")
            && dir_segs[i + 1].eq_ignore_ascii_case("common")
    }) {
        push_unique_scope_opt(
            &mut out,
            FolderScopeOption {
                pattern: "steamapps\\common".into(),
                label_zh: "Steam 游戏库".into(),
                label_en: "Steam Library".into(),
                chip_zh: "Steam 游戏库".into(),
                chip_en: "Steam Library".into(),
                recommended_category_id: Some("games_play".into()),
                is_library_root: true,
                is_game_library: true,
            },
        );
        if !prefix.is_empty() {
            let rooted = join_win_prefix_and_segs(&prefix, &dir_segs[..=sa_idx + 1]);
            push_unique_scope_opt(
                &mut out,
                FolderScopeOption {
                    pattern: rooted.clone(),
                    label_zh: format!("仅当前盘: {rooted}"),
                    label_en: format!("This drive: {rooted}"),
                    chip_zh: format!("仅当前盘 {prefix}"),
                    chip_en: format!("Only {prefix}"),
                    recommended_category_id: Some("games_play".into()),
                    is_library_root: false,
                    is_game_library: true,
                },
            );
        }
        if let Some(game_dir) = dir_segs.get(sa_idx + 2) {
            let single_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..=sa_idx + 2]);
            push_unique_scope_opt(
                &mut out,
                FolderScopeOption {
                    pattern: single_pat,
                    label_zh: format!("仅单款: {game_dir}"),
                    label_en: format!("Single title: {game_dir}"),
                    chip_zh: format!("仅单款 {game_dir}"),
                    chip_en: format!("Only {game_dir}"),
                    recommended_category_id: Some("games_play".into()),
                    is_library_root: false,
                    is_game_library: false,
                },
            );
        }
        return out;
    }

    // 2. MSIX / Microsoft Store (`...\WindowsApps\<Name>_<Ver>_<Arch>_<ResId>_<PubId>\...`)
    if let Some(wa_idx) = dir_segs
        .iter()
        .position(|s| s.eq_ignore_ascii_case("WindowsApps"))
    {
        if let Some(pkg_seg) = dir_segs.get(wa_idx + 1) {
            let parts: Vec<&str> = pkg_seg.split('_').collect();
            if parts.len() >= 4 {
                let name = parts[0];
                let pub_id = parts[parts.len() - 1];
                if !name.is_empty()
                    && pub_id.len() >= 10
                    && pub_id.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    let mut segs = dir_segs[..=wa_idx].to_vec();
                    segs.push(format!("{name}_*_{pub_id}"));
                    let pat = join_win_prefix_and_segs(&prefix, &segs);
                    push_unique_scope_opt(
                        &mut out,
                        FolderScopeOption {
                            pattern: pat,
                            label_zh: format!("Store 应用: {name}"),
                            label_en: format!("Store App: {name}"),
                            chip_zh: format!("{name} 目录"),
                            chip_en: format!("{name} folder"),
                            recommended_category_id: None,
                            is_library_root: false,
                            is_game_library: false,
                        },
                    );
                    return out;
                }
            }
        }
    }

    // 3. Multi-segment Game Libraries (`GOG Galaxy\Games`, `Ubisoft Game Launcher\games`)
    for (seg_a, seg_b, zh, en) in [
        ("gog galaxy", "games", "GOG 游戏库", "GOG Library"),
        (
            "ubisoft game launcher",
            "games",
            "Ubisoft 游戏库",
            "Ubisoft Library",
        ),
    ] {
        if let Some(idx) = (0..dir_segs.len().saturating_sub(1)).find(|&i| {
            dir_segs[i].eq_ignore_ascii_case(seg_a)
                && dir_segs[i + 1].eq_ignore_ascii_case(seg_b)
        }) {
            let lib_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..=idx + 1]);
            push_unique_scope_opt(
                &mut out,
                FolderScopeOption {
                    pattern: lib_pat,
                    label_zh: zh.into(),
                    label_en: en.into(),
                    chip_zh: zh.into(),
                    chip_en: en.into(),
                    recommended_category_id: Some("games_play".into()),
                    is_library_root: true,
                    is_game_library: true,
                },
            );
            if let Some(game_dir) = dir_segs.get(idx + 2) {
                let single_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..=idx + 2]);
                push_unique_scope_opt(
                    &mut out,
                    FolderScopeOption {
                        pattern: single_pat,
                        label_zh: format!("仅单款: {game_dir}"),
                        label_en: format!("Single title: {game_dir}"),
                        chip_zh: format!("仅单款 {game_dir}"),
                        chip_en: format!("Only {game_dir}"),
                        recommended_category_id: Some("games_play".into()),
                        is_library_root: false,
                        is_game_library: false,
                    },
                );
            }
            return out;
        }
    }

    // 4. Single-segment Named Game Libraries (`Epic Games`, `XboxGames`, `GOG Games`, `WeGameApps`, `EA Games`, `Battle.net`)
    for (marker, zh, en) in [
        ("epic games", "Epic 游戏库", "Epic Library"),
        ("xboxgames", "Xbox 游戏库", "Xbox Library"),
        ("gog games", "GOG 游戏库", "GOG Library"),
        ("wegameapps", "WeGame 游戏库", "WeGame Library"),
        ("ea games", "EA 游戏库", "EA Games Library"),
        ("battle.net", "暴雪战网游戏库", "Battle.net Library"),
    ] {
        if let Some(idx) = dir_segs.iter().position(|s| s.eq_ignore_ascii_case(marker)) {
            let lib_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..=idx]);
            push_unique_scope_opt(
                &mut out,
                FolderScopeOption {
                    pattern: lib_pat,
                    label_zh: zh.into(),
                    label_en: en.into(),
                    chip_zh: zh.into(),
                    chip_en: en.into(),
                    recommended_category_id: Some("games_play".into()),
                    is_library_root: true,
                    is_game_library: true,
                },
            );
            if let Some(game_dir) = dir_segs.get(idx + 1) {
                let single_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..=idx + 1]);
                push_unique_scope_opt(
                    &mut out,
                    FolderScopeOption {
                        pattern: single_pat,
                        label_zh: format!("仅单款: {game_dir}"),
                        label_en: format!("Single title: {game_dir}"),
                        chip_zh: format!("仅单款 {game_dir}"),
                        chip_en: format!("Only {game_dir}"),
                        recommended_category_id: Some("games_play".into()),
                        is_library_root: false,
                        is_game_library: false,
                    },
                );
            }
            return out;
        }
    }

    // 5. Drive-level `<Drive>:\Games` / `<Drive>:\Game` / `<Drive>:\游戏`
    if prefix.ends_with(':')
        && matches!(
            dir_segs[0].to_lowercase().as_str(),
            "games" | "game" | "游戏"
        )
    {
        let root_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..1]);
        push_unique_scope_opt(
            &mut out,
            FolderScopeOption {
                pattern: root_pat.clone(),
                label_zh: format!("本地游戏目录 ({root_pat})"),
                label_en: format!("Local Games ({root_pat})"),
                chip_zh: format!("本地游戏目录 ({root_pat})"),
                chip_en: format!("Local Games ({root_pat})"),
                recommended_category_id: Some("games_play".into()),
                is_library_root: true,
                is_game_library: true,
            },
        );
        if let Some(game_dir) = dir_segs.get(1) {
            let single_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..=1]);
            push_unique_scope_opt(
                &mut out,
                FolderScopeOption {
                    pattern: single_pat,
                    label_zh: format!("仅单款: {game_dir}"),
                    label_en: format!("Single title: {game_dir}"),
                    chip_zh: format!("仅单款 {game_dir}"),
                    chip_en: format!("Only {game_dir}"),
                    recommended_category_id: Some("games_play".into()),
                    is_library_root: false,
                    is_game_library: false,
                },
            );
        }
        return out;
    }

    // 6. Scoop (`...\scoop\apps\<pkg>\...` -> offer `...\scoop\apps` + `...\scoop\apps\<pkg>`)
    if let Some(sc_idx) = (0..dir_segs.len().saturating_sub(1)).find(|&i| {
        dir_segs[i].eq_ignore_ascii_case("scoop") && dir_segs[i + 1].eq_ignore_ascii_case("apps")
    }) {
        let scoop_root = join_win_prefix_and_segs(&prefix, &dir_segs[..=sc_idx + 1]);
        push_unique_scope_opt(
            &mut out,
            FolderScopeOption {
                pattern: scoop_root,
                label_zh: "Scoop 软件库".into(),
                label_en: "Scoop Apps".into(),
                chip_zh: "Scoop 软件库".into(),
                chip_en: "Scoop Apps".into(),
                recommended_category_id: None,
                is_library_root: true,
                is_game_library: false,
            },
        );
        if let Some(pkg) = dir_segs.get(sc_idx + 2) {
            let pkg_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..=sc_idx + 2]);
            push_unique_scope_opt(
                &mut out,
                FolderScopeOption {
                    pattern: pkg_pat,
                    label_zh: format!("Scoop 单包: {pkg}"),
                    label_en: format!("Scoop pkg: {pkg}"),
                    chip_zh: format!("仅 {pkg} 目录"),
                    chip_en: format!("Only {pkg}"),
                    recommended_category_id: None,
                    is_library_root: false,
                    is_game_library: false,
                },
            );
        }
        return out;
    }

    // 7. JetBrains & Adobe Suite Libraries
    for (marker, zh, en, rec_cat) in [
        ("jetbrains", "JetBrains 开发套件", "JetBrains Suite", "engineering"),
        ("adobe", "Adobe 创作套件", "Adobe Creative Suite", "design_writing"),
    ] {
        if let Some(idx) = dir_segs.iter().position(|s| s.eq_ignore_ascii_case(marker)) {
            let in_appdata_cfg = dir_segs.first().is_some_and(|s| s.eq_ignore_ascii_case("users"))
                && dir_segs.iter().any(|s| s.eq_ignore_ascii_case("appdata"))
                && !dir_segs.iter().any(|s| {
                    s.eq_ignore_ascii_case("programs") || s.eq_ignore_ascii_case("toolbox")
                });
            if !in_appdata_cfg {
                let lib_end = if marker == "jetbrains"
                    && dir_segs
                        .get(idx + 1)
                        .is_some_and(|s| s.eq_ignore_ascii_case("toolbox"))
                    && dir_segs
                        .get(idx + 2)
                        .is_some_and(|s| s.eq_ignore_ascii_case("apps"))
                {
                    idx + 2
                } else {
                    idx
                };
                let suite_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..=lib_end]);
                push_unique_scope_opt(
                    &mut out,
                    FolderScopeOption {
                        pattern: suite_pat,
                        label_zh: zh.into(),
                        label_en: en.into(),
                        chip_zh: zh.into(),
                        chip_en: en.into(),
                        recommended_category_id: Some(rec_cat.into()),
                        is_library_root: true,
                        is_game_library: false,
                    },
                );
                if let Some(app_sub) = dir_segs.get(lib_end + 1) {
                    let app_pat = join_win_prefix_and_segs(&prefix, &dir_segs[..=lib_end + 1]);
                    push_unique_scope_opt(
                        &mut out,
                        FolderScopeOption {
                            pattern: app_pat,
                            label_zh: format!("仅单款: {app_sub}"),
                            label_en: format!("Single app: {app_sub}"),
                            chip_zh: format!("仅 {app_sub}"),
                            chip_en: format!("Only {app_sub}"),
                            recommended_category_id: Some(rec_cat.into()),
                            is_library_root: false,
                            is_game_library: false,
                        },
                    );
                }
                return out;
            }
        }
    }

    // 8. Generic multi-level non-system paths (e.g. `D:\Tools\Media\mpv\mpv.exe` ->
    //    `D:\Tools`, `D:\Tools\Media`, `D:\Tools\Media\mpv`)
    let mut non_sys_levels: Vec<(String, String)> = Vec::new();
    for depth in 1..=dir_segs.len() {
        let candidate = join_win_prefix_and_segs(&prefix, &dir_segs[..depth]);
        if !candidate.is_empty() && !is_system_os_directory(&candidate) {
            let leaf = dir_segs[depth - 1].clone();
            non_sys_levels.push((candidate, leaf));
        }
    }
    let total_levels = non_sys_levels.len();
    for (idx, (pat, leaf)) in non_sys_levels.into_iter().enumerate() {
        let is_leaf = idx + 1 == total_levels;
        let (chip_zh, chip_en) = if total_levels > 1 && !is_leaf {
            if idx == 0 {
                (format!("上级 {pat}"), format!("Parent {pat}"))
            } else {
                (format!("上级 {leaf}"), format!("Parent {leaf}"))
            }
        } else {
            (format!("{leaf} 目录"), format!("{leaf} folder"))
        };
        push_unique_scope_opt(
            &mut out,
            FolderScopeOption {
                pattern: pat.clone(),
                label_zh: pat.clone(),
                label_en: pat,
                chip_zh,
                chip_en,
                recommended_category_id: None,
                is_library_root: false,
                is_game_library: false,
            },
        );
    }

    out
}

/// Resolves the primary folder rule option + level-adjust alternatives when the user explicitly
/// picks a directory via `+ 选文件夹…` (`IFileOpenDialog(FOS_PICKFOLDERS)`).
pub fn suggest_picked_folder_options(
    picked_dir: &str,
    is_en: bool,
) -> Result<(FolderScopeOption, Vec<FolderScopeOption>), &'static str> {
    let norm = normalize_win_path_display(picked_dir);
    if norm.is_empty() {
        return Err(if is_en {
            "Selected folder path is empty"
        } else {
            "所选目录路径为空"
        });
    }
    let hierarchy = suggest_folder_hierarchy_for_path(&norm);
    if let Some(first) = hierarchy.first() {
        if first.is_library_root {
            return Ok((first.clone(), hierarchy));
        }
    }
    if is_system_os_directory(&norm) {
        return Err(if is_en {
            "System root folder is too broad — please pick a specific library or app subfolder"
        } else {
            "系统根目录范围过大，请选择具体软件库或子目录"
        });
    }
    if hierarchy.is_empty() {
        return Err(if is_en {
            "Invalid folder path"
        } else {
            "所选目录格式无效"
        });
    }
    let primary = hierarchy.last().cloned().unwrap();
    Ok((primary, hierarchy))
}

/// Builds human-friendly visual labels and 1-click level adjustment chips for an active plain folder rule.
pub fn describe_folder_rule_pattern(pattern: &str) -> FolderRulePresentation {
    let clean = normalize_win_path_display(pattern);
    if clean.eq_ignore_ascii_case("steamapps\\common") {
        return FolderRulePresentation {
            title_zh: "Steam 游戏库".into(),
            title_en: "Steam Library".into(),
            subtitle_zh: "跨盘通用 · steamapps\\common".into(),
            subtitle_en: "All drives · steamapps\\common".into(),
            is_game_library: true,
            level_alternatives: Vec::new(),
        };
    }

    let hierarchy = suggest_folder_hierarchy_for_path(&clean);
    let clean_key = normalize_win_path_key(&clean);

    if hierarchy
        .first()
        .is_some_and(|h| h.pattern.eq_ignore_ascii_case("steamapps\\common"))
    {
        let mut alts = Vec::new();
        for opt in &hierarchy {
            if normalize_win_path_key(&opt.pattern) != clean_key {
                let (cz, ce) = if opt.pattern.eq_ignore_ascii_case("steamapps\\common") {
                    ("改为跨盘通用".to_string(), "Widen to all drives".to_string())
                } else {
                    (opt.chip_zh.clone(), opt.chip_en.clone())
                };
                alts.push((cz, ce, opt.pattern.clone()));
            }
        }
        let is_drive_steam = clean.to_ascii_lowercase().ends_with("steamapps\\common");
        let leaf = clean.rsplit('\\').find(|s| !s.is_empty()).unwrap_or(&clean);
        let (title_zh, title_en) = if is_drive_steam {
            let drv = clean.get(..2).unwrap_or("本地");
            (
                format!("Steam 游戏库（仅 {drv} 盘）"),
                format!("Steam Library ({drv} only)"),
            )
        } else {
            (format!("{leaf}（Steam 单款）"), format!("{leaf} (Steam title)"))
        };
        return FolderRulePresentation {
            title_zh,
            title_en,
            subtitle_zh: clean.clone(),
            subtitle_en: clean,
            is_game_library: is_drive_steam,
            level_alternatives: alts,
        };
    }

    if let Some(first) = hierarchy.first() {
        if first.is_library_root {
            if normalize_win_path_key(&first.pattern) == clean_key {
                return FolderRulePresentation {
                    title_zh: first.label_zh.clone(),
                    title_en: first.label_en.clone(),
                    subtitle_zh: clean.clone(),
                    subtitle_en: clean,
                    is_game_library: first.is_game_library,
                    level_alternatives: Vec::new(),
                };
            } else {
                let leaf = clean.rsplit('\\').find(|s| !s.is_empty()).unwrap_or(&clean);
                return FolderRulePresentation {
                    title_zh: format!("{leaf} 目录"),
                    title_en: format!("{leaf} Folder"),
                    subtitle_zh: clean.clone(),
                    subtitle_en: clean,
                    is_game_library: false,
                    level_alternatives: vec![(
                        format!("↑ 扩大到{}", first.label_zh),
                        format!("↑ Widen to {}", first.label_en),
                        first.pattern.clone(),
                    )],
                };
            }
        }
    }

    let leaf = clean
        .rsplit('\\')
        .find(|s| !s.is_empty())
        .unwrap_or(&clean);
    let mut alts = Vec::new();
    if let Some(cur_pos) = hierarchy
        .iter()
        .position(|h| normalize_win_path_key(&h.pattern) == clean_key)
    {
        if cur_pos > 0 {
            let parent = &hierarchy[cur_pos - 1];
            alts.push((
                format!("↑ 扩大到上级 {}", parent.pattern),
                format!("↑ Widen to {}", parent.pattern),
                parent.pattern.clone(),
            ));
        }
    }
    FolderRulePresentation {
        title_zh: format!("{leaf} 目录"),
        title_en: format!("{leaf} Folder"),
        subtitle_zh: clean.clone(),
        subtitle_en: clean,
        is_game_library: false,
        level_alternatives: alts,
    }
}

/// Insert or update a `1000`-priority plain folder rule (`match_path: [pattern]`), returning its
/// opaque `rule_id`. Strictly preserves compound multi-axis rules and uses opaque FNV-1a rule IDs
/// so local directory paths never leak into `MatchRule.id`.
pub fn upsert_plain_folder_rule(
    rules: &mut RulesConfig,
    pattern: &str,
    target_cat: Category,
    target_cat_id: Option<&str>,
) -> Option<String> {
    let norm = normalize_win_path_display(pattern);
    if norm.is_empty() || InnerPathPattern::compile(&norm).is_none() {
        return None;
    }
    ensure_builtin_categories(rules);
    let resolved = resolve_category(rules, target_cat, target_cat_id);
    let assign_cat = Category::from_builtin_id(&resolved.id).unwrap_or(target_cat);
    let is_distraction = resolved.focus_role == FocusRole::Distraction;
    let norm_key = normalize_win_path_key(&norm);

    if let Some(idx) = rules.rules.iter().position(|r| {
        r.is_plain_folder_rule()
            && r.match_path.len() == 1
            && normalize_win_path_key(&r.match_path[0]) == norm_key
    }) {
        let keep_id = rules.rules[idx].id.clone();
        let keep_prio = if rules.rules[idx].priority > 0 {
            rules.rules[idx].priority
        } else {
            1000
        };
        let keep_proj = rules.rules[idx].assign_project.clone();
        rules.rules[idx] = MatchRule {
            id: keep_id.clone(),
            priority: keep_prio,
            enabled: true,
            builtin: false,
            match_path: vec![norm],
            assign_category: assign_cat,
            category_id: Some(resolved.id),
            assign_project: keep_proj,
            mark_distraction: Some(is_distraction),
            ..MatchRule::default()
        };
        Some(keep_id)
    } else {
        let id = build_opaque_rule_id(&format!("folder:{norm_key}"), &rules.rules);
        rules.rules.push(MatchRule {
            id: id.clone(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_path: vec![norm],
            assign_category: assign_cat,
            category_id: Some(resolved.id),
            assign_project: None,
            mark_distraction: Some(is_distraction),
            ..MatchRule::default()
        });
        Some(id)
    }
}

fn collect_unique_observed_exe_paths(
    rules: &RulesConfig,
    app_path_dict: &BTreeMap<PathId, AppPathDictEntry>,
    legacy_app_paths: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut seen_pairs: Vec<(String, String)> = Vec::new();
    let mut push_one = |exe: &str, path: &str| {
        let e = exe.trim();
        let p = normalize_win_path_display(path);
        if e.is_empty()
            || p.is_empty()
            || e.eq_ignore_ascii_case("__offline__")
            || e.eq_ignore_ascii_case("__system__")
            || is_system_os_directory(&p)
            || rules
                .ignore_apps
                .iter()
                .any(|ig| ig.trim().eq_ignore_ascii_case(e))
        {
            return;
        }
        let e_low = e.to_ascii_lowercase();
        let p_key = p.to_lowercase();
        if !seen_pairs
            .iter()
            .any(|(se, sp)| se == &e_low && sp.to_lowercase() == p_key)
        {
            seen_pairs.push((e_low, p));
        }
    };
    for entry in app_path_dict.values() {
        push_one(&entry.exe, &entry.path);
    }
    for (exe, path) in legacy_app_paths {
        push_one(exe, path);
    }
    seen_pairs
}

fn pretty_exe_stem(exe_lower: &str) -> String {
    let stem = strip_exe_suffix(exe_lower).unwrap_or(exe_lower);
    match stem {
        "code" => "VS Code".into(),
        "windowsterminal" => "Windows Terminal".into(),
        "obsidian" => "Obsidian".into(),
        "figma" => "Figma".into(),
        "blender" => "Blender".into(),
        "zotero" => "Zotero".into(),
        "wechat" => "微信".into(),
        "feishu" => "飞书".into(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

/// Count how many distinct recorded applications in `app_path_dict` / `legacy_app_paths` match
/// `rule`'s `match_path` patterns (plus up to 3 friendly sample app names).
pub fn count_matched_recorded_apps_for_rule(
    rule: &MatchRule,
    rules: &RulesConfig,
    app_path_dict: &BTreeMap<PathId, AppPathDictEntry>,
    legacy_app_paths: &BTreeMap<String, String>,
) -> (usize, Vec<String>) {
    if rule.match_path.is_empty() {
        return (0, Vec::new());
    }
    let compiled: Vec<InnerPathPattern> = rule
        .match_path
        .iter()
        .filter_map(|p| InnerPathPattern::compile(p))
        .collect();
    if compiled.is_empty() {
        return (0, Vec::new());
    }
    let observed = collect_unique_observed_exe_paths(rules, app_path_dict, legacy_app_paths);
    let mut matched_exes: Vec<String> = Vec::new();
    for (exe_low, full_path) in &observed {
        if matched_exes.contains(exe_low) {
            continue;
        }
        if let Some(np) = NormalizedWinPath::parse(full_path) {
            if compiled.iter().any(|pat| pat.matches_single(&np)) {
                matched_exes.push(exe_low.clone());
            }
        }
    }
    let samples = matched_exes
        .iter()
        .take(3)
        .map(|e| pretty_exe_stem(e))
        .collect();
    (matched_exes.len(), samples)
}

pub fn count_plain_folder_rules(rules: &RulesConfig) -> usize {
    rules
        .rules
        .iter()
        .filter(|r| r.is_plain_folder_rule())
        .count()
}

pub fn count_compound_path_rules(rules: &RulesConfig) -> usize {
    rules
        .rules
        .iter()
        .filter(|r| !r.builtin && r.has_path_clause() && !r.is_plain_folder_rule())
        .count()
}

/// Discovers unconfigured software/game libraries (from observed app paths AND panel-only
/// `local_probed_dirs`) plus multi-app shared non-system parent directories (`>= 2` apps).
pub fn discover_folder_candidates(
    rules: &RulesConfig,
    app_path_dict: &BTreeMap<PathId, AppPathDictEntry>,
    legacy_app_paths: &BTreeMap<String, String>,
    local_probed_dirs: &[String],
) -> Vec<DetectedFolderCandidate> {
    let observed = collect_unique_observed_exe_paths(rules, app_path_dict, legacy_app_paths);

    let active_folder_patterns: Vec<String> = rules
        .rules
        .iter()
        .filter(|r| r.enabled && r.is_plain_folder_rule())
        .flat_map(|r| r.match_path.iter().cloned())
        .collect();

    let is_already_covered = |cand_pattern: &str, probe_dir: Option<&str>| -> bool {
        let cand_key = normalize_win_path_key(cand_pattern);
        if active_folder_patterns
            .iter()
            .any(|p| normalize_win_path_key(p) == cand_key)
        {
            return true;
        }
        let check_dir = probe_dir.unwrap_or(cand_pattern);
        if is_local_drive_win_path(check_dir) || check_dir.starts_with("\\\\") {
            let synthetic_exe = format!("{}\\__probe__.exe", check_dir.trim_end_matches('\\'));
            if active_folder_patterns
                .iter()
                .any(|p| match_path_pattern(p, &synthetic_exe))
            {
                return true;
            }
        }
        false
    };

    let mut candidates: Vec<DetectedFolderCandidate> = Vec::new();
    let mut seen_cand_keys: Vec<String> = Vec::new();

    let count_for_pattern = |pat_str: &str| -> (usize, Vec<String>) {
        let Some(compiled) = InnerPathPattern::compile(pat_str) else {
            return (0, Vec::new());
        };
        let mut exes: Vec<String> = Vec::new();
        for (exe_low, full_path) in &observed {
            if exes.contains(exe_low) {
                continue;
            }
            if let Some(np) = NormalizedWinPath::parse(full_path) {
                if compiled.matches_single(&np) {
                    exes.push(exe_low.clone());
                }
            }
        }
        let samples = exes.iter().take(3).map(|e| pretty_exe_stem(e)).collect();
        (exes.len(), samples)
    };

    // 1. Surface recognized library roots from observed app paths AND `local_probed_dirs`
    let mut library_inputs: Vec<&str> = observed.iter().map(|(_, p)| p.as_str()).collect();
    for dir in local_probed_dirs {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            library_inputs.push(trimmed);
        }
    }

    for raw_input in library_inputs {
        let opts = suggest_folder_hierarchy_for_path(raw_input);
        let Some(first) = opts.first() else {
            continue;
        };
        if !first.is_library_root {
            continue;
        }
        let key = normalize_win_path_key(&first.pattern);
        if key.is_empty() || seen_cand_keys.contains(&key) {
            continue;
        }
        if is_already_covered(&first.pattern, Some(raw_input)) {
            continue;
        }
        seen_cand_keys.push(key);
        let (cnt, samples) = count_for_pattern(&first.pattern);
        let (hint_zh, hint_en) = if first.pattern.eq_ignore_ascii_case("steamapps\\common") {
            (
                "跨盘通用 · steamapps\\common".to_string(),
                "All drives · steamapps\\common".to_string(),
            )
        } else {
            (first.pattern.clone(), first.pattern.clone())
        };
        candidates.push(DetectedFolderCandidate {
            pattern: first.pattern.clone(),
            title_zh: first.label_zh.clone(),
            title_en: first.label_en.clone(),
            path_hint_zh: hint_zh,
            path_hint_en: hint_en,
            recommended_category_id: first.recommended_category_id.clone(),
            is_library_root: true,
            is_game_library: first.is_game_library,
            matched_app_count: cnt,
            sample_apps: samples,
        });
    }

    // 2. Aggregate shared non-system parent directories covering `>= 2` distinct recorded apps
    let mut parent_map: BTreeMap<String, (String, usize, Vec<String>)> = BTreeMap::new();
    for (exe_low, full_path) in &observed {
        let opts = suggest_folder_hierarchy_for_path(full_path);
        if opts.first().is_some_and(|o| o.is_library_root) {
            continue;
        }
        for (depth, opt) in opts.iter().enumerate() {
            let key = normalize_win_path_key(&opt.pattern);
            if key.is_empty() {
                continue;
            }
            let entry = parent_map
                .entry(key)
                .or_insert_with(|| (opt.pattern.clone(), depth, Vec::new()));
            if !entry.2.contains(exe_low) {
                entry.2.push(exe_low.clone());
            }
        }
    }

    let multi_parents: Vec<(String, String, usize, Vec<String>)> = parent_map
        .into_iter()
        .filter(|(_, (_, _, exes))| exes.len() >= 2)
        .map(|(k, (pat, depth, exes))| (k, pat, depth, exes))
        .collect();

    for (key, pat, _depth, exes) in &multi_parents {
        if seen_cand_keys.contains(key) || is_already_covered(pat, Some(pat)) {
            continue;
        }
        let prefix_slash = format!("{key}\\");
        let has_tighter_equal_child = multi_parents
            .iter()
            .any(|(ok, _, _, oexes)| ok.starts_with(&prefix_slash) && oexes.len() == exes.len());
        if has_tighter_equal_child {
            continue;
        }
        seen_cand_keys.push(key.clone());
        let leaf = pat.rsplit('\\').find(|s| !s.is_empty()).unwrap_or(pat);
        let samples = exes.iter().take(3).map(|e| pretty_exe_stem(e)).collect();
        candidates.push(DetectedFolderCandidate {
            pattern: pat.clone(),
            title_zh: format!("{leaf} 公共目录"),
            title_en: format!("{leaf} Shared Folder"),
            path_hint_zh: pat.clone(),
            path_hint_en: pat.clone(),
            recommended_category_id: None,
            is_library_root: false,
            is_game_library: false,
            matched_app_count: exes.len(),
            sample_apps: samples,
        });
    }

    // 3. Surface any explicit non-system generic directories passed in `local_probed_dirs`
    for raw_dir in local_probed_dirs {
        let norm = normalize_win_path_display(raw_dir);
        if norm.is_empty() || is_system_os_directory(&norm) {
            continue;
        }
        let opts = suggest_folder_hierarchy_for_path(&norm);
        if opts.first().is_some_and(|o| o.is_library_root) {
            continue;
        }
        let key = normalize_win_path_key(&norm);
        if key.is_empty() || seen_cand_keys.contains(&key) || is_already_covered(&norm, Some(&norm))
        {
            continue;
        }
        seen_cand_keys.push(key);
        let (cnt, samples) = count_for_pattern(&norm);
        let leaf = norm.rsplit('\\').find(|s| !s.is_empty()).unwrap_or(&norm);
        candidates.push(DetectedFolderCandidate {
            pattern: norm.clone(),
            title_zh: format!("{leaf} 公共目录"),
            title_en: format!("{leaf} Shared Folder"),
            path_hint_zh: norm.clone(),
            path_hint_en: norm,
            recommended_category_id: None,
            is_library_root: false,
            is_game_library: false,
            matched_app_count: cnt,
            sample_apps: samples,
        });
    }

    candidates.sort_by(|a, b| {
        let a_steam = a.pattern.eq_ignore_ascii_case("steamapps\\common");
        let b_steam = b.pattern.eq_ignore_ascii_case("steamapps\\common");
        b_steam
            .cmp(&a_steam)
            .then_with(|| b.is_game_library.cmp(&a.is_game_library))
            .then_with(|| b.is_library_root.cmp(&a.is_library_root))
            .then_with(|| b.matched_app_count.cmp(&a.matched_app_count))
            .then_with(|| a.pattern.cmp(&b.pattern))
    });
    candidates
}

// ============================================================================
// Unified `RuleSelector` Editor Lexer & Formatter (`dir:` / `path:` / `@browser`)
// ============================================================================

#[inline]
fn is_path_prefix_ci(prefix_before_quote: &str) -> bool {
    let p = prefix_before_quote
        .strip_prefix('!')
        .unwrap_or(prefix_before_quote);
    p.eq_ignore_ascii_case("dir:")
        || p.eq_ignore_ascii_case("path:")
        || p.eq_ignore_ascii_case("folder:")
}

#[inline]
fn looks_like_bare_win_path(s: &str) -> bool {
    let t = s.trim();
    if strip_regex_prefix(t).is_some() {
        return false;
    }
    let b = t.as_bytes();
    if b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/')
    {
        return true;
    }
    t.starts_with("\\\\")
}

/// Tokenize inline selector syntax on whitespace while treating `\` literally inside quoted
/// Windows paths (`dir:"..."`, `path:"..."`, `"C:\..."`, `"\\nas\Share\..."`), preventing
/// trailing `\"` from swallowing subsequent tokens and preserving UNC `\\` prefixes.
pub fn split_selector_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut literal_backslash_quotes = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if literal_backslash_quotes {
                cur.push(ch);
                if ch == '"' {
                    in_quotes = false;
                    literal_backslash_quotes = false;
                }
            } else {
                cur.push(ch);
                if ch == '\\' {
                    if let Some(next_ch) = chars.next() {
                        cur.push(next_ch);
                    }
                } else if ch == '"' {
                    in_quotes = false;
                }
            }
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            if ch == '"' {
                in_quotes = true;
                let rest_preview: String = chars.clone().take(4).collect();
                let bare_prefix = cur.strip_prefix('!').unwrap_or(cur.as_str());
                literal_backslash_quotes = is_path_prefix_ci(&cur)
                    || (bare_prefix.is_empty() && looks_like_bare_win_path(&rest_preview));
            }
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn unquote_selector_value(raw: &str, literal_backslash: bool) -> String {
    let t = raw.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        if literal_backslash {
            return inner.to_string();
        }
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        t.to_string()
    }
}

fn quote_non_path_if_needed(val: &str) -> String {
    if val.chars().any(char::is_whitespace) || val.contains('"') {
        format!("\"{}\"", val.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        val.to_string()
    }
}

fn quote_path_literal_if_needed(val: &str) -> String {
    // Strip trailing `\` (except drive root `C:\`) so formatted tokens never end in `\"`.
    let clean = if strip_regex_prefix(val).is_some() {
        val.trim().to_string()
    } else {
        normalize_win_path_display(val)
    };
    if clean.chars().any(char::is_whitespace) {
        format!("\"{clean}\"")
    } else {
        clean
    }
}

#[inline]
fn has_explicit_selector_prefix(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    lower.starts_with("app:")
        || lower.starts_with("dom:")
        || lower.starts_with("domain:")
        || lower.starts_with("title:")
        || lower.starts_with("dir:")
        || lower.starts_with("path:")
        || lower.starts_with("folder:")
}

#[inline]
fn is_structured_selector_token(tok: &str) -> bool {
    if has_explicit_selector_prefix(tok) {
        return true;
    }
    let unq = unquote_selector_value(tok, looks_like_bare_win_path(tok.trim_matches('"')));
    let unq_trim = unq.trim();
    if looks_like_bare_win_path(unq_trim) || unq_trim.eq_ignore_ascii_case("@browser") {
        return true;
    }
    let lower = unq_trim.to_ascii_lowercase();
    if strip_regex_prefix(unq_trim).is_some() {
        return false;
    }
    lower.ends_with(".exe") || (!unq_trim.chars().any(char::is_whitespace) && unq_trim.contains('.'))
}

impl RuleSelector {
    /// Parse unified inline selector syntax (`app:`, `dom:`, `title:`, `dir:`, `path:`, `!`,
    /// `@browser`, bare paths `D:\Work` / `\\nas\Share`, bare `.exe`, bare domains, and mixed
    /// tokens like `dir:"D:\Work" python.exe` or `app:@browser 中国知网`).
    pub fn parse_editor_text(raw: &str, is_en: bool) -> Result<Self, String> {
        let mut out = Self::default();
        let tokens = split_selector_tokens(raw);
        let mut main_tokens: Vec<&str> = Vec::new();
        let mut ex_tokens: Vec<&str> = Vec::new();

        for tok in &tokens {
            if let Some(ex) = tok.strip_prefix('!') {
                if !ex.is_empty() {
                    ex_tokens.push(ex);
                }
            } else {
                main_tokens.push(tok.as_str());
            }
        }

        if main_tokens.is_empty() {
            return Err(if is_en {
                "Enter a primary match pattern before !exclusion clauses".to_string()
            } else {
                "请先输入主匹配条件，再附加 !排除项".to_string()
            });
        }

        let route_one = |tok: &str,
                         apps: &mut Vec<String>,
                         doms: &mut Vec<String>,
                         titles: &mut Vec<String>,
                         paths: &mut Vec<String>|
         -> Result<(), String> {
            let lower = tok.to_ascii_lowercase();
            let (bucket, val) = if lower.starts_with("app:") {
                (0u8, unquote_selector_value(&tok[4..], false))
            } else if lower.starts_with("dom:") {
                (1u8, unquote_selector_value(&tok[4..], false))
            } else if lower.starts_with("domain:") {
                (1u8, unquote_selector_value(&tok[7..], false))
            } else if lower.starts_with("title:") {
                (2u8, unquote_selector_value(&tok[6..], false))
            } else if lower.starts_with("dir:") {
                (3u8, unquote_selector_value(&tok[4..], true))
            } else if lower.starts_with("path:") {
                (3u8, unquote_selector_value(&tok[5..], true))
            } else if lower.starts_with("folder:") {
                (3u8, unquote_selector_value(&tok[7..], true))
            } else {
                let is_bare_quoted_path =
                    tok.starts_with('"') && looks_like_bare_win_path(tok.trim_matches('"'));
                let unq = unquote_selector_value(tok, is_bare_quoted_path);
                let unq_trim = unq.trim();
                let unq_lower = unq_trim.to_ascii_lowercase();
                if strip_regex_prefix(unq_trim).is_some() {
                    (2u8, unq)
                } else if looks_like_bare_win_path(unq_trim) {
                    // Bare rooted / UNC paths route to `match_path` ahead of `.exe` and `.`!
                    (3u8, unq)
                } else if unq_trim.eq_ignore_ascii_case("@browser") || unq_lower.ends_with(".exe") {
                    (0u8, unq)
                } else if !unq_trim.chars().any(char::is_whitespace) && unq_trim.contains('.') {
                    (1u8, unq)
                } else {
                    (2u8, unq)
                }
            };

            let val = if bucket == 3 && strip_regex_prefix(&val).is_none() {
                normalize_win_path_display(&val)
            } else {
                val.trim().to_string()
            };
            if val.is_empty() {
                return Err(if is_en {
                    format!("Empty rule clause: {tok}")
                } else {
                    format!("规则条件为空：{tok}")
                });
            }
            validate_rule_pattern(&val).map_err(|e| {
                if is_en {
                    format!("Invalid regex syntax: {e}")
                } else {
                    format!("正则语法无效：{e}")
                }
            })?;
            if bucket == 3 && strip_regex_prefix(&val).is_none() {
                if InnerPathPattern::compile(&val).is_none() {
                    return Err(if is_en {
                        format!("Invalid folder/path pattern: {val}")
                    } else {
                        format!("目录或路径格式无效：{val}")
                    });
                }
            }
            match bucket {
                0 => apps.push(val),
                1 => doms.push(val),
                2 => titles.push(val),
                _ => paths.push(val),
            }
            Ok(())
        };

        let any_structured = main_tokens
            .iter()
            .any(|t| has_explicit_selector_prefix(t) || looks_like_bare_win_path(t.trim_matches('"')));

        if main_tokens.len() == 1 {
            route_one(
                main_tokens[0],
                &mut out.match_app,
                &mut out.match_domain,
                &mut out.match_title_contains,
                &mut out.match_path,
            )?;
        } else if any_structured {
            // Route structured tokens individually while coalescing adjacent bare title words!
            let mut bare_phrase: Vec<&str> = Vec::new();
            for tok in main_tokens {
                if is_structured_selector_token(tok) {
                    if !bare_phrase.is_empty() {
                        let joined = bare_phrase.join(" ");
                        bare_phrase.clear();
                        route_one(
                            &format!("title:\"{}\"", joined.replace('\\', "\\\\").replace('"', "\\\"")),
                            &mut out.match_app,
                            &mut out.match_domain,
                            &mut out.match_title_contains,
                            &mut out.match_path,
                        )?;
                    }
                    route_one(
                        tok,
                        &mut out.match_app,
                        &mut out.match_domain,
                        &mut out.match_title_contains,
                        &mut out.match_path,
                    )?;
                } else {
                    bare_phrase.push(tok);
                }
            }
            if !bare_phrase.is_empty() {
                let joined = bare_phrase.join(" ");
                route_one(
                    &format!("title:\"{}\"", joined.replace('\\', "\\\\").replace('"', "\\\"")),
                    &mut out.match_app,
                    &mut out.match_domain,
                    &mut out.match_title_contains,
                    &mut out.match_path,
                )?;
            }
        } else {
            let joined = main_tokens.join(" ");
            route_one(
                joined.trim(),
                &mut out.match_app,
                &mut out.match_domain,
                &mut out.match_title_contains,
                &mut out.match_path,
            )?;
        }

        for ex in ex_tokens {
            route_one(
                ex,
                &mut out.exclude_app,
                &mut out.exclude_domain,
                &mut out.exclude_title_contains,
                &mut out.exclude_path,
            )?;
        }

        Ok(out)
    }

    /// Format this selector back into canonical round-trippable inline editor text
    /// (preserving literal `\` in `dir:"..."` without double-backslash escaping).
    pub fn format_editor_text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let positive_count = self.match_domain.len()
            + self.match_title_contains.len()
            + self.match_app.len()
            + self.match_path.len();
        let has_exclusions = self.as_selector_ref().has_any_exclusion();
        let multi = positive_count > 1;

        let fmt_app = |a: &str, force_prefix: bool| -> String {
            let t = a.trim();
            let has_ws = t.chars().any(char::is_whitespace);
            let q = quote_non_path_if_needed(t);
            if force_prefix
                || strip_regex_prefix(t).is_some()
                || (!t.to_ascii_lowercase().ends_with(".exe")
                    && !t.eq_ignore_ascii_case("@browser"))
                || t.eq_ignore_ascii_case("@browser")
                || has_ws
            {
                format!("app:{q}")
            } else {
                q
            }
        };
        let fmt_dom = |d: &str, force_prefix: bool| -> String {
            let t = d.trim();
            let has_ws = t.chars().any(char::is_whitespace);
            let q = quote_non_path_if_needed(t);
            if force_prefix || strip_regex_prefix(t).is_some() || !t.contains('.') || has_ws {
                format!("dom:{q}")
            } else {
                q
            }
        };
        let fmt_title = |title: &str, force_prefix: bool, quote_ws: bool| -> String {
            let t = title.trim();
            let lower = t.to_ascii_lowercase();
            let has_ws = t.chars().any(char::is_whitespace);
            let looks_like_other = strip_regex_prefix(t).is_none()
                && (lower.ends_with(".exe")
                    || t.eq_ignore_ascii_case("@browser")
                    || looks_like_bare_win_path(t)
                    || (!has_ws && t.contains('.')));
            let ambiguous_prefix = t.starts_with('!') || has_explicit_selector_prefix(t);
            let body = if quote_ws || t.contains('"') || ambiguous_prefix {
                quote_non_path_if_needed(t)
            } else {
                t.to_string()
            };
            if force_prefix || looks_like_other || ambiguous_prefix {
                format!("title:{body}")
            } else {
                body
            }
        };
        let fmt_path = |p: &str| -> String {
            let q = quote_path_literal_if_needed(p);
            let looks_file = strip_regex_prefix(p).is_none()
                && NormalizedWinPath::parse(p)
                    .and_then(|np| np.components.last().cloned())
                    .is_some_and(|last| component_has_exe_ext(&last));
            if looks_file {
                format!("path:{q}")
            } else {
                format!("dir:{q}")
            }
        };

        for d in &self.match_domain {
            parts.push(fmt_dom(d, multi));
        }
        for p in &self.match_path {
            parts.push(fmt_path(p));
        }
        for t in &self.match_title_contains {
            parts.push(fmt_title(t, multi, multi || has_exclusions));
        }
        for a in &self.match_app {
            parts.push(fmt_app(a, multi));
        }
        for a in &self.exclude_app {
            parts.push(format!("!{}", fmt_app(a, true)));
        }
        for p in &self.exclude_path {
            parts.push(format!("!{}", fmt_path(p)));
        }
        for d in &self.exclude_domain {
            parts.push(format!("!{}", fmt_dom(d, true)));
        }
        for t in &self.exclude_title_contains {
            parts.push(format!("!{}", fmt_title(t, false, true)));
        }
        parts.join(" ")
    }
}

/// One-click quick-assign from Today's `应用与活动` list:
/// Creates or updates a priority-`1100` custom rule matching ONLY `domain` (when `Some`) or
/// ONLY `app_exe` (when `None`), strictly guarding both ID and pattern lookups with
/// `is_plain_domain_rule` / `is_plain_app_rule` so scoped directory/title/exclusion rules
/// are NEVER overwritten.
pub fn quick_assign_app_category(
    rules: &mut RulesConfig,
    app_exe: &str,
    domain: Option<&str>,
    target_cat: Category,
    target_cat_id: Option<&str>,
) {
    ensure_builtin_categories(rules);
    let resolved = resolve_category(rules, target_cat, target_cat_id);
    let assign_cat = Category::from_builtin_id(&resolved.id).unwrap_or(target_cat);
    let is_distraction = resolved.focus_role == FocusRole::Distraction;

    if let Some(dom_raw) = domain.map(str::trim).filter(|s| !s.is_empty()) {
        let norm_dom = normalize_domain(dom_raw);
        let slug = slugify_ascii(&norm_dom);
        let base_id = if slug.is_empty() {
            format!("user-quick-dom-{}", fnv1a_32_hex(&norm_dom))
        } else {
            format!("user-quick-dom-{slug}")
        };
        if let Some(idx) = rules.rules.iter().position(|r| {
            (r.id == base_id && r.is_plain_domain_rule(&norm_dom))
                || r.is_plain_domain_rule(&norm_dom)
        }) {
            let keep_id = rules.rules[idx].id.clone();
            rules.rules[idx] = MatchRule {
                id: keep_id,
                priority: 1100,
                enabled: true,
                builtin: false,
                match_domain: vec![norm_dom],
                assign_category: assign_cat,
                category_id: Some(resolved.id),
                mark_distraction: Some(is_distraction),
                ..MatchRule::default()
            };
        } else {
            let mut rule_id = base_id.clone();
            let mut suffix = 2u32;
            while rules.rules.iter().any(|r| r.id == rule_id) {
                rule_id = format!("{base_id}-{suffix}");
                suffix += 1;
            }
            rules.rules.push(MatchRule {
                id: rule_id,
                priority: 1100,
                enabled: true,
                builtin: false,
                match_domain: vec![norm_dom],
                assign_category: assign_cat,
                category_id: Some(resolved.id),
                mark_distraction: Some(is_distraction),
                ..MatchRule::default()
            });
        }
        return;
    }

    let exe = app_exe.trim();
    if exe.is_empty() {
        return;
    }
    let slug = slugify_ascii(&exe.to_ascii_lowercase());
    let base_id = if slug.is_empty() {
        format!("user-quick-app-{}", fnv1a_32_hex(&exe.to_ascii_lowercase()))
    } else {
        format!("user-quick-app-{slug}")
    };
    if let Some(idx) = rules
        .rules
        .iter()
        .position(|r| (r.id == base_id && r.is_plain_app_rule(exe)) || r.is_plain_app_rule(exe))
    {
        let keep_id = rules.rules[idx].id.clone();
        rules.rules[idx] = MatchRule {
            id: keep_id,
            priority: 1100,
            enabled: true,
            builtin: false,
            match_app: vec![exe.to_string()],
            assign_category: assign_cat,
            category_id: Some(resolved.id),
            mark_distraction: Some(is_distraction),
            ..MatchRule::default()
        };
    } else {
        let mut rule_id = base_id.clone();
        let mut suffix = 2u32;
        while rules.rules.iter().any(|r| r.id == rule_id) {
            rule_id = format!("{base_id}-{suffix}");
            suffix += 1;
        }
        rules.rules.push(MatchRule {
            id: rule_id,
            priority: 1100,
            enabled: true,
            builtin: false,
            match_app: vec![exe.to_string()],
            assign_category: assign_cat,
            category_id: Some(resolved.id),
            mark_distraction: Some(is_distraction),
            ..MatchRule::default()
        });
    }
}

#[inline]
fn effective_rule_distraction_role(
    rule: &MatchRule,
    modified_builtin: bool,
    cat_focus_role: FocusRole,
) -> bool {
    let role_is_distraction = cat_focus_role == FocusRole::Distraction;
    if !rule.builtin || modified_builtin {
        return rule.mark_distraction.unwrap_or(role_is_distraction);
    }
    // For unmodified built-ins, honor explicit exception flags that intentionally differ from
    // the built-in category's factory role (e.g. Bilibili video = MediaMeeting + distraction,
    // Email = CommsChat + non-distraction), otherwise defer to the live `CategoryDef.focus_role`.
    if let Some(explicit) = rule.mark_distraction {
        let factory_cat_default = rule.assign_category.is_default_distraction();
        if explicit != factory_cat_default {
            return explicit;
        }
    }
    role_is_distraction
}

fn builtin_rule(
    id: &str,
    priority: i32,
    match_app: &[&str],
    match_domain: &[&str],
    match_title_contains: &[&str],
    assign_category: Category,
    mark_distraction: Option<bool>,
) -> MatchRule {
    MatchRule {
        id: id.to_string(),
        priority,
        enabled: true,
        builtin: true,
        match_app: match_app.iter().map(|s| (*s).to_string()).collect(),
        match_domain: match_domain.iter().map(|s| (*s).to_string()).collect(),
        match_title_contains: match_title_contains
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        match_path: Vec::new(),
        exclude_app: Vec::new(),
        exclude_domain: Vec::new(),
        exclude_title_contains: Vec::new(),
        exclude_path: Vec::new(),
        assign_category,
        category_id: Some(assign_category.builtin_id().to_string()),
        assign_project: None,
        mark_distraction,
    }
}

fn rules_semantically_equal(a: &MatchRule, b: &MatchRule) -> bool {
    fn norm_cid(r: &MatchRule) -> &str {
        r.category_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| r.assign_category.builtin_id())
    }
    fn norm_dist(r: &MatchRule) -> bool {
        r.mark_distraction
            .unwrap_or_else(|| r.assign_category.is_default_distraction())
    }
    a.enabled == b.enabled
        && a.assign_category == b.assign_category
        && norm_cid(a).eq_ignore_ascii_case(norm_cid(b))
        && a.assign_project == b.assign_project
        && norm_dist(a) == norm_dist(b)
        && a.match_app == b.match_app
        && a.match_domain == b.match_domain
        && a.match_title_contains == b.match_title_contains
        && a.match_path == b.match_path
        && a.exclude_app == b.exclude_app
        && a.exclude_domain == b.exclude_domain
        && a.exclude_title_contains == b.exclude_title_contains
        && a.exclude_path == b.exclude_path
}

fn legacy_title_builtin_rules() -> Vec<MatchRule> {
    vec![
        builtin_rule(
            "builtin-title-github",
            155,
            &[],
            &[],
            &["GitHub", "GitLab"],
            Category::Engineering,
            Some(false),
        ),
        builtin_rule(
            "builtin-title-dev-docs",
            150,
            &[],
            &[],
            &["Docs.rs", "MDN Web Docs", "Microsoft Learn", "Stack Overflow"],
            Category::ResearchWeb,
            Some(false),
        ),
        builtin_rule(
            "builtin-title-ai-assistants",
            150,
            &[],
            &[],
            &["ChatGPT", "Claude", "Gemini"],
            Category::ResearchWeb,
            Some(false),
        ),
        builtin_rule(
            "builtin-title-video",
            155,
            &[],
            &[],
            &["哔哩哔哩", "Bilibili", "YouTube"],
            Category::MediaMeeting,
            Some(true),
        ),
        builtin_rule(
            "builtin-title-zhihu",
            150,
            &[],
            &[],
            &["知乎"],
            Category::ResearchWeb,
            Some(true),
        ),
    ]
}

fn all_known_factory_builtins() -> &'static HashMap<String, MatchRule> {
    static CACHE: OnceLock<HashMap<String, MatchRule>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let mut map = HashMap::with_capacity(40);
        for r in default_builtin_rules()
            .into_iter()
            .chain(legacy_title_builtin_rules())
        {
            map.insert(r.id.clone(), r);
        }
        map
    })
}

fn factory_builtin_by_id(rule_id: &str) -> Option<MatchRule> {
    all_known_factory_builtins().get(rule_id).cloned()
}

/// Curated factory built-in rules covering Windows IDEs, terminals, browsers, design/writing,
/// documentation, AI assistants, communication, meetings, and entertainment/media.
///
/// Domain rules automatically match both extracted hostnames (`seg.dom`) and title-inferred
/// domains when Browser UIA is disabled, avoiding duplicate conflicting title rules.
pub fn default_builtin_rules() -> Vec<MatchRule> {
    vec![
        // --- Engineering: Editors & IDEs ---
        builtin_rule(
            "builtin-vscode",
            120,
            &[
                "Code.exe",
                "Code - Insiders.exe",
                "VSCodium.exe",
                "VS Code",
            ],
            &[],
            &[],
            Category::Engineering,
            Some(false),
        ),
        builtin_rule(
            "builtin-ai-editors",
            120,
            &[
                "Cursor.exe",
                "Windsurf.exe",
                "Zed.exe",
                "Trae.exe",
                "Antigravity.exe",
            ],
            &[],
            &[],
            Category::Engineering,
            Some(false),
        ),
        builtin_rule(
            "builtin-jetbrains",
            120,
            &[
                "idea64.exe",
                "rustrover64.exe",
                "clion64.exe",
                "pycharm64.exe",
                "webstorm64.exe",
                "goland64.exe",
                "rider64.exe",
                "datagrip64.exe",
                "fleet.exe",
            ],
            &[],
            &[],
            Category::Engineering,
            Some(false),
        ),
        builtin_rule(
            "builtin-visual-studio",
            120,
            &["devenv.exe", "Visual Studio"],
            &[],
            &[],
            Category::Engineering,
            Some(false),
        ),
        builtin_rule(
            "builtin-terminals",
            115,
            &[
                "WindowsTerminal.exe",
                "pwsh.exe",
                "powershell.exe",
                "cmd.exe",
                "alacritty.exe",
                "wezterm-gui.exe",
                "warp.exe",
                "mintty.exe",
                "Windows Terminal",
            ],
            &[],
            &[],
            Category::Engineering,
            Some(false),
        ),
        builtin_rule(
            "builtin-dev-tools",
            110,
            &[
                "sublime_text.exe",
                "notepad++.exe",
                "GitHubDesktop.exe",
                "Postman.exe",
                "Insomnia.exe",
                "DBeaver.exe",
                "Docker Desktop.exe",
            ],
            &[],
            &[],
            Category::Engineering,
            Some(false),
        ),
        // --- Engineering Web: Code Forges & Localhost ---
        builtin_rule(
            "builtin-web-code-forges",
            165,
            &[],
            &[
                "github.com",
                "gitlab.com",
                "bitbucket.org",
                "linear.app",
                "localhost",
                "127.0.0.1",
            ],
            &[],
            Category::Engineering,
            Some(false),
        ),
        // --- Design & Writing ---
        builtin_rule(
            "builtin-figma",
            125,
            &["Figma.exe", "Figma"],
            &[],
            &[],
            Category::DesignWriting,
            Some(false),
        ),
        builtin_rule(
            "builtin-web-design",
            165,
            &[],
            &["figma.com", "excalidraw.com", "miro.com", "canva.com"],
            &[],
            Category::DesignWriting,
            Some(false),
        ),
        builtin_rule(
            "builtin-obsidian-notion",
            125,
            &[
                "Obsidian.exe",
                "Notion.exe",
                "Typora.exe",
                "Logseq.exe",
                "Obsidian",
                "Notion",
            ],
            &[],
            &[],
            Category::DesignWriting,
            Some(false),
        ),
        builtin_rule(
            "builtin-web-notion",
            165,
            &[],
            &["notion.so", "notion.site", "yuque.com", "docs.google.com"],
            &[],
            Category::DesignWriting,
            Some(false),
        ),
        builtin_rule(
            "builtin-office",
            110,
            &[
                "WINWORD.EXE",
                "POWERPNT.EXE",
                "EXCEL.EXE",
                "wps.exe",
                "Photoshop.exe",
                "Illustrator.exe",
                "Blender.exe",
            ],
            &[],
            &[],
            Category::DesignWriting,
            Some(false),
        ),
        // --- Research, Documentation & AI Assistants ---
        builtin_rule(
            "builtin-web-dev-docs",
            170,
            &[],
            &[
                "docs.rs",
                "doc.rust-lang.org",
                "crates.io",
                "developer.mozilla.org",
                "learn.microsoft.com",
                "stackoverflow.com",
                "cppreference.com",
                "arxiv.org",
                "wikipedia.org",
            ],
            &[],
            Category::ResearchWeb,
            Some(false),
        ),
        builtin_rule(
            "builtin-web-ai-assistants",
            170,
            &[],
            &[
                "chatgpt.com",
                "chat.openai.com",
                "claude.ai",
                "gemini.google.com",
                "perplexity.ai",
                "deepseek.com",
            ],
            &[],
            Category::ResearchWeb,
            Some(false),
        ),
        builtin_rule(
            "builtin-ai-desktop-apps",
            135,
            &[
                "gemini.exe",
                "claude.exe",
                "chatgpt.exe",
                "Gemini",
                "Claude",
                "ChatGPT",
            ],
            &[],
            &[],
            Category::ResearchWeb,
            Some(false),
        ),
        // --- Communication & Chat (Distraction-marked by default) ---
        builtin_rule(
            "builtin-wechat",
            140,
            &["WeChat.exe", "Weixin.exe", "WeChat", "微信"],
            &[],
            &[],
            Category::CommsChat,
            Some(true),
        ),
        builtin_rule(
            "builtin-feishu-dingtalk",
            140,
            &[
                "Feishu.exe",
                "Lark.exe",
                "DingTalk.exe",
                "Feishu",
                "飞书",
                "钉钉",
            ],
            &[],
            &[],
            Category::CommsChat,
            Some(true),
        ),
        builtin_rule(
            "builtin-slack-discord",
            140,
            &[
                "Slack.exe",
                "Discord.exe",
                "Telegram.exe",
                "QQ.exe",
                "TIM.exe",
                "Slack",
                "Discord",
            ],
            &[],
            &[],
            Category::CommsChat,
            Some(true),
        ),
        builtin_rule(
            "builtin-web-chat",
            165,
            &[],
            &["slack.com", "discord.com", "web.telegram.org"],
            &[],
            Category::CommsChat,
            Some(true),
        ),
        builtin_rule(
            "builtin-email",
            130,
            &["OUTLOOK.EXE", "olk.exe", "thunderbird.exe"],
            &[],
            &[],
            Category::CommsChat,
            Some(false),
        ),
        // --- Meetings (Non-distraction scheduled collaboration) ---
        builtin_rule(
            "builtin-meetings",
            150,
            &[
                "wemeetapp.exe",
                "Zoom.exe",
                "ms-teams.exe",
                "Teams.exe",
                "Tencent Meeting",
                "腾讯会议",
                "Zoom",
            ],
            &[],
            &[],
            Category::MediaMeeting,
            Some(false),
        ),
        builtin_rule(
            "builtin-web-meetings",
            175,
            &[],
            &[
                "meet.google.com",
                "zoom.us",
                "meeting.tencent.com",
                "vc.feishu.cn",
            ],
            &[],
            Category::MediaMeeting,
            Some(false),
        ),
        // --- Video, Streaming & Social Feeds ---
        builtin_rule(
            "builtin-web-video",
            170,
            &[],
            &[
                "bilibili.com",
                "youtube.com",
                "youtu.be",
                "twitch.tv",
                "netflix.com",
            ],
            &[],
            Category::MediaMeeting,
            Some(true),
        ),
        builtin_rule(
            "builtin-web-social-feeds",
            165,
            &[],
            &[
                "zhihu.com",
                "x.com",
                "twitter.com",
                "reddit.com",
                "weibo.com",
                "xiaohongshu.com",
            ],
            &[],
            Category::ResearchWeb,
            Some(true),
        ),
        builtin_rule(
            "builtin-media-players",
            120,
            &[
                "PotPlayerMini64.exe",
                "vlc.exe",
                "mpv.exe",
                "Spotify.exe",
                "cloudmusic.exe",
                "QQMusic.exe",
            ],
            &[],
            &[],
            Category::MediaMeeting,
            Some(false),
        ),
        // --- Generic Browsers Fallback (lower priority than domain/title rules) ---
        builtin_rule(
            "builtin-browsers-fallback",
            50,
            &[
                "msedge.exe",
                "chrome.exe",
                "firefox.exe",
                "brave.exe",
                "arc.exe",
                "vivaldi.exe",
                "opera.exe",
                "zen.exe",
                "Edge",
                "Chrome",
                "Firefox",
                "Brave",
                "Arc",
            ],
            &[],
            &[],
            Category::ResearchWeb,
            Some(false),
        ),
    ]
}

/// Complete default `RulesConfig` populated with built-in categories, Windows rules, and shell ignore list.
pub fn default_rules_config() -> RulesConfig {
    RulesConfig {
        v: 1,
        categories: default_categories(),
        rules: default_builtin_rules(),
        focus_groups: Vec::new(),
        projects: Vec::new(),
        project_aliases: BTreeMap::new(),
        ignore_apps: vec![
            "LockApp.exe".into(),
            "SearchHost.exe".into(),
            "ShellExperienceHost.exe".into(),
            "StartMenuExperienceHost.exe".into(),
            "ScreenClippingHost.exe".into(),
            "daydial.exe".into(),
            "trace.exe".into(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(app: &str, name: &str, title: &str, proj: Option<&str>, dom: Option<&str>) -> ActivitySegment {
        ActivitySegment {
            v: 1,
            s: 1000,
            e: 1600,
            app: app.into(),
            name: name.into(),
            title: title.into(),
            proj: proj.map(Into::into),
            dom: dom.map(Into::into),
            src: None,
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        }
    }

    #[test]
    fn wildcard_matching_is_case_insensitive_and_exact() {
        assert!(wildcard_match_ci("*.github.com", "docs.GITHUB.com"));
        assert!(wildcard_match_ci("*code*.exe", "VSCode.exe"));
        assert!(!wildcard_match_ci("*.github.com", "github.com"));
        assert!(wildcard_match_ci("a?c", "AbC"));
        assert!(!wildcard_match_ci("a?c", "ac"));
        assert!(wildcard_match_ci("*架构*", "Q4-架构设计评审"));
    }

    #[test]
    fn domain_matching_handles_subdomains_and_wildcards() {
        assert!(match_domain_pattern("github.com", "github.com"));
        assert!(match_domain_pattern("github.com", "www.github.com"));
        assert!(match_domain_pattern("github.com", "gist.github.com"));
        assert!(!match_domain_pattern("github.com", "evilgithub.com"));
        assert!(match_domain_pattern("*.github.com", "docs.github.com"));
        assert!(!match_domain_pattern("*.github.com", "github.com"));
    }

    #[test]
    fn builtin_rules_classify_major_windows_apps_and_sites() {
        let engine = RuleEngine::with_builtins();

        let code = engine.classify(&seg("Code.exe", "VS Code", "main.rs - trace", Some("trace"), None));
        assert_eq!(code.category, Category::Engineering);
        assert!(!code.is_distraction);

        let term = engine.classify(&seg("WindowsTerminal.exe", "Windows Terminal", "cargo test", None, None));
        assert_eq!(term.category, Category::Engineering);

        let figma = engine.classify(&seg("Figma.exe", "Figma", "Trace UI v2", Some("design"), None));
        assert_eq!(figma.category, Category::DesignWriting);

        let docs = engine.classify(&seg("msedge.exe", "Edge", "chrono - Docs.rs", None, Some("docs.rs")));
        assert_eq!(docs.category, Category::ResearchWeb);
        assert!(!docs.is_distraction);

        let gh = engine.classify(&seg("chrome.exe", "Chrome", "Pull Request #1", None, Some("github.com")));
        assert_eq!(gh.category, Category::Engineering);

        let wechat = engine.classify(&seg("WeChat.exe", "WeChat", "微信", None, None));
        assert_eq!(wechat.category, Category::CommsChat);
        assert!(wechat.is_distraction);

        let meeting = engine.classify(&seg("wemeetapp.exe", "Tencent Meeting", "周会", None, None));
        assert_eq!(meeting.category, Category::MediaMeeting);
        assert!(!meeting.is_distraction);

        let bili = engine.classify(&seg("msedge.exe", "Edge", "RustConf - 哔哩哔哩", None, Some("bilibili.com")));
        assert_eq!(bili.category, Category::MediaMeeting);
        assert!(bili.is_distraction);

        let claude = engine.classify(&seg("Arc.exe", "Arc", "Architecture - Claude", None, Some("claude.ai")));
        assert_eq!(claude.category, Category::ResearchWeb);
        assert!(!claude.is_distraction);
    }

    #[test]
    fn user_rule_priority_and_project_aliases_work() {
        let mut cfg = default_rules_config();
        cfg.project_aliases.insert(
            "time-trace".into(),
            vec!["daydial-core".into(), "daydial-ui".into()],
        );
        cfg.rules.push(MatchRule {
            id: "user-bili-study".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["msedge.exe".into()],
            match_domain: vec!["bilibili.com".into()],
            match_title_contains: vec!["RustConf".into()],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::ResearchWeb,
            category_id: Some("research_web".into()),
            assign_project: Some("daydial-core".into()),
            mark_distraction: Some(false),
        });

        let engine = RuleEngine::from_config(cfg);
        let c = engine.classify(&seg(
            "msedge.exe",
            "Edge",
            "RustConf 2026 Direct2D - 哔哩哔哩",
            None,
            Some("bilibili.com"),
        ));
        assert_eq!(c.category, Category::ResearchWeb);
        assert_eq!(c.project.as_deref(), Some("time-trace"));
        assert!(!c.is_distraction);
    }

    #[test]
    fn rules_hash_is_deterministic_and_sensitive_to_mutations() {
        let mut engine = RuleEngine::with_builtins();
        let h1 = engine.rules_hash().to_string();
        assert_eq!(h1.len(), 16);

        let engine2 = RuleEngine::with_builtins();
        assert_eq!(h1, engine2.rules_hash());

        assert!(engine.toggle_rule_distraction("builtin-wechat"));
        let h2 = engine.rules_hash().to_string();
        assert_ne!(h1, h2);

        assert!(engine.reset_builtin_rule("builtin-wechat"));
        assert_eq!(h1, engine.rules_hash());
    }

    #[test]
    fn rule_crud_helpers_reclassify_immediately() {
        let mut engine = RuleEngine::with_builtins();
        let s = seg("CustomApp.exe", "CustomApp", "Secret Spec", None, None);
        assert_eq!(engine.classify(&s).category, Category::Uncategorized);

        engine.upsert_rule(MatchRule {
            id: "user-custom-1".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["CustomApp.exe".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::DesignWriting,
            category_id: Some("design_writing".into()),
            assign_project: Some("spec-proj".into()),
            mark_distraction: Some(false),
        });
        engine.add_project_alias("Q4-Spec", "spec-proj");

        let c1 = engine.classify(&s);
        assert_eq!(c1.category, Category::DesignWriting);
        assert_eq!(c1.project.as_deref(), Some("Q4-Spec"));

        assert!(engine.set_rule_category("user-custom-1", Category::DeepFocus));
        assert_eq!(engine.classify(&s).category, Category::DeepFocus);

        assert!(engine.toggle_rule_enabled("user-custom-1"));
        assert_eq!(engine.classify(&s).category, Category::Uncategorized);

        assert!(engine.remove_rule("user-custom-1"));
        assert!(!engine.remove_rule("user-custom-1"));
    }

    #[test]
    fn editing_github_rule_or_legacy_title_rule_immediately_updates_github_segments() {
        // Case 1: Fresh builtins — edit `builtin-web-code-forges` (github.com) to ResearchWeb
        let mut engine = RuleEngine::with_builtins();
        let gh_with_dom = seg(
            "msedge.exe",
            "Edge",
            "org/repo - GitHub",
            Some("org/repo"),
            Some("github.com"),
        );
        let gh_title_only = seg(
            "msedge.exe",
            "Edge",
            "Pull Requests · GitHub - Microsoft Edge",
            None,
            None,
        );
        assert_eq!(engine.classify(&gh_with_dom).category, Category::Engineering);
        assert_eq!(engine.classify(&gh_title_only).category, Category::Engineering);

        // Even if the project has ProjectMeta::Engineering, an explicitly edited rule wins!
        engine.upsert_project_meta(ProjectMeta {
            name: "org/repo".into(),
            category: Category::Engineering,
            category_id: Some("engineering".into()),
            sensitive: false,
            aliases: vec![],
        });
        assert!(engine.set_rule_category("builtin-web-code-forges", Category::ResearchWeb));
        assert_eq!(engine.classify(&gh_with_dom).category, Category::ResearchWeb);
        assert_eq!(engine.classify(&gh_title_only).category, Category::ResearchWeb);

        // Case 2: Legacy rules.json containing BOTH `builtin-web-code-forges` (165) and `builtin-title-github` (155)
        let mut legacy_cfg = default_rules_config();
        legacy_cfg.rules.push(builtin_rule(
            "builtin-title-github",
            155,
            &[],
            &[],
            &["GitHub", "GitLab"],
            Category::DesignWriting, // User edited the legacy title rule!
            Some(false),
        ));
        let legacy_engine = RuleEngine::from_config(legacy_cfg);
        // Modified legacy title rule (Tier 2) MUST beat untouched domain rule (Tier 1, prio 165)!
        assert_eq!(
            legacy_engine.classify(&gh_with_dom).category,
            Category::DesignWriting
        );
        assert_eq!(
            legacy_engine.classify(&gh_title_only).category,
            Category::DesignWriting
        );
    }

    #[test]
    fn project_meta_category_override_reclassifies_project_segments_and_changes_hash() {
        let mut engine = RuleEngine::with_builtins();
        let h_before = engine.rules_hash().to_string();

        let code_seg = seg(
            "Code.exe",
            "VS Code",
            "spec.md - my-proj - Visual Studio Code",
            Some("my-proj"),
            None,
        );
        let gh_seg = seg(
            "msedge.exe",
            "Edge",
            "my-proj · GitHub",
            Some("my-proj"),
            Some("github.com"),
        );
        assert_eq!(engine.classify(&code_seg).category, Category::Engineering);
        assert_eq!(engine.classify(&gh_seg).category, Category::Engineering);

        engine.upsert_project_meta(ProjectMeta {
            name: "my-proj".into(),
            category: Category::DesignWriting,
            category_id: Some("design_writing".into()),
            sensitive: false,
            aliases: vec![],
        });
        assert_ne!(engine.rules_hash(), h_before);
        assert_eq!(engine.classify(&code_seg).category, Category::DesignWriting);
        assert_eq!(engine.classify(&gh_seg).category, Category::DesignWriting);
    }

    #[test]
    fn category_crud_create_update_delete_reset_and_hash_invalidation() {
        let mut cfg = default_rules_config();
        assert_eq!(cfg.categories.len(), 7);
        let h0 = compute_rules_hash(&cfg);

        // 1. Create custom category ("学习", teal, Deep) -> inserted before uncategorized
        let study = create_custom_category(&mut cfg, "学习", "teal", FocusRole::Deep);
        assert!(study.id.starts_with("cat-"));
        assert_eq!(study.name, "学习");
        assert_eq!(study.short_name, "学习");
        assert_eq!(study.color_key, "teal");
        assert_eq!(study.focus_role, FocusRole::Deep);
        assert!(!study.builtin);
        assert_eq!(cfg.categories.last().unwrap().id, "uncategorized");

        let h1 = compute_rules_hash(&cfg);
        assert_ne!(h0, h1);

        // Duplicate name gets unique suffixed ID
        let study2 = create_custom_category(&mut cfg, "学习", "indigo", FocusRole::Neutral);
        assert_ne!(study.id, study2.id);

        // 2. Update custom category (rename + recolor + role edit)
        assert!(update_category(
            &mut cfg,
            &study.id,
            "深度阅读与学习",
            "emerald",
            FocusRole::Deep
        ));
        let resolved = resolve_category(&cfg, Category::Uncategorized, Some(&study.id));
        assert_eq!(resolved.name, "深度阅读与学习");
        assert_eq!(resolved.short_name, "深度阅读");
        assert_eq!(resolved.color_key, "emerald");
        let h2 = compute_rules_hash(&cfg);
        assert_ne!(h1, h2);

        // 3. Update & reset built-in category
        assert!(update_category(
            &mut cfg,
            "engineering",
            "核心研发",
            "indigo",
            FocusRole::Neutral
        ));
        let eng = resolve_category(&cfg, Category::Engineering, Some("engineering"));
        assert_eq!(eng.name, "核心研发");
        assert_eq!(eng.color_key, "indigo");
        assert_eq!(eng.focus_role, FocusRole::Neutral);
        assert!(reset_builtin_category(&mut cfg, "engineering"));
        let eng_reset = resolve_category(&cfg, Category::Engineering, None);
        assert_eq!(eng_reset.name, "工程与代码");
        assert_eq!(eng_reset.color_key, "steel");
        assert_eq!(eng_reset.focus_role, FocusRole::Deep);

        // 4. Delete refuses built-ins
        assert!(!delete_custom_category(&mut cfg, "engineering"));
        assert!(!delete_custom_category(&mut cfg, "uncategorized"));

        // 5. Delete custom category resets referencing rules & projects to Uncategorized
        quick_assign_app_category(
            &mut cfg,
            "Anki.exe",
            None,
            Category::Uncategorized,
            Some(&study.id),
        );
        cfg.projects.push(ProjectMeta {
            name: "rust-book".into(),
            category: Category::Uncategorized,
            category_id: Some(study.id.clone()),
            sensitive: false,
            aliases: vec![],
        });
        assert!(delete_custom_category(&mut cfg, &study.id));
        let anki_rule = cfg
            .rules
            .iter()
            .find(|r| r.id == "user-quick-app-anki-exe")
            .unwrap();
        assert_eq!(anki_rule.category_id, None);
        assert_eq!(anki_rule.assign_category, Category::Uncategorized);
        let proj = cfg.projects.iter().find(|p| p.name == "rust-book").unwrap();
        assert_eq!(proj.category_id, None);
        assert_eq!(proj.category, Category::Uncategorized);
    }

    #[test]
    fn quick_assign_app_category_works_for_domains_and_native_apps() {
        let mut cfg = default_rules_config();
        let study = create_custom_category(&mut cfg, "学习", "teal", FocusRole::Deep);
        let gaming = create_custom_category(&mut cfg, "游戏娱乐", "coral", FocusRole::Distraction);

        // 1. Browser domain quick-assign: bilibili.com -> custom "学习" (Deep, non-distraction)
        quick_assign_app_category(
            &mut cfg,
            "msedge.exe",
            Some("www.bilibili.com"),
            Category::Uncategorized,
            Some(&study.id),
        );
        // 2. Native app quick-assign: CalculatorApp.exe -> custom "游戏娱乐" (Distraction)
        quick_assign_app_category(
            &mut cfg,
            "CalculatorApp.exe",
            None,
            Category::Uncategorized,
            Some(&gaming.id),
        );

        let engine = RuleEngine::from_config(cfg.clone());
        let bili = engine.classify(&seg(
            "msedge.exe",
            "Edge",
            "CSAPP Lecture - 哔哩哔哩",
            None,
            Some("bilibili.com"),
        ));
        assert_eq!(bili.category_id.as_deref(), Some(study.id.as_str()));
        assert_eq!(bili.focus_role, FocusRole::Deep);
        assert!(!bili.is_distraction);

        let calc = engine.classify(&seg("CalculatorApp.exe", "计算器", "计算器", None, None));
        assert_eq!(calc.category_id.as_deref(), Some(gaming.id.as_str()));
        assert_eq!(calc.focus_role, FocusRole::Distraction);
        assert!(calc.is_distraction);

        // Repeated quick-assign updates the same rule in place (zero duplicate buildup!)
        let count_before = cfg.rules.len();
        quick_assign_app_category(
            &mut cfg,
            "msedge.exe",
            Some("bilibili.com"),
            Category::Engineering,
            Some("engineering"),
        );
        assert_eq!(cfg.rules.len(), count_before);
        let engine2 = RuleEngine::from_config(cfg);
        let bili2 = engine2.classify(&seg(
            "msedge.exe",
            "Edge",
            "RustConf - 哔哩哔哩",
            None,
            Some("bilibili.com"),
        ));
        assert_eq!(bili2.category, Category::Engineering);
        assert_eq!(bili2.category_id.as_deref(), Some("engineering"));
    }

    #[test]
    fn desktop_ai_rules_trace_self_ignore_and_linux_do_inference() {
        let defaults = default_rules_config();
        assert!(
            defaults
                .ignore_apps
                .iter()
                .any(|a| a.eq_ignore_ascii_case("trace.exe")),
            "default ignore_apps must contain trace.exe"
        );

        let engine = RuleEngine::with_builtins();
        for (exe, name) in [
            ("gemini.exe", "Gemini"),
            ("claude.exe", "Claude"),
            ("chatgpt.exe", "ChatGPT"),
        ] {
            let c = engine.classify(&seg(exe, name, "Architecture Q&A", None, None));
            assert_eq!(c.category, Category::ResearchWeb, "{exe} should map to ResearchWeb");
            assert!(!c.is_distraction, "{exe} must not be marked distraction");
        }

        // Defense-in-depth: even a legacy rules.json with empty ignore_apps ignores trace.exe
        let mut legacy = default_rules_config();
        legacy.ignore_apps.clear();
        let legacy_engine = RuleEngine::from_config(legacy);
        assert!(legacy_engine.is_ignored_app("trace.exe"));
        assert!(legacy_engine.is_ignored_app("TRACE.EXE"));
        assert!(!legacy_engine.is_ignored_app("Code.exe"));

        // Browser title domain inference additions
        assert_eq!(
            infer_domain_from_title("LINUX DO - 社区讨论 - Microsoft Edge"),
            Some("linux.do")
        );
        assert_eq!(
            infer_domain_from_title("Your Repositories - Microsoft Edge"),
            Some("github.com")
        );
    }

    #[test]
    fn add_and_remove_ignored_app_are_case_insensitive_and_invalidate_rules_hash() {
        let mut cfg = default_rules_config();
        let h0 = compute_rules_hash(&cfg);

        assert!(add_ignored_app(&mut cfg, "Steam.exe"));
        assert!(!add_ignored_app(&mut cfg, "steam.exe")); // duplicate ignored
        assert!(!add_ignored_app(&mut cfg, "   ")); // empty ignored
        let h1 = compute_rules_hash(&cfg);
        assert_ne!(h0, h1);

        let mut engine = RuleEngine::from_config(cfg.clone());
        assert!(engine.is_ignored_app("STEAM.EXE"));
        assert_eq!(engine.rules_hash(), h1);

        assert!(engine.remove_ignored_app("steam.exe"));
        assert!(!engine.is_ignored_app("Steam.exe"));
        assert_eq!(engine.rules_hash(), h0);
        assert!(!engine.remove_ignored_app("Steam.exe"));

        // Re-adding via RuleEngine updates hash identically
        assert!(engine.add_ignored_app("Steam.exe"));
        assert_eq!(engine.rules_hash(), h1);
    }

    #[test]
    fn classify_borrowed_and_meta_match_classify_across_edge_cases() {
        let mut cfg = default_rules_config();
        let custom_cat = create_custom_category(&mut cfg, "深度阅读", "amber", FocusRole::Deep);
        cfg.rules.push(MatchRule {
            id: "usr-custom-read".into(),
            priority: 260,
            enabled: true,
            builtin: false,
            match_app: vec!["msedge.exe".into()],
            match_domain: vec!["*.arxiv.org".into(), "arxiv.org".into()],
            match_title_contains: vec!["Paper".into()],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::ResearchWeb,
            category_id: Some(custom_cat.id.clone()),
            assign_project: Some("thesis-2026".into()),
            mark_distraction: Some(false),
        });
        cfg.rules.push(MatchRule {
            id: "usr-disabled".into(),
            priority: 999,
            enabled: false,
            builtin: false,
            match_app: vec!["Code.exe".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::MediaMeeting,
            category_id: None,
            assign_project: None,
            mark_distraction: Some(true),
        });
        cfg.project_aliases
            .insert("daydial-rs".into(), vec!["daydial-core".into()]);
        cfg.projects.push(ProjectMeta {
            name: "client-audit".into(),
            category: Category::DesignWriting,
            category_id: None,
            sensitive: true,
            aliases: vec!["审计报告".into()],
        });

        let engine = RuleEngine::from_config(cfg);

        let samples = vec![
            seg("Code.exe", "VS Code", "analytics.rs - daydial-core - Visual Studio Code", None, None),
            seg("msedge.exe", "Edge", "Attention Paper - arXiv - Edge", None, Some("WWW.ARXIV.ORG")),
            seg("msedge.exe", "Edge", "github.com/rust-lang/rust - Microsoft Edge", None, None),
            seg("msedge.exe", "Edge", "LINUX DO - 社区讨论 - Microsoft Edge", None, None),
            seg("msedge.exe", "Edge", "哔哩哔哩 (゜-゜)つロ 干杯~ - Edge", None, Some("www.bilibili.com")),
            seg("WINWORD.EXE", "Word", "2026 审计报告 v3.docx", None, None),
            seg("WeChat.exe", "微信", "群聊", None, None),
            seg("UnknownApp.exe", "Unknown", "plain title without dots", None, None),
        ];

        for s in &samples {
            let owned = engine.classify(s);
            let meta = engine.classify_meta(s);
            let borrowed = engine.classify_borrowed(s);

            assert_eq!(meta.category, owned.category);
            assert_eq!(meta.category_id, owned.category_id);
            assert_eq!(meta.focus_role, owned.focus_role);
            assert_eq!(meta.project, owned.project);
            assert_eq!(meta.is_distraction, owned.is_distraction);

            assert_eq!(borrowed.category, owned.category);
            assert_eq!(
                borrowed.category_id,
                owned.category_id.as_deref().unwrap_or(owned.category.builtin_id())
            );
            assert_eq!(borrowed.focus_role, owned.focus_role);
            assert_eq!(borrowed.project, owned.project.as_deref());
            assert_eq!(borrowed.is_distraction, owned.is_distraction);
        }

        // Verify zero-alloc Category::from_builtin_id roundtrip
        for cat in Category::ALL {
            assert_eq!(Category::from_builtin_id(cat.builtin_id()), Some(cat));
            assert_eq!(
                Category::from_builtin_id(&cat.builtin_id().to_ascii_uppercase()),
                Some(cat)
            );
        }
        assert_eq!(Category::from_builtin_id("custom_xyz"), None);
    }

    #[test]
    fn regex_rules_and_exclusions_match_and_guard_against_redos_or_bad_syntax() {
        let mut cfg = default_rules_config();
        let h0 = compute_rules_hash(&cfg);

        // Regex title rule with exclusion: match YouTube tutorials/lectures, exclude music/vlog
        cfg.rules.push(MatchRule {
            id: "usr-yt-study-re".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["re:^(msedge|chrome)\\.exe$".into()],
            match_domain: vec!["re:(^|\\.)youtu(be\\.com|\\.be)$".into()],
            match_title_contains: vec!["re:(rust|csapp|算法|教程)\\b".into()],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec!["vlog".into(), "re:music|音乐".into()],
            exclude_path: vec![],
            assign_category: Category::ResearchWeb,
            category_id: Some("research_web".into()),
            assign_project: Some("self-study".into()),
            mark_distraction: Some(false),
        });

        // Invalid regex pattern must never panic and simply fails to match
        cfg.rules.push(MatchRule {
            id: "usr-bad-re".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec![],
            match_domain: vec![],
            match_title_contains: vec!["re:[unclosed(".into()],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::DeepFocus,
            category_id: None,
            assign_project: None,
            mark_distraction: None,
        });

        let h1 = compute_rules_hash(&cfg);
        assert_ne!(h0, h1);

        // Mutating exclude_title_contains must invalidate rules hash
        let mut cfg_alt = cfg.clone();
        cfg_alt.rules.iter_mut().find(|r| r.id == "usr-yt-study-re").unwrap().exclude_title_contains.push("podcast".into());
        assert_ne!(h1, compute_rules_hash(&cfg_alt));

        let engine = RuleEngine::from_config(cfg);

        // Matches regex app + regex domain + regex title
        let study = seg(
            "msedge.exe",
            "Edge",
            "Rust Async Deep Dive - YouTube",
            None,
            Some("www.youtube.com"),
        );
        let c1 = engine.classify(&study);
        assert_eq!(c1.category, Category::ResearchWeb);
        assert_eq!(c1.project.as_deref(), Some("self-study"));
        assert!(!c1.is_distraction);

        // Excluded by exclude_title_contains ("vlog") -> falls back to builtin YouTube distraction rule
        let excluded = seg(
            "msedge.exe",
            "Edge",
            "Rust conference vlog - YouTube",
            None,
            Some("www.youtube.com"),
        );
        let c2 = engine.classify(&excluded);
        assert_eq!(c2.category, Category::MediaMeeting);
        assert!(c2.is_distraction);

        // Excluded by regex exclusion ("音乐")
        let excluded_re = seg(
            "chrome.exe",
            "Chrome",
            "Rust 编程背景音乐 - YouTube",
            None,
            Some("youtu.be"),
        );
        let c3 = engine.classify(&excluded_re);
        assert_eq!(c3.category, Category::MediaMeeting);
        assert!(c3.is_distraction);

        // Pattern validation checks
        assert!(validate_rule_pattern("re:^foo\\d+$").is_ok());
        assert!(validate_rule_pattern("re:[broken").is_err());
        assert!(validate_rule_pattern("plain-wildcard*").is_ok());

        // ReDoS-prone regex executes in linear time without hanging
        assert!(validate_rule_pattern("re:(a+)+b").is_ok());
        assert!(!match_title_pattern("re:(a+)+b", &"a".repeat(200)));
    }

    #[test]
    fn segment_level_category_override_wins_over_rules_and_supports_custom_categories() {
        let mut cfg = default_rules_config();
        let study = create_custom_category(&mut cfg, "线下学习", "teal", FocusRole::Deep);
        let engine = RuleEngine::from_config(cfg);

        let mut s = seg("WeChat.exe", "微信", "群聊", None, None);
        assert_eq!(engine.classify(&s).category, Category::CommsChat);
        assert!(engine.classify(&s).is_distraction);

        // Explicit per-segment category override beats builtin WeChat rule
        s.cat_id = Some(study.id.clone());
        let c = engine.classify(&s);
        assert_eq!(c.category_id.as_deref(), Some(study.id.as_str()));
        assert_eq!(c.focus_role, FocusRole::Deep);
        assert!(!c.is_distraction);

        // Offline manual activity with built-in category
        let mut offline = seg(
            crate::model::OFFLINE_APP_EXE,
            "离线活动",
            "白板架构评审",
            Some("daydial"),
            None,
        );
        offline.manual = true;
        offline.cat = Some(Category::DesignWriting);
        offline.cat_id = Some("design_writing".into());
        let co = engine.classify(&offline);
        assert_eq!(co.category, Category::DesignWriting);
        assert_eq!(co.category_id.as_deref(), Some("design_writing"));
        assert_eq!(co.project.as_deref(), Some("daydial"));
        assert!(!co.is_distraction);
    }

    #[test]
    fn non_ascii_domain_literal_matching_respects_utf8_boundaries_and_unicode_case() {
        let mut cfg = default_rules_config();
        cfg.rules.push(MatchRule {
            id: "custom_unicode_dom".into(),
            enabled: true,
            builtin: false,
            match_app: vec![],
            match_domain: vec!["测试.cn".into(), "Übung.de".into()],
            match_title_contains: vec![],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::ResearchWeb,
            category_id: Some("research_web".into()),
            assign_project: Some("unicode-site".into()),
            mark_distraction: Some(false),
            priority: 99,
        });
        let engine = RuleEngine::from_config(cfg);

        // Adjacent ASCII alphanumeric triggers left_ok == false and retries past a 3-byte UTF-8 char
        let rejected = seg("chrome.exe", "Chrome", "a测试.cn - 搜索", None, None);
        assert_ne!(
            engine.classify(&rejected).project.as_deref(),
            Some("unicode-site")
        );

        // Second occurrence after a rejected non-ASCII match must succeed without panicking
        let matched = seg("chrome.exe", "Chrome", "a测试.cn 测试.cn - 文档", None, None);
        assert_eq!(
            engine.classify(&matched).project.as_deref(),
            Some("unicode-site")
        );

        // Unicode case folding matches lowercase title against uppercase non-ASCII domain literal
        let folded = seg("chrome.exe", "Chrome", "xübung.de übung.de - 练习", None, None);
        assert_eq!(
            engine.classify(&folded).project.as_deref(),
            Some("unicode-site")
        );
    }

    #[test]
    fn antigravity_editor_ascii_word_boundary_and_cleared_project_sentinel() {
        let mut cfg = default_rules_config();
        cfg.projects.push(ProjectMeta {
            name: "daydial".into(),
            category: Category::Engineering,
            category_id: Some("engineering".into()),
            sensitive: false,
            aliases: vec!["log".into()],
        });
        cfg.rules.push(MatchRule {
            id: "usr-assign-proj".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["Code.exe".into()],
            match_domain: vec![],
            match_title_contains: vec!["special".into()],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("daydial".into()),
            mark_distraction: Some(false),
        });
        let engine = RuleEngine::from_config(cfg);

        // Antigravity.exe is built-in Engineering (non-distraction)
        let agy = engine.classify(&seg("Antigravity.exe", "Antigravity", "workspace", None, None));
        assert_eq!(agy.category, Category::Engineering);
        assert!(!agy.is_distraction);

        // ASCII word boundary matches mixed CJK/ASCII & hyphenated titles without false substring hits
        let extra = vec![("daydial".to_string(), "daydial".to_string(), true)];
        assert_eq!(
            engine.infer_project_from_title_with_extra("DayDial专注时间统计复盘", &extra),
            Some("daydial")
        );
        assert_eq!(
            engine.infer_project_from_title_with_extra("【开源】DayDial: 轻量工具", &extra),
            Some("daydial")
        );
        assert_eq!(
            engine.infer_project_from_title_with_extra("daydial-launch-posts - 文件资源管理器", &extra),
            Some("daydial")
        );
        assert_eq!(
            engine.infer_project_from_title_with_extra("⠋ 检查 daydial 项目缺陷 | agent-home", &extra),
            Some("daydial")
        );
        // Must NOT match substring inside another ASCII word ("catalog" != "log", "mydaydialapp" != "daydial")
        assert_eq!(
            engine.classify(&seg("msedge.exe", "Edge", "product catalog overview", None, None)).project,
            None
        );
        assert_eq!(
            engine.infer_project_from_title_with_extra("mydaydialapp settings", &extra),
            None
        );

        // Explicit cleared sentinel `Some("")` suppresses both MatchRule.assign_project and title inference
        let cleared = seg("Code.exe", "VS Code", "special DayDial doc", Some(""), None);
        assert_eq!(engine.classify(&cleared).project, None);
    }

    #[test]
    fn upsert_and_merge_projects_consolidate_aliases_sensitivity_rules_and_hash() {
        let mut cfg = default_rules_config();
        let h0 = compute_rules_hash(&cfg);

        // Blank project rejected
        assert!(upsert_project(&mut cfg, "   ", Category::Engineering, None, false, vec![]).is_err());

        // Create two projects + a custom rule pointing to source
        upsert_project(
            &mut cfg,
            "daydial-core",
            Category::Engineering,
            Some("engineering".into()),
            true,
            vec!["dd-core".into(), "daydial-core".into(), "DD-CORE".into()],
        )
        .unwrap();
        upsert_project(
            &mut cfg,
            "daydial",
            Category::Engineering,
            Some("engineering".into()),
            false,
            vec!["daydial-rs".into()],
        )
        .unwrap();
        cfg.rules.push(MatchRule {
            id: "usr-core-rule".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["WindowsTerminal.exe".into()],
            match_domain: vec![],
            match_title_contains: vec!["cargo test".into()],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("daydial-core".into()),
            mark_distraction: Some(false),
        });

        let h1 = compute_rules_hash(&cfg);
        assert_ne!(h0, h1);

        // Self-merge rejected (case-insensitive)
        assert!(merge_projects(&mut cfg, "daydial", "DAYDIAL").is_err());
        assert!(merge_projects(&mut cfg, "", "daydial").is_err());

        // Merge `daydial-core` into `daydial`
        merge_projects(&mut cfg, "daydial-core", "daydial").unwrap();
        let h2 = compute_rules_hash(&cfg);
        assert_ne!(h1, h2);

        // Source removed, target inherits sensitive=true and all aliases
        assert!(!cfg.projects.iter().any(|p| p.name.eq_ignore_ascii_case("daydial-core")));
        let target = cfg.projects.iter().find(|p| p.name == "daydial").unwrap();
        assert!(target.sensitive, "target.sensitive must absorb source.sensitive");
        assert!(target.aliases.iter().any(|a| a.eq_ignore_ascii_case("daydial-rs")));
        assert!(target.aliases.iter().any(|a| a.eq_ignore_ascii_case("daydial-core")));
        assert!(target.aliases.iter().any(|a| a.eq_ignore_ascii_case("dd-core")));

        // Rule assign_project rewritten to target
        let r = cfg.rules.iter().find(|r| r.id == "usr-core-rule").unwrap();
        assert_eq!(r.assign_project.as_deref(), Some("daydial"));

        // RuleEngine resolves old source & aliases cleanly to `daydial`
        let engine = RuleEngine::from_config(cfg);
        assert_eq!(engine.resolve_project_alias("daydial-core"), "daydial");
        assert_eq!(engine.resolve_project_alias("dd-core"), "daydial");
        assert!(engine.is_project_sensitive("daydial"));
        assert!(engine.is_project_sensitive("dd-core"));
    }

    #[test]
    fn issue1_and_issue2_core_ui_scale_hidden_categories_suppressed_builtins_and_restore() {
        // 1. AppConfig.ui_scale_pct backward-compatible serde default (Auto=0), OS TextScaleFactor
        //    integration, calibrated panel baseline, clamping (`80..=200`), and stepping
        let cfg_legacy: crate::model::AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg_legacy.ui_scale_pct, 0);
        assert!(cfg_legacy.is_ui_scale_auto());
        assert!((cfg_legacy.effective_ui_scale() - 1.0).abs() < 1e-6);
        assert!(
            (cfg_legacy.effective_panel_scale(100) - crate::model::PANEL_BASE_SCALE).abs() < 1e-6
        );
        // Auto mode follows Windows Accessibility Text Size automatically
        assert!((cfg_legacy.effective_ui_scale_with_text_pct(125) - 1.25).abs() < 1e-6);
        assert!(
            (cfg_legacy.effective_panel_scale(125) - crate::model::PANEL_BASE_SCALE * 1.25).abs()
                < 1e-5
        );
        // Stepping up from Auto(100%) -> 105%, then stepping down returns cleanly to Auto(0)
        assert_eq!(cfg_legacy.stepped_ui_scale_pct(5, 100), 105);
        let mut cfg_scaled = cfg_legacy.clone();
        cfg_scaled.ui_scale_pct = 105;
        assert_eq!(cfg_scaled.stepped_ui_scale_pct(-5, 100), 0);
        // Non-multiple OS text scale snaps cleanly to 5% steps
        assert_eq!(cfg_legacy.stepped_ui_scale_pct(5, 117), 120);
        assert_eq!(cfg_legacy.stepped_ui_scale_pct(-5, 117), 115);
        // Manual override clamps cleanly to 80..=200 (panel) and 80..=160 (capsule)
        cfg_scaled.ui_scale_pct = 125;
        assert!((cfg_scaled.effective_ui_scale() - 1.25).abs() < 1e-6);
        cfg_scaled.ui_scale_pct = 250;
        assert!((cfg_scaled.effective_ui_scale() - 2.0).abs() < 1e-6);
        assert!((cfg_scaled.effective_capsule_scale(100) - 1.6).abs() < 1e-6);
        cfg_scaled.ui_scale_pct = 50;
        assert!((cfg_scaled.effective_ui_scale() - 0.8).abs() < 1e-6);
        assert!((cfg_scaled.effective_capsule_scale(100) - 0.8).abs() < 1e-6);

        // 2. Hidden built-in categories: set/refuse/hash/reset
        let mut rules = default_rules_config();
        let h_before = compute_rules_hash(&rules);
        assert!(!set_builtin_category_hidden(&mut rules, "uncategorized", true));
        let custom = create_custom_category(&mut rules, "考研复习", "emerald", FocusRole::Deep);
        assert!(!set_builtin_category_hidden(&mut rules, &custom.id, true));
        assert!(set_builtin_category_hidden(&mut rules, "engineering", true));
        let h_hidden = compute_rules_hash(&rules);
        assert_ne!(h_before, h_hidden);
        assert!(rules
            .categories
            .iter()
            .find(|c| c.id == "engineering")
            .unwrap()
            .hidden);

        // Collector-stamped `seg.cat = Some(Engineering)` must NOT resurrect a hidden category
        let hidden_eng_seg = ActivitySegment {
            cat: Some(Category::Engineering),
            ..seg("UnknownTool.exe", "Unknown", "work", None, None)
        };
        let eng_hidden = RuleEngine::from_config(rules.clone());
        assert_eq!(eng_hidden.classify(&hidden_eng_seg).category, Category::Uncategorized);

        // Resetting a built-in category restores `hidden = false` AND syncs `user-quick-*` distraction
        rules.rules.push(MatchRule {
            id: "user-quick-test-comms".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["MyChat.exe".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::CommsChat,
            category_id: Some("comms_chat".into()),
            assign_project: None,
            mark_distraction: Some(false),
        });
        update_category(&mut rules, "comms_chat", "沟通与消息", "amber", FocusRole::Neutral);
        assert!(reset_builtin_category(&mut rules, "comms_chat"));
        assert_eq!(
            rules
                .rules
                .iter()
                .find(|r| r.id == "user-quick-test-comms")
                .unwrap()
                .mark_distraction,
            Some(true),
            "reset_builtin_category must resync user-quick-* distraction flags"
        );
        assert!(reset_builtin_category(&mut rules, "engineering"));
        assert!(
            !rules
                .categories
                .iter()
                .find(|c| c.id == "engineering")
                .unwrap()
                .hidden
        );

        // 3. Disabling or deleting a built-in rule suppresses collector-stamped zombie `seg.cat`
        let mut r2 = default_rules_config();
        r2.rules
            .iter_mut()
            .find(|r| r.id == "builtin-vscode")
            .unwrap()
            .enabled = false;
        r2.rules.retain(|r| r.id != "builtin-wechat");
        r2.rules.push(MatchRule {
            id: "user-keep-me".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["Obsidian.exe".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::DesignWriting,
            category_id: Some("design_writing".into()),
            assign_project: None,
            mark_distraction: Some(false),
        });
        assert!(has_deleted_or_modified_builtin_rules(&r2));

        let eng2 = RuleEngine::from_config(r2.clone());
        let vscode_zombie = ActivitySegment {
            cat: Some(Category::Engineering),
            ..seg("Code.exe", "VS Code", "main.rs", None, None)
        };
        let wechat_zombie = ActivitySegment {
            cat: Some(Category::CommsChat),
            ..seg("WeChat.exe", "WeChat", "chat", None, None)
        };
        assert_eq!(
            eng2.classify(&vscode_zombie).category,
            Category::Uncategorized,
            "disabled built-in rule must suppress collector seg.cat fallback"
        );
        assert_eq!(
            eng2.classify(&wechat_zombie).category,
            Category::Uncategorized,
            "deleted built-in rule must suppress collector seg.cat fallback"
        );

        // 3b. Narrowing an enabled built-in rule in place must also suppress collector seg.cat fallback
        let mut r_narrow = default_rules_config();
        let vs_narrow = r_narrow
            .rules
            .iter_mut()
            .find(|r| r.id == "builtin-vscode")
            .unwrap();
        vs_narrow.match_app = vec!["Code - Insiders.exe".into()];
        let eng_narrow = RuleEngine::from_config(r_narrow);
        assert_eq!(
            eng_narrow.classify(&vscode_zombie).category,
            Category::Uncategorized,
            "narrowed enabled built-in rule must suppress collector seg.cat fallback for removed app"
        );
        let insiders = seg("Code - Insiders.exe", "VS Code Insiders", "main.rs", None, None);
        assert_eq!(eng_narrow.classify(&insiders).category, Category::Engineering);

        // 4. `restore_default_builtin_rules` restores deleted/disabled built-ins & keeps user rules
        let restored = restore_default_builtin_rules(&mut r2);
        assert!(restored >= 2);
        assert!(!has_deleted_or_modified_builtin_rules(&r2));
        assert!(r2.rules.iter().any(|r| r.id == "user-keep-me"));
        assert!(r2.rules.iter().any(|r| r.id == "builtin-wechat" && r.enabled));
        assert!(r2.rules.iter().any(|r| r.id == "builtin-vscode" && r.enabled));

        // 5. `update_category` role-only change on `uncategorized` preserves short_name `"其他"`
        let mut r3 = default_rules_config();
        update_category(&mut r3, "uncategorized", "未分类", "slate", FocusRole::Deep);
        assert_eq!(
            r3.categories
                .iter()
                .find(|c| c.id == "uncategorized")
                .unwrap()
                .short_name,
            "其他"
        );

        // 6. `ensure_builtin_categories` does NOT re-inject Antigravity.exe into a disabled AI-editors rule
        let mut r4 = default_rules_config();
        let ai_rule = r4
            .rules
            .iter_mut()
            .find(|r| r.id == "builtin-ai-editors")
            .unwrap();
        ai_rule.match_app = vec![
            "Cursor.exe".into(),
            "Windsurf.exe".into(),
            "Zed.exe".into(),
            "Trae.exe".into(),
        ];
        ai_rule.enabled = false;
        ensure_builtin_categories(&mut r4);
        assert!(
            !r4.rules
                .iter()
                .find(|r| r.id == "builtin-ai-editors")
                .unwrap()
                .match_app
                .iter()
                .any(|a| a.eq_ignore_ascii_case("Antigravity.exe")),
            "disabled legacy AI-editors rule must not be silently mutated"
        );

        // 7. Turning off distraction on a rule under a Distraction category (`comms_chat`)
        //    must downgrade `focus_role` to `FocusRole::Neutral` (not keep `Distraction`).
        let mut r5 = default_rules_config();
        let wechat_rule = r5
            .rules
            .iter_mut()
            .find(|r| r.id == "builtin-wechat")
            .unwrap();
        wechat_rule.mark_distraction = Some(false);
        let eng5 = RuleEngine::from_config(r5);
        let cls_wechat = eng5.classify(&seg("WeChat.exe", "WeChat", "work discussion", None, None));
        assert_eq!(cls_wechat.category, Category::CommsChat);
        assert!(!cls_wechat.is_distraction);
        assert_eq!(
            cls_wechat.focus_role,
            FocusRole::Neutral,
            "explicit non-distraction rule under distraction category must downgrade focus_role to Neutral"
        );

        // 8. Batch built-in enable/disable/clear preserve custom user rules & suppress zombie seg.cat
        let mut r6 = default_rules_config();
        r6.rules.push(MatchRule {
            id: "user-batch-keep".into(),
            enabled: true,
            builtin: false,
            priority: 100,
            match_app: vec!["MyTool.exe".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::DesignWriting,
            category_id: Some("design_writing".into()),
            assign_project: None,
            mark_distraction: Some(false),
        });
        let off_cnt = set_all_builtin_rules_enabled(&mut r6, false);
        assert!(off_cnt >= 20);
        assert!(r6.rules.iter().filter(|r| r.builtin).all(|r| !r.enabled));
        assert!(r6.rules.iter().any(|r| r.id == "user-batch-keep" && r.enabled));
        let on_cnt = set_all_builtin_rules_enabled(&mut r6, true);
        assert_eq!(on_cnt, off_cnt);
        let cleared_cnt = clear_all_builtin_rules(&mut r6);
        assert_eq!(cleared_cnt, off_cnt);
        assert!(r6.rules.iter().all(|r| !r.builtin));
        assert!(r6.rules.iter().any(|r| r.id == "user-batch-keep"));
        let eng6 = RuleEngine::from_config(r6.clone());
        assert_eq!(
            eng6.classify(&vscode_zombie).category,
            Category::Uncategorized,
            "clearing all built-in rules must suppress collector-stamped seg.cat fallback"
        );
        assert_eq!(
            eng6.classify(&seg("MyTool.exe", "MyTool", "doc", None, None)).category,
            Category::DesignWriting
        );
        assert_eq!(restore_default_builtin_rules(&mut r6), cleared_cnt);
    }

    #[test]
    fn path_id_53bit_siphash_salt_serde_and_choice_2a_fallback() {
        let salt_a = [0x1234_5678_9abc_def0, 0x0fed_cba9_8765_4321];
        let salt_b = [0x1111_2222_3333_4444, 0x5555_6666_7777_8888];

        let pid1 = compute_salted_path_id(salt_a, "Python.exe", r"D:\Work\venv\Scripts\python.exe");
        let pid1_ci =
            compute_salted_path_id(salt_a, "python.exe", "d:/work/venv/scripts/PYTHON.EXE");
        let pid_diff_salt =
            compute_salted_path_id(salt_b, "python.exe", r"D:\Work\venv\Scripts\python.exe");
        assert_eq!(pid1, pid1_ci, "PathId must normalize exe & Windows path case/slashes");
        assert_ne!(pid1, pid_diff_salt, "different 128-bit salt must change PathId");
        assert!(pid1.get() >= 1 && pid1.get() <= PathId::MAX_RAW);

        // AppPathDict serde round-trip with BTreeMap<PathId, AppPathDictEntry>
        let mut dict = AppPathDict {
            v: 1,
            epoch: 0,
            salt: salt_a,
            entries: BTreeMap::new(),
        };
        let (p_work, ch1) = dict
            .upsert_entry(
                "python.exe",
                r"D:\Work\venv\Scripts\python.exe",
                Some(r"E:\RealEnv\venv\Scripts\python.exe".into()),
            )
            .unwrap();
        assert!(ch1);
        assert_eq!(dict.epoch, 1);
        let json = serde_json::to_string(&dict).unwrap();
        let back: AppPathDict = serde_json::from_str(&json).unwrap();
        assert_eq!(back, dict);

        // ActivitySegment compact `p` field omitted when None, present as integer when Some
        let s_none = seg("python.exe", "Python", "train.py", None, None);
        let j_none = serde_json::to_string(&s_none).unwrap();
        assert!(!j_none.contains("\"p\":"), "None path_id must omit `p`: {j_none}");
        let mut s_some = s_none.clone();
        s_some.path_id = Some(p_work);
        let j_some = serde_json::to_string(&s_some).unwrap();
        assert!(j_some.contains(&format!("\"p\":{}", p_work.get())));
        let s_back: ActivitySegment = serde_json::from_str(&j_some).unwrap();
        assert_eq!(s_back.path_id, Some(p_work));

        // Choice 2A: unambiguous 1:1 fallback for legacy `path_id: None` segments
        let mut rules = default_rules_config();
        rules.rules.push(MatchRule {
            id: "r-work-dir".into(),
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
        let idx_unambiguous = PathIndex::from_dict(&dict);
        let eng1 = RuleEngine::from_config_with_paths(
            rules.clone(),
            idx_unambiguous,
            BTreeMap::new(),
        );
        assert_eq!(
            eng1.classify(&s_none).project.as_deref(),
            Some("WorkML"),
            "Choice 2A: single known path for python.exe must fall back for legacy path_id: None"
        );

        // Foreign / unknown `Some(pid)` must strictly return None (never fall back to local unambiguous exe!)
        let mut s_foreign = s_none.clone();
        s_foreign.path_id = Some(pid_diff_salt);
        assert_eq!(
            eng1.classify(&s_foreign).project,
            None,
            "unknown Some(PathId) must fail closed instead of falling back to local exe"
        );

        // Choice 2A: once a second distinct path for `python.exe` exists, `path_id: None` becomes ambiguous -> None!
        let (p_side, _) = dict
            .upsert_entry("python.exe", r"D:\Side\venv\Scripts\python.exe", None)
            .unwrap();
        let idx_ambiguous = PathIndex::from_dict(&dict);
        let eng2 = RuleEngine::from_config_with_paths(rules, idx_ambiguous, BTreeMap::new());
        assert_eq!(
            eng2.classify(&s_none).project,
            None,
            "Choice 2A: >=2 paths for python.exe must refuse legacy path_id: None fallback"
        );
        assert_eq!(eng2.classify(&s_some).project.as_deref(), Some("WorkML"));
        let mut s_side = s_none;
        s_side.path_id = Some(p_side);
        assert_eq!(eng2.classify(&s_side).project, None);
    }

    #[test]
    fn component_wise_path_matching_dual_view_and_fail_closed() {
        // 1. Drive boundary (`C:\Game` vs `C:\GameDev` vs `D:\Game`)
        assert!(match_path_pattern(r"C:\Game", r"C:\Game\bin\client.exe"));
        assert!(!match_path_pattern(r"C:\Game", r"C:\GameDev\client.exe"));
        assert!(!match_path_pattern(r"C:\Game", r"D:\Game\bin\client.exe"));

        // 2. UNC share boundary (`\\nas\Proj` vs `\\nas\ProjArchive`)
        assert!(match_path_pattern(r"\\nas\Proj", r"\\nas\Proj\tools\runner.exe"));
        assert!(!match_path_pattern(
            r"\\nas\Proj",
            r"\\nas\ProjArchive\tools\runner.exe"
        ));

        // 3. Unrooted contiguous directory subsequence
        assert!(match_path_pattern(
            r"SteamLibrary\steamapps\common",
            r"E:\Games\SteamLibrary\steamapps\common\Hades\Hades.exe"
        ));
        assert!(!match_path_pattern(
            r"SteamLibrary\steamapps\common",
            r"E:\SteamLibrary\middle\steamapps\common\Hades\Hades.exe"
        ));

        // 4. Per-component `*` / `?` glob never crosses `\`
        assert!(match_path_pattern(r"D:\Work\*\bin", r"D:\Work\repo-a\bin\tool.exe"));
        assert!(
            !match_path_pattern(r"D:\Work\*\bin", r"D:\Work\a\b\bin\tool.exe"),
            "`*` in path segment must not cross directory separator"
        );

        // 5. `re:` regex matches `/`-normalized path
        assert!(match_path_pattern(
            r"re:^d:/work/repo-[a-z]+/bin/tool\.exe$",
            r"D:\Work\repo-a\bin\tool.exe"
        ));

        // 6. Dual-view `real` + forward canonical alias (`C:\Users\dev\scoop` <-> `C:\Env\Scoop`)
        let mut dict = AppPathDict {
            v: 1,
            epoch: 1,
            salt: [11, 22],
            entries: BTreeMap::new(),
        };
        let (pid_scoop, _) = dict
            .upsert_entry(
                "zotero.exe",
                r"C:\Users\dev\scoop\apps\zotero\current\zotero.exe",
                Some(r"C:\Env\Scoop\apps\zotero\7.0\zotero.exe".into()),
            )
            .unwrap();
        let (pid_real_launch, _) = dict
            .upsert_entry(
                "sumatrapdf.exe",
                r"C:\Env\Scoop\apps\sumatrapdf\3.5\SumatraPDF.exe",
                None,
            )
            .unwrap();
        let mut aliases = BTreeMap::new();
        aliases.insert(
            normalize_win_path_key(r"C:\Users\dev\scoop"),
            r"C:\Env\Scoop".to_string(),
        );

        let mut cfg = default_rules_config();
        cfg.rules.push(MatchRule {
            id: "r-real-target".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_path: vec![r"C:\Env\Scoop\apps\zotero".into()],
            assign_category: Category::ResearchWeb,
            assign_project: Some("ZoteroViaReal".into()),
            ..MatchRule::default()
        });
        cfg.rules.push(MatchRule {
            id: "r-junction-rule".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_path: vec![r"C:\Users\dev\scoop\apps\sumatrapdf".into()],
            assign_category: Category::ResearchWeb,
            assign_project: Some("SumatraViaAlias".into()),
            ..MatchRule::default()
        });
        // Fail-closed rule with `exclude_path`: MUST NOT match when path is unknown!
        cfg.rules.push(MatchRule {
            id: "r-excl-path-fail-closed".into(),
            priority: 1300,
            enabled: true,
            builtin: false,
            match_app: vec!["mystery.exe".into()],
            exclude_path: vec![r"D:\Safe".into()],
            assign_category: Category::Engineering,
            assign_project: Some("ShouldNotMatchUnknownPath".into()),
            ..MatchRule::default()
        });
        // Fail-closed rule with invalid exclusion regex: MUST be poisoned!
        cfg.rules.push(MatchRule {
            id: "r-bad-excl-regex".into(),
            priority: 1300,
            enabled: true,
            builtin: false,
            match_app: vec!["notepad.exe".into()],
            exclude_title_contains: vec!["re:[unclosed".into()],
            assign_category: Category::Engineering,
            assign_project: Some("PoisonedRule".into()),
            ..MatchRule::default()
        });

        let eng = RuleEngine::from_config_with_paths(cfg, PathIndex::from_dict(&dict), aliases);
        let mut s_zot = seg("zotero.exe", "Zotero", "Paper", None, None);
        s_zot.path_id = Some(pid_scoop);
        assert_eq!(eng.classify(&s_zot).project.as_deref(), Some("ZoteroViaReal"));

        let mut s_sum = seg("SumatraPDF.exe", "SumatraPDF", "Doc.pdf", None, None);
        s_sum.path_id = Some(pid_real_launch);
        assert_eq!(
            eng.classify(&s_sum).project.as_deref(),
            Some("SumatraViaAlias")
        );

        let s_unknown = seg("mystery.exe", "Mystery", "Window", None, None);
        assert_eq!(
            eng.classify(&s_unknown).project,
            None,
            "selector with exclude_path must fail closed when segment path is unknown"
        );

        let s_notepad = seg("notepad.exe", "Notepad", "notes.txt", None, None);
        assert_eq!(
            eng.classify(&s_notepad).project,
            None,
            "rule with invalid exclusion regex must fail closed (poisoned)"
        );
    }

    #[test]
    fn virtual_browser_token_priority_ladder_fallthrough_and_quick_assign_guards() {
        let mut dict = AppPathDict {
            v: 1,
            epoch: 1,
            salt: [33, 44],
            entries: BTreeMap::new(),
        };
        let (pid_edge, _) = dict
            .upsert_entry(
                "msedge.exe",
                r"D:\ThesisWorkspace\PortableEdge\msedge.exe",
                None,
            )
            .unwrap();
        let (pid_py_work, _) = dict
            .upsert_entry("python.exe", r"D:\Work\venv\Scripts\python.exe", None)
            .unwrap();
        let (pid_py_other, _) = dict
            .upsert_entry("python.exe", r"C:\Python312\python.exe", None)
            .unwrap();

        let mut cfg = default_rules_config();
        // `@browser` in `ignore_apps` MUST be disabled so users can never wipe all browser tracking
        cfg.ignore_apps.push("@browser".into());

        // Broad directory rule (priority 1000) assigning project "Thesis"
        let broad_dir_rule = MatchRule {
            id: "r-broad-thesis-dir".into(),
            priority: suggested_user_rule_priority(
                MatchRule {
                    match_path: vec![r"D:\ThesisWorkspace".into()],
                    ..MatchRule::default()
                }
                .as_selector_ref(),
            ),
            enabled: true,
            builtin: false,
            match_path: vec![r"D:\ThesisWorkspace".into()],
            assign_category: Category::ResearchWeb,
            category_id: Some("research_web".into()),
            assign_project: Some("Thesis".into()),
            mark_distraction: Some(false),
            ..MatchRule::default()
        };
        assert_eq!(broad_dir_rule.priority, 1000);
        cfg.rules.push(broad_dir_rule);

        // `@browser` distraction rule (priority 1200 compound app+domain, `assign_project: None`)
        let browser_dist_rule = MatchRule {
            id: "r-browser-weibo".into(),
            priority: suggested_user_rule_priority(
                MatchRule {
                    match_app: vec!["@browser".into()],
                    match_domain: vec!["weibo.com".into()],
                    ..MatchRule::default()
                }
                .as_selector_ref(),
            ),
            enabled: true,
            builtin: false,
            match_app: vec!["@browser".into()],
            match_domain: vec!["weibo.com".into()],
            assign_category: Category::CommsChat,
            category_id: Some("comms_chat".into()),
            assign_project: None,
            mark_distraction: Some(true),
            ..MatchRule::default()
        };
        assert_eq!(browser_dist_rule.priority, 1200);
        cfg.rules.push(browser_dist_rule);

        // Compound rule WITH a `user-quick-*` ID prefix (`python.exe` + `D:\Work`, priority 1200)
        cfg.rules.push(MatchRule {
            id: "user-quick-app-python-exe".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_app: vec!["python.exe".into()],
            match_path: vec![r"D:\Work".into()],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("WorkVenv".into()),
            mark_distraction: Some(false),
            ..MatchRule::default()
        });

        // Quick-assign plain `python.exe` -> `research_web` (priority 1100):
        // MUST NOT clobber the compound `python.exe + D:\Work` rule despite matching ID & app!
        quick_assign_app_category(
            &mut cfg,
            "python.exe",
            None,
            Category::ResearchWeb,
            Some("research_web"),
        );
        assert_eq!(
            cfg.rules
                .iter()
                .filter(|r| r.match_app == vec!["python.exe".to_string()])
                .count(),
            2,
            "quick_assign_app_category must preserve compound app+path rule and insert separate plain rule"
        );

        let eng = RuleEngine::from_config_with_paths(cfg, PathIndex::from_dict(&dict), BTreeMap::new());
        assert!(
            !eng.is_ignored_app("msedge.exe") && !eng.is_ignored_app("chrome.exe"),
            "@browser must be inert inside ignore_apps"
        );

        // 1. `@browser` matches Edge on weibo.com -> wins CommsChat + Distraction, while falling
        //    through to `r-broad-thesis-dir` (`1000`) for `assign_project: Some("Thesis")`!
        let mut s_edge = seg("msedge.exe", "Edge", "热搜 - 微博", None, Some("weibo.com"));
        s_edge.path_id = Some(pid_edge);
        let cls_edge = eng.classify(&s_edge);
        assert_eq!(cls_edge.category, Category::CommsChat);
        assert!(cls_edge.is_distraction);
        assert_eq!(
            cls_edge.project.as_deref(),
            Some("Thesis"),
            "winning rule with assign_project: None must fall through to lower-priority project rule"
        );

        // 2. Priority ladder: `1200` (`python.exe + D:\Work`) beats `1100` plain quick-assign (`python.exe`),
        //    while `C:\Python312\python.exe` hits `1100` plain quick-assign (`ResearchWeb`)!
        let mut s_py_work = seg("python.exe", "Python", "train.py", None, None);
        s_py_work.path_id = Some(pid_py_work);
        let cls_py_work = eng.classify(&s_py_work);
        assert_eq!(cls_py_work.category, Category::Engineering);
        assert_eq!(cls_py_work.project.as_deref(), Some("WorkVenv"));

        let mut s_py_other = seg("python.exe", "Python", "repl.py", None, None);
        s_py_other.path_id = Some(pid_py_other);
        let cls_py_other = eng.classify(&s_py_other);
        assert_eq!(cls_py_other.category, Category::ResearchWeb);
    }

    #[test]
    fn focus_group_cap_crud_editor_dsl_and_folder_folding() {
        // Choice 1A: empty focus_groups by default
        let mut cfg = default_rules_config();
        assert!(cfg.focus_groups.is_empty());

        // DSL parsing: UNC `\\`, trailing `\"` inside quoted dir, bare path ahead of `.exe`, mixed tokens
        let sel = RuleSelector::parse_editor_text(
            r#"dir:"D:\Work\My Project\" dir:"\\nas\team\tools" python.exe !dir:"D:\Work\My Project\tmp" Deep Learning"#,
            true,
        )
        .expect("parse complex selector");
        assert_eq!(
            sel.match_path,
            vec![r"D:\Work\My Project".to_string(), r"\\nas\team\tools".to_string()]
        );
        assert_eq!(sel.match_app, vec!["python.exe".to_string()]);
        assert_eq!(sel.exclude_path, vec![r"D:\Work\My Project\tmp".to_string()]);
        assert_eq!(sel.match_title_contains, vec!["Deep Learning".to_string()]);

        let formatted = sel.format_editor_text();
        let reparsed = RuleSelector::parse_editor_text(&formatted, true).expect("round-trip DSL");
        assert_eq!(reparsed, sel);

        // Bare unquoted rooted path with `.exe` must route to `match_path` (NOT `match_app`)
        let bare_exe_path =
            RuleSelector::parse_editor_text(r"D:\Tools\Runner\my.tool.exe", true).unwrap();
        assert_eq!(
            bare_exe_path.match_path,
            vec![r"D:\Tools\Runner\my.tool.exe".to_string()]
        );
        assert!(bare_exe_path.match_app.is_empty());

        // Folder folding for MSIX / Scoop / Squirrel + OS directory safety guard
        assert_eq!(
            fold_install_folder_for_rule(
                r"C:\Program Files\WindowsApps\Mozilla.Firefox_133.0.0_x64__n80bbvh6b1yt2\VFS\ProgramFiles\Firefox\firefox.exe"
            ),
            Some(r"C:\Program Files\WindowsApps\Mozilla.Firefox_*_n80bbvh6b1yt2".to_string())
        );
        assert_eq!(
            fold_install_folder_for_rule(r"C:\Users\dev\scoop\apps\zotero\7.0.11\zotero.exe"),
            Some(r"C:\Users\dev\scoop\apps\zotero".to_string())
        );
        assert_eq!(
            fold_install_folder_for_rule(r"C:\Users\dev\AppData\Local\Obsidian\app-1.7.7\Obsidian.exe"),
            Some(r"C:\Users\dev\AppData\Local\Obsidian".to_string())
        );
        assert!(is_system_os_directory(r"C:\Windows\System32"));
        assert!(is_system_os_directory(r"C:\Program Files"));
        assert!(is_system_os_directory(r"C:\Users\dev\AppData\Local"));
        assert!(!is_system_os_directory(r"C:\Program Files\Zotero\zotero.exe"));
        assert!(!is_system_os_directory(r"C:\Users\dev\AppData\Local\Obsidian"));
        assert!(!is_system_os_directory(r"D:\Work\daydial"));

        // 32-enabled FocusGroup cap + legacy `anchors`/`companions` JSON migration
        let primary_sel = RuleSelector::parse_editor_text("Zotero.exe", true).unwrap();
        let comp_sel = RuleSelector::parse_editor_text("dom:cnki.net", true).unwrap();
        let legacy_json = r#"{"id":"fg-legacy","name":"Paper","enabled":true,"anchors":[{"match_app":["Zotero.exe"]}],"companions":[{"match_domain":["cnki.net"]},{"match_app":["Zotero.exe"]}]}"#;
        let migrated: FocusGroup =
            serde_json::from_str(legacy_json).expect("deserialize legacy anchors/companions");
        assert_eq!(migrated.members, vec![primary_sel.clone(), comp_sel.clone()]);

        for i in 0..MAX_ENABLED_FOCUS_GROUPS {
            upsert_focus_group(
                &mut cfg,
                FocusGroup {
                    id: format!("fg-{i:02}"),
                    name: format!("Group {i}"),
                    enabled: true,
                    members: vec![primary_sel.clone(), comp_sel.clone()],
                },
            )
            .expect("within 32 enabled cap");
        }
        // 33rd enabled group rejected, disabled 33rd group allowed (and enabling it later rejected)
        assert!(upsert_focus_group(
            &mut cfg,
            FocusGroup {
                id: "fg-33".into(),
                name: "Overflow".into(),
                enabled: true,
                members: vec![primary_sel.clone()],
            },
        )
        .is_err());
        upsert_focus_group(
            &mut cfg,
            FocusGroup {
                id: "fg-33-off".into(),
                name: "Disabled 33rd".into(),
                enabled: false,
                members: vec![primary_sel],
            },
        )
        .expect("disabled 33rd group allowed");
        assert!(set_focus_group_enabled(&mut cfg, "fg-33-off", true).is_err());

        // GroupMembership bitmask populated even on manually overridden `cat_id` segment
        let eng = RuleEngine::from_config(cfg.clone());
        let mut s_zot = seg("Zotero.exe", "Zotero", "Paper", None, None);
        s_zot.manual = true;
        s_zot.cat = Some(Category::ResearchWeb);
        s_zot.cat_id = Some("research_web".into());
        let cls_zot = eng.classify_meta(&s_zot);
        assert_eq!(cls_zot.groups.members, u32::MAX);
        assert!(remove_focus_group(&mut cfg, "fg-33-off"));
    }

    #[test]
    fn steam_cross_drive_folder_rule_and_single_app_blender_1100_override() {
        let mut cfg = default_rules_config();
        let mut dict = AppPathDict::default();
        let (pid_c_game, _) = dict
            .upsert_entry(
                "Hades.exe",
                r"C:\Program Files (x86)\Steam\steamapps\common\Hades\x64\Hades.exe",
                None,
            )
            .unwrap();
        let (pid_d_game, _) = dict
            .upsert_entry(
                "b1-Win64-Shipping.exe",
                r"D:\SteamLibrary\steamapps\common\BlackMythWukong\b1\Binaries\Win64\b1-Win64-Shipping.exe",
                None,
            )
            .unwrap();
        let (pid_e_game, _) = dict
            .upsert_entry(
                "eldenring.exe",
                r"E:\Games\Steam\steamapps\common\ELDEN RING\Game\eldenring.exe",
                None,
            )
            .unwrap();
        let (pid_blender, _) = dict
            .upsert_entry(
                "blender.exe",
                r"D:\SteamLibrary\steamapps\common\Blender\blender.exe",
                None,
            )
            .unwrap();

        // 1. 1-click Steam Library rule (`steamapps\common`, priority 1000 -> `games_play`)
        let steam_rule_id = upsert_plain_folder_rule(
            &mut cfg,
            r"steamapps\common",
            Category::Uncategorized,
            Some("games_play"),
        )
        .expect("create steamapps\\common rule");
        assert!(
            !steam_rule_id.to_lowercase().contains("steam"),
            "rule ID must remain opaque FNV-1a: {steam_rule_id}"
        );

        // 2. User sets Steam `blender.exe` individually on Today (`priority 1100` -> `design_writing`)
        quick_assign_app_category(
            &mut cfg,
            "blender.exe",
            None,
            Category::DesignWriting,
            Some("design_writing"),
        );

        let eng = RuleEngine::from_config_with_paths(
            cfg.clone(),
            PathIndex::from_dict(&dict),
            BTreeMap::new(),
        );

        for (exe, pid) in [
            ("Hades.exe", pid_c_game),
            ("b1-Win64-Shipping.exe", pid_d_game),
            ("eldenring.exe", pid_e_game),
        ] {
            let mut s = seg(exe, exe, "Game", None, None);
            s.path_id = Some(pid);
            let cls = eng.classify_meta(&s);
            assert_eq!(cls.category_id.as_deref(), Some("games_play"), "{exe} should match cross-drive Steam rule");
            assert_eq!(cls.focus_role, FocusRole::Distraction);
            assert!(cls.is_distraction);
        }

        let mut s_blender = seg("blender.exe", "Blender", "scene.blend - Blender", None, None);
        s_blender.path_id = Some(pid_blender);
        let cls_b = eng.classify_meta(&s_blender);
        assert_eq!(cls_b.category, Category::DesignWriting);
        assert_eq!(cls_b.category_id.as_deref(), Some("design_writing"));
        assert_eq!(cls_b.focus_role, FocusRole::Deep);
        assert!(!cls_b.is_distraction, "1100 single-app Blender override must beat 1000 Steam folder rule");
    }

    #[test]
    fn library_root_lifting_common_parent_aggregation_and_games_play_upgrade() {
        use crate::model::{builtin_category_def_labels, DashboardSnapshot, LanguageMode};
        use crate::privacy::Redactor;

        // 1. Legacy v0.4.1 6-category config auto-upgrades with `games_play` inserted before `uncategorized`
        let mut legacy = RulesConfig {
            categories: default_categories()
                .into_iter()
                .filter(|c| c.id != "games_play")
                .collect(),
            ..RulesConfig::default()
        };
        assert_eq!(legacy.categories.len(), 6);
        ensure_builtin_categories(&mut legacy);
        assert_eq!(legacy.categories.len(), 7);
        assert_eq!(legacy.categories[5].id, "games_play");
        assert_eq!(legacy.categories[6].id, "uncategorized");
        let gp = &legacy.categories[5];
        assert_eq!(gp.display_name(false), "游戏与娱乐");
        assert_eq!(gp.display_name(true), "Games & Play");
        assert_eq!(gp.display_short_name(false), "游戏");
        assert_eq!(gp.display_short_name(true), "Games");
        assert!(builtin_category_def_labels("games_play").is_some());
        assert!(set_builtin_category_hidden(&mut legacy, "games_play", true));
        assert!(reset_builtin_category(&mut legacy, "games_play"));
        assert!(!legacy.categories[5].hidden);

        // 2. Hierarchy lifting across Steam, Epic, Xbox, GOG, WeGame, Ubisoft, Scoop, JetBrains, Adobe, generic
        let steam_opts = suggest_folder_hierarchy_for_path(
            r"D:\SteamLibrary\steamapps\common\BlackMythWukong\b1\Binaries\Win64\b1-Win64-Shipping.exe",
        );
        assert_eq!(steam_opts[0].pattern, r"steamapps\common");
        assert_eq!(steam_opts[0].recommended_category_id.as_deref(), Some("games_play"));
        assert!(steam_opts[0].is_game_library);
        assert_eq!(steam_opts[1].pattern, r"D:\SteamLibrary\steamapps\common");
        assert_eq!(steam_opts[2].pattern, r"D:\SteamLibrary\steamapps\common\BlackMythWukong");

        for (sample_path, expected_root, is_game) in [
            (r"D:\Epic Games\AlanWake2\AlanWake2.exe", r"D:\Epic Games", true),
            (r"C:\XboxGames\Forza\Content\Forza.exe", r"C:\XboxGames", true),
            (r"D:\GOG Galaxy\Games\Cyberpunk 2077\bin\x64\Cyberpunk2077.exe", r"D:\GOG Galaxy\Games", true),
            (r"E:\WeGameApps\rail_apps\LoL\Client.exe", r"E:\WeGameApps", true),
            (r"D:\Games\IndieTitle\game.exe", r"D:\Games", true),
            (r"C:\Users\alice\scoop\apps\zotero\7.0.11\zotero.exe", r"C:\Users\alice\scoop\apps", false),
            (r"C:\Program Files\JetBrains\RustRover 2024.3\bin\rustrover64.exe", r"C:\Program Files\JetBrains", false),
            (r"C:\Program Files\Adobe\Adobe Photoshop 2025\Photoshop.exe", r"C:\Program Files\Adobe", false),
        ] {
            let opts = suggest_folder_hierarchy_for_path(sample_path);
            assert_eq!(opts[0].pattern, expected_root, "failed root lift for {sample_path}");
            assert_eq!(opts[0].is_game_library, is_game);
            assert!(opts[0].is_library_root);
        }

        // Generic multi-level path excludes OS/system roots (`%LOCALAPPDATA%\Programs` excluded!)
        assert!(is_system_os_directory(r"C:\Users\alice\AppData\Local\Programs"));
        let generic = suggest_folder_hierarchy_for_path(r"D:\Tools\Media\mpv\mpv.exe");
        let generic_pats: Vec<&str> = generic.iter().map(|o| o.pattern.as_str()).collect();
        assert_eq!(
            generic_pats,
            vec![r"D:\Tools", r"D:\Tools\Media", r"D:\Tools\Media\mpv"]
        );

        // 3. Common parent grouping (`>= 2` apps) + panel-probed library discovery
        let mut dict = AppPathDict::default();
        let _ = dict.upsert_entry("mpv.exe", r"D:\Tools\Media\mpv\mpv.exe", None);
        let _ = dict.upsert_entry("ShareX.exe", r"D:\Tools\Capture\ShareX\ShareX.exe", None);
        let _ = dict.upsert_entry("Obsidian.exe", r"C:\Users\alice\scoop\apps\obsidian\current\Obsidian.exe", None);
        let probed = vec![r"C:\Program Files (x86)\Steam\steamapps\common".to_string()];

        let cands = discover_folder_candidates(&legacy, &dict.entries, &BTreeMap::new(), &probed);
        assert!(cands.iter().any(|c| c.pattern == r"steamapps\common" && c.is_game_library));
        assert!(cands.iter().any(|c| c.pattern == r"C:\Users\alice\scoop\apps" && c.matched_app_count == 1));
        assert!(cands.iter().any(|c| c.pattern == r"D:\Tools" && c.matched_app_count == 2));

        // Configuring `steamapps\common` removes Steam from unconfigured candidates
        let _ = upsert_plain_folder_rule(&mut legacy, r"steamapps\common", Category::Uncategorized, Some("games_play"));
        let cands_after = discover_folder_candidates(&legacy, &dict.entries, &BTreeMap::new(), &probed);
        assert!(!cands_after.iter().any(|c| c.pattern == r"steamapps\common"));

        // 4. Privacy Mode (`P`) scrubs `detected_library_dirs` and `app_path_dict` while preserving unmodified `games_play`
        let raw_snap = DashboardSnapshot {
            rules: legacy,
            app_path_dict: dict.entries,
            detected_library_dirs: probed,
            ..DashboardSnapshot::default()
        };
        let mut red = Redactor::new(true, LanguageMode::Zh);
        let red_snap = red.redact_snapshot(&raw_snap);
        assert!(red_snap.app_path_dict.is_empty());
        assert!(red_snap.detected_library_dirs.is_empty());
        assert!(red_snap.rules.categories.iter().any(|c| c.id == "games_play" && c.name == "游戏与娱乐"));
        let json = serde_json::to_string(&red_snap).unwrap();
        assert!(!json.to_lowercase().contains("steamapps"));
        assert!(!json.to_lowercase().contains("alice"));
    }
}
