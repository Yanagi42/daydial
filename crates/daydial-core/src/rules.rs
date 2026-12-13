//! Zero-regex priority rule engine, `*` wildcard glob matcher, cross-app
//! `project_aliases` unification, built-in Windows ruleset, live CRUD helpers,
//! and deterministic FNV-1a `rules_hash`.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use crate::mini_regex::MiniRegex;
use crate::model::{
    ActivitySegment, Category, CategoryDef, ClassifiedSegment, FocusRole, MatchRule, ProjectMeta,
    RulesConfig, SegmentState, CATEGORY_COLOR_KEYS,
};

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
/// Supports exact match, `*`/`?` wildcards, and linear-time `re:<regex>`.
pub fn match_app_pattern(pattern: &str, app_exe: &str, app_name: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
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
}

/// Zero-allocation borrowed classification metadata used on hot analytics & search paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BorrowedClassification<'a> {
    pub category: Category,
    pub category_id: &'a str,
    pub focus_role: FocusRole,
    pub project: Option<&'a str>,
    pub is_distraction: bool,
}

#[derive(Debug, Clone)]
enum CompiledAppPattern {
    Exact(String),
    Glob(String),
    Regex(MiniRegex),
}

impl CompiledAppPattern {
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
        } else {
            Some(Self::Exact(pat.to_string()))
        }
    }

    #[inline]
    fn matches(&self, app_exe: &str, app_stem: Option<&str>, app_name: &str) -> bool {
        match self {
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

struct ClassifyContext<'a> {
    seg: &'a ActivitySegment,
    app_stem: Option<&'a str>,
    effective_dom: Option<Option<(Cow<'a, str>, &'a str)>>,
    title_has_dot: Option<bool>,
    title_lower: Option<String>,
}

impl<'a> ClassifyContext<'a> {
    #[inline]
    fn new(seg: &'a ActivitySegment) -> Self {
        Self {
            seg,
            app_stem: strip_exe_suffix(&seg.app),
            effective_dom: None,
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
    fn title_has_dot(&mut self) -> bool {
        *self
            .title_has_dot
            .get_or_insert_with(|| memchr::memchr(b'.', self.seg.title.as_bytes()).is_some())
    }
}

#[derive(Debug, Clone)]
struct CompiledRule {
    rule: MatchRule,
    /// True when this is a built-in rule whose classification or match parameters
    /// have been edited by the user away from factory defaults.
    modified_builtin: bool,
    has_app: bool,
    has_dom: bool,
    has_title: bool,
    app_patterns: Vec<CompiledAppPattern>,
    dom_patterns: Vec<CompiledDomainPattern>,
    title_patterns: Vec<CompiledTitlePattern>,
    exclude_app_patterns: Vec<CompiledAppPattern>,
    exclude_dom_patterns: Vec<CompiledDomainPattern>,
    exclude_title_patterns: Vec<CompiledTitlePattern>,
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
    fn matches(&self, ctx: &mut ClassifyContext<'_>) -> bool {
        if !self.has_app && !self.has_dom && !self.has_title {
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
        // Exclusion clauses: if ANY configured exclusion matches, disqualify this rule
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

/// Compiled high-speed rule & project alias engine.
#[derive(Debug, Clone)]
pub struct RuleEngine {
    config: RulesConfig,
    compiled: Vec<CompiledRule>,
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
    hash: String,
}

impl RuleEngine {
    pub fn from_config(mut config: RulesConfig) -> Self {
        let suppress_missing_builtins = !config.rules.is_empty() || !config.categories.is_empty();
        ensure_builtin_categories(&mut config);
        let mut engine = Self {
            config,
            compiled: Vec::new(),
            suppressed_rules: Vec::new(),
            suppress_missing_builtins,
            compiled_ignore_apps: Vec::new(),
            alias_lookup: HashMap::new(),
            title_aliases: Vec::new(),
            project_meta_lookup: HashMap::new(),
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

    /// Zero-allocation classification returning borrowed references into `self` and `seg`.
    pub(crate) fn classify_borrowed<'a>(&'a self, seg: &'a ActivitySegment) -> BorrowedClassification<'a> {
        if seg.state.is_away() {
            return BorrowedClassification {
                category: Category::IdleAfk,
                category_id: Category::IdleAfk.builtin_id(),
                focus_role: FocusRole::Neutral,
                project: None,
                is_distraction: false,
            };
        }

        // Sentinel: `Some("")` means a per-segment `SegmentOverride` explicitly cleared project
        // ownership — skip rule `assign_project`, raw hint, and title alias inference.
        let proj_explicitly_cleared = seg.proj.as_deref() == Some("");

        // 0. Per-segment explicit override or manual offline activity (`cat_id` or `manual`)
        //    takes top precedence over app/domain rules so single-segment edits never mutate rules.
        let explicit_seg_cat_id = seg.cat_id.as_deref().filter(|s| !s.trim().is_empty());
        if explicit_seg_cat_id.is_some() || seg.manual {
            let mut title_lower = None;
            let raw_project: Option<&'a str> = if proj_explicitly_cleared {
                None
            } else {
                seg.proj
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| self.infer_project_from_title_ref(&seg.title, &mut title_lower))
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
            };
        }

        let mut ctx = ClassifyContext::new(seg);
        let matched = self.compiled.iter().find(|r| r.matches(&mut ctx));

        // 1. Resolve raw project candidate: explicit rule > segment hint > alias scan in title
        let raw_project: Option<&'a str> = if proj_explicitly_cleared {
            None
        } else {
            matched
                .and_then(|r| r.rule.assign_project.as_deref())
                .filter(|s| !s.trim().is_empty())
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

        BorrowedClassification {
            category,
            category_id: cat_def_id,
            focus_role,
            project,
            is_distraction,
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
        let has_app = !rule.match_app.is_empty();
        let has_dom = !rule.match_domain.is_empty();
        let has_title = !rule.match_title_contains.is_empty();
        let app_patterns: Vec<CompiledAppPattern> = rule
            .match_app
            .iter()
            .filter_map(|p| CompiledAppPattern::compile(p))
            .collect();
        let dom_patterns: Vec<CompiledDomainPattern> = rule
            .match_domain
            .iter()
            .filter_map(|p| CompiledDomainPattern::compile(p))
            .collect();
        let title_patterns: Vec<CompiledTitlePattern> = rule
            .match_title_contains
            .iter()
            .filter_map(|p| CompiledTitlePattern::compile(p))
            .collect();
        let exclude_app_patterns: Vec<CompiledAppPattern> = rule
            .exclude_app
            .iter()
            .filter_map(|p| CompiledAppPattern::compile(p))
            .collect();
        let exclude_dom_patterns: Vec<CompiledDomainPattern> = rule
            .exclude_domain
            .iter()
            .filter_map(|p| CompiledDomainPattern::compile(p))
            .collect();
        let exclude_title_patterns: Vec<CompiledTitlePattern> = rule
            .exclude_title_contains
            .iter()
            .filter_map(|p| CompiledTitlePattern::compile(p))
            .collect();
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
            has_app,
            has_dom,
            has_title,
            app_patterns,
            dom_patterns,
            title_patterns,
            exclude_app_patterns,
            exclude_dom_patterns,
            exclude_title_patterns,
            matched_is_distraction,
        }
    }

    fn rebuild_indices(&mut self) {
        // 1. Compile and sort enabled rules deterministically:
        //    tier desc (custom user > modified built-in > factory built-in)
        //    -> priority desc -> id asc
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
                .then_with(|| a.rule.id.cmp(&b.rule.id))
        });
        self.compiled = compiled;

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

        self.compiled_ignore_apps = self
            .config
            .ignore_apps
            .iter()
            .filter_map(|p| CompiledAppPattern::compile(p))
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

        // 3. Recompute deterministic FNV-1a 64-bit rules hash
        self.hash = compute_rules_hash(&self.config);
    }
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

/// Default 6 built-in active categories (aligned with Swiss dual-theme swatches).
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

/// Ensure all 6 built-in categories exist in `rules.categories` without losing user edits
/// or custom categories (automatically upgrades legacy `rules.json` files lacking `categories`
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

/// One-click quick-assign from Today's `应用与活动` list:
/// Creates or updates a high-priority custom rule matching `domain` (when `Some`, e.g.
/// `github.com`, `bilibili.com`) or `app_exe` (when `None`, e.g. `WeChat.exe`, `CalculatorApp.exe`),
/// syncing `mark_distraction` to the target category's `FocusRole == Distraction`.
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
        let rule_id = if slug.is_empty() {
            format!("user-quick-dom-{}", fnv1a_32_hex(&norm_dom))
        } else {
            format!("user-quick-dom-{slug}")
        };
        let new_rule = MatchRule {
            id: rule_id.clone(),
            priority: 1100,
            enabled: true,
            builtin: false,
            match_app: Vec::new(),
            match_domain: vec![norm_dom.clone()],
            match_title_contains: Vec::new(),
            exclude_app: Vec::new(),
            exclude_domain: Vec::new(),
            exclude_title_contains: Vec::new(),
            assign_category: assign_cat,
            category_id: Some(resolved.id),
            assign_project: None,
            mark_distraction: Some(is_distraction),
        };
        if let Some(slot) = rules.rules.iter_mut().find(|r| {
            r.id == rule_id
                || (!r.builtin
                    && r.match_app.is_empty()
                    && r.match_title_contains.is_empty()
                    && r.match_domain.len() == 1
                    && normalize_domain(&r.match_domain[0]) == norm_dom)
        }) {
            *slot = new_rule;
        } else {
            rules.rules.push(new_rule);
        }
        return;
    }

    let exe = app_exe.trim();
    if exe.is_empty() {
        return;
    }
    let slug = slugify_ascii(&exe.to_ascii_lowercase());
    let rule_id = if slug.is_empty() {
        format!("user-quick-app-{}", fnv1a_32_hex(&exe.to_ascii_lowercase()))
    } else {
        format!("user-quick-app-{slug}")
    };
    let new_rule = MatchRule {
        id: rule_id.clone(),
        priority: 1100,
        enabled: true,
        builtin: false,
        match_app: vec![exe.to_string()],
        match_domain: Vec::new(),
        match_title_contains: Vec::new(),
        exclude_app: Vec::new(),
        exclude_domain: Vec::new(),
        exclude_title_contains: Vec::new(),
        assign_category: assign_cat,
        category_id: Some(resolved.id),
        assign_project: None,
        mark_distraction: Some(is_distraction),
    };
    if let Some(slot) = rules.rules.iter_mut().find(|r| {
        r.id == rule_id
            || (!r.builtin
                && r.match_domain.is_empty()
                && r.match_title_contains.is_empty()
                && r.match_app.len() == 1
                && r.match_app[0].eq_ignore_ascii_case(exe))
    }) {
        *slot = new_rule;
    } else {
        rules.rules.push(new_rule);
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
        exclude_app: Vec::new(),
        exclude_domain: Vec::new(),
        exclude_title_contains: Vec::new(),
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
        && a.exclude_app == b.exclude_app
        && a.exclude_domain == b.exclude_domain
        && a.exclude_title_contains == b.exclude_title_contains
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
        assert_eq!(cfg.categories.len(), 6);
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec!["vlog".into(), "re:music|音乐".into()],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
}
