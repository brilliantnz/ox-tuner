//! The shared blockers shown by write confirmations.

use super::*;

/// The reasons a write or burn cannot start, in one place.
///
/// Both dialogs name the same blockers; only the conflict sentence differs, so
/// the caller passes it already translated.
pub(crate) fn safety_warnings(
    cx: &App,
    conflict: Option<SharedString>,
    writes_enabled: bool,
    connected: bool,
    halted: Option<String>,
) -> impl IntoElement {
    let danger = cx.theme().danger;
    v_flex()
        .gap_1()
        .when_some(conflict, |this, text| {
            this.child(div().text_xs().text_color(danger).child(text))
        })
        .when(!writes_enabled, |this| {
            this.child(
                div()
                    .text_xs()
                    .text_color(danger)
                    .child(t!("app.write.writes_off")),
            )
        })
        .when(!connected, |this| {
            this.child(
                div()
                    .text_xs()
                    .text_color(danger)
                    .child(t!("app.write.not_connected")),
            )
        })
        .when_some(halted, |this, reason| {
            this.child(
                div()
                    .text_xs()
                    .text_color(danger)
                    .child(t!("app.write.halted", reason = reason)),
            )
        })
}
