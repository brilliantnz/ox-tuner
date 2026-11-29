//! Consent for importing a different-signature tune.

use super::*;

/// Asks for consent to import a tune with a different signature (S9).
pub(crate) fn show_import_consent(window: &mut Window, cx: &mut App) {
    let Some(path) = CoreService::status(cx).import_consent.clone() else {
        return;
    };

    dialog::open(window, cx, move |dialog, _, cx| {
        let danger = cx.theme().danger;
        let muted = cx.theme().muted_foreground;
        dialog
            .title(t!("app.import.consent_title"))
            .width(px(580.))
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(danger)
                            .font_weight(FontWeight::MEDIUM)
                            .child(t!("app.import.consent_warning")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(path.display().to_string()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.import.consent_body")),
                    ),
            )
            .footer(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("import-consent-cancel")
                            .label(t!("app.import.cancel"))
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("import-consent-confirm")
                            .label(t!("app.import.consent_confirm"))
                            .danger()
                            .on_click({
                                let path = path.clone();
                                move |_, window, cx| {
                                    core::import_tune_with_consent(&path, cx);
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
    });
}
