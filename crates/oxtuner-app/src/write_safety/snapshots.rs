//! Listing snapshots and asking for a restore.

use super::*;

/// Lists the project's snapshots with a restore button each.
pub(crate) fn show_snapshots(window: &mut Window, cx: &mut App) {
    dialog::open(window, cx, |dialog, _, cx| {
        let snapshots = CoreService::status(cx).snapshots.clone();
        let muted = cx.theme().muted_foreground;
        let rows: Vec<_> = snapshots
            .iter()
            .rev()
            .map(|path| {
                let restore = path.clone();
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_0p5()
                    .text_xs()
                    .child(div().flex_1().child(path.file_name().map_or_else(
                        || path.display().to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    )))
                    .child(
                        Button::new(gpui_kit::ElementId::Name(
                            format!("restore-snapshot-{}", path.display()).into(),
                        ))
                        .label(t!("app.snapshots.restore"))
                        .small()
                        .ghost()
                        .on_click(move |_, window, cx| {
                            core::restore_snapshot(&restore, cx);
                            window.close_dialog(cx);
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        dialog
            .title(t!("app.snapshots.title"))
            .width(px(620.))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.snapshots.hint")),
                    )
                    .child(
                        div()
                            .max_h(px(420.))
                            .overflow_y_scrollbar()
                            .id("snapshot-list")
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
                                                .child(t!("app.snapshots.empty")),
                                        )
                                    })
                                    .children(rows),
                            ),
                    ),
            )
            .footer(h_flex().justify_end().child(dialog::close_button(
                "snapshots-close",
                t!("app.snapshots.close"),
            )))
    });
}
