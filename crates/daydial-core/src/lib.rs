//! `daydial-core`: Pure-Rust domain model, storage, session debouncing/merging,
//! rule engine, deep-focus & fragmentation analytics, privacy redaction,
//! Markdown reports, SVG Focus Card generator, and deterministic `--demo` dataset.

pub mod analytics;
pub mod backup;
pub mod card_svg;
pub mod continuity;
pub mod demo;
pub mod format;
pub mod merger;
pub mod mini_regex;
pub mod model;
pub mod privacy;
pub mod report;
pub mod rules;
pub mod storage;

#[cfg(test)]
pub(crate) mod testutil;

pub use model::*;
