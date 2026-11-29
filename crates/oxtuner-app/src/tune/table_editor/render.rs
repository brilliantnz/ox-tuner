//! The table editor's toolbar, grid and status line.

use super::*;

impl TableEditor {
    #[expect(
        clippy::too_many_lines,
        reason = "one header render lays out the axes, corner and controls together"
    )]
    fn render_header(&self, table: Option<&TableView>, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let title: SharedString =
            table.map_or_else(|| self.label.clone(), |table| table.title.clone().into());
        let power_cycle = t!("app.table.power_cycle");
        let axis_caption = |axis: &oxtuner_core::AxisView| {
            if axis.power_cycle {
                format!("{} ({power_cycle})", axis.caption())
            } else {
                axis.caption()
            }
        };
        let axes = table.map(|table| {
            format!(
                "{} · {}",
                axis_caption(&table.x_axis),
                axis_caption(&table.y_axis)
            )
        });
        let read_only = table.is_some_and(|table| !table.writable);
        let table_power_cycle = table.is_some_and(|table| table.power_cycle);
        let has_table = table.is_some();
        let is_curve = table.is_some_and(|table| table.curve.is_some());

        let copy = self.table.clone();
        let paste = self.table.clone();
        let undo = self.table.clone();
        let redo = self.table.clone();
        let operations = self.table.clone();

        // A menu entry that cannot run is shown disabled: the selection's shape
        // decides, and the operation explains itself in its label.
        let (can_undo, can_redo, bulk, rebin) = {
            let model = self.table.read(cx).model();
            (
                model.can_undo(),
                model.can_redo(),
                [
                    model.bulk_available(BulkOp::InterpolateRows),
                    model.bulk_available(BulkOp::InterpolateColumns),
                    model.bulk_available(BulkOp::Smooth),
                    model.bulk_available(BulkOp::Equalize),
                    model.bulk_available(BulkOp::FillDown),
                    model.bulk_available(BulkOp::FillRight),
                ],
                [
                    model.can_rebin(oxtuner_core::AxisKind::X),
                    model.can_rebin(oxtuner_core::AxisKind::Y),
                ],
            )
        };
        let [
            interpolate_rows,
            interpolate_columns,
            smooth,
            equalize,
            fill_down,
            fill_right,
        ] = bulk;
        let [rebin_x, rebin_y] = rebin;

        let changed = table.map_or(0, oxtuner_core::TableView::changed_cells);
        let operations_button = Button::new("table-operations")
            .label(t!("app.table.operations"))
            .compact()
            .ghost()
            .dropdown_caret(true)
            .disabled(!has_table || read_only)
            .dropdown_menu(move |menu, _, _| {
                menu.item(bulk_item(
                    operations.clone(),
                    t!("app.table.interpolate_rows"),
                    BulkOp::InterpolateRows,
                    !interpolate_rows,
                ))
                .item(bulk_item(
                    operations.clone(),
                    t!("app.table.interpolate_columns"),
                    BulkOp::InterpolateColumns,
                    !interpolate_columns,
                ))
                .item(bulk_item(
                    operations.clone(),
                    t!("app.table.smooth"),
                    BulkOp::Smooth,
                    !smooth,
                ))
                .item(bulk_item(
                    operations.clone(),
                    t!("app.table.equalize"),
                    BulkOp::Equalize,
                    !equalize,
                ))
                .item(bulk_item(
                    operations.clone(),
                    t!("app.table.fill_down"),
                    BulkOp::FillDown,
                    !fill_down,
                ))
                .item(bulk_item(
                    operations.clone(),
                    t!("app.table.fill_right"),
                    BulkOp::FillRight,
                    !fill_right,
                ))
                .separator()
                .item(rebin_item(
                    operations.clone(),
                    t!("app.table.rebin_x"),
                    oxtuner_core::AxisKind::X,
                    !rebin_x,
                ))
                .item(rebin_item(
                    operations.clone(),
                    t!("app.table.rebin_y"),
                    oxtuner_core::AxisKind::Y,
                    !rebin_y,
                ))
            });
        let toolbar = Toolbar::new("table-toolbar")
            .child(
                Button::new("table-undo")
                    .icon(IconName::Undo2)
                    .ghost()
                    .accessibility_label(t!("app.table.undo"))
                    .tooltip(t!("app.table.undo_tooltip"))
                    .disabled(!can_undo)
                    .on_click(move |_, window, cx| {
                        let focus = undo.read(cx).focus_handle(cx);
                        undo.update(cx, oxtuner_ui::Table::undo);
                        window.focus(&focus, cx);
                    }),
            )
            .child(
                Button::new("table-redo")
                    .icon(IconName::Redo2)
                    .ghost()
                    .accessibility_label(t!("app.table.redo"))
                    .tooltip(t!("app.table.redo_tooltip"))
                    .disabled(!can_redo)
                    .on_click(move |_, window, cx| {
                        let focus = redo.read(cx).focus_handle(cx);
                        redo.update(cx, oxtuner_ui::Table::redo);
                        window.focus(&focus, cx);
                    }),
            )
            .content(Separator::vertical().h_5())
            .child(
                Button::new("table-copy")
                    .icon(IconName::Copy)
                    .label(t!("app.table.copy"))
                    .ghost()
                    .tooltip(t!("app.table.copy_tooltip"))
                    .disabled(!has_table)
                    .on_click(move |_, window, cx| {
                        let focus = copy.read(cx).focus_handle(cx);
                        copy.update(cx, oxtuner_ui::Table::copy_selection);
                        window.focus(&focus, cx);
                    }),
            )
            .child(
                Button::new("table-paste")
                    .label(t!("app.table.paste"))
                    .ghost()
                    .tooltip(t!("app.table.paste_tooltip"))
                    .disabled(!has_table || read_only)
                    .on_click(move |_, window, cx| {
                        let focus = paste.read(cx).focus_handle(cx);
                        paste.update(cx, oxtuner_ui::Table::paste_clipboard);
                        window.focus(&focus, cx);
                    }),
            )
            .child(
                Button::new("table-save")
                    .icon(IconName::HardDrive)
                    .label(t!("app.table.save"))
                    .primary()
                    .tooltip(t!("app.table.save_tooltip"))
                    .disabled(!has_table || read_only || changed == 0)
                    .on_click(|_, _, cx| crate::core::save_tune(cx)),
            )
            .content(Separator::vertical().h_5());

        // A curve has one row, so flipping the row axis has nothing to show.
        let toolbar = toolbar.when(!is_curve, |this| {
            this.child(
                Button::new("table-flip-y")
                    .icon(IconName::ChevronsUpDown)
                    .label(t!("app.table.flip_y"))
                    .ghost()
                    .tooltip(t!("app.table.flip_y_tooltip"))
                    .selected(self.flip_y)
                    .disabled(!has_table)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_flip_y(cx);
                        let focus = this.table.read(cx).focus_handle(cx);
                        window.focus(&focus, cx);
                    })),
            )
        });

        h_flex()
            .h_10()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(title),
                    )
                    .when(table_power_cycle, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(theme.warning)
                                .child(power_cycle.clone()),
                        )
                    })
                    .when_some(axes, |this, axes| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(axes),
                        )
                    })
                    .when(read_only, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(theme.danger)
                                .child(t!("app.table.read_only")),
                        )
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(operations_button)
                    .child(toolbar),
            )
            .into_any_element()
    }

    fn render_content(
        &self,
        has_table: bool,
        failure: Option<&Failure>,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        if has_table {
            // A curve opens as a plot above its one-row table. The plot takes
            // the surplus height and the values stay visible under it.
            if self.is_curve(cx) {
                return v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .p_2()
                    .gap_2()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            this.table.update(cx, oxtuner_ui::Table::dismiss_focus);
                        }),
                    )
                    .child(div().flex_1().min_h_0().w_full().child(self.curve.clone()))
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w_full()
                            .overflow_hidden()
                            .child(self.table.clone()),
                    )
                    .into_any_element();
            }

            // The editor owns the surface around the grid: the grid reports
            // its own size, so the surface fits it instead of filling the
            // editor.
            return v_flex()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .items_start()
                .p_2()
                // Clicks that land on the padding around the grid dismiss
                // the table's focus. Presses on cells and headers stop at
                // the table, so the toolbar and the selection it acts on
                // are unaffected.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.table.update(cx, oxtuner_ui::Table::dismiss_focus);
                    }),
                )
                .child(
                    // The surface fits the table: it is as wide as the grid
                    // and as tall as the grid, up to the editor's height; the
                    // grid scrolls inside once it does not fit.
                    div()
                        .max_w_full()
                        .max_h_full()
                        .overflow_hidden()
                        .child(self.table.clone()),
                )
                .into_any_element();
        }

        let body =
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .px_6()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(
                    if failure.is_some() {
                        t!("app.table.unavailable")
                    } else {
                        t!("app.table.loading")
                    },
                ));

        if let Some(failure) = failure {
            body.child(
                div()
                    .max_w(px(440.))
                    .text_sm()
                    .text_center()
                    .text_color(theme.muted_foreground)
                    .child(failure.message.clone()),
            )
            .child(
                Button::new("table-retry")
                    .label(t!("app.table.retry"))
                    .outline()
                    .on_click(cx.listener(|this, _, _, cx| this.retry(cx))),
            )
            .into_any_element()
        } else {
            body.into_any_element()
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the status line combines cursor, selection, change and failure facts"
    )]
    fn render_status(&self, table: &TableView, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let model = self.table.read(cx).model();
        let cursor = model.selection().cursor;
        // Bins come from the model so an optimistic header edit shows in the
        // same frame the key was pressed, before the core echoes it.
        let x_value = model.axis_value(oxtuner_core::AxisKind::X, cursor.column);
        let y_value = model.axis_value(oxtuner_core::AxisKind::Y, cursor.row);
        let x_text = format!(
            "{} {} {}",
            table.x_axis.label,
            format_value(x_value, table.x_axis.digits),
            table.x_axis.units
        )
        .trim_end()
        .to_owned();
        let y_text = format!(
            "{} {} {}",
            table.y_axis.label,
            format_value(y_value, table.y_axis.digits),
            table.y_axis.units
        )
        .trim_end()
        .to_owned();
        let cell_value = model.value(cursor);
        let value_text = if table.units.is_empty() {
            format_value(cell_value, table.digits)
        } else {
            format!("{} {}", format_value(cell_value, table.digits), table.units)
        };
        let axis_warning = if !model.axis_monotonic(oxtuner_core::AxisKind::X) {
            Some(t!(
                "app.table.axis_order",
                axis = table.x_axis.label.clone()
            ))
        } else if !model.axis_monotonic(oxtuner_core::AxisKind::Y) {
            Some(t!(
                "app.table.axis_order",
                axis = table.y_axis.label.clone()
            ))
        } else {
            None
        };

        let changed = table.changed_cells();
        let action = model.action().map(|action| match action {
            GridAction::Copied { cells } => t!("app.table.copied", count = cells.to_string()),
            GridAction::Pasted { cells } => t!("app.table.pasted", count = cells.to_string()),
            GridAction::PasteRejected => t!("app.table.paste_rejected"),
            GridAction::Interpolated { cells } => {
                t!("app.table.interpolated", count = cells.to_string())
            }
            GridAction::Smoothed { cells } => t!("app.table.smoothed", count = cells.to_string()),
            GridAction::Equalized { cells } => t!("app.table.equalized", count = cells.to_string()),
            GridAction::Filled { cells } => t!("app.table.filled", count = cells.to_string()),
            GridAction::Undone { cells } => t!("app.table.undone", count = cells.to_string()),
            GridAction::Redone { cells } => t!("app.table.redone", count = cells.to_string()),
            GridAction::UndoneAxis { bins } => {
                t!("app.table.undone_axis", count = bins.to_string())
            }
            GridAction::RedoneAxis { bins } => {
                t!("app.table.redone_axis", count = bins.to_string())
            }
            GridAction::TooSmall => t!("app.table.too_small"),
            GridAction::RebinnedAxis { bins } => {
                t!("app.table.rebinned_axis", count = bins.to_string())
            }
        });

        h_flex()
            .h_8()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_4()
            .px_3()
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(
                h_flex()
                    .items_center()
                    .gap_4()
                    .child(t!("app.table.position", x = x_text, y = y_text))
                    .when_some(self.failure.as_ref(), |this, failure| {
                        this.child(
                            div()
                                .max_w(px(360.))
                                .truncate()
                                .text_color(theme.danger)
                                .child(failure.message.clone()),
                        )
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_4()
                    .child(t!(
                        "app.table.selection",
                        count = model.selection().cell_count().to_string()
                    ))
                    .child(t!("app.table.cursor_value", value = value_text))
                    .when(changed > 0, |this| {
                        this.child(
                            div()
                                .text_color(theme.warning)
                                .child(t!("app.table.changed", count = changed.to_string())),
                        )
                    })
                    .when_some(axis_warning, |this, warning| {
                        this.child(div().text_color(theme.danger).child(warning))
                    })
                    .when_some(action, gpui_kit::ParentElement::child),
            )
            .into_any_element()
    }
}

impl Render for TableEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        // One small snapshot clone per frame keeps the borrow of the table out
        // of the render helpers, which need `cx` mutably for their buttons.
        let snapshot = self.table.read(cx).model().table().cloned();
        let has_table = snapshot.is_some();
        let failure = self.failure.as_ref();
        let header = self.render_header(snapshot.as_ref(), cx);
        let content = self.render_content(has_table, failure, cx);
        let status = snapshot.as_ref().map(|table| self.render_status(table, cx));

        v_flex()
            .size_full()
            .min_h_0()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(header)
            .child(content)
            .when_some(status, gpui_kit::ParentElement::child)
    }
}
