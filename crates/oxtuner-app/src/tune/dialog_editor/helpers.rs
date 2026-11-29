//! Pure helpers shared by the dialog editor's modules.

use gpui_kit::SharedString;
use oxtuner_core::{DialogAction, DialogField, DialogView};

use crate::i18n::t;
use oxtuner_ui::table::{EditOp, parse_edit};

/// One card's rows, in document order.
pub(super) struct SectionGroup {
    pub(super) title: String,
    pub(super) items: Vec<usize>,
}

/// Groups visible rows into consecutive panels.
///
/// The definition stores a panel title on every row, and a row's position is
/// the reading order the definition chose. A title that appears twice with
/// another panel between them is two cards, not one, so the grouping follows
/// runs of equal titles instead of collecting by title.
pub(super) fn sections(dialog_title: &str, fields: &[DialogField]) -> Vec<SectionGroup> {
    let mut groups: Vec<SectionGroup> = Vec::new();
    let mut current: Option<&str> = None;

    for (index, field) in fields.iter().enumerate() {
        if !field.gates.visible {
            continue;
        }

        if current != Some(field.section.as_str()) {
            current = Some(field.section.as_str());
            groups.push(SectionGroup {
                title: if field.section.is_empty() {
                    dialog_title.to_owned()
                } else {
                    field.section.clone()
                },
                items: Vec::new(),
            });
        }

        if let Some(group) = groups.last_mut() {
            group.items.push(index);
        }
    }

    groups
}

/// Whether the definition currently shows a row and lets it accept edits.
pub(super) fn row_available(field: &DialogField) -> bool {
    field.gates.visible && field.gates.enabled
}

/// Whether this session may start an edit on a row.
pub(super) fn row_editable(field: &DialogField) -> bool {
    field.writable && row_available(field)
}

/// Why a command button cannot run, or `None` when it can.
pub(super) fn command_block_reason(
    command: &DialogAction,
    writable: bool,
    can_reach_ecu: bool,
    writes_enabled: bool,
) -> Option<SharedString> {
    if !command.known {
        return Some(t!("app.dialog.command_unknown").to_string().into());
    }
    if !command.gates.enabled {
        return Some(t!("app.dialog.command_disabled").to_string().into());
    }
    if !writable {
        return Some(t!("app.dialog.read_only").to_string().into());
    }
    if !can_reach_ecu {
        return Some(t!("app.dialog.command_needs_connection").to_string().into());
    }
    if !writes_enabled {
        return Some(t!("app.dialog.command_needs_writes").to_string().into());
    }

    None
}

/// The message a `showMessageOnClick` flag carries, when the row has one.
pub(super) fn controller_message_from_flags(command: &DialogAction) -> Option<String> {
    let (index, _) = command
        .flags
        .iter()
        .enumerate()
        .find(|(_, flag)| flag.eq_ignore_ascii_case("showMessageOnClick"))?;
    let message = command.flags.get(index + 1)?.trim();

    (!message.is_empty()).then(|| message.to_owned())
}

/// Keeps a typed value inside the range the definition accepts.
pub(super) fn clamp(value: f64, minimum: Option<f64>, maximum: Option<f64>) -> f64 {
    let mut value = value;

    if let Some(minimum) = minimum {
        value = value.max(minimum);
    }
    if let Some(maximum) = maximum {
        value = value.min(maximum);
    }

    value
}

/// The raw value a switch position stores, honouring a flipped row.
pub(super) fn switch_raw_value(flip: bool, checked: bool) -> f64 {
    if flip == checked { 0.0 } else { 1.0 }
}

/// The value a typed edit asks for, from the row's current value.
///
/// A bare number replaces the value; `+2`, `*3`, `/4` and `+10%` are the
/// relative forms the table grid also accepts. `None` means the text is not an
/// edit and the row keeps its value.
#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "hex rows are integer constants; the parsed value is a small bit pattern"
)]
pub(super) fn edited_value_with_hex(current: f64, text: &str, hex: bool) -> Option<f64> {
    if hex {
        let trimmed = text.trim();
        if let Some(hex) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            && let Ok(value) = i64::from_str_radix(hex, 16)
        {
            return Some(value as f64);
        }
    }

    edited_value(current, text)
}

pub(super) fn edited_value(current: f64, text: &str) -> Option<f64> {
    let (operation, amount) = parse_edit(text).ok().flatten()?;
    let value = match operation {
        EditOp::Set => amount,
        EditOp::Add => current + amount,
        EditOp::Multiply => current * amount,
        EditOp::Divide => current / amount,
        EditOp::Percent => current * (1.0 + amount / 100.0),
    };

    value.is_finite().then_some(value)
}

/// The snapshot value of one variable, for echo reconciliation.
pub(super) fn field_value(dialog: &DialogView, variable: &str) -> Option<f64> {
    dialog
        .fields
        .iter()
        .find(|field| field.variable == variable)
        .and_then(|field| field.value)
}
