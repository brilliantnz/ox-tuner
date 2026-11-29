//! The dialog editor's cards, fields and actions.

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::toolbar::Toolbar;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Disableable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px, rems,
};
use oxtuner_core::{DialogField, DialogFieldKind, DialogView, Failure};

use super::constant;
use crate::core::CoreService;
use crate::i18n::t;
use crate::notifications::{self, NotificationDraft, NotificationKey, NotificationSeverity};

use super::DialogEditor;
use super::helpers::{
    command_block_reason, controller_message_from_flags, row_available, row_editable, sections,
};

impl DialogEditor {
    fn render_header(&self, dialog: Option<&DialogView>, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let title: SharedString =
            dialog.map_or_else(|| self.label.clone(), |dialog| dialog.title.clone().into());
        let writable = dialog.is_some_and(|dialog| dialog.writable);
        let dirty = dialog.is_some_and(|dialog| dialog.changed > 0 || !self.pending.is_empty());

        let toolbar = Toolbar::new("dialog-toolbar").child(
            Button::new("dialog-save")
                .label(t!("app.dialog.save"))
                .tooltip(t!("app.dialog.save_tooltip"))
                .primary()
                .disabled(!writable || !dirty)
                .on_click(|_, _, cx| crate::core::save_tune(cx)),
        );

        h_flex()
            .h_10()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(title),
                    )
                    .when(!writable && dialog.is_some(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(theme.danger)
                                .child(t!("app.dialog.read_only")),
                        )
                    }),
            )
            .child(toolbar)
            .into_any_element()
    }

    /// The panel cards, in document order.
    fn render_board(&self, dialog: &DialogView, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let groups = sections(&dialog.title, &dialog.fields);

        let mut board = v_flex()
            .debug_selector(|| "constant-board".to_string())
            .id("constant-board")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_4()
            .gap_4();

        // The power-cycle notice is a notification now, so it does not move the
        // cards when it appears.

        for (ordinal, group) in groups.iter().enumerate() {
            let rows = group
                .items
                .iter()
                .map(|index| self.render_field(dialog, *index, &dialog.fields[*index], cx))
                .collect();

            board = board.child(constant::card(
                ("constant-card", ordinal),
                group.title.clone().into(),
                // The definition id used to sit under the card title.
                // dialog.id.clone().into(),
                rows,
                cx,
            ));
        }

        if let Some(actions) = command_card(dialog, cx) {
            board = board.child(actions);
        }

        if let Some(help) = help_card(dialog, cx) {
            board = board.child(help);
        }

        if !dialog.unmodeled.is_empty() {
            let names = dialog
                .unmodeled
                .iter()
                .map(|row| row.keyword.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            board = board.child(
                div()
                    .px_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t!("app.dialog.unmodeled", names = names)),
            );
        }

        if !dialog.unavailable.is_empty() {
            board = board.child(
                div()
                    .px_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t!(
                        "app.dialog.unavailable_panels",
                        names = dialog.unavailable.join(", ")
                    )),
            );
        }

        board.into_any_element()
    }

    /// One row: label and metadata on the leading edge, control on the trailing.
    fn render_field(
        &self,
        dialog: &DialogView,
        index: usize,
        field: &DialogField,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let available = row_available(field);
        let value = self.value(dialog, index);
        let changed = field.changed || self.pending.contains_key(&field.variable);

        let control = match field.kind {
            DialogFieldKind::Note => return constant::note(index, field, cx),
            DialogFieldKind::Toggle => {
                let raw = value.unwrap_or(0.0);
                let checked = if field.flip { raw == 0.0 } else { raw != 0.0 };

                constant::switch_control(
                    ("constant-switch", index),
                    checked,
                    row_editable(field),
                    field.label.clone().into(),
                    cx.listener(move |this, checked: &bool, _, cx| {
                        this.set_toggle(index, *checked, cx);
                    }),
                )
                .into_any_element()
            }
            DialogFieldKind::Select => self.selects.get(&index).map_or_else(
                || fallback_value(field, value, cx),
                |select| select.render(row_editable(field), field.label.clone().into()),
            ),
            DialogFieldKind::Value | DialogFieldKind::Slider => {
                self.inputs.get(&index).map_or_else(
                    || fallback_value(field, value, cx),
                    |input| {
                        input.render(
                            field.units.clone().into(),
                            available,
                            row_editable(field),
                            cx,
                        )
                    },
                )
            }
        };

        let mut lane = div()
            .id(format!(
                "constant-control-{}-{}-{}",
                dialog.id, index, field.variable
            ))
            .w_48()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_end()
            .gap_2();

        if !available {
            let reason = t!("app.dialog.unavailable_for_settings").to_string();

            lane = lane.tooltip(move |window, cx| {
                Tooltip::new(reason.clone()).text_xs().build(window, cx)
            });
        }

        h_flex()
            .debug_selector(move || format!("constant-row-{index}"))
            .h(rems(3.5))
            .items_center()
            .gap_4()
            .px_4()
            .py_2()
            // To drop the first row's top border again, replace these two
            // lines with `.when(!first, |this| this.border_t_1()...)`.
            .border_t_1()
            .border_color(theme.border.opacity(0.5))
            .child(constant::field_label(field, index, available, cx))
            .child(
                lane.child(constant::changed_mark(changed, cx))
                    .child(div().flex_1().min_w_0().flex().justify_end().child(control)),
            )
            .into_any_element()
    }

    fn render_content(
        &self,
        dialog: Option<&DialogView>,
        failure: Option<&Failure>,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();

        if let Some(dialog) = dialog {
            let has_visible = dialog.fields.iter().any(|field| field.gates.visible)
                || dialog.actions.iter().any(|command| command.gates.visible);

            if !has_visible && dialog.unavailable.is_empty() {
                let message = if dialog.fields.is_empty() {
                    t!("app.dialog.empty")
                } else {
                    t!("app.dialog.no_visible_fields")
                };

                return div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(message)
                    .into_any_element();
            }

            return div()
                .flex_1()
                .min_h_0()
                .child(self.render_board(dialog, cx))
                .into_any_element();
        }

        let body =
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .px_6()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(
                    if failure.is_some() {
                        t!("app.dialog.unavailable")
                    } else {
                        t!("app.dialog.loading")
                    },
                ));

        if let Some(failure) = failure {
            body.child(
                div()
                    .max_w(px(440.))
                    .text_sm()
                    .text_center()
                    .text_color(theme.muted_foreground)
                    .child(failure.message.clone()),
            )
            .child(
                Button::new("dialog-retry")
                    .label(t!("app.dialog.retry"))
                    .outline()
                    .on_click(cx.listener(|this, _, _, cx| this.retry(cx))),
            )
            .into_any_element()
        } else {
            body.into_any_element()
        }
    }

    fn render_status(&self, dialog: &DialogView, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let changed = dialog.changed + self.pending.len();

        h_flex()
            .h_8()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_4()
            .px_3()
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(t!("app.dialog.hint"))
            .child(
                h_flex()
                    .items_center()
                    .gap_4()
                    .when(changed > 0, |this| {
                        this.child(
                            div()
                                .text_color(theme.warning)
                                .child(t!("app.dialog.changed", count = changed.to_string())),
                        )
                    })
                    .when_some(self.failure.as_ref(), |this, failure| {
                        this.child(
                            div()
                                .max_w(px(360.))
                                .truncate()
                                .text_color(theme.danger)
                                .child(failure.message.clone()),
                        )
                    }),
            )
            .into_any_element()
    }
}

