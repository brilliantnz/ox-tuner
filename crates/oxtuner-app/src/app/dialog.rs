//! One modal at a time, dismissed only by its own controls.
//!
//! Two rules live here because every dialog needs both and they are easy to
//! get wrong per call site:
//!
//! - **Never stack.** A menu item or a shortcut still fires while a dialog is
//!   open, so opening another copy would hide the first one under an identical
//!   frame. The open dialog owns the interaction until it closes.
//! - **No accidental dismissal.** Clicking the backdrop and pressing Escape are
//!   off; the close icon and an explicit button are the only ways out, so a
//!   stray click cannot drop a half-filled connection form.

use gpui_kit::SharedString;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{AlertDialog, Dialog};
use gpui_kit::{App, Global, Window};

/// Which asynchronous task owns the open modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogOwner {
    Connect,
    NewProject,
}

#[derive(Default)]
struct DialogOwnerSlot(Option<DialogOwner>);

impl Global for DialogOwnerSlot {}

/// Records which task owns the modal the app is about to open.
pub(crate) fn begin(cx: &mut App, owner: DialogOwner) {
    cx.set_global(DialogOwnerSlot(Some(owner)));
}

/// Clears the owner after the owning task answered or the dialog closed.
pub(crate) fn finish(cx: &mut App) {
    cx.set_global(DialogOwnerSlot(None));
}

/// The owner of the open modal, when a task opened it.
pub(crate) fn owner(cx: &App) -> Option<DialogOwner> {
    cx.try_global::<DialogOwnerSlot>().and_then(|slot| slot.0)
}

/// Opens `build` as the window's modal, unless one is already open.
pub(crate) fn open(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
) -> bool {
    if window.has_active_dialog(cx) {
        return false;
    }
    finish(cx);
    window.open_dialog(cx, move |dialog, window, cx| {
        build(
            dialog
                .overlay_closable(false)
                .keyboard(false)
                .close_button(true),
            window,
            cx,
        )
    });
    true
}

/// A quiet button that closes the current dialog.
pub(crate) fn close_button(id: &'static str, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .label(label)
        .ghost()
        .on_click(|_, window, cx| window.close_dialog(cx))
}

/// Opens `build` as the window's alert dialog, under the same rules.
pub(crate) fn open_alert(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static,
) -> bool {
    if window.has_active_dialog(cx) {
        return false;
    }
    window.open_alert_dialog(cx, move |alert, window, cx| {
        // An alert's backdrop dismissal is disabled by the library itself;
        // Escape is the one door this helper still has to close.
        build(alert.keyboard(false), window, cx)
    });
    true
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn the_owner_is_recorded_and_cleared(cx: &mut TestAppContext) {
        cx.update(|cx| {
            begin(cx, DialogOwner::Connect);
            assert_eq!(owner(cx), Some(DialogOwner::Connect));

            finish(cx);
            assert_eq!(owner(cx), None);
        });
    }
}
