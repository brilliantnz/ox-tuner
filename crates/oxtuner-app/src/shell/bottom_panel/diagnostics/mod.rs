//! The diagnostics tab: a bounded live tail of the tracing pipeline.
//!
//! The ring lives in `oxtuner-log`; this view only reads it. It never installs
//! a subscriber and never blocks on the file. While the tab is visible it asks
//! for a repaint a few times a second, then filters and lays out the newest
//! snapshot on the render tick. A paused view keeps the snapshot it paused on
//! and stops asking for repaints; the ring and the file keep running.

use std::rc::Rc;

use gpui_kit::base::{h_flex, v_flex, v_virtual_list};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, ScrollDelta, ScrollEvent, ScrollStrategy, Styled as _, Window, div, px,
};

use crate::i18n::t;
use crate::state::session::{AppState, schedule_save};

mod filters;
mod render;
mod rows;
mod state;
#[cfg(test)]
mod tests;

pub(crate) use self::state::DiagnosticsView;

impl Render for DiagnosticsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if self.active {
            let width = self.scroll.base_handle().bounds().size.width;
            if width > px(0.) && width != self.last_width {
                self.last_width = width;
                self.force_refresh = true;
            }

            self.stop_following_if_scrolled_away();
            self.refresh(cx);
        }

        let body = if self.records.is_empty() {
            self.empty(cx)
        } else {
            let list = v_virtual_list(
                cx.entity(),
                "diagnostics-list",
                Rc::clone(&self.row_sizes),
                move |this, range, _, cx| {
                    range
                        .map(|index| this.row(index, cx))
                        .collect::<Vec<AnyElement>>()
                },
            )
            .track_scroll(&self.scroll)
            .size_full();

            if self.follow && self.follow_pending {
                // `scroll_to_bottom` uses the item count from the previous
                // layout. With a record just added that count is one short, so
                // the newest row stops just below the viewport. Naming the
                // newest row directly makes the deferred scroll use this
                // frame's sizes.
                self.scroll
                    .scroll_to_item(self.records.len().saturating_sub(1), ScrollStrategy::Top);
                self.follow_pending = false;
            }

            list.into_any_element()
        };

        v_flex()
            .size_full()
            .w_full()
            .min_h_0()
            .gap_2()
            .child(self.toolbar_row(cx))
            .child(header(cx, self.status_info(cx)))
            .child(
                div()
                    .id("diagnostics-list-scroll")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pr_1()
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                        let upward = match event.delta {
                            ScrollDelta::Pixels(delta) => delta.y > px(0.),
                            ScrollDelta::Lines(delta) => delta.y > 0.,
                        };

                        if upward && this.follow {
                            this.follow = false;
                            cx.notify();
                        }
                    }))
                    .child(body)
                    // A virtual list owns its scroll and virtualization, so
                    // it takes the scrollbar directly instead of the
                    // `Scrollable` wrapper.
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .bottom_0()
                            .w(px(6.))
                            .child(
                                Scrollbar::vertical(&self.scroll)
                                    .id("diagnostics-list-scrollbar")
                                    .mode(ScrollbarMode::Scrolling)
                                    .viewport_from_layout(),
                            ),
                    ),
            )
    }
}

fn header(cx: &App, status: AnyElement) -> AnyElement {
    let muted = cx.theme().muted_foreground;

    h_flex()
        .w_full()
        .flex_none()
        .justify_between()
        .gap_3()
        .px_1()
        .py_1()
        .border_b_1()
        .border_color(cx.theme().border)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(muted)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(div().w(px(110.)).child(t!("app.diagnostics.column_time")))
                .child(div().w(px(50.)).child(t!("app.diagnostics.column_level")))
                .child(
                    div()
                        .w(px(140.))
                        .child(t!("app.diagnostics.column_subsystem")),
                )
                .child(div().w(px(100.)).child(t!("app.diagnostics.column_thread")))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(t!("app.diagnostics.column_message")),
                ),
        )
        .child(status)
        .into_any_element()
}

/// Opens the panel on Diagnostics and puts `filter` in its search box.
///
/// The notification surface calls this when the user asks for details. The
/// panel is forced visible first, because a notification can arrive while it
/// was hidden; the filter and the tab then change in the same update. The view
/// is updated once so the tab switch and the filter land in the same frame.
pub(crate) fn show_diagnostics(window: &mut Window, cx: &mut App, filter: Option<String>) {
    AppState::update_global(cx, |data| data.layout.bottom_panel_visible = true);
    schedule_save(cx);

    match crate::app::window::main_view(cx) {
        Some(view) => {
            view.update(cx, |this, cx| {
                this.bottom_panel
                    .update(cx, |panel, cx| panel.show_diagnostics(filter, window, cx));
                cx.notify();
            });
        }
        None => crate::app::window::notify_main(cx),
    }
}
