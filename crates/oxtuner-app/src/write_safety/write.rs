//! Confirming a write to ECU RAM.

use super::*;

/// Confirms syncing tune values that differ from ECU RAM.
pub(crate) fn show_write(window: &mut Window, cx: &mut App) {
    let status = CoreService::status(cx);
    let writes_enabled = status.writes_enabled;
    let pending = status
        .tune_status
        .as_ref()
        .map_or(0, |status| status.pending_write.cells);
    let conflicts = status
        .tune_status
        .as_ref()
        .map_or(0, |status| status.conflicts);
    let halted = status.write_halted.clone();
    let connected = status.connection.is_some();

    dialog::open(window, cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let ready =
            writes_enabled && connected && halted.is_none() && conflicts == 0 && pending > 0;
        dialog
            .title(t!("app.write.title"))
            .width(px(540.))
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .child(t!("app.write.body", cells = pending.to_string())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.write.snapshot")),
                    )
                    .child(safety_warnings(
                        cx,
                        (conflicts > 0)
                            .then(|| t!("app.write.conflicts", cells = conflicts.to_string())),
                        writes_enabled,
                        connected,
                        halted.clone(),
                    ))
                    .when_some(halted.clone(), |this, _| {
                        this.child(
                            Button::new("write-acknowledge")
                                .label(t!("app.write.acknowledge"))
                                .small()
                                .ghost()
                                .on_click(|_, window, cx| {
                                    core::acknowledge_write_failure(cx);
                                    window.close_dialog(cx);
                                }),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.write.verify")),
                    ),
            )
            .footer(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("write-cancel")
                            .label(t!("app.write.cancel"))
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("write-confirm")
                            .label(t!("app.write.confirm"))
                            .primary()
                            .disabled(!ready)
                            .on_click(|_, window, cx| {
                                core::write_to_ram(cx);
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
