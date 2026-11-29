//! `oxtuner` application library.
//!
//! The whole application lives in this library; the binary in `main.rs` owns the
//! start-up sequence and hands off to [`init`]. Modules are grouped by
//! capability so they can become crates later:
//!
//! - [`app`] — app-level wiring: actions, bindings, menus, modal policy and the
//!   main window's identity and geometry
//! - [`shell`] — the main window's chrome and panels
//! - `workspace` — the dock with its pinned and document tabs
//! - [`project`], [`connection`], [`write_safety`], `tune`, [`realtime`] — features
//! - `wizard` — the new-project flow; `notifications` — the inbox and outcome policy
//! - [`core`] — the boundary to the headless core thread
//! - [`settings`], [`state`], [`platform`] — preferences, session, infrastructure
//! - [`i18n`], [`theme`], [`constants`], [`disclaimer`] — application foundations
//!
//! Views live in this crate next to the state they render; reusable widgets
//! belong in `oxtuner-ui` (ADR-0001).

// Application copy lives in the workspace-root `locales/` directory so later
// crates can reach the same files; `build.rs` makes edits rebuild this crate.
rust_i18n::i18n!("../../locales", fallback = "en");

pub mod app;
pub mod connection;
pub mod constants;
pub mod core;
pub mod disclaimer;
pub mod i18n;
mod notifications;
pub mod platform;
pub mod project;
pub mod realtime;
pub mod settings;
pub mod shell;
pub mod state;
pub mod theme;
pub(crate) mod tune;
pub(crate) mod ui;
pub(crate) mod wizard;
pub(crate) mod workspace;
pub mod write_safety;

/// Initialize GPUI Kit, the interface language, the keymap and the app-level
/// action handlers. Call once inside `Application::run`, before creating any
/// window.
pub fn init(cx: &mut gpui_kit::App) {
    // The identity the system shows notifications under, set before any window
    // opens: on Windows the AppUserModelID.
    cx.set_app_identity(app::app_identity(), "OxTuner");
    app::init(cx);
}
