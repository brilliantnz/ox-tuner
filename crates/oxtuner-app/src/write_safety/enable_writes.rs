//! The explicit consent that turns writes on.

use super::*;

/// Explains the write switch and turns it on after an explicit confirmation.
pub(crate) fn show_enable_writes(window: &mut Window, cx: &mut App) {
    let already = CoreService::status(cx).writes_enabled;
    let acknowledged = Rc::new(Cell::new(false));

    dialog::open(window, cx, move |dialog, _, cx| {
        let danger = cx.theme().danger;
        let muted = cx.theme().muted_foreground;
        let checked = acknowledged.get();
        dialog
            .title(if already {
                t!("app.writes.disable_title")
            } else {
                t!("app.writes.enable_title")
            })
            .width(px(560.))
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(danger)
                            .font_weight(FontWeight::MEDIUM)
                            .child(t!("app.writes.warning")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.writes.rules")),
                    )
                    .when(!already, |this| {
                        this.child(
                            Checkbox::new("writes-acknowledge")
                                .label(t!("app.writes.confirm_check"))
                                .checked(checked)
                                .on_click({
                                    let acknowledged = Rc::clone(&acknowledged);
                                    move |checked, _, cx| {
                                        acknowledged.set(*checked);
                                        cx.refresh_windows();
                                    }
                                }),
                        )
                    }),
            )
            .footer(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("writes-cancel")
                            .label(t!("app.writes.cancel"))
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("writes-confirm")
                            .label(if already {
                                t!("app.writes.disable")
                            } else {
                                t!("app.writes.enable")
                            })
                            .danger()
                            .disabled(!already && !checked)
                            .on_click(move |_, window, cx| {
                                core::set_writes_enabled(!already, cx);
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
