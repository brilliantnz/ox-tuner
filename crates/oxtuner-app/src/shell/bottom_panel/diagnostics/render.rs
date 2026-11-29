//! The diagnostics view's rendering methods.
//!
//! They read the retained state in `state` and lay it out; they never poll or
//! mutate the snapshot.

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::select::Select;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, FontWeight, IntoElement, ParentElement as _, Styled as _, div, px,
};
use tracing::Level;

use crate::i18n::t;

use super::rows::{record_body, subsystem_label, time_label};
use super::state::DiagnosticsView;

impl DiagnosticsView {
    pub(super) fn toolbar_row(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let has_file = crate::platform::logging::handle(cx)
            .and_then(|handle| handle.path())
            .is_some();

        h_flex()
            .w_full()
            .flex_none()
            .justify_between()
            .gap_3()
            .items_center()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.query).small().w_full()),
                    )
                    .child(
                        div().w(px(110.)).child(
                            Select::new(&self.level)
                                .small()
                                .w_full()
                                .title_prefix(format!("{}: ", t!("app.diagnostics.level")))
                                .accessibility_label(t!("app.diagnostics.level")),
                        ),
                    )
                    .child(
                        div().w(px(140.)).child(
                            Select::new(&self.subsystem)
                                .small()
                                .w_full()
                                .title_prefix(format!("{}: ", t!("app.diagnostics.subsystem")))
                                .accessibility_label(t!("app.diagnostics.subsystem")),
                        ),
                    ),
            )
            .child(
                ButtonGroup::new("diagnostics-actions")
                    .small()
                    .child(
                        Button::new("diagnostics-pause")
                            .label(if self.paused {
                                t!("app.diagnostics.resume")
                            } else {
                                t!("app.diagnostics.pause")
                            })
                            .ghost()
                            .selected(self.paused)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_paused(cx))),
                    )
                    .child(
                        Button::new("diagnostics-follow")
                            .label(t!("app.diagnostics.follow"))
                            .ghost()
                            .selected(self.follow)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.follow = !this.follow;
                                this.follow_pending = this.follow;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("diagnostics-clear")
                            .label(t!("app.diagnostics.clear"))
                            .outline()
                            .disabled(self.records.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.clear_view(cx))),
                    )
                    .child(
                        Button::new("diagnostics-copy")
                            .label(t!("app.diagnostics.copy"))
                            .ghost()
                            .disabled(self.records.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                    )
                    .child(
                        Button::new("diagnostics-open")
                            .label(t!("app.diagnostics.open"))
                            .ghost()
                            .disabled(!has_file)
                            .on_click(cx.listener(|_, _, _, cx| Self::open_file(cx))),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn status_info(&self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let path = crate::platform::logging::handle(cx)
            .and_then(|handle| handle.path())
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().to_string());

        h_flex()
            .flex_none()
            .gap_2()
            .items_center()
            .text_xs()
            .text_color(muted)
            .child(t!(
                "app.diagnostics.count",
                shown = self.records.len().to_string(),
                total = self.ring_total.to_string(),
            ))
            .when(self.ring_dropped > 0, |this| {
                this.child(t!(
                    "app.diagnostics.ring_dropped",
                    count = self.ring_dropped.to_string(),
                ))
            })
            .when(self.file_dropped > 0, |this| {
                this.child(t!(
                    "app.diagnostics.file_dropped",
                    count = self.file_dropped.to_string(),
                ))
            })
            .when(self.paused, |this| this.child(t!("app.diagnostics.paused")))
            .when_some(path, |this, path| {
                this.child(div().text_color(muted).child(path))
            })
            .into_any_element()
    }

    pub(super) fn empty(&self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let (title, hint) = if crate::platform::logging::handle(cx).is_none() {
            (
                t!("app.diagnostics.unavailable"),
                t!("app.diagnostics.unavailable_hint"),
            )
        } else if self.records.is_empty() && self.ring_total > 0 {
            (
                t!("app.diagnostics.empty_filtered"),
                t!("app.diagnostics.empty_filtered_hint"),
            )
        } else {
            (
                t!("app.diagnostics.empty"),
                t!("app.diagnostics.empty_hint"),
            )
        };

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_1()
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
            .child(div().text_xs().text_color(muted).child(hint))
            .into_any_element()
    }

    pub(super) fn row(&self, index: usize, cx: &App) -> AnyElement {
        let Some(record) = self.records.get(index) else {
            return div().into_any_element();
        };

        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let level_color = match record.level {
            Level::ERROR => theme.danger,
            Level::WARN => theme.warning,
            Level::INFO => theme.foreground,
            Level::DEBUG | Level::TRACE => theme.muted_foreground,
        };
        let text = record_body(record);

        h_flex()
            .w_full()
            .gap_2()
            .px_1()
            .py_0p5()
            .items_start()
            .when(index % 2 == 1, |this| this.bg(theme.tokens.list_even))
            .text_size(theme.mono_font_size)
            .font_family(theme.mono_font_family.clone())
            .child(
                div()
                    .w(px(110.))
                    .truncate()
                    .text_color(muted)
                    .child(time_label(&record.local_timestamp).to_string()),
            )
            .child(
                div()
                    .w(px(50.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(level_color)
                    .child(record.level.to_string()),
            )
            .child(
                div()
                    .w(px(140.))
                    .whitespace_normal()
                    .line_clamp(2)
                    .child(subsystem_label(&record.target)),
            )
            .child(
                div()
                    .w(px(100.))
                    .whitespace_normal()
                    .line_clamp(2)
                    .text_color(muted)
                    .child(record.thread.as_deref().unwrap_or("-").to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .line_clamp(2)
                    .child(text),
            )
            .into_any_element()
    }
}
