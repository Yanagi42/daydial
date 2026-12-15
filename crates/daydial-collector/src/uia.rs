//! Opt-in (`false` default) low-priority COM MTA UIA browser address bar reader
//! with DOM pruning (`UIA_DocumentControlTypeId` skip), bounded `(HWND, title_hash)` cache,
//! and strict hostname-only privacy sanitizer.
//!
//! Zero threads and zero `UIAutomationCore.dll` loaded when `enable_browser_uia == false`.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{BSTR, Interface, VARIANT};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationElement, IUIAutomationTreeWalker, IUIAutomationValuePattern,
    UIA_AccessKeyPropertyId, UIA_AutomationIdPropertyId, UIA_ButtonControlTypeId,
    UIA_CONTROLTYPE_ID, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId,
    UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_ValuePatternId,
    UIA_ValueValuePropertyId,
};

use crate::title::{is_chromium_browser_exe, is_gecko_browser_exe};
use crate::traits::{CollectorEvent, RawHwnd};

const UIA_CACHE_CAP: usize = 256;
const UIA_CACHE_TTL: Duration = Duration::from_secs(300);
const UIA_NEGATIVE_TTL: Duration = Duration::from_secs(8);
const UIA_MAX_DEPTH: usize = 12;
const UIA_MAX_NODES: usize = 320;
const UIA_CONN_TIMEOUT_MS: u32 = 150;
const UIA_TX_TIMEOUT_MS: u32 = 250;

/// Strict privacy sanitizer: extracts ONLY lowercase hostname/domain from an address-bar string.
/// Strips scheme, userinfo, port, path, query, fragment, and `www.`; rejects internal schemes,
/// local paths, and omnibox search queries.
pub fn extract_domain_only(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return None;
    }
    // Reject omnibox search text (contains whitespace)
    if trimmed.chars().any(char::is_whitespace) {
        return None;
    }

    let lower_prefix = trimmed.to_ascii_lowercase();
    for forbidden in [
        "about:",
        "chrome:",
        "edge:",
        "brave:",
        "vivaldi:",
        "opera:",
        "arc:",
        "moz-extension:",
        "chrome-extension:",
        "extension:",
        "file:",
        "data:",
        "javascript:",
        "view-source:",
        "devtools:",
        "blob:",
    ] {
        if lower_prefix.starts_with(forbidden) {
            return None;
        }
    }

    // Strip optional http:// or https:// scheme (Chromium hides https:// in the address bar)
    let after_scheme = if let Some(rest) = strip_scheme_icase(trimmed, "https://") {
        rest
    } else if let Some(rest) = strip_scheme_icase(trimmed, "http://") {
        rest
    } else if trimmed.contains("://") {
        // Reject unknown non-HTTP schemes
        return None;
    } else {
        trimmed
    };

    // Cut path, query, and fragment immediately
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty() {
        return None;
    }

    // Strip userinfo (`user:pass@host`)
    let host_port = match authority.rfind('@') {
        Some(idx) => &authority[idx + 1..],
        None => authority,
    };
    if host_port.is_empty() {
        return None;
    }

    // Strip port (handling bracketed IPv6 `[::1]:8080`)
    let host_raw = if let Some(rest) = host_port.strip_prefix('[') {
        let close = rest.find(']')?;
        &rest[..close]
    } else {
        match host_port.rsplit_once(':') {
            Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
            Some(_) => return None,
            None => host_port,
        }
    };

    let host_lower = host_raw.trim_end_matches('.').to_ascii_lowercase();
    let host = host_lower.strip_prefix("www.").unwrap_or(&host_lower);
    if host.is_empty() || host.len() > 253 {
        return None;
    }

    if host == "localhost" || is_ipv4_literal(host) || is_ipv6_literal(host) {
        return Some(host.to_string());
    }

    // Validate LDH domain with at least one dot and non-empty alphabetic TLD
    if !host.contains('.') || host.starts_with('.') || host.contains("..") {
        return None;
    }
    let mut labels = host.split('.');
    let mut last_label = "";
    for label in &mut labels {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return None;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
        last_label = label;
    }
    // Require TLD to have >= 2 chars and not all digits (rejects e.g. `1.2` or `foo.1`)
    if last_label.len() < 2 || last_label.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    Some(host.to_string())
}

