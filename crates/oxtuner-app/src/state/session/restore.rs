//! Window geometry capture, restore and maximize heuristics.

use std::cell::Cell;
use std::time::{Duration, Instant};

use gpui_kit::{App, Bounds, Pixels, Window};

use super::{AppState, WindowRect};

/// How close a frame must be to a display's usable area to *record* a maximize.
///
/// One pixel, not a generous band: this only absorbs the rounding a zoomed frame
/// can carry. It is never used to *decide* whether a window is maximized from a
/// stored rectangle, only to recognise the frame zoom produces.
///
/// macOS-only: `is_zoom_frame` is the only reader, and Windows and Linux get the
/// answer from `Window::is_maximized` alone.
#[cfg(target_os = "macos")]
pub(crate) const MAXIMIZE_EPSILON_PX: f32 = 1.;

/// How much room a stored **windowed** rectangle must leave around itself.
///
/// Zoom is not the only way to end up with a frame the size of the display.
/// `AppKit`'s `zoom:` on a window that already fills the usable area *shrinks* it to
/// the "standard frame" — measured at 1780×1110 on a 1800×1130 display, i.e.
/// exactly 20 pt of margin on the trailing edges. That frame is maximized in
/// everything but name: it cannot be told apart from a maximized window by the
/// platform's flag, and creating the window at it makes every later zoom step
/// smaller.
///
/// So a rectangle that leaves less than this around the display is never kept as
/// the windowed size. 24 pt covers `AppKit`'s 20 pt with room for a different
/// display scale, while staying far below any window a person would actually
/// choose to work in.
pub(crate) const WINDOWED_MIN_MARGIN_PX: f32 = 24.;

/// Whether `window` is **maximize-shaped**: it leaves less than
/// [`WINDOWED_MIN_MARGIN_PX`] of the display uncovered in both axes.
///
/// This is the storage rule, not a maximize test. It catches every frame a
/// maximize can leave behind — the zoomed frame itself, and `AppKit`'s "standard
/// frame" (usable area minus 20 pt, what a window that already fills the display
/// becomes when zoomed) — without ever deciding from geometry that a window *is*
/// maximized.
pub(crate) fn fills_display(display: &Bounds<Pixels>, window: &Bounds<Pixels>) -> bool {
    let nearly = |window: Pixels, display: Pixels| {
        window.as_f32() >= display.as_f32() - WINDOWED_MIN_MARGIN_PX
    };

    nearly(window.size.width, display.size.width) && nearly(window.size.height, display.size.height)
}

/// Whether a stored frame can only be a maximize artifact rather than the
/// designed windowed size.
///
/// When the display cannot hold the designed window, every frame is
/// display-sized and geometry carries no information about a maximize, so the
/// stored rectangle is trusted.
pub(crate) fn maximize_shaped(
    display: &Bounds<Pixels>,
    stored: &Bounds<Pixels>,
    designed: &Bounds<Pixels>,
) -> bool {
    !fills_display(display, designed) && fills_display(display, stored)
}

/// Whether `window` *is* the frame zoom produces: the display's usable area at the
/// display's origin, within `MAXIMIZE_EPSILON_PX`.
///
/// macOS-only: gpui's platform check compares sizes exactly, so a zoomed window
/// can read as "not maximized" there. Windows and Linux answer the question
/// themselves.
#[cfg(target_os = "macos")]
pub(crate) fn is_zoom_frame(display: &Bounds<Pixels>, window: &Bounds<Pixels>) -> bool {
    let close = |a: Pixels, b: Pixels| (a.as_f32() - b.as_f32()).abs() <= MAXIMIZE_EPSILON_PX;

    close(window.origin.x, display.origin.x)
        && close(window.origin.y, display.origin.y)
        && close(window.size.width, display.size.width)
        && close(window.size.height, display.size.height)
}

/// How much of `window` lands inside `display`, in square pixels.
pub(crate) fn overlap_area(display: &Bounds<Pixels>, window: &Bounds<Pixels>) -> f32 {
    let overlap = display.intersect(window).size;
    (overlap.width.as_f32() * overlap.height.as_f32()).max(0.)
}

