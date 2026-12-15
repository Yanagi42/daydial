//! Shared unit-test helpers (`TempDirGuard`, concise `ActivitySegment` & `MatchRule` builders).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::{ActivitySegment, SegmentState};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) struct TempDirGuard(pub(crate) PathBuf);

impl TempDirGuard {
    pub(crate) fn new(label: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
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

    pub(crate) fn path(&self) -> PathBuf {
        self.0.clone()
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn seg(s: i64, e: i64, app: &str) -> ActivitySegment {
    ActivitySegment {
        v: ActivitySegment::SCHEMA_VERSION,
        s,
        e,
        app: app.into(),
        name: app.into(),
        title: String::new(),
        proj: None,
        dom: None,
        src: None,
        cat: None,
        cat_id: None,
        note: None,
        manual: false,
        state: SegmentState::Active,
        path_id: None,
    }
}
