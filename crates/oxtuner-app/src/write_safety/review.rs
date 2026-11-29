//! The review prompt and the import that is waiting for consent.

use std::path::PathBuf;

use gpui_kit::{App, Global};

#[derive(Default)]
struct ReviewState {
    pending: bool,
    pending_import: Option<PathBuf>,
}

impl Global for ReviewState {}

fn state(cx: &App) -> &ReviewState {
    cx.try_global::<ReviewState>().unwrap_or(&DEFAULT)
}

static DEFAULT: ReviewState = ReviewState {
    pending: false,
    pending_import: None,
};

fn state_mut(cx: &mut App) -> &mut ReviewState {
    if !cx.has_global::<ReviewState>() {
        cx.set_global(ReviewState::default());
    }

    cx.global_mut::<ReviewState>()
}

/// Whether a conflict review is still owed.
pub(crate) fn is_pending(cx: &App) -> bool {
    state(cx).pending
}

/// Records that a conflict review is owed, or that it was decided.
pub(crate) fn set_pending(cx: &mut App, pending: bool) {
    state_mut(cx).pending = pending;
}

/// Remembers the import that is waiting for consent.
pub(crate) fn set_pending_import(cx: &mut App, path: Option<PathBuf>) {
    state_mut(cx).pending_import = path;
}

/// Takes the import that is waiting for consent, if any.
pub(crate) fn take_pending_import(cx: &mut App) -> Option<PathBuf> {
    state_mut(cx).pending_import.take()
}
