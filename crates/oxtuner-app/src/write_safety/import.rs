//! Choosing a `.msq` to import.

use gpui_kit::{App, PathPromptOptions};
use oxtuner_core::FailureCode;
use rust_i18n::t;

use crate::core;

/// Asks the OS for a `.msq` and imports it.
pub(crate) fn choose_import(cx: &mut App) {
    crate::app::picker::pick_path(
        cx,
        PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("app.import.title").to_string().into()),
        },
        "import picker",
        FailureCode::PickerFailed,
        |cx, path| core::import_tune(&path, cx),
    );
}
