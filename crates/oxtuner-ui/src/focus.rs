//! Window focus helpers shared by host views.

use gpui_kit::{App, MouseButton, MouseDownEvent, Window};

/// Releases window focus when a left press lands on the background.
///
/// Capture runs before the press reaches its target, so blurring now still
/// lets a control take focus afterwards: inputs focus on press, buttons and
/// pickers stop the event and focus themselves. Anything else leaves the
/// window unfocused. Blurring before delivery also disarms popover focus
/// restore, which would otherwise pull focus back to a dismissed dropdown's
/// trigger and make a compare-after-delivery lie.
pub fn release_on_background() -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    |event, window, cx| {
        if event.button != MouseButton::Left {
            return;
        }

        if window.focused(cx).is_some() {
            window.blur(cx);
        }
    }
}
