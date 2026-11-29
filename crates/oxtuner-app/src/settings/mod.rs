//! The Settings window.
//!
//! A utility window (one focused task, short action path) rather than a dialog.
//! settings grow beyond a single decision. The page itself is gpui-kit's
//! [`Settings`] component — its sidebar, search and grouped pages are the
//! standard macOS-like settings layout.
//!
//! Only settings that work today appear here. The theme preference is read
//! from and written to `settings.json`, so the choice survives a restart;
//! further sections arrive with the features they configure.

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::GroupBoxVariant;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::setting::{
    SettingField, SettingGroup, SettingItem, SettingPage, Settings,
};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Global, IntoElement, Keystroke,
    ParentElement as _, Pixels, Render, SharedString, Styled as _, WeakEntity, Window,
    WindowBounds, WindowKind, WindowOptions, div, px, size,
};

pub(crate) mod pages;
pub mod preferences;

use self::pages::pages;
use self::preferences::{AppSettings, ThemePreference};
use crate::{
    app::bindings::{SHORTCUTS, Shortcut},
    constants::APP_NAME,
    i18n::t,
};

/// Width of the settings sidebar.
///
/// Fixed: the component's sidebar has to line up with the window's drag strip
/// for it to read as one column running to the top edge of the window.
pub(crate) const SIDEBAR_WIDTH: Pixels = px(190.);

/// The open Settings window, so invoking `Settings` again focuses the existing
/// window instead of stacking copies.
///
/// Liveness comes from the view, not the window handle: the window's root holds
/// the view, so a successful upgrade means the window is still open, while
/// asking the handle can fail during the window's own creation. That failure is
/// what made every `Settings` command open another window.
#[derive(Clone)]
struct OpenWindowState {
    handle: AnyWindowHandle,
    view: WeakEntity<SettingsWindow>,
}

#[derive(Default)]
struct OpenWindow(Option<OpenWindowState>);

impl Global for OpenWindow {}

/// Opens the Settings window, or brings the existing one to the front.
pub(crate) fn open(cx: &mut App) {
    if let Some(open) = cx
        .try_global::<OpenWindow>()
        .and_then(|open| open.0.clone())
        && open.view.upgrade().is_some()
    {
        if let Err(error) = cx.update_window(open.handle, |_, window, _| window.activate_window()) {
            // The view is alive, so the window exists; report without opening a
            // duplicate, which would leave two live copies of the same page.
            tracing::debug!(%error, "could not activate the settings window");
        }
        return;
    }

    let bounds = Bounds::centered(None, size(px(720.), px(640.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        kind: WindowKind::Floating,
        is_resizable: true,
        window_min_size: Some(size(px(620.), px(460.))),
        app_id: Some(APP_NAME.into()),
        ..Default::default()
    };

    let (handle, view) = gpui_kit::open_window(options, cx, |_, cx| cx.new(SettingsWindow::new))
        .expect("failed to open the settings window");
    cx.set_global(OpenWindow(Some(OpenWindowState {
        handle,
        view: view.downgrade(),
    })));
}

/// The settings page.
///
/// Stateless on purpose: every field reads its value from the live
/// [`AppSettings`] global, so the controls cannot drift from what the windows
/// actually use (including an OS appearance change while the page is open).
pub(crate) struct SettingsWindow;

impl SettingsWindow {
    fn new(_: &mut Context<'_, Self>) -> Self {
        Self
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                div().flex_1().min_h_0().child(
                    Settings::new("preferences")
                        // The sidebar keeps its own drag strip so it runs to the
                        // window's top edge, like the main window's columns.
                        .sidebar_width(SIDEBAR_WIDTH)
                        .sidebar_size_range(SIDEBAR_WIDTH..px(250.))
                        .with_group_variant(GroupBoxVariant::Outline)
                        .pages(pages()),
                ),
            )
    }
}

#[cfg(test)]
mod tests;
