//! Connecting the app to an ECU or the simulator.
//!
//! This capability owns the connection dialog and the composition root's
//! custom link. The commands themselves stay in [`crate::core::commands`], the
//! one dispatch boundary shared by every feature.

pub(crate) mod connect_dialog;
pub(crate) mod link;

pub(crate) use self::link::simulator;

use gpui_kit::App;

/// Asks for the port list, then opens the connect dialog.
///
/// The dialog renders the core's pushed list; the request only hurries the
/// first snapshot along when the core has not sampled yet.
pub(crate) fn request_connect(cx: &mut App) {
    // The first sample publishes even when it finds no ports, so a missing
    // snapshot really does mean "not sampled yet": ask once, and the answer
    // fills the dialog.
    if crate::core::ports(cx).is_none() {
        crate::core::refresh_ports(cx);
    }

    crate::app::window::with_main_window(cx, connect_dialog::show);
}
