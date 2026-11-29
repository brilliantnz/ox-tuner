//! The asynchronous OS path pickers.
//!
//! Every picker has the same shape: ask the platform, take the first path, and
//! report a failed channel through the notification policy. Callers supply only
//! the prompt and what to do with the chosen path.

use std::path::PathBuf;

use gpui_kit::{App, PathPromptOptions};
use oxtuner_core::FailureCode;

use crate::core;

/// Prompts for one path and hands it to `on_pick` on the UI thread.
///
/// A cancelled dialog is not an error. A failed prompt is reported with
/// `failure` and a `what` label for the log.
pub(crate) fn pick_path(
    cx: &mut App,
    options: PathPromptOptions,
    what: &'static str,
    failure: FailureCode,
    on_pick: impl FnOnce(&mut App, PathBuf) + 'static,
) {
    let receiver = cx.prompt_for_paths(options);

    cx.spawn(async move |cx| match receiver.await {
        Ok(Ok(Some(paths))) => {
            if let Some(path) = paths.into_iter().next() {
                cx.update(move |cx| on_pick(cx, path));
            }
        }
        Ok(Ok(None)) => {}
        Ok(Err(error)) => {
            tracing::warn!(%error, picker = what, "path picker failed");

            cx.update(|cx| core::report_failure(cx, failure, error.to_string()));
        }
        Err(error) => {
            tracing::warn!(%error, picker = what, "path picker channel closed");

            cx.update(|cx| core::report_failure(cx, failure, error.to_string()));
        }
    })
    .detach();
}
