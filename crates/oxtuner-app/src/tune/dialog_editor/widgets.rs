//! Per-row inputs, selects and their subscriptions.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::{Context, Entity, Subscription, Window};
use oxtuner_core::{DialogField, DialogFieldKind};

use super::constant::{self, ConstantInput, ConstantOption, ConstantSelect, InputKind};

use super::DialogEditor;

/// What a visible row needs as its trailing control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WidgetKind {
    /// A number input.
    Number,
    /// A text input, read-only until the core can store strings.
    Text,
    /// A definition-supplied option list.
    Select,
}

impl DialogEditor {
    /// Builds or refreshes the controls for the rows on screen.
    ///
    /// Widget entities need a window, and the editor learns of a snapshot in an
    /// observer, so the controls are made on the first render after the data
    /// arrives. Every later frame only syncs values the user is not typing into.
    pub(super) fn ensure_widgets(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };

        if self.widget_dialog.as_deref() != Some(dialog.id.as_str()) {
            self.inputs.clear();
            self.selects.clear();
            self.subscriptions.clear();
            self.force_sync = false;
            self.widget_dialog = Some(dialog.id.clone());
        }

        let force = std::mem::take(&mut self.force_sync);

        for (index, field) in dialog.fields.iter().enumerate() {
            if !field.gates.visible {
                continue;
            }

            match widget_kind(field) {
                None => {
                    self.inputs.remove(&index);
                    self.selects.remove(&index);
                    self.subscriptions.remove(&index);
                }
                Some(WidgetKind::Select) => {
                    self.inputs.remove(&index);

                    if !self.selects.contains_key(&index) {
                        let selected = constant::option_value(self.value(dialog, index));
                        let select = ConstantSelect::new(window, cx, &field.options, selected);
                        let subscription = subscribe_select(cx, index, select.state(), window);

                        self.selects.insert(index, select);
                        self.subscriptions.insert(index, subscription);
                    }

                    let selected = constant::option_value(self.value(dialog, index));

                    if let Some(select) = self.selects.get_mut(&index)
                        && (force || !select.is_focused(window, cx))
                    {
                        select.set_selected(selected, window, cx);
                    }
                }
                Some(kind @ (WidgetKind::Number | WidgetKind::Text)) => {
                    self.selects.remove(&index);

                    if !self.inputs.contains_key(&index) {
                        let text = constant::value_text(field, self.value(dialog, index));
                        let input_kind = if kind == WidgetKind::Number {
                            InputKind::Number
                        } else {
                            InputKind::Text
                        };
                        let input = ConstantInput::new(window, cx, text, input_kind);
                        let subscription = subscribe_input(cx, index, input.state(), window);

                        self.inputs.insert(index, input);
                        self.subscriptions.insert(index, subscription);
                    }

                    if let Some(input) = self.inputs.get(&index)
                        && (force || !input.is_focused(window, cx))
                    {
                        let text = constant::value_text(field, self.value(dialog, index));

                        input.set_text(text, window, cx);
                    }
                }
            }
        }
    }
}

/// The control a visible row needs, or none for a note or switch.
pub(super) fn widget_kind(field: &DialogField) -> Option<WidgetKind> {
    match field.kind {
        DialogFieldKind::Note | DialogFieldKind::Toggle => None,
        // A `bits` list with no usable label is a raw number in disguise; the
        // definition gives the tuner nothing to recognize, so the input shows
        // the value instead of an empty picker.
        DialogFieldKind::Select
            if field
                .options
                .iter()
                .any(|option| !option.label.trim().is_empty()) =>
        {
            Some(WidgetKind::Select)
        }
        _ if field.value.is_some() => Some(WidgetKind::Number),
        _ => Some(WidgetKind::Text),
    }
}

/// The subscription behind one numeric or text row.
fn subscribe_input(
    cx: &mut Context<'_, DialogEditor>,
    index: usize,
    state: &Entity<InputState>,
    window: &mut Window,
) -> Subscription {
    cx.subscribe_in(
        state,
        window,
        move |this, state, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit_input(index, state, window, cx);
            }
        },
    )
}

/// The subscription behind one select row.
fn subscribe_select(
    cx: &mut Context<'_, DialogEditor>,
    index: usize,
    state: &Entity<SelectState<Vec<ConstantOption>>>,
    window: &mut Window,
) -> Subscription {
    cx.subscribe_in(
        state,
        window,
        move |this, _, event: &SelectEvent<Vec<ConstantOption>>, _, cx| {
            if let SelectEvent::Confirm(Some(value)) = event {
                this.commit_select(index, *value, cx);
            }
        },
    )
}
