//! Import, snapshot and journal file commands.

use std::path::Path;

use gpui_kit::App;
use oxtuner_core::{CoreError, CoreHandle, FailureCode};

use super::{core_handle_or_report_failure, report_failure, send};

/// Asks the core to import a `.msq` whose signature matches the open definition.
pub(crate) fn import_tune(path: &Path, cx: &mut App) {
    send_import(cx, path, |handle| handle.import_tune(path));
}

/// Asks the core to import a `.msq` after the user approved a different
/// signature.
pub(crate) fn import_tune_with_consent(path: &Path, cx: &mut App) {
    send_import(cx, path, |handle| handle.import_tune_with_consent(path));
}

fn send_import<T>(
    cx: &mut App,
    path: &Path,
    send: impl FnOnce(CoreHandle) -> Result<T, CoreError>,
) {
    let Some(handle) = core_handle_or_report_failure(cx, FailureCode::ImportRejected) else {
        return;
    };
    crate::write_safety::review::set_pending_import(cx, Some(path.to_owned()));
    if let Err(error) = send(handle) {
        tracing::warn!(%error, path = %path.display(), "the core refused the import");
        crate::write_safety::review::set_pending_import(cx, None);
        report_failure(cx, FailureCode::ImportRejected, error.to_string());
    }
}

/// Restores one of the project's snapshots.
pub(crate) fn restore_snapshot(path: &Path, cx: &mut App) {
    send(
        cx,
        FailureCode::ImportRejected,
        "restore-snapshot",
        |handle| handle.restore_snapshot(path),
    );
}

/// Lists the open project's snapshots.
pub(crate) fn list_snapshots(cx: &mut App) {
    send(
        cx,
        FailureCode::SnapshotFailed,
        "list-snapshots",
        |handle| handle.list_snapshots(),
    );
}

/// Reads the open project's write journal.
pub(crate) fn read_journal(cx: &mut App) {
    send(cx, FailureCode::JournalFailed, "read-journal", |handle| {
        handle.read_journal()
    });
}
