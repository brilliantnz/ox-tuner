//! Pure helpers shared by the table editor's modules.

use super::*;

pub(crate) fn bulk_item(
    grid: Entity<Table>,
    label: SharedString,
    op: BulkOp,
    disabled: bool,
) -> PopupMenuItem {
    PopupMenuItem::new(label)
        .disabled(disabled)
        .on_click(move |_, window, cx| {
            let focus = grid.read(cx).focus_handle(cx);
            grid.update(cx, |grid, cx| grid.bulk(op, cx));
            window.focus(&focus, cx);
        })
}

pub(crate) fn rebin_item(
    grid: Entity<Table>,
    label: SharedString,
    axis: oxtuner_core::AxisKind,
    disabled: bool,
) -> PopupMenuItem {
    PopupMenuItem::new(label)
        .disabled(disabled)
        .on_click(move |_, window, cx| {
            let focus = grid.read(cx).focus_handle(cx);
            grid.update(cx, |grid, cx| grid.rebin(axis, cx));
            window.focus(&focus, cx);
        })
}

pub(crate) fn format_value(value: f64, digits: u8) -> String {
    oxtuner_ui::format::fixed(value, digits)
}
