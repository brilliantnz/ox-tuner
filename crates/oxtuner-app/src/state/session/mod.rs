//! Application session state: the parts of the workspace that should survive a
//! restart.
//!
//! Unlike [`crate::settings::preferences`], this file changes on a human/OS timescale
//! (drags, window resizes, opening a project), so writes are debounced before
//! they hit disk and flushed once more on quit. The data is deliberately
//! separate from settings: losing a window position is harmless, while
//! settings are the user's explicit choices.
//!
//! The file is `<config>/state.json` — small, readable, and next to
//! `settings.json` so the whole application's local state can be inspected in
//! one place.

mod document;
mod restore;
#[cfg(test)]
mod tests;
mod writer;

pub use document::AppState;
pub(crate) use document::{
    BOTTOM_PANEL_HEIGHT_RANGE, LayoutState, PRIMARY_SIDEBAR_WIDTH_RANGE,
    SECONDARY_SIDEBAR_WIDTH_RANGE, WindowRect,
};
pub(crate) use restore::{begin_restore, capture_window, maximize_shaped, overlap_area};
pub(crate) use writer::{forget_sent_layout, schedule_save};

#[cfg(test)]
pub(crate) use document::{AppStateData, STATE_SCHEMA_VERSION, WindowState};
#[cfg(test)]
pub(crate) use restore::fills_display;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use restore::is_zoom_frame;
#[cfg(test)]
pub(crate) use writer::SENT_LAYOUT;

#[cfg(test)]
use std::path::PathBuf;

#[cfg(test)]
use gpui_kit::{Bounds, point, px, size};
#[cfg(test)]
use oxtuner_core::ProjectLayout;

#[cfg(test)]
use crate::constants::{MAIN_WINDOW_MIN_HEIGHT, MAIN_WINDOW_MIN_WIDTH};
