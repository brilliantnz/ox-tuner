//! Application-level wiring: actions, the static shortcut table, the menu, and
//! the identity and geometry of the main window.
//!
//! Everything here is app-wide rather than owned by a view. The bootstrap that
//! loads settings and opens the first window lives in `main.rs`, which is where
//! an application's start-up belongs; [`crate::init`] calls [`init`] to
//! register what GPUI and the keymap need before any window exists.
//!
//! Window-dependent commands look the main window up through
//! [`window::main`] instead of capturing a handle at start-up, so a command
//! handler never holds a stale window just because it was registered early.

pub mod actions;
pub mod bindings;
pub mod dialog;
pub mod menus;
pub mod picker;
pub mod window;

use gpui_kit::App;

/// The application identifier the platform stores window state under.
pub fn app_identity() -> &'static str {
    "com.oxtuner.OxTuner"
}

/// Registers everything global to the application: gpui-kit, the keymap and the
/// app-level action handlers. Call once inside `Application::run`, before any
/// window is created.
pub fn init(cx: &mut App) {
    // gpui-kit first: it registers the components' own actions and bindings.
    gpui_kit::init(cx);
    // The notification inbox and the toast placement both need gpui-kit's
    // theme and window layers to exist.
    crate::notifications::init(cx);

    // Before ours, so a rebuild starts from gpui-kit's copy rather than an
    // empty keymap.
    bindings::keep_kit_bindings(cx);
    // gpui-kit's own text in the language ox-tuner's is in: the saved one,
    // which `main` selected before anything was built.
    crate::i18n::set_locale(crate::i18n::locale());
    bindings::apply_shortcuts(cx);

    // Menu commands work with no view in focus, so their handlers are owned by
    // the app rather than by a window or a view.
    actions::register_handlers(cx);
}
