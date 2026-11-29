//! Confirming that local edits are discarded.

use super::*;

/// Confirms discarding local edits.
pub(crate) fn show_revert(window: &mut Window, cx: &mut App) {
    let unsaved = CoreService::status(cx)
        .tune_status
        .as_ref()
        .map_or(0, |status| status.unsaved.cells);

    dialog::open(window, cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        dialog
            .title(t!("app.revert.title"))
            .width(px(500.))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .child(t!("app.revert.body", cells = unsaved.to_string())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.revert.snapshot")),
                    ),
            )
            .footer(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(dialog::close_button(
                        "revert-cancel",
                        t!("app.revert.cancel"),
                    ))
                    .child(
                        Button::new("revert-confirm")
                            .label(t!("app.revert.confirm"))
                            .danger()
                            .disabled(unsaved == 0)
                            .on_click(|_, window, cx| {
                                core::revert_tune(cx);
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
