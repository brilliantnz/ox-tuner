//! Application-level actions: commands that are not owned by a single view.
//!
//! They are bound from the table in `bindings.rs` and referenced by the menu
//! in `menus.rs`. A view that triggers one (a menu item, a toolbar button)
//! emits the same action, so the keyboard and pointer paths cannot drift apart.
//! [`register_handlers`] installs every handler at app level, where menu commands work
//! even when no view holds focus.

#![expect(
    missing_docs,
    reason = "the actions macro generates the namespace type for documented actions"
)]

use gpui_kit::App;

use super::{
    menus,
    window::{self, with_main_window},
};
use crate::{connection, core, disclaimer, project, settings, shell, wizard, write_safety};

gpui_kit::actions!(
    oxtuner,
    [
        Quit,
        About,
        Hide,
        HideOthers,
        ShowAll,
        OpenDefinition,
        OpenProject,
        NewProject,
        ManageProjects,
        CloseProject,
        SaveTune,
        OpenHomepage,
        Settings,
        ShowDisclaimer,
        TogglePrimarySidebar,
        ToggleSecondarySidebar,
        ToggleBottomPanel,
        ConnectEcu,
        DisconnectEcu,
        SaveSessionTrace,
        WriteToRam,
        BurnToFlash,
        AdoptEcuTune,
        ReviewTuneDifferences,
        RevertTune,
        EnableWrites,
        ImportTune,
        WriteJournal,
        OpenSnapshots
    ]
);

/// Registers the handler for every app-level action. Call once inside
/// [`super::init`], after the keymap is installed and before any window opens.
pub(crate) fn register_handlers(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Settings, cx| settings::open(cx));
    cx.on_action(|_: &OpenDefinition, cx| project::choose_definition(cx));
    cx.on_action(|_: &OpenProject, cx| {
        // The folder picker, for the tuner who knows the path.
        project::choose(cx);
    });
    cx.on_action(|_: &NewProject, cx| with_main_window(cx, wizard::show));
    cx.on_action(|_: &ManageProjects, cx| {
        // The Projects dialog, for everything else about a project.
        with_main_window(cx, project::projects_dialog::show);
    });
    cx.on_action(|_: &CloseProject, cx| core::close_project(cx));
    cx.on_action(|_: &SaveTune, cx| core::save_tune(cx));
    cx.on_action(|_: &ConnectEcu, cx| connection::request_connect(cx));
    cx.on_action(|_: &DisconnectEcu, cx| core::disconnect(cx));
    cx.on_action(|_: &SaveSessionTrace, cx| core::save_trace(cx));

    // Destructive operations open a confirmation first; the core keeps the
    // safety gate and only receives the intent the dialog collected.
    cx.on_action(|_: &WriteToRam, cx| with_main_window(cx, write_safety::show_write));
    cx.on_action(|_: &BurnToFlash, cx| with_main_window(cx, write_safety::show_burn));
    cx.on_action(|_: &AdoptEcuTune, cx| core::adopt_ecu_tune(cx));
    cx.on_action(|_: &ReviewTuneDifferences, cx| {
        with_main_window(cx, write_safety::show_conflicts);
    });
    cx.on_action(|_: &RevertTune, cx| with_main_window(cx, write_safety::show_revert));
    cx.on_action(|_: &EnableWrites, cx| {
        with_main_window(cx, write_safety::show_enable_writes);
    });
    cx.on_action(|_: &ImportTune, cx| write_safety::choose_import(cx));
    cx.on_action(|_: &WriteJournal, cx| {
        core::read_journal(cx);
        with_main_window(cx, write_safety::show_journal);
    });
    cx.on_action(|_: &OpenSnapshots, cx| {
        core::list_snapshots(cx);
        with_main_window(cx, write_safety::show_snapshots);
    });

    cx.on_action(|_: &OpenHomepage, cx| {
        cx.open_url("https://github.com/brilliantnz/ox-tuner");
    });

    // Panel visibility is session state, not view state, so the toggles only
    // need the app context.
    cx.on_action(|_: &TogglePrimarySidebar, cx| shell::toggle_primary_sidebar(cx));
    cx.on_action(|_: &ToggleSecondarySidebar, cx| shell::toggle_secondary_sidebar(cx));
    cx.on_action(|_: &ToggleBottomPanel, cx| shell::toggle_bottom_panel(cx));

    // Dialogs need a window; `defer` avoids touching the dispatching window
    // from inside the action handler, where GPUI reports "window not found".
    cx.on_action(|_: &About, cx| {
        cx.defer(|cx| {
            if let Some(main) = window::main(cx) {
                main.update(cx, |_, window, cx| menus::show_about(window, cx))
                    .ok();
            }
        });
    });
    cx.on_action(|_: &ShowDisclaimer, cx| {
        cx.defer(|cx| {
            if let Some(main) = window::main(cx) {
                main.update(cx, |_, window, cx| disclaimer::show(window, cx))
                    .ok();
            }
        });
    });
}