/// Copies the current window geometry into the session document.
///
/// Ignored while a start-up restore is in flight ([`begin_restore`]): the first
/// bounds events after opening describe the transient windowed frame, and saving
/// that is exactly how a maximized session used to reopen as an ordinary window.
///
/// A maximize-shaped frame is never stored as the windowed size, even when the
/// platform's maximize flag says otherwise. That combination — flag false, frame
/// the size of the display — is what made a maximized session reopen smaller: the
/// window was created at that size, and then `zoom_window()` produced a *smaller*
/// frame instead of enlarging it.
pub(crate) fn capture_window(window: &Window, cx: &mut App) {
    if restoring() {
        return;
    }

    let maximized = window_is_maximized(window, cx);
    let bounds = window.bounds();
    let maximize_shaped = cx
        .displays()
        .iter()
        .any(|display| fills_display(&display.visible_bounds(), &bounds));

    // Worth a line in the log — this is the state that used to be persisted, and
    // the only way to tell a platform artifact from a real window size when
    // someone reports the window "coming back smaller". Logged on the transition
    // only: a maximized window still emits bounds events while it is dragged.
    if maximize_shaped != MAXIMIZE_SHAPED_SEEN.with(Cell::get) {
        MAXIMIZE_SHAPED_SEEN.with(|seen| seen.set(maximize_shaped));
        if maximize_shaped {
            tracing::debug!(
                width = bounds.size.width.as_f32(),
                height = bounds.size.height.as_f32(),
                maximized,
                "window: maximize-shaped frame, keeping the stored windowed size"
            );
        }
    }

    AppState::update_global(cx, |state| {
        state.window.maximized = maximized;
        if !maximized && !maximize_shaped {
            state.window.bounds = Some(WindowRect::from_bounds(&bounds));
        }
    });
}

/// Whether the window is maximized right now.
///
/// `Window::is_maximized` is the primary signal, and the only one Windows and
/// Linux need: it asks `IsZoomed` and the window manager's state respectively.
#[cfg(not(target_os = "macos"))]
pub(crate) fn window_is_maximized(window: &Window, _cx: &App) -> bool {
    window.is_maximized()
}

/// Whether the window is maximized right now.
///
/// macOS additionally accepts the frame zoom produces — the display's usable area
/// at its origin, within one pixel — because gpui's macOS check compares sizes
/// exactly and misses a zoomed window by a pixel often enough that the flag was
/// saved as `false`. This *records* the state; nothing infers a maximize from a
/// size when opening.
#[cfg(target_os = "macos")]
pub(crate) fn window_is_maximized(window: &Window, cx: &App) -> bool {
    window.is_maximized()
        || window
            .display(cx)
            .is_some_and(|display| is_zoom_frame(&display.visible_bounds(), &window.bounds()))
}

thread_local! {
    /// Deadline until which window-geometry writes are ignored.
    pub(crate) static RESTORE_GRACE_UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Whether the previous geometry capture saw a maximize-shaped frame, so the
    /// log line about it is written once per transition instead of per event.
    pub(crate) static MAXIMIZE_SHAPED_SEEN: Cell<bool> = const { Cell::new(false) };
}

/// Ignore window-geometry writes for `grace`, while start-up restores the window.
///
/// Restoring is asynchronous: the platform applies the frame and the zoom after
/// the window exists, and the bounds observer sees the windowed frame in between.
/// Those events are not the user's window state, so they must not be saved.
pub(crate) fn begin_restore(grace: Duration) {
    RESTORE_GRACE_UNTIL.with(|until| until.set(Some(Instant::now() + grace)));
}

pub(crate) fn restoring() -> bool {
    RESTORE_GRACE_UNTIL.with(|until| match until.get() {
        Some(deadline) if Instant::now() < deadline => true,
        Some(_) => {
            until.set(None);
            false
        }
        None => false,
    })
}
