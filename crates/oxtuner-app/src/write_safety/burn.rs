//! Confirming a burn from RAM to flash.

use super::*;

/// The burn confirmation's main sentence.
fn burn_body(flash_known: bool, pending: usize, pages: usize) -> SharedString {
    if flash_known {
        t!(
            "app.burn.body",
            pages = pages.to_string(),
            cells = pending.to_string()
        )
    } else {
        t!("app.burn.body_unknown")
    }
}

/// Confirms burning RAM to flash.
pub(crate) fn show_burn(window: &mut Window, cx: &mut App) {
    let status = CoreService::status(cx);
    let writes_enabled = status.writes_enabled;
    let pending = status
        .tune_status
        .as_ref()
        .map_or(0, |status| status.pending_burn.cells);
    let unsent = status
        .tune_status
        .as_ref()
        .map_or(0, |status| status.pending_write.cells);
    let conflicts = status
        .tune_status
        .as_ref()
        .map_or(0, |status| status.conflicts);
    let flash_known = status
        .tune_status
        .as_ref()
        .is_some_and(|status| status.flash_known);
    let connected = status.connection.is_some();
    let halted = status.write_halted.clone();
    let pages = status
        .connection
        .as_ref()
        .map_or(0, |connection| connection.pages);

    dialog::open(window, cx, move |dialog, _, cx| {
        let danger = cx.theme().danger;
        let muted = cx.theme().muted_foreground;
        let ready =
            writes_enabled && connected && halted.is_none() && conflicts == 0 && unsent == 0;
        dialog
            .title(t!("app.burn.title"))
            .width(px(560.))
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(danger)
                            .font_weight(FontWeight::MEDIUM)
                            .child(t!("app.burn.warning")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .child(burn_body(flash_known, pending, pages)),
                    )
                    .child(safety_warnings(
                        cx,
                        (conflicts > 0)
                            .then(|| t!("app.burn.conflicts", cells = conflicts.to_string())),
                        writes_enabled,
                        connected,
                        halted.clone(),
                    ))
                    .when(unsent > 0, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(danger)
                                .child(t!("app.burn.unsent", cells = unsent.to_string())),
                        )
                    })
                    .when(connected && !flash_known, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(t!("app.burn.flash_unknown")),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.burn.snapshot")),
                    ),
            )
            .footer(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(dialog::close_button("burn-cancel", t!("app.burn.cancel")))
                    .child(
                        Button::new("burn-confirm")
                            .label(t!("app.burn.confirm"))
                            .danger()
                            .disabled(!ready)
                            .on_click(|_, window, cx| {
                                core::burn_to_flash(cx);
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