/// The `commandButton` rows the definition declares, as one card.
///
/// A raw controller action is never run on open, close or edit; every button
/// is a separate click. A button is muted when the definition does not declare
/// the command, its gate is off, the session is read-only, or there is no
/// connection or no write access to carry it.
fn command_card(dialog: &DialogView, cx: &mut Context<'_, DialogEditor>) -> Option<AnyElement> {
    let theme = cx.theme().clone();
    let status = CoreService::status(cx);
    let can_reach_ecu = status
        .connection
        .as_ref()
        .is_some_and(|connection| !connection.read_only);
    let writes_enabled = status.writes_enabled;

    let rows: Vec<AnyElement> = dialog
        .actions
        .iter()
        .filter(|command| command.gates.visible)
        .map(|command| {
            let blocked =
                command_block_reason(command, dialog.writable, can_reach_ecu, writes_enabled);
            let message = controller_message_from_flags(command);
            let dialog_id = dialog.id.clone();
            let command_name = command.command.clone();
            let command_label = command.label.clone();

            // A dialog that declares the same command with the same label
            // twice would share this id; that would be one row's worth of UI
            // written twice, not two commands.
            let mut button = Button::new(format!(
                "dialog-command-{}-{}-{}",
                dialog.id, command.command, command.label
            ))
            .label(t!("app.dialog.run"))
            .ghost();

            match blocked {
                Some(reason) => {
                    button = button.disabled(true).tooltip(reason);
                }
                None => {
                    button = button.on_click(move |_, _, cx| {
                        send_command(
                            CommandRef {
                                dialog: &dialog_id,
                                command: &command_name,
                                label: &command_label,
                            },
                            message.clone(),
                            cx,
                        );
                    });
                }
            }

            h_flex()
                .h(rems(3.5))
                .items_center()
                .justify_between()
                .gap_4()
                .px_4()
                .py_2()
                .border_t_1()
                .border_color(theme.border.opacity(0.5))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_sm()
                        .child(command.label.clone()),
                )
                .child(button)
                .into_any_element()
        })
        .collect();

    if rows.is_empty() {
        return None;
    }

    Some(constant::card(
        ("constant-actions", 0usize),
        t!("app.dialog.actions"),
        rows,
        cx,
    ))
}