fn strip_scheme_icase<'a>(s: &'a str, scheme: &str) -> Option<&'a str> {
    let prefix = s.as_bytes().get(..scheme.len())?;
    if prefix.eq_ignore_ascii_case(scheme.as_bytes()) {
        debug_assert!(s.is_char_boundary(scheme.len()));
        s.get(scheme.len()..)
    } else {
        None
    }
}

fn is_ipv4_literal(host: &str) -> bool {
    let mut parts = host.split('.');
    let mut count = 0usize;
    for p in &mut parts {
        if p.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

fn is_ipv6_literal(host: &str) -> bool {
    host.contains(':') && host.bytes().all(|b| b.is_ascii_hexdigit() || b == b':')
}

/// Bounded `(HWND, title_hash)` domain cache with 5-minute positive TTL and short 8s negative
/// backoff (stores ONLY sanitized hostnames; prevents a single transient `None` from poisoning 5m).
#[derive(Debug)]
pub struct UiaDomainCache {
    cap: usize,
    ttl: Duration,
    negative_ttl: Duration,
    map: HashMap<(RawHwnd, u64), (Option<String>, Instant, u64)>,
    next_seq: u64,
}

impl Default for UiaDomainCache {
    fn default() -> Self {
        Self::new_with_negative_ttl(UIA_CACHE_CAP, UIA_CACHE_TTL, UIA_NEGATIVE_TTL)
    }
}

impl UiaDomainCache {
    pub fn new(cap: usize, ttl: Duration) -> Self {
        Self::new_with_negative_ttl(cap, ttl, ttl.min(UIA_NEGATIVE_TTL))
    }

    pub fn new_with_negative_ttl(cap: usize, ttl: Duration, negative_ttl: Duration) -> Self {
        Self {
            cap: cap.max(1),
            ttl,
            negative_ttl,
            map: HashMap::new(),
            next_seq: 0,
        }
    }

    #[inline]
    fn effective_ttl(&self, val: &Option<String>) -> Duration {
        if val.is_some() {
            self.ttl
        } else {
            self.negative_ttl
        }
    }

    pub fn get(&mut self, hwnd: RawHwnd, title_hash: u64, now: Instant) -> Option<Option<String>> {
        let key = (hwnd, title_hash);
        if let Some((val, inserted_at, _)) = self.map.get(&key) {
            let effective_ttl = self.effective_ttl(val);
            if now.duration_since(*inserted_at) <= effective_ttl {
                return Some(val.clone());
            }
            self.map.remove(&key);
        }
        None
    }

    pub fn insert(&mut self, hwnd: RawHwnd, title_hash: u64, domain: Option<String>, now: Instant) {
        let key = (hwnd, title_hash);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.map.contains_key(&key) {
            self.map.insert(key, (domain, now, seq));
            return;
        }
        if self.map.len() >= self.cap {
            let ttl = self.ttl;
            let negative_ttl = self.negative_ttl;
            self.map.retain(|_, (val, inserted_at, _)| {
                let effective = if val.is_some() { ttl } else { negative_ttl };
                now.duration_since(*inserted_at) <= effective
            });
            while self.map.len() >= self.cap {
                let Some(oldest_key) = self
                    .map
                    .iter()
                    .min_by_key(|(_, (_, _, s))| *s)
                    .map(|(k, _)| *k)
                else {
                    break;
                };
                self.map.remove(&oldest_key);
            }
        }
        self.map.insert(key, (domain, now, seq));
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

#[derive(Debug, Clone)]
struct UiaRequest {
    hwnd: RawHwnd,
    title_hash: u64,
    exe_lower: String,
}

struct UiaSlot {
    pending: Option<UiaRequest>,
    shutdown: bool,
}

/// Handle to the opt-in `daydial-uia` background thread.
/// NEVER created when `enable_browser_uia == false`.
pub struct UiaReaderHandle {
    slot: Arc<(Mutex<UiaSlot>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

impl UiaReaderHandle {
    /// Spawns the low-priority `daydial-uia` thread (`BELOW_NORMAL`, 128 KiB stack, COM MTA).
    pub fn start(tx: SyncSender<CollectorEvent>) -> Result<Self, String> {
        let slot = Arc::new((
            Mutex::new(UiaSlot {
                pending: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let slot_bg = Arc::clone(&slot);

        let join = thread::Builder::new()
            .name("daydial-uia".into())
            .stack_size(128 * 1024)
            .spawn(move || run_uia_worker(slot_bg, tx))
            .map_err(|e| format!("failed to spawn daydial-uia thread: {e}"))?;

        Ok(Self {
            slot,
            join: Some(join),
        })
    }

    /// Enqueues a latest-wins address-bar domain probe (never blocks, overwrites any stale probe).
    pub fn request_probe(&self, hwnd: RawHwnd, title_hash: u64, exe_lower: String) {
        let (lock, cvar) = &*self.slot;
        if let Ok(mut guard) = lock.lock() {
            if !guard.shutdown {
                guard.pending = Some(UiaRequest {
                    hwnd,
                    title_hash,
                    exe_lower,
                });
                cvar.notify_one();
            }
        }
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        let (lock, cvar) = &*self.slot;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            guard.pending = None;
            cvar.notify_one();
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for UiaReaderHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

struct ComMtaGuard(bool);

impl ComMtaGuard {
    fn init() -> Self {
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self(ok)
    }
}

impl Drop for ComMtaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn run_uia_worker(slot: Arc<(Mutex<UiaSlot>, Condvar)>, tx: SyncSender<CollectorEvent>) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let _com = ComMtaGuard::init();

    let Some(uia) = create_uia_instance() else {
        return;
    };
    let Some(walker) = (unsafe { uia.ControlViewWalker().ok() }) else {
        return;
    };
    let Some(cache_req) = build_cache_request(&uia) else {
        return;
    };

    let mut cache = UiaDomainCache::default();
    let (lock, cvar) = &*slot;

    loop {
        let req = {
            let Ok(mut guard) = lock.lock() else {
                break;
            };
            while guard.pending.is_none() && !guard.shutdown {
                guard = match cvar.wait(guard) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
            if guard.shutdown {
                break;
            }
            guard.pending.take()
        };

        let Some(req) = req else {
            continue;
        };

        let now = Instant::now();
        let domain = if let Some(hit) = cache.get(req.hwnd, req.title_hash, now) {
            hit
        } else {
            let probed = probe_browser_domain(&uia, &walker, &cache_req, &req);
            cache.insert(req.hwnd, req.title_hash, probed.clone(), now);
            probed
        };

        if let Some(dom) = domain {
            let _ = tx.try_send(CollectorEvent::DomainEnriched {
                hwnd: req.hwnd,
                title_hash: req.title_hash,
                domain: dom,
            });
        }
    }
}

fn create_uia_instance() -> Option<IUIAutomation> {
    unsafe {
        if let Ok(uia2) = CoCreateInstance::<_, IUIAutomation2>(
            &CUIAutomation8,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            let _ = uia2.SetAutoSetFocus(false);
            let _ = uia2.SetConnectionTimeout(UIA_CONN_TIMEOUT_MS);
            let _ = uia2.SetTransactionTimeout(UIA_TX_TIMEOUT_MS);
            return uia2.cast::<IUIAutomation>().ok();
        }
        CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
    }
}

fn build_cache_request(uia: &IUIAutomation) -> Option<IUIAutomationCacheRequest> {
    unsafe {
        let req = uia.CreateCacheRequest().ok()?;
        let _ = req.AddProperty(UIA_ControlTypePropertyId);
        let _ = req.AddProperty(UIA_AccessKeyPropertyId);
        let _ = req.AddProperty(UIA_AutomationIdPropertyId);
        let _ = req.AddProperty(UIA_NamePropertyId);
        let _ = req.AddProperty(UIA_ValueValuePropertyId);
        let _ = req.AddPattern(UIA_ValuePatternId);
        Some(req)
    }
}

fn probe_browser_domain(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    cache_req: &IUIAutomationCacheRequest,
    req: &UiaRequest,
) -> Option<String> {
    if req.hwnd == 0 {
        return None;
    }
    let root = unsafe {
        uia.ElementFromHandleBuildCache(HWND(req.hwnd as *mut c_void), cache_req)
            .ok()?
    };

    let chromium = is_chromium_browser_exe(&req.exe_lower);
    let gecko = is_gecko_browser_exe(&req.exe_lower);
    if !chromium && !gecko {
        return None;
    }

    // Bounded BFS over browser top-chrome ONLY, explicitly pruning `UIA_DocumentControlTypeId`
    // and leaf-heavy tab/button/menu subtrees so Chrome/Edge 130+ omnibox at depth 8–10 is
    // reached in < 3ms without EVER entering the web page DOM!
    let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::with_capacity(48);
    queue.push_back((root, 0));
    let mut visited = 0usize;

    while let Some((node, depth)) = queue.pop_front() {
        visited += 1;
        if visited > UIA_MAX_NODES {
            break;
        }

        let ctrl_type = unsafe { node.CachedControlType().ok() };
        if ctrl_type.is_some_and(should_prune_uia_subtree) {
            continue;
        }

        if ctrl_type == Some(UIA_EditControlTypeId) && is_address_bar_edit(&node, chromium, gecko) {
            if let Some(raw_val) = read_element_value(&node) {
                if let Some(dom) = extract_domain_only(&raw_val) {
                    return Some(dom);
                }
            }
        }

        if depth >= UIA_MAX_DEPTH {
            continue;
        }

        let mut child = unsafe { walker.GetFirstChildElementBuildCache(&node, cache_req).ok() };
        while let Some(c) = child {
            let c_type = unsafe { c.CachedControlType().ok() };
            if !c_type.is_some_and(should_prune_uia_subtree) {
                queue.push_back((c.clone(), depth + 1));
            }
            child = unsafe { walker.GetNextSiblingElementBuildCache(&c, cache_req).ok() };
            if queue.len() > UIA_MAX_NODES {
                break;
            }
        }
    }

    None
}

#[inline]
fn should_prune_uia_subtree(ct: UIA_CONTROLTYPE_ID) -> bool {
    ct == UIA_DocumentControlTypeId
        || ct == UIA_TabControlTypeId
        || ct == UIA_TabItemControlTypeId
        || ct == UIA_ButtonControlTypeId
        || ct == UIA_MenuItemControlTypeId
        || ct == UIA_ListItemControlTypeId
        || ct == UIA_HyperlinkControlTypeId
        || ct == UIA_ImageControlTypeId
        || ct == UIA_TextControlTypeId
}

fn is_address_bar_edit(el: &IUIAutomationElement, chromium: bool, gecko: bool) -> bool {
    let auto_id = unsafe { el.CachedAutomationId().map(|b| b.to_string()).unwrap_or_default() };
    if gecko && auto_id.eq_ignore_ascii_case("urlbar-input") {
        return true;
    }
    if chromium {
        if auto_id.eq_ignore_ascii_case("view_1012") {
            return true;
        }
        let access_key = unsafe { el.CachedAccessKey().map(|b| b.to_string()).unwrap_or_default() };
        let ak_lower = access_key.to_ascii_lowercase();
        if ak_lower.contains("ctrl+l") || ak_lower.contains("alt+d") {
            return true;
        }
        let name = unsafe { el.CachedName().map(|b| b.to_string()).unwrap_or_default() };
        let nl = name.to_ascii_lowercase();
        if nl.contains("address and search bar")
            || nl.contains("address bar")
            || nl.contains("search or enter web address")
            || name.contains("地址和搜索栏")
            || name.contains("地址栏")
            || name.contains("搜索或输入网页地址")
            || nl == "address"
            || nl.contains("search with")
        {
            return true;
        }
    }
    false
}

/// Extract a UTF-8 `String` from a COM `VT_BSTR` `VARIANT` directly without invoking
/// `BSTR::try_from(&VARIANT)` (which pulls `propsys.dll` into the static PE IAT).
fn variant_bstr_to_string(var: &VARIANT) -> Option<String> {
    const VT_BSTR: u16 = 8;
    let raw = var.as_raw();
    // SAFETY:
    // - `raw` points to a valid initialized COM `VARIANT` owned by `var`.
    // - Reading the discriminant `raw.Anonymous.Anonymous.vt` is always valid on an
    //   initialized `VARIANT` (`VARIANT_0_0` is the standard tag header in `oaidl.h`).
    // - Only when `vt == VT_BSTR (8)` do we read the `bstrVal` union arm, which by the
    //   COM `VARIANT` ABI contract is either null or a valid `SysAllocString*`-allocated
    //   BSTR owned by `var` for the duration of this borrow.
    // - Wrapping `BSTR::from_raw(ptr)` in `ManuallyDrop` ensures we only borrow the BSTR
    //   to decode its UTF-16 contents via `oleaut32!SysStringLen` and never call
    //   `SysFreeString`, leaving ownership exclusively to `VARIANT::drop` (`VariantClear`).
    unsafe {
        if raw.Anonymous.Anonymous.vt != VT_BSTR {
            return None;
        }
        let bstr_ptr = raw.Anonymous.Anonymous.Anonymous.bstrVal;
        if bstr_ptr.is_null() {
            return None;
        }
        let borrowed = ManuallyDrop::new(BSTR::from_raw(bstr_ptr));
        let s = borrowed.to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

fn read_element_value(el: &IUIAutomationElement) -> Option<String> {
    unsafe {
        if let Ok(var) = el.GetCachedPropertyValue(UIA_ValueValuePropertyId) {
            if let Some(s) = variant_bstr_to_string(&var) {
                return Some(s);
            }
        }
        if let Ok(pat) = el.GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            if let Ok(bstr) = pat.CachedValue().or_else(|_| pat.CurrentValue()) {
                let s = bstr.to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizer_strips_secrets_and_preserves_host_only() {
        assert_eq!(
            extract_domain_only("https://user:secret@github.com:443/org/private?token=xyz#L1"),
            Some("github.com".into())
        );
        assert_eq!(
            extract_domain_only("www.bilibili.com/video/BV1xx?p=2"),
            Some("bilibili.com".into())
        );
        assert_eq!(
            extract_domain_only("docs.rs/windows/0.58.0/windows/"),
            Some("docs.rs".into())
        );
        assert_eq!(
            extract_domain_only("HTTP://CHAT.DEEPSEEK.COM/a/chat/s/123"),
            Some("chat.deepseek.com".into())
        );
        assert_eq!(
            extract_domain_only("localhost:5173/admin?debug=1"),
            Some("localhost".into())
        );
        assert_eq!(
            extract_domain_only("http://127.0.0.1:8080/api"),
            Some("127.0.0.1".into())
        );
    }

    #[test]
    fn sanitizer_rejects_internal_schemes_and_search_queries() {
        assert_eq!(extract_domain_only("chrome://settings/passwords"), None);
        assert_eq!(extract_domain_only("edge://flags"), None);
        assert_eq!(extract_domain_only("about:blank"), None);
        assert_eq!(extract_domain_only("file:///C:/Users/secret.pdf"), None);
        assert_eq!(extract_domain_only("data:text/html,<h1>hi</h1>"), None);
        assert_eq!(extract_domain_only("javascript:alert(1)"), None);
        assert_eq!(extract_domain_only("how to fix rust borrow checker"), None);
        assert_eq!(extract_domain_only(""), None);
        assert_eq!(extract_domain_only("not-a-domain"), None);
        // Non-ASCII omnibox inputs >= 8 bytes without spaces must never panic on UTF-8 boundaries
        assert_eq!(extract_domain_only("中文搜索测试"), None);
        assert_eq!(extract_domain_only("🎉🚀测试abc"), None);
        assert_eq!(extract_domain_only("https://中文"), None);
    }

    #[test]
    fn domain_cache_respects_ttl_and_capacity() {
        let t0 = Instant::now();
        let mut cache = UiaDomainCache::new(2, Duration::from_secs(60));
        cache.insert(1, 100, Some("github.com".into()), t0);
        cache.insert(2, 200, None, t0);
        // Positive hit stays cached for full TTL (30s <= 60s)
        assert_eq!(cache.get(1, 100, t0 + Duration::from_secs(30)), Some(Some("github.com".into())));
        // Negative `None` hit uses short 8s backoff — does NOT poison 5-min cache!
        assert_eq!(cache.get(2, 200, t0 + Duration::from_secs(5)), Some(None));
        assert_eq!(cache.get(2, 200, t0 + Duration::from_secs(9)), None);
        // Re-fill and verify capacity eviction
        cache.insert(2, 200, Some("linux.do".into()), t0 + Duration::from_secs(10));
        cache.insert(3, 300, Some("docs.rs".into()), t0 + Duration::from_secs(31));
        assert_eq!(cache.get(1, 100, t0 + Duration::from_secs(32)), None);
        // Positive TTL expiry
        assert_eq!(cache.get(3, 300, t0 + Duration::from_secs(95)), None);
    }

    #[test]
    fn domain_cache_reinsert_after_expiry_never_evicts_fresh_entry() {
        let t0 = Instant::now();
        let mut cache = UiaDomainCache::new(2, Duration::from_secs(60));
        cache.insert(1, 100, None, t0);
        cache.insert(2, 200, Some("docs.rs".into()), t0 + Duration::from_secs(1));

        // Key (1, 100) expires after 8s negative TTL and is removed via `get()`
        assert_eq!(cache.get(1, 100, t0 + Duration::from_secs(9)), None);
        // Re-inserting (1, 100) makes it fresher than (2, 200)
        cache.insert(1, 100, Some("github.com".into()), t0 + Duration::from_secs(10));
        // Inserting a third key at capacity must evict oldest (2, 200), NOT fresh (1, 100)
        cache.insert(3, 300, Some("rust-lang.org".into()), t0 + Duration::from_secs(12));

        assert_eq!(cache.len(), 2);
        assert_eq!(
            cache.get(1, 100, t0 + Duration::from_secs(15)),
            Some(Some("github.com".into()))
        );
        assert_eq!(cache.get(2, 200, t0 + Duration::from_secs(15)), None);
        assert_eq!(
            cache.get(3, 300, t0 + Duration::from_secs(15)),
            Some(Some("rust-lang.org".into()))
        );
    }

    #[test]
    fn variant_bstr_to_string_handles_bstr_empty_and_non_bstr_safely() {
        let v_url = VARIANT::from("https://github.com/daydial?token=secret");
        assert_eq!(
            variant_bstr_to_string(&v_url).as_deref(),
            Some("https://github.com/daydial?token=secret")
        );
        // Repeated read must remain valid (proves `ManuallyDrop` did NOT free `v_url`'s BSTR!)
        assert_eq!(
            variant_bstr_to_string(&v_url).as_deref(),
            Some("https://github.com/daydial?token=secret")
        );

        let v_unicode = VARIANT::from("https://linux.do/t/中文标题");
        assert_eq!(
            variant_bstr_to_string(&v_unicode).as_deref(),
            Some("https://linux.do/t/中文标题")
        );

        let v_empty_str = VARIANT::from("");
        assert_eq!(variant_bstr_to_string(&v_empty_str), None);

        let v_int = VARIANT::from(42i32);
        assert_eq!(variant_bstr_to_string(&v_int), None);

        let v_empty = VARIANT::new();
        assert_eq!(variant_bstr_to_string(&v_empty), None);
    }
}
