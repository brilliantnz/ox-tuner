//! Reviewing project-versus-ECU differences.

use super::*;

/// The project-versus-ECU comparison table.
fn conflict_table(
    cx: &App,
    rows: Vec<oxtuner_core::ConflictReport>,
    hidden: usize,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let mono = cx.theme().mono_font_family.clone();

    v_flex()
        .border_1()
        .border_color(border)
        .rounded(cx.theme().radius)
        .overflow_hidden()
        .child(
            h_flex()
                .gap_3()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(muted)
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .w(px(200.))
                        .min_w_0()
                        .truncate()
                        .child(t!("app.conflict.column_variable")),
                )
                .child(
                    div()
                        .w(px(64.))
                        .min_w_0()
                        .truncate()
                        .child(t!("app.conflict.column_cell")),
                )
                .child(div().flex_1().child(t!("app.conflict.column_project")))
                .child(div().flex_1().child(t!("app.conflict.column_ecu"))),
        )
        .children(rows.into_iter().map(move |row| {
            h_flex()
                .gap_3()
                .px_2()
                .py_1()
                .text_sm()
                .child(div().w(px(200.)).min_w_0().child(row.name))
                .child(div().w(px(64.)).text_xs().text_color(muted).child(
                    if row.row == 0 && row.column == 0 {
                        "—".to_owned()
                    } else {
                        format!("[{}:{}]", row.row, row.column)
                    },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(mono.clone())
                        .child(row.working),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(mono.clone())
                        .child(row.ecu),
                )
        }))
        .when(hidden > 0, |this| {
            this.child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(muted)
                    .child(t!("app.conflict.more", count = hidden.to_string())),
            )
        })
}

/// Opens the queued review prompt, if one is still owed.
pub(crate) fn retry_pending_review(cx: &mut App) {
    if !super::review::is_pending(cx) {
        return;
    }
    let Some(window) = crate::app::window::main(cx) else {
        return;
    };
    window
        .update(cx, |_, window, cx| show_conflicts(window, cx))
        .ok();
}

/// Shows the cells that differ between the project tune and the ECU tune.
#[expect(
    clippy::too_many_lines,
    reason = "the dialog reads its live gates, table and two choices in one builder"
)]
pub(crate) fn show_conflicts(window: &mut Window, cx: &mut App) {
    let status = CoreService::status(cx);
    let Some(read) = status.pages_read.clone() else {
        super::review::set_pending(cx, false);
        return;
    };
    // A dialog for a difference the core has already decided would offer
    // choices that no longer apply; every operation that decides clears the
    // list. The status can lag the read by one refresh, so it is not consulted.
    if read.conflicts.is_empty() {
        super::review::set_pending(cx, false);
        return;
    }

    // A read-only project cannot save either choice, so the dialog would be a
    // modal with both buttons disabled; the status bar carries the reason.
    let blocked = status
        .project
        .as_ref()
        .is_some_and(|project| project.read_only)
        || status.project_missing;
    if blocked {
        super::review::set_pending(cx, false);
        return;
    }

    // The review is the only path that satisfies the core's write gate. It
    // replaces whatever dialog is in the way instead of being dropped.
    if window.has_active_dialog(cx) {
        window.close_dialog(cx);
    }

    let total = read.conflicts.len();
    let rows: Vec<oxtuner_core::ConflictReport> = read.conflicts.iter().take(10).cloned().collect();
    let hidden = total.saturating_sub(rows.len());

    let opened = dialog::open(window, cx, move |dialog, _, cx| {
        let status = CoreService::status(cx);
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let connected = status.connection.is_some() && status.link_lost.is_none();
        let read_only = status
            .project
            .as_ref()
            .is_some_and(|project| project.read_only)
            || status.project_missing;
        let signature_ok = status.connection.as_ref().is_some_and(|connection| {
            !connection.read_only && connection.verdict == oxtuner_core::SignatureVerdict::Match
        });
        let ready = status.writes_enabled
            && connected
            && signature_ok
            && !read_only
            && status.write_halted.is_none();
        let ecu_ready = connected && !read_only;

        dialog
            .title(t!("app.conflict.title"))
            .width(px(680.))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child(if total == 1 {
                        t!("app.conflict.body_one")
                    } else {
                        t!("app.conflict.body", count = total.to_string())
                    }))
                    .child(conflict_table(cx, rows.clone(), hidden))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.conflict.keep_hint")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.conflict.use_ecu_hint")),
                    )
                    .when(read_only, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(danger)
                                .child(t!("app.conflict.read_only")),
                        )
                    })
                    .when(!read_only, |this| {
                        this.child(safety_warnings(
                            cx,
                            None,
                            status.writes_enabled,
                            connected,
                            status.write_halted.clone(),
                        ))
                    })
                    .when(connected && !signature_ok, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(danger)
                                .child(t!("app.conflict.signature")),
                        )
                    }),
            )
            .footer(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("conflict-project")
                            .label(t!("app.conflict.keep"))
                            .outline()
                            .disabled(!ready)
                            .on_click(|_, window, cx| {
                                core::resolve_conflicts(
                                    oxtuner_core::ConflictResolution::UseProject,
                                    cx,
                                );
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("conflict-ecu")
                            .label(t!("app.conflict.use_ecu"))
                            .primary()
                            .disabled(!ecu_ready)
                            .on_click(|_, window, cx| {
                                core::resolve_conflicts(
                                    oxtuner_core::ConflictResolution::UseEcu,
                                    cx,
                                );
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });

    super::review::set_pending(cx, !opened);
}
