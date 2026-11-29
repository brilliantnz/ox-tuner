//! Reading the project's write journal.

use oxtuner_core::JournalEntry;

use super::*;

/// One journal row, shared by the dialog and the Activity panel.
pub(crate) fn entry_row(entry: &JournalEntry, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let color = if entry.result == "ok" {
        theme.success
    } else if entry.result == "failed" {
        theme.danger
    } else {
        theme.muted_foreground
    };

    h_flex()
        .gap_2()
        .py_0p5()
        .text_xs()
        .child(
            div()
                .w_48()
                .text_color(theme.muted_foreground)
                .child(entry.at.clone()),
        )
        .child(
            div()
                .w_20()
                .font_weight(FontWeight::MEDIUM)
                .child(entry.operation.clone()),
        )
        .child(div().w_20().child(entry.phase.clone()))
        .child(div().w_24().child(format!("{} cells", entry.cells)))
        .child(
            div()
                .flex_1()
                .text_color(color)
                .child(if entry.detail.is_empty() {
                    entry.result.clone()
                } else {
                    format!("{} · {}", entry.result, entry.detail)
                }),
        )
        .into_any_element()
}

/// Shows the project's write journal, newest last.
pub(crate) fn show_journal(window: &mut Window, cx: &mut App) {
    dialog::open(window, cx, |dialog, _, cx| {
        let journal = CoreService::status(cx).journal.clone();
        let muted = cx.theme().muted_foreground;
        let rows: Vec<_> = journal.as_ref().map_or_default(|journal| {
            journal
                .entries
                .iter()
                .rev()
                .take(100)
                .map(|entry| entry_row(entry, cx))
                .collect()
        });
        let path = journal
            .as_ref()
            .and_then(|journal| journal.path.clone())
            .map_or_else(
                || t!("app.journal.no_file").to_string(),
                |path| path.display().to_string(),
            );

        dialog
            .title(t!("app.journal.title"))
            .width(px(760.))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child(path))
                    .child(
                        div()
                            .max_h(px(420.))
                            .overflow_y_scrollbar()
                            .id("write-journal-list")
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().border)
                            .p_2()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .when(rows.is_empty(), |this| {
                                        this.child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(t!("app.journal.empty")),
                                        )
                                    })
                                    .children(rows),
                            ),
                    ),
            )
            .footer(h_flex().justify_end().child(dialog::close_button(
                "journal-close",
                t!("app.journal.close"),
            )))
    });
}