/// The names one command button publishes under.
#[derive(Clone, Copy)]
struct CommandRef<'a> {
    dialog: &'a str,
    command: &'a str,
    label: &'a str,
}

/// Sends a command button's action and shows its declared message.
fn send_command(target: CommandRef<'_>, message: Option<String>, cx: &mut App) {
    let CommandRef {
        dialog,
        command,
        label,
    } = target;

    if crate::core::run_controller_command(dialog, command, cx)
        && let Some(message) = message
    {
        notifications::publish(
            NotificationDraft::new(
                NotificationSeverity::Info,
                t!("app.dialog.command_sent").to_string(),
                message,
            )
            .key(NotificationKey::named(format!(
                "dialog-command-{dialog}-{command}-{label}"
            ))),
            cx,
        );
    }
}

/// Help links declared by the dialog, as one card.
fn help_card(dialog: &DialogView, cx: &mut Context<'_, DialogEditor>) -> Option<AnyElement> {
    let mut rows = Vec::new();

    if let Some(topic) = dialog.topic_help.as_deref() {
        rows.push(help_row(
            "topic",
            t!("app.dialog.topic_help").to_string(),
            topic,
            cx,
        ));
    }

    for (index, link) in dialog.help_links.iter().enumerate() {
        let label = if link.title.trim().is_empty() {
            link.topic.clone()
        } else {
            link.title.clone()
        };
        rows.push(help_row(&format!("link-{index}"), label, &link.topic, cx));
    }

    if rows.is_empty() {
        return None;
    }

    Some(constant::card(
        ("constant-help", 0usize),
        t!("app.dialog.help"),
        rows,
        cx,
    ))
}

/// One help row: a URL opens in the browser, a topic id stays read-only.
fn help_row(id: &str, label: String, topic: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let opens = topic.starts_with("http://") || topic.starts_with("https://");

    let mut row = h_flex()
        .h(rems(3.5))
        .items_center()
        .justify_between()
        .gap_4()
        .px_4()
        .py_2()
        .border_t_1()
        .border_color(theme.border.opacity(0.5))
        .child(div().min_w_0().flex_1().truncate().text_sm().child(label));

    if opens {
        let url = topic.to_owned();
        row = row.child(
            Button::new(SharedString::from(format!("dialog-help-{id}")))
                .label(t!("app.dialog.open_help"))
                .ghost()
                .on_click(move |_, _, cx| cx.open_url(&url)),
        );
    } else {
        row = row.child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(topic.to_owned()),
        );
    }

    row.into_any_element()
}

impl Render for DialogEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.ensure_widgets(window, cx);

        let theme = cx.theme().clone();
        let header = self.render_header(self.dialog.as_ref(), cx);
        let content = self.render_content(self.dialog.as_ref(), self.failure.as_ref(), cx);
        let status = self
            .dialog
            .as_ref()
            .map(|dialog| self.render_status(dialog, cx));

        v_flex()
            .size_full()
            .min_h_0()
            .bg(theme.background)
            .text_color(theme.foreground)
            .track_focus(&self.focus)
            .child(header)
            .child(content)
            .when_some(status, gpui_kit::ParentElement::child)
    }
}

/// A read-only value when the control for a row is not available.
fn fallback_value(field: &DialogField, value: Option<f64>, cx: &App) -> AnyElement {
    div()
        .w_full()
        .truncate()
        .text_right()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(constant::value_text(field, value))
        .into_any_element()
}
