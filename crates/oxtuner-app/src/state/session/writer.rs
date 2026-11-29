//! Debounced persistence of session and layout changes.

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::App;
use oxtuner_core::ProjectLayout;

use super::AppState;
use crate::core::CoreService;
use crate::state::store;

/// How long to wait after the last layout/window change before writing.
///
/// A drag emits only one resize callback in gpui-kit's resizable component, but
/// window bounds can arrive in bursts while a window is being moved. Half a
/// second keeps a drag from causing a write per frame while still surviving a
/// crash with at most this much lost.
pub(crate) const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

thread_local! {
    /// The newest requested write. GPUI runs the app and every `cx.update` on
    /// the main thread, so a thread-local is the right scope for it — and unlike
    /// an app global it cannot be missing at the moment a drag fires.
    pub(crate) static SAVE_GENERATION: Cell<u64> = const { Cell::new(0) };
    /// Whether a debounce task is already waiting to write.
    pub(crate) static SAVE_PENDING: Cell<bool> = const { Cell::new(false) };
    /// The last layout sent to the core, keyed by project. Core conversations
    /// are strictly sequential, so a layout that did not move must not occupy
    /// the loop a drag never touched — only a change earns a command.
    pub(crate) static SENT_LAYOUT: std::cell::RefCell<Option<(PathBuf, ProjectLayout)>> =
        const { std::cell::RefCell::new(None) };
}

/// Forgets the layout recorded as sent, so the next change writes it again.
///
/// The core answers [`oxtuner_core::Event::ProjectLayoutSaved`] with whether
/// the layout reached the file. A refusal must not stay in the record, or the
/// next identical layout would look stored and never be retried.
pub(crate) fn forget_sent_layout() {
    SENT_LAYOUT.with(|last| *last.borrow_mut() = None);
}

/// Schedules a debounced state write.
///
/// Every call bumps a generation; the waiting task writes once the burst has
/// gone quiet, and writes again if changes arrived while it was writing.
///
/// Only one task ever waits. A live window resize reports bounds changes every
/// frame, and spawning a fresh timer task for each one kept the executor busy
/// on top of the layout work — which showed up as the panels stuttering while
/// the window was being dragged.
pub(crate) fn schedule_save(cx: &mut App) {
    SAVE_GENERATION.with(|next| next.set(next.get().wrapping_add(1)));

    if SAVE_PENDING.with(Cell::get) {
        return;
    }
    SAVE_PENDING.with(|pending| pending.set(true));

    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let generation = SAVE_GENERATION.with(Cell::get);

            // The snapshot is taken on the UI thread so the document stays
            // coherent. The flush and rename then run on the background
            // executor: `sync_all` can stall on a busy disk, and the UI thread
            // has no business waiting for it. The layout also belongs to the
            // open project, so it is captured with the same snapshot.
            let (path, data, project_snapshot) = cx.update(|cx| {
                let global = cx.global::<AppState>();
                let project_snapshot = CoreService::status(cx)
                    .project
                    .as_ref()
                    .map(|project| (project.root.clone(), global.data.layout.to_project_layout()));
                (global.path.clone(), global.data.clone(), project_snapshot)
            });
            let (path, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = store::write_json(&path, &data);
                    (path, result)
                })
                .await;
            if let Err(error) = result {
                tracing::error!(
                    %error,
                    path = %path.display(),
                    "could not save application state"
                );
            }
            if let Some((root, layout)) = project_snapshot {
                // The snapshot was taken up to a debounce interval ago: a
                // project switch in that window would write project A's
                // layout into B's state file. Only the open project's own
                // root may receive it.
                let fresh = SENT_LAYOUT
                    .with(|last| last.borrow().as_ref() != Some(&(root.clone(), layout.clone())));
                if fresh {
                    let accepted = cx.update(|cx| {
                        let still_open = CoreService::status(cx)
                            .project
                            .as_ref()
                            .is_some_and(|project| project.root == root);
                        still_open && crate::core::save_project_layout(cx, layout.clone())
                    });

                    // Recorded only after the send was accepted, so a refused
                    // command is retried on the next change instead of being
                    // remembered as stored.
                    if accepted {
                        SENT_LAYOUT.with(|last| *last.borrow_mut() = Some((root, layout)));
                    }
                }
            }

            // Checked and cleared with no await in between, so a change that
            // arrives later starts a new task rather than being swallowed.
            if SAVE_GENERATION.with(Cell::get) == generation {
                SAVE_PENDING.with(|pending| pending.set(false));
                return;
            }
        }
    })
    .detach();
}
