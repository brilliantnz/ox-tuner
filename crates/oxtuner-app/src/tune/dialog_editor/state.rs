//! The dialog editor's retained state and core snapshots.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui_kit::component::input::InputState;
use gpui_kit::{Context, Entity, FocusHandle, Focusable, SharedString, Subscription, Window};
use oxtuner_core::{DialogFieldKind, DialogView, Failure, FailureCode, GateState, SaveReport};

use super::constant::{self, ConstantInput, ConstantSelect};
use crate::core::CoreService;
use crate::i18n::t;
use crate::notifications::{self, NotificationDraft, NotificationKey, NotificationSeverity};

use super::helpers::{clamp, edited_value_with_hex, field_value, row_editable, switch_raw_value};

/// The dialog editor for the node selected in the navigation tree.
pub(crate) struct DialogEditor {
    pub(super) focus: FocusHandle,
    /// The menu label, shown until the snapshot arrives and if it never does.
    pub(super) label: SharedString,
    /// The dialog id the selection asked for.
    requested: Option<String>,
    /// Last seen snapshot. The editor owns it instead of reading the status in
    /// render, because a repaint would otherwise replace the row being edited.
    pub(super) dialog: Option<DialogView>,
    /// Last save seen, so its echo refreshes the "changed" marks.
    last_save: Option<SaveReport>,
    /// The failure that stopped this dialog from appearing or saving.
    pub(super) failure: Option<Failure>,
    /// Snapshots by dialog id, so a dialog that was open once draws on the next
    /// click instead of waiting for the core to answer again.
    cache: HashMap<String, DialogView>,
    /// The project the cache belongs to, so another folder starts clean.
    project_root: Option<PathBuf>,
    /// The definition revision the open rows were read under. A project switch
    /// or a reloaded definition invalidates the values on screen.
    definition_revision: u64,
    /// The tune revision the cache was filled at.
    cache_revision: u64,
    /// The tune revision the open snapshot was built at.
    dialog_revision: u64,
    /// The failure serial the editor has already acted on. A status change that
    /// carries the same rejection must not overwrite a newer keystroke.
    failure_serial: u64,
    /// Optimistic values not yet echoed by the core.
    pub(super) pending: HashMap<String, f64>,
    /// Per-row inputs, keyed by field index.
    pub(super) inputs: HashMap<usize, ConstantInput>,
    /// Per-row option pickers, keyed by field index.
    pub(super) selects: HashMap<usize, ConstantSelect>,
    /// The subscriptions that turn a control event into an edit.
    pub(super) subscriptions: HashMap<usize, Subscription>,
    /// Set when the core refused an edit, so the next frame redraws the stored
    /// value even inside a control the user still has focus in.
    pub(super) force_sync: bool,
    /// Whether this dialog already raised the power-cycle notice for its
    /// current set of changed settings.
    power_cycle_notified: bool,
    /// The dialog the controls were built for, so another dialog starts clean.
    pub(super) widget_dialog: Option<String>,
    _core: Subscription,
}

