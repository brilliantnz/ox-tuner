//! Choosing and reading an ECU definition file.

use std::path::PathBuf;

use gpui_kit::{App, PathPromptOptions};
use oxtuner_core::FailureCode;
use rust_i18n::t;

use crate::core;

/// Asks the OS for an ECU definition file, reads it, and hands it to the core.
pub(crate) fn choose_definition(cx: &mut App) {
    crate::app::picker::pick_path(
        cx,
        PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("app.menu.open_definition").to_string().into()),
        },
        "definition picker",
        FailureCode::PickerFailed,
        |cx, path| load(path, cx),
    );
}

/// Reads `path` and loads it in the core.
///
/// The read happens here, on the UI thread, because it is user-initiated and one
/// shot; the parsing it feeds is already off this thread.
#[expect(
    clippy::needless_pass_by_value,
    reason = "the file dialog hands the chosen path over to this one-shot load"
)]
fn load(path: PathBuf, cx: &mut App) {
    let label = path
        .file_name()
        .and_then(|name| name.to_str())
        .map_or_else(|| path.display().to_string(), str::to_owned);

    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "could not read the definition");
            core::report_failure(cx, FailureCode::DefinitionRejected, error.to_string());
            return;
        }
    };

    let Some(handle) = core::core_handle_or_report_failure(cx, FailureCode::DefinitionRejected)
    else {
        return;
    };
    if let Err(error) = handle.load_definition(label, bytes) {
        tracing::warn!(%error, "the core refused the definition");
        core::report_failure(cx, FailureCode::DefinitionRejected, error.to_string());
    }
}
