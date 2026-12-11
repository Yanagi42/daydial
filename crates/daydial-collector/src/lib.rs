//! `daydial-collector`: Zero-lag event-driven Win32 activity collector.
//!
//! Architecture (see `docs/WIN32_SPEC.md`):
//! - Dedicated `daydial-hook-pump` thread (64 KiB stack, hidden top-level `WS_POPUP`)
//! - Dedicated `daydial-collector` worker thread (128 KiB stack, `recv_timeout` / `INFINITE` when locked)
//! - Optional lazy `daydial-uia` thread (`BELOW_NORMAL`, not spawned when `enable_browser_uia == false`)

pub mod afk;
pub mod engine;
pub mod hook;
pub mod title;
pub mod traits;
pub mod uia;
pub mod uwp;

pub use afk::{compute_idle_ms, AfkAction, AfkMachine, OsClock, OsIdleProbe};
pub use engine::{
    split_segment_at_local_midnight, CollectorEngine, CollectorHandle, CollectorOptions,
};
pub use hook::{
    dispatch_collector_event, CriticalEdge, CriticalEdges, HookPumpHandle, OverflowTracker,
};
pub use title::{build_activity_key, clean_title, fnv1a_64, parse_window_context};
pub use traits::*;
pub use uia::{extract_domain_only, UiaDomainCache, UiaReaderHandle};
pub use uwp::{
    curated_app_display_name, is_shell_chrome_window, resolve_uwp_by_title, AppNameCache,
    OsProcessInspector, Win32WindowInspector,
};