impl DialogEditor {
    /// An editor with no dialog loaded yet.
    #[expect(
        clippy::used_underscore_binding,
        reason = "the underscore marks a subscription kept only for its lifetime"
    )]
    pub(crate) fn new(cx: &mut Context<'_, Self>) -> Self {
        let _core = cx.observe_global::<CoreService>(DialogEditor::sync);
        let (project_root, definition_revision, failure_serial) = {
            let status = CoreService::status(cx);
            (
                status.project.as_ref().map(|project| project.root.clone()),
                status.definition_revision,
                status.failure_serial,
            )
        };

        Self {
            focus: cx.focus_handle(),
            label: SharedString::default(),
            requested: None,
            dialog: None,
            last_save: None,
            failure: None,
            cache: HashMap::new(),
            project_root,
            definition_revision,
            cache_revision: 0,
            dialog_revision: 0,
            failure_serial,
            pending: HashMap::new(),
            inputs: HashMap::new(),
            selects: HashMap::new(),
            subscriptions: HashMap::new(),
            force_sync: false,
            power_cycle_notified: false,
            widget_dialog: None,
            _core,
        }
    }

    /// Points the editor at a selected node.
    pub(crate) fn show(
        &mut self,
        label: SharedString,
        target: Option<&str>,
        cx: &mut Context<'_, Self>,
    ) {
        self.label = label;

        let Some(name) = target else {
            self.requested = None;
            self.failure = None;
            cx.notify();
            return;
        };

        let status = CoreService::status(cx);
        let tune_revision = status.tune_revision;
        let stale = self.dialog_revision != tune_revision;
        let already_shown = self.requested.as_deref() == Some(name)
            && self.dialog.as_ref().is_some_and(|dialog| dialog.id == name);

        if already_shown && !stale {
            cx.notify();
            return;
        }

        self.requested = Some(name.to_owned());
        self.failure = None;
        self.pending.clear();
        self.power_cycle_notified = false;

        let existing = status
            .dialog
            .as_ref()
            .filter(|dialog| dialog.id == name)
            .cloned();

        if stale {
            self.dialog = None;
            crate::core::read_dialog(name, cx);
        } else if let Some(dialog) = existing.or_else(|| self.cache.get(name).cloned()) {
            self.dialog = Some(dialog);
            self.dialog_revision = tune_revision;
        } else {
            self.dialog = None;
            crate::core::read_dialog(name, cx);
        }

        self.publish_power_cycle_notice(cx);
        cx.notify();
    }

    /// The gate of the table or curve the open dialog embeds, when carried.
    ///
    /// A dialog that wraps a grid reads its snapshot even while the grid is in
    /// front, so the panel can decide whether the definition still offers that
    /// grid. `None` means the snapshot has not arrived or the dialog carries no
    /// such embed; callers keep the grid available then.
    pub(crate) fn embed_state(&self, target: &str) -> Option<GateState> {
        let cached = self
            .requested
            .as_deref()
            .and_then(|name| self.cache.get(name));
        let dialog = self.dialog.as_ref().or(cached)?;

        dialog
            .tables
            .iter()
            .chain(dialog.curves.iter())
            .find(|embed| embed.id.eq_ignore_ascii_case(target))
            .map(|embed| embed.gates)
    }

    /// Drops the rows a different project or definition invalidates.
    fn reload(&mut self, cx: &mut Context<'_, Self>) {
        self.cache.clear();
        self.failure = None;
        self.dialog = None;
        self.dialog_revision = 0;
        self.pending.clear();
        self.power_cycle_notified = false;
        self.drop_controls();

        let Some(name) = self.requested.clone() else {
            return;
        };

        crate::core::read_dialog(&name, cx);
    }

    /// Drops every control and the subscription that keeps it alive.
    fn drop_controls(&mut self) {
        self.inputs.clear();
        self.selects.clear();
        self.subscriptions.clear();
        self.force_sync = false;
        self.widget_dialog = None;
    }

    /// Raises one notice while any visible setting still needs a power cycle.
    ///
    /// The notice lives in the notification surface, not in the board, so it
    /// can never push the cards down when it appears.
    fn publish_power_cycle_notice(&mut self, cx: &mut Context<'_, Self>) {
        let power_cycle_changed = self.dialog.as_ref().is_some_and(|dialog| {
            dialog
                .fields
                .iter()
                .any(|field| field.gates.visible && field.power_cycle && field.changed)
        });

        if power_cycle_changed && !self.power_cycle_notified {
            self.power_cycle_notified = true;
            notifications::publish(
                NotificationDraft::new(
                    NotificationSeverity::Warning,
                    t!("app.dialog.power_cycle").to_string(),
                    t!("app.dialog.power_cycle_changed").to_string(),
                )
                .key(NotificationKey::named("dialog-power-cycle")),
                cx,
            );
        } else if !power_cycle_changed {
            self.power_cycle_notified = false;
        }
    }

    /// Follows core events: a new snapshot, a failure, or a save that makes the
    /// changed marks stale.
    #[expect(
        clippy::too_many_lines,
        reason = "one observer folds the whole core status into the editor"
    )]
    fn sync(&mut self, cx: &mut Context<'_, Self>) {
        let mut snapshot = None;
        let mut failure = None;
        let mut edit_failed = false;
        let mut cleared = false;
        let mut saved = false;
        let mut reload = None;
        let mut dialog_matches = false;

        // A different project invalidates every snapshot. An edit or a save
        // moves the tune itself, so cached rows elsewhere are stale too.
        let (root, revision, definition_revision, failure_serial) = {
            let status = CoreService::status(cx);
            (
                status.project.as_ref().map(|project| project.root.clone()),
                status.tune_revision,
                status.definition_revision,
                status.failure_serial,
            )
        };
        let new_failure = failure_serial != self.failure_serial;
        self.failure_serial = failure_serial;

        if root != self.project_root || definition_revision != self.definition_revision {
            self.project_root = root;
            self.definition_revision = definition_revision;
            self.cache_revision = revision;
            self.reload(cx);
        } else if revision != self.cache_revision {
            self.cache_revision = revision;
            self.cache.clear();
        }

        {
            let status = CoreService::status(cx);
            if let Some(requested) = &self.requested {
                match status
                    .dialog
                    .as_ref()
                    .filter(|dialog| &dialog.id == requested)
                {
                    Some(dialog) => {
                        dialog_matches = true;
                        if self.dialog.as_ref() != Some(dialog) {
                            snapshot = Some(dialog.clone());
                        }
                    }
                    None => {
                        if status
                            .failure
                            .as_ref()
                            .is_some_and(|failure| failure.code == FailureCode::DialogUnavailable)
                        {
                            cleared = true;
                        }
                    }
                }
            }
            if let Some(failure_now) = &status.failure
                && matches!(
                    failure_now.code,
                    FailureCode::DialogUnavailable | FailureCode::DialogEditRejected
                )
            {
                edit_failed = new_failure && failure_now.code == FailureCode::DialogEditRejected;
                failure = Some(failure_now.clone());
            }
            if status.last_save != self.last_save {
                self.last_save.clone_from(&status.last_save);
                if self.last_save.is_some() {
                    saved = true;
                    reload.clone_from(&self.requested);
                }
            }
        }

        if let Some(dialog) = snapshot {
            self.failure = None;
            // An echo confirms only the values it carries; anything still
            // different stays optimistic.
            self.pending
                .retain(|variable, pending| field_value(&dialog, variable) != Some(*pending));
            self.cache.insert(dialog.id.clone(), dialog.clone());
            self.dialog = Some(dialog);
            self.dialog_revision = revision;
        }

        if dialog_matches {
            self.failure = None;
        }
        if edit_failed {
            // The core refused the value, so the editor must not keep showing
            // it as if it were pending. The next frame also redraws the stored
            // value inside a control that still has focus.
            self.pending.clear();
            self.force_sync = true;
        }
        if cleared {
            if let Some(name) = &self.requested {
                self.cache.remove(name);
            }
            self.dialog = None;
            self.dialog_revision = 0;
            self.pending.clear();
            self.drop_controls();
        }
        self.publish_power_cycle_notice(cx);
        if failure.is_some() {
            self.failure = failure;
        }
        if saved && let Some(name) = reload {
            crate::core::read_dialog(&name, cx);
        }
        cx.notify();
    }

    /// The displayed value of one field, optimistic edits first.
    pub(super) fn value(&self, dialog: &DialogView, index: usize) -> Option<f64> {
        let field = dialog.fields.get(index)?;

        self.pending.get(&field.variable).copied().or(field.value)
    }

    /// Commits a typed value after Enter or a focus change.
    pub(super) fn commit_input(
        &mut self,
        index: usize,
        state: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        let Some(field) = dialog.fields.get(index) else {
            return;
        };
        if !row_editable(field) || field.value.is_none() {
            return;
        }

        let text = state.read(cx).value().to_string();
        let Some(current) = self.value(dialog, index) else {
            return;
        };
        let Some(value) = edited_value_with_hex(current, &text, field.hex) else {
            return;
        };

        let value = clamp(value, field.minimum, field.maximum);
        let digits = field.digits;

        state.update(cx, |state, cx| {
            state.set_value(constant::number_text(value, digits), window, cx);
        });
        self.commit_value(index, value, cx);
    }

    /// Commits a picked option.
    pub(super) fn commit_select(&mut self, index: usize, value: u32, cx: &mut Context<'_, Self>) {
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        let Some(field) = dialog.fields.get(index) else {
            return;
        };
        if !row_editable(field) || field.kind != DialogFieldKind::Select {
            return;
        }

        self.commit_value(index, f64::from(value), cx);
    }

    /// Commits a switch position.
    pub(super) fn set_toggle(&mut self, index: usize, checked: bool, cx: &mut Context<'_, Self>) {
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        let Some(field) = dialog.fields.get(index) else {
            return;
        };
        if !row_editable(field) || field.kind != DialogFieldKind::Toggle {
            return;
        }

        let value = switch_raw_value(field.flip, checked);

        self.commit_value(index, value, cx);
    }

    /// Sends one value and marks it optimistic until the core echoes it.
    fn commit_value(&mut self, index: usize, value: f64, cx: &mut Context<'_, Self>) {
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        let Some(field) = dialog.fields.get(index) else {
            return;
        };
        if !row_editable(field) {
            return;
        }
        let Some(current) = self.value(dialog, index) else {
            return;
        };
        if constant::number_text(current, field.digits)
            == constant::number_text(value, field.digits)
        {
            return;
        }

        let variable = field.variable.clone();
        let dialog_id = dialog.id.clone();

        self.pending.insert(variable.clone(), value);
        self.failure = None;
        crate::core::edit_scalar(&dialog_id, &variable, field.index, value, cx);
        cx.notify();
    }

    pub(super) fn retry(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(name) = self.requested.clone() {
            crate::core::read_dialog(&name, cx);
            cx.notify();
        }
    }
}

impl Focusable for DialogEditor {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus.clone()
    }
}
