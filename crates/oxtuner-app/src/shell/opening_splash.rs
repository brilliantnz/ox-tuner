//! The opening splash over the workspace.

use gpui_kit::assets::IconName;
use gpui_kit::base::v_flex;
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::{
    AnyElement, App, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, div, px,
};

use crate::i18n::t;

/// The opening splash over the workspace.
///
/// It sits between the title bar and the status bar, covers the sidebars, the
/// workspace and the bottom panel, and blocks mouse interaction with everything
/// underneath. The window chrome stays visible: the title bar names the folder
/// and the status bar says what is happening, while their controls are
/// disabled until the open finishes.
pub(crate) fn render_opening_splash(pending: &crate::core::PendingProject, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let title = match pending.kind {
        crate::core::PendingProjectKind::Open => t!("app.editor.opening_project"),
        crate::core::PendingProjectKind::Create => t!("app.editor.creating_project"),
    };

    v_flex()
        .id("opening-project-splash")
        .occlude()
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .bg(cx.theme().background)
        .text_color(cx.theme().foreground)
        .child(
            v_flex()
                .items_center()
                .gap_3()
                .max_w(px(420.))
                .px_6()
                .text_center()
                .child(
                    ProgressCircle::new("opening-project-ring")
                        .loading(true)
                        .with_size(px(160.))
                        .color(cx.theme().primary)
                        .accessibility_label(title.clone())
                        .child(
                            Icon::new(IconName::Cpu)
                                .with_size(px(40.))
                                .text_color(muted),
                        ),
                )
                .child(div().text_lg().font_weight(FontWeight::MEDIUM).child(title))
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_sm()
                        .text_color(muted)
                        .child(pending.name.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_center()
                        .text_color(muted)
                        .child(t!("app.editor.opening_hint")),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "unit tests may unwrap; a failed call is a failed test"
    )]

    use super::*;
    use gpui_kit::Point;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Bounds, Context, IntoElement, Render, TestAppContext,
        Window, WindowBounds, WindowOptions, div, size,
    };

    use crate::core::{PendingProject, PendingProjectKind};

    struct Host {
        pending: PendingProject,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
            div()
                .relative()
                .size_full()
                .child(render_opening_splash(&self.pending, cx))
        }
    }

    fn open(cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let pending = PendingProject {
                path: std::path::PathBuf::from("/projects/roadster"),
                name: "roadster".into(),
                kind: PendingProjectKind::Open,
                op: None,
            };
            let host = cx.new(|_| Host { pending });
            let (handle, _) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Point::default(),
                        size(px(1200.), px(800.)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |_, _| host,
            )
            .expect("open test window");
            handle
        })
    }

    /// The loading state must render with the real gpui-kit progress ring,
    /// over the workspace, and survive a frame of animation.
    #[gpui_kit::test]
    fn the_opening_splash_renders(cx: &mut TestAppContext) {
        let handle = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    }
}
