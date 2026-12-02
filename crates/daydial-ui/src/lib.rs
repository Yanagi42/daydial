//! `daydial-ui`: Strictly layered native Windows UI for DayDial.
//!
//! Memory isolation boundary:
//! - `theme`, `platform`, and `capsule` NEVER initialize Direct2D, DirectWrite, WARP, or WIC
//!   (used in the 4–5 MB resident daemon process).
//! - `d2d`, `widgets`, and `panel` are instantiated ONLY inside `daydial.exe --panel` and `--capture`.

pub mod capsule;
pub mod d2d;
pub mod panel;
pub mod platform;
pub mod theme;
pub mod widgets;

pub use capsule::{CapsuleAction, CapsuleDragTracker, CapsuleRenderer, DragReleaseOutcome};
pub use panel::{PanelAction, PanelView};
pub use theme::{theme_for, ColorF, Theme, THEME_OBSIDIAN, THEME_PAPER};
pub use widgets::{HitId, HitRegistry, PanelUiState};
