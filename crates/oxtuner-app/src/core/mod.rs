//! The headless core, as the app sees it.
//!
//! `oxtuner-core` owns the work; this module owns the *relationship*: it starts
//! the core once per process, keeps the handle and the thread, and folds
//! incoming events into a small global the views can render.
//!
//! ```mermaid
//! flowchart LR
//!   UI[Menu actions] -->|command| Core[Core thread]
//!   Core -->|event| Service[CoreService]
//!   Service --> Status[Renderable status]
//!   Service --> Output[Output and notifications]
//! ```
//!
//! The event loop runs on GPUI's foreground executor, awaiting the crossfire
//! async receiver: no polling tick, no second runtime, and no `Send` bound on
//! the task (ADR-0005). The `gpui*` → core direction is a plain channel send,
//! so nothing core-side knows a UI exists.
//!
//! The module is split by concern: `status` is the renderable snapshot and its
//! fold, `service` owns the process-wide handle, `event` is the boundary from
//! core events to status updates and follow-up commands, `firmware` drives
//! detection and definition lookup, and `commands` holds the senders grouped
//! by the part of the session they act on.

mod commands;
mod event;
pub(crate) mod firmware;
mod service;
mod status;

use std::collections::BTreeSet;

use gpui_kit::App;
use oxtuner_core::{MenuNode, PortView};

pub(crate) use commands::{
    acknowledge_write_failure, adopt_ecu_tune, burn_to_flash, close_project, connect,
    core_handle_or_report_failure, create_project, create_project_from_ecu, disconnect, edit_axis,
    edit_scalar, edit_table, import_tune, import_tune_with_consent, inspect_definition,
    list_snapshots, open_project, read_dialog, read_journal, read_table, refresh_ports,
    refresh_project_availability, report_failure, request_shutdown, resolve_conflicts,
    restore_snapshot, revert_target, revert_tune, run_controller_command, save_project_layout,
    save_trace, save_tune, set_writes_enabled, start_log, stop_log, test_connection, write_to_ram,
};
pub(crate) use service::CoreService;
pub use service::start;
pub(crate) use status::{
    CoreStatus, PendingProject, PendingProjectKind, ProbeAttempt, ResolveChain, TestingConnection,
};

/// Whether `node` or anything under it has a target in the unsaved set.
///
/// A folder has no target of its own, so it lights up when one of the documents
/// inside it does, the way a source-control tree rolls status up.
pub(crate) fn node_has_unsaved(node: &MenuNode, unsaved: &BTreeSet<String>) -> bool {
    let own = node
        .target
        .as_deref()
        .is_some_and(|target| unsaved.contains(target))
        || node
            .embedded
            .as_deref()
            .is_some_and(|target| unsaved.contains(target));

    own || node
        .children
        .iter()
        .any(|child| node_has_unsaved(child, unsaved))
}

/// The port snapshot the core last published.
///
/// `None` until the core's first sample arrives; `Some`, possibly empty,
/// after that. Views render `None` as still looking and `Some([])` as no
/// ports, so an empty machine never reads as a broken scan.
pub(crate) fn ports(cx: &App) -> Option<&[PortView]> {
    let status = CoreService::status(cx);
    (status.ports_revision > 0).then_some(status.ports.as_slice())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use oxtuner_core::{GateState, MenuNode, MenuNodeKind};

    use super::node_has_unsaved;

    fn node(id: &str, target: Option<&str>) -> MenuNode {
        MenuNode {
            id: id.to_owned(),
            label: id.to_owned(),
            kind: MenuNodeKind::Table,
            detail: None,
            target: target.map(str::to_owned),
            embedded: None,
            enable_expression: None,
            visibility_expression: None,
            gates: GateState::default(),
            children: Vec::new(),
        }
    }

    #[test]
    fn a_folder_rolls_up_the_unsaved_mark_of_its_children() {
        let mut folder = node("folder", None);
        folder.children = vec![node("clean", Some("clean")), node("dirty", Some("dirty"))];

        let unsaved = BTreeSet::from(["dirty".to_owned()]);

        assert!(node_has_unsaved(&folder, &unsaved));
        assert!(node_has_unsaved(&node("dirty", Some("dirty")), &unsaved));
        assert!(!node_has_unsaved(&node("clean", Some("clean")), &unsaved));

        let mut hybrid = node("hybrid", Some("hybrid"));
        hybrid.children = vec![node("clean", Some("clean"))];
        assert!(node_has_unsaved(
            &hybrid,
            &BTreeSet::from(["hybrid".to_owned()])
        ));
    }
}
