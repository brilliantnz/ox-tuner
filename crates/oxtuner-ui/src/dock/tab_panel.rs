// Vendored from gpui-component 0.9.0; migrated to 0.12.0 (Apache-2.0).
// See NOTICE in this crate.

//! The appearance of a tab group.
//!
//! `gpui_kit::base::dock::TabGroup` owns the behavior — membership, the displayed
//! tab, drag hit-testing, the zoom flag — and draws none of it. Everything
//! visible is here: the tab bar, the toolbar, the ellipsis menu, the dock
//! collapse affordances, the drop placeholder, and the styled drag preview.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::Rc,
    sync::Arc,
};

use gpui_kit::base::{
    dock::{
        AnyDrag, DockPlacement, DragPanel, DropIndicator, NodeId, PaneNode, PaneRef, PanelId,
        TabGroupContext, TabGroupRenderer,
    },
    spring,
};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};
use gpui_kit::component::{
    ActiveTheme as _, Colorize as _, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
};
use gpui_kit::{
    Anchor, AnyElement, AnyView, App, AppContext as _, Context, Div, Empty,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement as _, StyleRefinement, Styled as _, TestSupportExt as _,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::dock::{
    ClosePanel, PanelControl, PanelHandle, PanelStyle, SkinShared, TabMenuContext, ToggleZoom,
    toggle_dock_by_user,
};
use crate::tabs::{Tab, TabBar};

/// Names the tab bar's zoom button in the debug-bounds map, so a test can ask
/// a really-drawn frame whether the control was offered.
const ZOOM_CONTROL_SELECTOR: &str = "oxtuner-dock-zoom-control";

/// Debug-bounds selector for a tab's close (X) button, for tests.
const CLOSE_BUTTON_SELECTOR: &str = "oxtuner-tab-close";

/// Debug-bounds selector prefix for a tab, suffixed with its panel index.
const TAB_SELECTOR: &str = "oxtuner-tab";

/// Debug-bounds selector prefix for a dock's collapse button, suffixed with
/// its placement.
const DOCK_TOGGLE_SELECTOR: &str = "oxtuner-dock-toggle";

/// The size the styled drag preview occupies, reported to base so a drop
/// placeholder knows where to fly in from.
const DRAG_PREVIEW_SIZE: gpui_kit::Size<gpui_kit::Pixels> = gpui_kit::size(px(96.), px(30.));

/// The preview that follows the cursor while a panel is dragged.
///
/// `gpui_kit::base::dock::DragPanel` is the payload and draws nothing; this is the
/// appearance half, reintroduced here.
pub struct DragPanelPreview {
    panel: Arc<dyn gpui_kit::base::dock::PanelView>,
}

impl Render for DragPanelPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("drag-panel")
            .cursor_grab()
            .py_1()
            .px_3()
            .w_24()
            .overflow_hidden()
            .whitespace_nowrap()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .text_color(cx.theme().tab_foreground)
            .bg(cx.theme().tokens.tab_active)
            .opacity(0.75)
            .child(panel_title(&self.panel, window, cx))
    }
}

/// The close affordance of a tab.
///
/// The tab's own gap is the only space between the name and this control, so
/// the pair reads as one unit instead of leaving the button floating at the
/// trailing edge. It is a real button, so it keeps the role and the keyboard
/// affordances a close action needs.
fn close_button(
    cx: &App,
    group: TabGroupContext,
    panel: PanelId,
    shared: Rc<SkinShared>,
) -> impl IntoElement {
    // The panel's entity id, not the tab index: closing a tab must not move
    // every later close button onto a different element.
    let button = Button::new(("close-tab", panel.as_u64()))
        .icon(IconName::Close)
        .xsmall()
        .tab_stop(false)
        .debug_selector(|| CLOSE_BUTTON_SELECTOR.to_string());

    // The ghost hover fill disappears into the tab on both modes (dark
    // swallows it, light only hints at it), so each mode carries its own
    // lifted variant: a stronger lift on dark, a gentler one on light.
    let button = if cx.theme().mode.is_dark() {
        let style = ButtonCustomVariant::new(cx)
            .color(cx.theme().transparent)
            .foreground(cx.theme().tab_active_foreground)
            .hover(cx.theme().tab_active.mix_oklab(cx.theme().foreground, 0.75))
            .active(cx.theme().tab_active.mix_oklab(cx.theme().foreground, 0.65));

        button.custom(style)
    } else {
        let style = ButtonCustomVariant::new(cx)
            .color(cx.theme().transparent)
            .foreground(cx.theme().tab_active_foreground)
            .hover(cx.theme().tab_active.mix_oklab(cx.theme().foreground, 0.88))
            .active(cx.theme().tab_active.mix_oklab(cx.theme().foreground, 0.83));

        button.custom(style)
    };

    button.on_click(move |_, window, cx| {
        cx.stop_propagation();
        // The host may need to ask first (unsaved work); only close when
        // it says the tab can go.
        if shared.request_close(panel, window, cx) {
            group.close(panel, window, cx);
        }
    })
}

/// A panel's title, or its registered name when it reached base without this
/// crate's handle and so carries no presentation. See [`PanelHandle::of`].
pub(crate) fn panel_title(
    panel: &Arc<dyn gpui_kit::base::dock::PanelView>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(handle) = PanelHandle::of(panel) else {
        let name = panel.panel_name(cx);
        warn_unwrapped_once(panel.panel_id(cx), name);
        return SharedString::from(name).into_any_element();
    };
    handle.title(window, cx)
}

thread_local! {
    /// Panels already warned about. `panel_title` sits on the render path, so
    /// an unguarded warning would repeat at frame rate and bury the very
    /// signal it exists to give.
    ///
    /// Keyed by panel rather than a bare `Once` so a second wrongly installed
    /// panel is still named, and a runtime set rather than a `debug_assert!`
    /// so a release build says it too — the consequence is a shipped app whose
    /// tabs are titleless, which is exactly when someone needs to be told.
    /// Thread-local because rendering happens on one thread, so no lock is
    /// needed.
    static WARNED_UNWRAPPED: RefCell<HashSet<PanelId>> = RefCell::new(HashSet::new());
}

/// Say once, per panel, that a panel reached the skin without its
/// presentation handle. Silent otherwise, and visual-only: the panel docks,
/// drags and persists, it just has no title. The shorter method is the wrong
/// one — `DockLayout::panel` and `DockArea::add_panel` accept a
/// `gpui_component::dock::Panel` and store the bare entity — so this says
/// which panel and what to call instead.
fn warn_unwrapped_once(panel: PanelId, name: &'static str) {
    if !WARNED_UNWRAPPED.with(|warned| warned.borrow_mut().insert(panel)) {
        return;
    }
    tracing::warn!(
        panel = name,
        "dock panel reached the skin without its presentation handle, so it \
         draws its panel name instead of its title; install it with \
         `gpui_component::dock::panel_handle(..)` and `DockLayout::panel_view` \
         / `DockArea::add_panel_view` rather than `DockLayout::panel` / \
         `DockArea::add_panel`"
    );
}

/// Where the zoom affordance goes for the group's displayed panel, or `None`
/// when there is none to offer.
///
/// Two questions, and both have to be asked. [`Panel::zoom_control`] says
/// *where* the control appears; [`gpui_kit::base::dock::Panel::zoomable`] says
/// whether zooming happens at all, and base refuses a zoom that fails it. The
/// old dock had a single `zoomable() -> Option<PanelControl>` that could not
/// disagree with itself; split across the seam it can, and a panel answering
/// `zoomable() == false` with `zoom_control() == Some(Toolbar)` would
/// otherwise draw a button that does nothing.
fn zoom_control(group: &TabGroupContext, cx: &App) -> Option<PanelControl> {
    let panel = group.active_panel()?;
    panel
        .zoomable(cx)
        .then(|| PanelHandle::of(panel).and_then(|handle| handle.zoom_control(cx)))
        .flatten()
}

/// The payload for dragging the tab at `ix` out of its group, or `None` when
/// this group must not be rearranged.
///
/// The guard is the skin's. [`TabGroupContext::drag_panel`] answers for any
/// tab in range whether or not the group may be rearranged, so a tab bar that
/// forgets to ask [`TabGroupContext::is_draggable`] makes a group that has
/// nowhere to go — a dock's last group, a locked dock — draggable anyway. The
/// old dock asked the same question, spelled `state.draggable`.
fn tab_drag(group: &TabGroupContext, ix: usize, cx: &App) -> Option<DragPanel> {
    group
        .is_draggable()
        .then(|| group.drag_panel(ix, cx))
        .flatten()
}

/// The left-most, top-most tab group in a container — where a left dock's
/// collapse affordance goes. Mirrors the old `StackPanel::left_top_tab_panel`.
fn left_top_group(node: &PaneNode) -> Option<NodeId> {
    match node.kind() {
        PaneRef::Tabs { .. } => Some(node.id()),
        PaneRef::Split { children, .. } => children.first().and_then(left_top_group),
    }
}

/// The right-most, top-most tab group. A vertical split stacks its children,
/// so its *first* child is the top one; a horizontal split's last child is the
/// right-most. Mirrors the old `StackPanel::right_top_tab_panel`.
fn right_top_group(node: &PaneNode) -> Option<NodeId> {
    match node.kind() {
        PaneRef::Tabs { .. } => Some(node.id()),
        PaneRef::Split { axis, children, .. } => match axis {
            gpui_kit::Axis::Vertical => children.first(),
            gpui_kit::Axis::Horizontal => children.last(),
        }
        .and_then(right_top_group),
    }
}

/// One tab group's appearance.
///
/// Built per group — `DockAreaRenderer::tab_group_renderer` is called once per
/// container — so the tab bar's scroll position belongs to the group whose
/// tabs it scrolls.
pub(crate) struct TabGroupSkin {
    shared: Rc<SkinShared>,
    scroll_handle: ScrollHandle,
    /// The displayed tab the last frame drew, so a change scrolls the new tab
    /// into view. The old dock recorded this at the moment of selection; the
    /// group now owns selection, so the skin notices instead of being told.
    last_active_ix: Rc<Cell<Option<usize>>>,
}

/// Describes what a right-clicked tab's menu can act on.
///
/// `visible` maps a bar child index to the group's panel index, so "left" and
/// "right" follow what the user sees. Only panels the dock would let go become
/// targets: a pinned page reports `closable() == false`, the same gate the X
/// button uses. The host decides which of these commands to show or disable.
fn tab_menu_context(
    group: &TabGroupContext,
    shared: &Rc<SkinShared>,
    visible: &[usize],
    clicked: usize,
    enabled: bool,
    cx: &App,
) -> TabMenuContext {
    // Ask the host before each close, then let the dock remove the panel.
    // Stop at the first refusal so only one confirmation dialog is open.
    let close = {
        let group = group.clone();
        let shared = Rc::clone(shared);
        move |ids: &[PanelId], window: &mut Window, cx: &mut App| {
            for &id in ids {
                // A host may pass ids it found elsewhere; never ask about a
                // panel the dock would refuse to close anyway.
                if !group.is_panel_closable(id, cx) {
                    continue;
                }
                if !shared.request_close(id, window, cx) {
                    break;
                }
                group.close(id, window, cx);
            }
        }
    };

    // A collapsed strip is a way back in, not a place to rearrange tabs, so
    // the X button is hidden there too. Offer the commands but with no targets.
    if !enabled || clicked >= visible.len() {
        return TabMenuContext::new(None, Vec::new(), Vec::new(), Vec::new(), Rc::new(close));
    }

    let panel_id = |ix: usize| group.panels().get(ix).map(|panel| panel.panel_id(cx));
    let closable = |ixs: &[usize]| {
        ixs.iter()
            .filter_map(|&ix| panel_id(ix))
            .filter(|id| group.is_panel_closable(*id, cx))
            .collect::<Vec<_>>()
    };

    let one = closable(std::slice::from_ref(&visible[clicked]));
    let all = closable(visible);
    let left = closable(&visible[..clicked]);
    let right = closable(&visible[clicked.saturating_add(1)..]);

    TabMenuContext::new(one.first().copied(), all, left, right, Rc::new(close))
}

impl TabGroupSkin {
    pub(crate) fn new(shared: Rc<SkinShared>) -> Self {
        Self {
            shared,
            scroll_handle: ScrollHandle::default(),
            last_active_ix: Rc::new(Cell::new(None)),
        }
    }

    /// Whether a dock's collapse affordance belongs in *this* group's tab bar,
    /// and which way it points. `None` means this group draws none.
    fn dock_toggle_button(
        &self,
        placement: DockPlacement,
        group: &TabGroupContext,
        cx: &mut App,
    ) -> Option<Button> {
        if group.is_zoomed() || !self.shared.is_toggle_button_visible() {
            return None;
        }

        let area = self.shared.area().upgrade()?;
        let area = area.read(cx);
        // A dock that does not exist is not collapsible, so this covers the
        // old `left_dock.is_some()` test too.
        if !area.is_dock_collapsible(placement) {
            return None;
        }

        let designated = match placement {
            DockPlacement::Left => area
                .layout(DockPlacement::Center)
                .and_then(|tree| left_top_group(tree.root())),
            DockPlacement::Right => area
                .layout(DockPlacement::Center)
                .and_then(|tree| right_top_group(tree.root())),
            DockPlacement::Bottom => area
                .layout(DockPlacement::Bottom)
                .and_then(|tree| left_top_group(tree.root())),
            DockPlacement::Center => None,
        };
        if designated != Some(group.node()) {
            return None;
        }

        let is_open = area.is_dock_open(placement);
        let icon = match (placement, is_open) {
            (DockPlacement::Left, true) => IconName::PanelLeft,
            (DockPlacement::Left, false) => IconName::PanelLeftOpen,
            (DockPlacement::Right, true) => IconName::PanelRight,
            (DockPlacement::Right, false) => IconName::PanelRightOpen,
            (DockPlacement::Bottom, true) => IconName::PanelBottom,
            (DockPlacement::Bottom, false) => IconName::PanelBottomOpen,
            (DockPlacement::Center, _) => return None,
        };

        let area = self.shared.area().clone();
        Some(
            Button::new(SharedString::from(format!("toggle-dock:{:?}", placement)))
                .icon(icon)
                .xsmall()
                .ghost()
                .tab_stop(false)
                .tooltip(match is_open {
                    true => "Collapse",
                    false => "Expand",
                })
                .debug_selector(move || format!("{DOCK_TOGGLE_SELECTOR}-{placement:?}"))
                .on_click(move |_, window, cx| {
                    _ = area.update(cx, |area, cx| {
                        toggle_dock_by_user(area, placement, window, cx)
                    });
                }),
        )
    }

    /// The trailing controls: the panel's own buttons, the zoom affordance,
    /// and the ellipsis menu.
    fn render_toolbar(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        if group.is_collapsed() {
            return div();
        }

        let zoomed = group.is_zoomed();
        let handle = group.active_panel().and_then(PanelHandle::of);
        let control = zoom_control(group, cx);
        let toolbar_zoom = control.is_some_and(|control| control.toolbar_visible());
        let menu_zoom = control.is_some_and(|control| control.menu_visible());
        let closable = group.is_closable();
        let buttons = handle.and_then(|handle| handle.toolbar_buttons(window, cx));
        let panel = handle.map(|handle| handle.panel());

        h_flex()
            .gap_1()
            .occlude()
            .when_some(buttons, |this, buttons| {
                this.children(
                    buttons
                        .into_iter()
                        .map(|button| button.xsmall().ghost().tab_stop(false)),
                )
            })
            .when_some(
                match (zoomed, toolbar_zoom) {
                    (true, _) => Some(("zoom-out", IconName::Minimize, "Zoom out")),
                    (false, true) => Some(("zoom-in", IconName::Maximize, "Zoom in")),
                    (false, false) => None,
                },
                |this, (id, icon, tooltip)| {
                    this.child(
                        Button::new(id)
                            .icon(icon)
                            .xsmall()
                            .ghost()
                            .tab_stop(false)
                            .tooltip_with_action(tooltip, &ToggleZoom, None)
                            .selected(zoomed)
                            // Whether this button was drawn is the whole of
                            // the `zoom_control` decision, and there is no
                            // other way to ask a drawn tree about it. A no-op
                            // outside test builds; see `debug_selector`.
                            .debug_selector(|| ZOOM_CONTROL_SELECTOR.to_string())
                            .on_click({
                                let group = group.clone();
                                move |_, window, cx| group.toggle_zoom(window, cx)
                            }),
                    )
                },
            )
            .child(
                Button::new("menu")
                    .icon(IconName::Ellipsis)
                    .xsmall()
                    .ghost()
                    .tab_stop(false)
                    .dropdown_menu(move |menu, window, cx| {
                        menu.when_some(panel.clone(), |menu, panel| {
                            panel.dropdown_menu(menu, window, cx)
                        })
                        .separator()
                        .menu_with_disabled(
                            match zoomed {
                                true => "Zoom out",
                                false => "Zoom in",
                            },
                            Box::new(ToggleZoom),
                            !menu_zoom,
                        )
                        .when(closable, |menu| {
                            menu.separator().menu("Close", Box::new(ClosePanel))
                        })
                    })
                    .anchor(Anchor::TopRight),
            )
    }

    /// The one-panel title bar: no tabs, just the title and the controls.
    fn render_title(
        &self,
        group: &TabGroupContext,
        ix: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let panel = &group.panels()[ix];
        let left_button = self.dock_toggle_button(DockPlacement::Left, group, cx);
        let bottom_button = self.dock_toggle_button(DockPlacement::Bottom, group, cx);
        let right_button = self.dock_toggle_button(DockPlacement::Right, group, cx);
        let has_leading = left_button.is_some() || bottom_button.is_some();
        let handle = PanelHandle::of(panel);
        let title_style = handle.and_then(|handle| handle.title_style(cx));
        let drag = tab_drag(group, ix, cx);

        let row = h_flex()
            .id("tab-title")
            .test_support()
            .justify_between()
            .h(px(30.))
            .py_2()
            .pl_3()
            .pr_2()
            .when(left_button.is_some(), |this| this.pl_2())
            .when(right_button.is_some(), |this| this.pr_2())
            .when_some(title_style, |this, style| {
                this.bg(style.background).text_color(style.foreground)
            })
            .when(has_leading, |this| {
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .mr_1()
                        .gap_1()
                        .children(left_button)
                        .children(bottom_button),
                )
            })
            .child(
                div()
                    .id("tab")
                    .flex_1()
                    .min_w_16()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(panel_title(panel, window, cx))
                    .when_some(drag, |this, drag| {
                        this.on_drag(drag, {
                            let panel = Arc::clone(&panel);
                            move |drag, offset, _, cx| {
                                cx.stop_propagation();
                                drag.set_drag_offset(offset);
                                drag.set_preview_size(DRAG_PREVIEW_SIZE);
                                cx.new(|_| DragPanelPreview {
                                    panel: Arc::clone(&panel),
                                })
                            }
                        })
                    }),
            )
            .children(handle.and_then(|handle| handle.title_suffix(window, cx)))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .ml_1()
                    .gap_1()
                    .child(self.render_toolbar(group, window, cx))
                    .children(right_button),
            )
            // The title row stands in for the tab strip, so a tab dropped on
            // it joins the group, as it would on the group's content. Its own
            // panel dropped back is ignored by base.
            .when(group.is_droppable(), |this| {
                this.drag_over::<DragPanel>(|this, _, _, cx| this.bg(cx.theme().tokens.drop_target))
                    .on_drop({
                        let group = group.clone();
                        move |drag: &DragPanel, window, cx| {
                            group.drop_panel(drag.clone(), None, true, window, cx);
                        }
                    })
                    .drag_over::<AnyDrag>(|this, _, _, cx| this.bg(cx.theme().tokens.drop_target))
                    .on_drop({
                        let group = group.clone();
                        move |item: &AnyDrag, window, cx| {
                            group.drop_item(item.clone(), None, window, cx);
                        }
                    })
            });

        // A lone document draws a title row instead of a tab strip; the host's
        // tab menu still applies, with commands disabled where they cannot act.
        if let Some(build) = self.shared.tab_menu() {
            row.context_menu({
                let group = group.clone();
                let shared = Rc::clone(&self.shared);
                move |menu, _, cx| {
                    let targets = tab_menu_context(&group, &shared, &[ix], 0, true, cx);
                    build(targets, menu, cx)
                }
            })
            .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    /// The full tab bar.
    fn render_tabs(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let left_button = self.dock_toggle_button(DockPlacement::Left, group, cx);
        let bottom_button = self.dock_toggle_button(DockPlacement::Bottom, group, cx);
        let right_button = self.dock_toggle_button(DockPlacement::Right, group, cx);
        let has_leading = left_button.is_some() || bottom_button.is_some();
        let is_bottom_dock = bottom_button.is_some();
        let collapsed = group.is_collapsed();

        let droppable = group.is_droppable();
        let tabs_count = group.panels().len();
        let active_ix = group.active_ix();
        let displayed = group.active_panel().map(|panel| panel.panel_id(cx));
        let visible: Vec<usize> = group
            .panels()
            .iter()
            .enumerate()
            .filter(|(_, panel)| panel.visible(cx))
            .map(|(ix, _)| ix)
            .collect();
        let displayed_ix = displayed.and_then(|displayed| {
            group
                .panels()
                .iter()
                .position(|panel| panel.panel_id(cx) == displayed)
        });

        // Bring a newly displayed tab into view. The group owns selection now,
        // so the skin notices the change rather than being told about it.
        if self.last_active_ix.replace(Some(active_ix)) != Some(active_ix) {
            if let Some(visible_ix) = visible.iter().position(|ix| *ix == active_ix) {
                self.scroll_handle.scroll_to_item(visible_ix);
            }
        }

        // The bar numbers children among visible tabs; the menu maps that
        // index back to the group's panel index before closing anything.
        // This is the list the frame drew, so the menu follows what was on
        // screen even if the layout changes before the right-click.
        let menu_visible = visible.clone();

        let bar = TabBar::new("tab-bar")
            .with_variant(self.shared.tab_variant())
            .track_scroll(&self.scroll_handle)
            .when(has_leading, |this| {
                this.prefix(
                    h_flex()
                        .items_center()
                        .top_0()
                        // Right -1 for avoid border overlap with the first tab
                        .right(-px(1.))
                        .border_r_1()
                        .border_b_1()
                        .h_full()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().tokens.tab_bar)
                        .px_2()
                        .children(left_button)
                        .children(bottom_button),
                )
            })
            .children(
                visible
                    .into_iter()
                    .map(|ix| {
                        let panel = &group.panels()[ix];
                        let handle = PanelHandle::of(panel);
                        let modified = handle.is_some_and(|handle| handle.modified(cx));
                        let drag = tab_drag(group, ix, cx);

                        Tab::new()
                            .modified(modified)
                            .ix(ix)
                            .debug_selector(move || format!("{TAB_SELECTOR}-{ix}"))
                            .tab_bar_prefix(has_leading)
                            .map(|this| match handle.and_then(|handle| handle.tab_name(cx)) {
                                Some(tab_name) => this.child(tab_name),
                                None => this.child(panel_title(panel, window, cx)),
                            })
                            // Per-tab close (X) button. The gate mirrors
                            // `TabGroup::close_panel`, plus `!collapsed`, since a
                            // collapsed strip is a way back in, not a place to
                            // close. Stops propagation so the click closes by id
                            // without also selecting the tab.
                            .when(
                                !collapsed
                                    && self.shared.close_button_visible.get()
                                    && group.is_panel_closable(panel.panel_id(cx), cx),
                                |this| {
                                    this.suffix_on_hover().suffix(close_button(
                                        cx,
                                        group.clone(),
                                        panel.panel_id(cx),
                                        Rc::clone(&self.shared),
                                    ))
                                },
                            )
                            // A collapsed group shows no tab as active: the
                            // strip is a way back in, not a selection. The
                            // comparison is against the panel on screen, not
                            // the stored index: a hidden displayed tab falls
                            // back to the first visible one.
                            .selected(!collapsed && Some(ix) == displayed_ix)
                            .on_click({
                                let group = group.clone();
                                let area = self.shared.area().clone();
                                let last_active_ix = Rc::clone(&self.last_active_ix);
                                let shared = Rc::clone(&self.shared);
                                move |_, window, cx| {
                                    // The tab bar reveals a clicked tab itself,
                                    // so the change must not snap it into view.
                                    last_active_ix.set(Some(ix));
                                    group.select_tab(ix, window, cx);

                                    if let Some(panel) = group.panels().get(ix) {
                                        shared.report_tab_picked(panel.panel_id(cx), cx);
                                    }

                                    // Clicking the strip of a collapsed bottom
                                    // dock is how it is opened again.
                                    if is_bottom_dock && collapsed {
                                        _ = area.update(cx, |area, cx| {
                                            toggle_dock_by_user(
                                                area,
                                                DockPlacement::Bottom,
                                                window,
                                                cx,
                                            )
                                        });
                                    }
                                }
                            })
                            // A collapsed group is a strip of tabs with no
                            // content, so there is nothing to rearrange in it.
                            .when(!collapsed, |this| {
                                this.when_some(drag, |this, drag| {
                                    this.on_drag(drag, {
                                        let panel = Arc::clone(&panel);
                                        move |drag, offset, _, cx| {
                                            cx.stop_propagation();
                                            drag.set_drag_offset(offset);
                                            drag.set_preview_size(DRAG_PREVIEW_SIZE);
                                            cx.new(|_| DragPanelPreview {
                                                panel: Arc::clone(&panel),
                                            })
                                        }
                                    })
                                })
                                .when(droppable, |this| {
                                    this.drag_over::<DragPanel>(|this, _, _, cx| {
                                        this.rounded_l_none()
                                            .border_l_2()
                                            .border_r_0()
                                            .border_color(cx.theme().drag_border)
                                    })
                                    .on_drop({
                                        let group = group.clone();
                                        move |drag: &DragPanel, window, cx| {
                                            group.drop_panel(
                                                drag.clone(),
                                                Some(ix),
                                                true,
                                                window,
                                                cx,
                                            );
                                        }
                                    })
                                    .drag_over::<AnyDrag>(|this, _, _, cx| {
                                        this.rounded_l_none()
                                            .border_l_2()
                                            .border_r_0()
                                            .border_color(cx.theme().drag_border)
                                    })
                                    .on_drop({
                                        let group = group.clone();
                                        move |item: &AnyDrag, window, cx| {
                                            group.drop_item(item.clone(), None, window, cx);
                                        }
                                    })
                                })
                            })
                    })
                    .collect::<Vec<_>>(),
            )
            .last_empty_space(
                // Empty space so a panel can be moved past the last tab.
                div()
                    .id("tab-bar-empty-space")
                    .h_full()
                    .flex_grow_1()
                    .min_w_16()
                    .when(droppable, |this| {
                        this.drag_over::<DragPanel>(|this, _, _, cx| {
                            this.bg(cx.theme().tokens.drop_target)
                        })
                        .on_drop({
                            let group = group.clone();
                            let node = group.node();
                            move |drag: &DragPanel, window, cx| {
                                // A panel dropped past its own last tab lands
                                // in the final slot; one from elsewhere is
                                // appended in the background.
                                let ix = (drag.source() == node).then(|| tabs_count - 1);
                                group.drop_panel(drag.clone(), ix, false, window, cx);
                            }
                        })
                        .drag_over::<AnyDrag>(|this, _, _, cx| {
                            this.bg(cx.theme().tokens.drop_target)
                        })
                        .on_drop({
                            let group = group.clone();
                            move |item: &AnyDrag, window, cx| {
                                group.drop_item(item.clone(), None, window, cx);
                            }
                        })
                    }),
            )
            .when(!collapsed, |this| {
                this.suffix(
                    h_flex()
                        .items_center()
                        .top_0()
                        .right_0()
                        .border_l_1()
                        .border_b_1()
                        .h_full()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().tokens.tab_bar)
                        .px_2()
                        .gap_1()
                        .children(
                            group
                                .active_panel()
                                .and_then(PanelHandle::of)
                                .and_then(|handle| handle.title_suffix(window, cx)),
                        )
                        .child(self.render_toolbar(group, window, cx))
                        .children(right_button),
                )
            });

        if let Some(build) = self.shared.tab_menu() {
            bar.context_menu({
                let group = group.clone();
                let shared = Rc::clone(&self.shared);
                move |ix, menu, _, cx| {
                    let targets =
                        tab_menu_context(&group, &shared, &menu_visible, ix, !collapsed, cx);
                    build(targets, menu, cx)
                }
            })
            .into_any_element()
        } else {
            bar.into_any_element()
        }
    }
}

impl TabGroupRenderer for TabGroupSkin {
    fn frame(&self, group: &TabGroupContext, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let control = zoom_control(group, cx);

        // The column, the fill and the clip are base's now, applied around
        // this. What is left is the background and the two actions.
        div()
            .id("oxtuner-tab-panel")
            .bg(cx.theme().tokens.background)
            // A collapsed group is a strip of tabs with no content, and the
            // actions act on content. The old dock gated them the same way.
            .when(!group.is_collapsed(), |this| {
                this.on_action({
                    let group = group.clone();
                    move |_: &ToggleZoom, window, cx| {
                        // The affordance decides the control, so a panel that
                        // offers none is not zoomed *in* by the keybinding
                        // either. Zooming out is never refused: a panel that
                        // stopped offering the control while zoomed would
                        // otherwise strand the user with no way back.
                        if !group.is_zoomed() && control.is_none() {
                            return;
                        }
                        group.toggle_zoom(window, cx);
                    }
                })
                .on_action({
                    let group = group.clone();
                    let shared = Rc::clone(&self.shared);
                    move |_: &ClosePanel, window, cx| {
                        let Some(panel) = group.active_panel() else {
                            return;
                        };
                        let panel = panel.panel_id(cx);
                        if shared.request_close(panel, window, cx) {
                            group.close(panel, window, cx);
                        }
                    }
                })
            })
    }

    fn content_frame(
        &self,
        group: &TabGroupContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let padded = group.panels().len() > 1
            && group
                .active_panel()
                .and_then(PanelHandle::of)
                .is_none_or(|handle| handle.inner_padding(cx));

        // The fill and the collapsed-group exception are base's; the padding
        // is this skin's, and is the only reason this hook is implemented.
        div()
            .id("oxtuner-active-panel")
            .when(padded, |this| this.pt_2())
    }

    fn render_tab_bar(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let visible: Vec<usize> = group
            .panels()
            .iter()
            .enumerate()
            .filter(|(_, panel)| panel.visible(cx))
            .map(|(ix, _)| ix)
            .collect();

        match visible.as_slice() {
            [] => Empty.into_any_element(),
            [ix] if self.shared.panel_style() == PanelStyle::Auto => {
                // A panel that draws its own chrome declines the title bar.
                let panel = &group.panels()[*ix];
                if PanelHandle::of(panel).is_some_and(|handle| !handle.title_bar(cx)) {
                    return Empty.into_any_element();
                }
                self.render_title(group, *ix, window, cx)
            }
            _ => self.render_tabs(group, window, cx),
        }
    }

    fn render_active_panel(
        &self,
        panel: AnyView,
        group: &TabGroupContext,
        _: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        if group.is_collapsed() {
            return Empty.into_any_element();
        }

        let displayed = group.active_panel().map(|panel| panel.panel_id(cx));
        let shared = Rc::clone(&self.shared);

        div()
            .id("oxtuner-tab-content")
            .overflow_y_scroll()
            .overflow_x_hidden()
            .flex_1()
            .when_some(displayed, |this, panel| {
                this.capture_any_mouse_down(move |_, _, cx| {
                    shared.report_tab_picked(panel, cx);
                })
            })
            .child(panel.cached(StyleRefinement::default().absolute().size_full()))
            .into_any_element()
    }

    fn render_drop_indicator(
        &self,
        indicator: DropIndicator,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let to = indicator.to();
        // The placeholder chases the drop it would land in. Its rect was
        // previously replayed from the drag source on every epoch, so crossing
        // several drop zones in one drag restarted the walk at each one; the
        // springs carry it through instead, and the element no longer needs an
        // outer frame to hold the destination while an inner one walks to it.
        let id = "drop-placeholder";
        let placeholder_spring = cx.theme().motion_tokens().spring_move.with_epsilon(0.5);
        let left = spring((id, "left"), to.origin().x, placeholder_spring, window, cx);
        let top = spring((id, "top"), to.origin().y, placeholder_spring, window, cx);
        let width = spring(
            (id, "width"),
            to.size().width,
            placeholder_spring,
            window,
            cx,
        );
        let height = spring(
            (id, "height"),
            to.size().height,
            placeholder_spring,
            window,
            cx,
        );

        Some(
            div()
                .absolute()
                .bg(cx.theme().tokens.drop_target)
                .left(left)
                .top(top)
                .w(width)
                .h(height)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::component::menu::PopupMenuItem;
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{
        App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, Modifiers,
        MouseButton, Render, TestAppContext, VisualTestContext, Window, div,
    };

    use super::*;
    use crate::dock::{DockArea, DockLayout, DockSkin, Panel, PanelEvent, TabMenu, panel_handle};

    /// A panel with nothing but a name, for a layout that only moves it.
    struct Probe {
        focus_handle: FocusHandle,
        closable: bool,
    }

    impl Probe {
        fn new(cx: &mut App) -> Entity<Self> {
            Self::create(cx, true)
        }

        /// A pinned workspace page: the tab menu must never close it.
        fn pinned(cx: &mut App) -> Entity<Self> {
            Self::create(cx, false)
        }

        fn create(cx: &mut App, closable: bool) -> Entity<Self> {
            cx.new(|cx| Self {
                focus_handle: cx.focus_handle(),
                closable,
            })
        }
    }

    impl gpui_kit::base::dock::Panel for Probe {
        fn panel_name(&self) -> &'static str {
            "Probe"
        }

        fn closable(&self, _: &App) -> bool {
            self.closable
        }
    }

    impl Panel for Probe {}

    impl EventEmitter<PanelEvent> for Probe {}

    impl Focusable for Probe {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    struct Host {
        area: Entity<DockArea>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            div().size_full().child(self.area.clone())
        }
    }

    /// A group showing one panel draws a title row instead of a tab strip, and
    /// that row takes a dropped tab like the strip does.
    #[gpui_kit::test]
    fn a_tab_dropped_on_a_one_panel_title_row_joins_that_group(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let slot: Rc<RefCell<Option<Entity<DockArea>>>> = Rc::default();
        let slot_for_build = Rc::clone(&slot);
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let (area, _skin) = DockSkin::dock_area("droppable-title", None, window, cx);
            slot_for_build.borrow_mut().replace(area.clone());

            Host { area }
        });

        let area = slot
            .borrow_mut()
            .take()
            .expect("the window built the dock area");
        let (left_id, right_id) = cx.update(|window, cx| {
            let left = panel_handle(Probe::new(cx));
            let right = panel_handle(Probe::new(cx));
            let ids = (left.panel_id(cx), right.panel_id(cx));

            let layout = DockLayout::h_split()
                .child(DockLayout::tabs().panel_view(left, cx), None)
                .child(DockLayout::tabs().panel_view(right, cx), None);
            area.update(cx, |area, cx| area.set_center(layout, window, cx));

            ids
        });

        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        let titles = cx.update(|window, _| window.find_all("tab-title"));
        let [left, right] = titles.as_slice() else {
            panic!("each one-panel group draws a title row, not a tab strip");
        };

        // Grab the left title well inside it and release on the right one,
        // clear of its toolbar.
        let from = left.bounds().center();
        let to = right.bounds().center();
        cx.update(|window, cx| window.drag(from, to, cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        let (left_group, right_group) = cx.update(|_, cx| {
            let tree = area
                .read(cx)
                .layout(DockPlacement::Center)
                .expect("the center region is installed");

            (
                tree.find_panel_node(left_id),
                tree.find_panel_node(right_id),
            )
        });

        assert_eq!(
            left_group, right_group,
            "the panel joins the group whose title row it was dropped on"
        );
    }

    /// The menu the app installs, simplified to plain labels for these tests.
    fn test_tab_menu() -> TabMenu {
        Rc::new(|targets, menu, _| {
            let clicked = targets.clicked();
            let all = targets.all().to_vec();
            let left = targets.left().to_vec();
            let right = targets.right().to_vec();

            menu.item(
                PopupMenuItem::new("Close")
                    .disabled(clicked.is_none())
                    .on_click({
                        let targets = targets.clone();
                        move |_, window, cx| {
                            if let Some(id) = clicked {
                                targets.close(&[id], window, cx);
                            }
                        }
                    }),
            )
            .item(
                PopupMenuItem::new("Close All")
                    .disabled(all.is_empty())
                    .on_click({
                        let targets = targets.clone();
                        move |_, window, cx| targets.close(&all, window, cx)
                    }),
            )
            .item(
                PopupMenuItem::new("Close Left")
                    .disabled(left.is_empty())
                    .on_click({
                        let targets = targets.clone();
                        move |_, window, cx| targets.close(&left, window, cx)
                    }),
            )
            .item(
                PopupMenuItem::new("Close Right")
                    .disabled(right.is_empty())
                    .on_click(move |_, window, cx| targets.close(&right, window, cx)),
            )
        })
    }

    /// Opens one tab group with a pinned page and three closable documents.
    fn open_menu_case<'a>(
        cx: &'a mut TestAppContext,
    ) -> (Entity<DockArea>, Vec<PanelId>, &'a mut VisualTestContext) {
        open_menu_case_with(cx, None)
    }

    /// Same fixture, with a host that decides whether a panel may close.
    fn open_menu_case_with<'a>(
        cx: &'a mut TestAppContext,
        close: Option<crate::dock::CloseRequest>,
    ) -> (Entity<DockArea>, Vec<PanelId>, &'a mut VisualTestContext) {
        cx.update(gpui_kit::init);

        let slot: Rc<RefCell<Option<Entity<DockArea>>>> = Rc::default();
        let slot_for_build = Rc::clone(&slot);
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let (area, skin) = DockSkin::dock_area("tab-menu", None, window, cx);
            skin.set_tab_menu(test_tab_menu(), cx);
            if let Some(request) = close {
                skin.set_close_request(request);
            }
            slot_for_build.borrow_mut().replace(area.clone());

            Host { area }
        });

        let area = slot
            .borrow_mut()
            .take()
            .expect("the window built the dock area");
        let ids = cx.update(|window, cx| {
            let pinned = panel_handle(Probe::pinned(cx));
            let first = panel_handle(Probe::new(cx));
            let second = panel_handle(Probe::new(cx));
            let third = panel_handle(Probe::new(cx));
            let ids = vec![
                pinned.panel_id(cx),
                first.panel_id(cx),
                second.panel_id(cx),
                third.panel_id(cx),
            ];

            let layout = DockLayout::tabs()
                .panel_view(pinned, cx)
                .panel_view(first, cx)
                .panel_view(second, cx)
                .panel_view(third, cx);
            area.update(cx, |area, cx| area.set_center(layout, window, cx));

            ids
        });

        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
        (area, ids, cx)
    }

    /// Right-clicks the tab at `bar_ix`, then activates a named menu item.
    ///
    /// The fixture has no hidden panels, so `bar_ix` is also the panel index;
    /// a hidden-panel case needs a position-aware tab lookup here.
    fn pick(cx: &mut VisualTestContext, bar_ix: usize, label: &str) {
        let press = cx.update(|window, _| window.find(bar_ix).bounds().center());
        cx.simulate_mouse_down(press, MouseButton::Right, Modifiers::default());
        cx.simulate_mouse_up(press, MouseButton::Right, Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        let item = cx.update(|window, _| window.find_by_label(label).bounds().center());
        cx.simulate_click(item, Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
    }

    fn held(area: &Entity<DockArea>, ids: &[PanelId], cx: &App) -> Vec<PanelId> {
        let tree = area
            .read(cx)
            .layout(DockPlacement::Center)
            .expect("the center region is installed");

        ids.iter()
            .copied()
            .filter(|id| tree.contains_panel(*id))
            .collect()
    }

    #[gpui_kit::test]
    fn a_tab_menu_offers_every_command_disabling_those_without_targets(cx: &mut TestAppContext) {
        let (_, _, cx) = open_menu_case(cx);

        // The pinned tab is child 0: Close has no target; the documents to its
        // right do, so Close All and Close Right stay enabled.
        let press = cx.update(|window, _| window.find(0usize).bounds().center());
        cx.simulate_mouse_down(press, MouseButton::Right, Modifiers::default());
        cx.simulate_mouse_up(press, MouseButton::Right, Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        let states = cx.update(|window, _| {
            [
                ("Close", window.find_by_label("Close").disabled()),
                ("Close All", window.find_by_label("Close All").disabled()),
                ("Close Left", window.find_by_label("Close Left").disabled()),
                (
                    "Close Right",
                    window.find_by_label("Close Right").disabled(),
                ),
            ]
        });

        assert_eq!(
            states,
            [
                ("Close", Some(true)),
                ("Close All", None),
                ("Close Left", Some(true)),
                ("Close Right", None),
            ],
            "every command is visible; only targetless ones are disabled"
        );
    }

    #[gpui_kit::test]
    fn a_tab_menu_closes_only_the_clicked_tab(cx: &mut TestAppContext) {
        let (area, ids, cx) = open_menu_case(cx);

        // Index 2 is the second document, between two other tabs.
        pick(cx, 2, "Close");

        let remaining = cx.update(|_, cx| held(&area, &ids, cx));
        assert_eq!(
            remaining,
            vec![ids[0], ids[1], ids[3]],
            "only the clicked tab closes"
        );
    }

    #[gpui_kit::test]
    fn a_refused_close_stops_the_rest_of_a_batch(cx: &mut TestAppContext) {
        let calls: Rc<RefCell<usize>> = Rc::default();
        let count = Rc::clone(&calls);
        let (area, ids, cx) = open_menu_case_with(
            cx,
            Some(Rc::new(move |_, _, _| {
                *count.borrow_mut() += 1;
                false
            })),
        );

        pick(cx, 2, "Close All");

        let remaining = cx.update(|_, cx| held(&area, &ids, cx));
        assert_eq!(remaining, ids, "a refusal leaves every panel open");
        assert_eq!(
            *calls.borrow(),
            1,
            "one refusal asks once, so no confirmation dialogs stack"
        );
    }

    #[gpui_kit::test]
    fn a_tab_menu_closes_every_document_but_the_pinned_page(cx: &mut TestAppContext) {
        let (area, ids, cx) = open_menu_case(cx);

        pick(cx, 2, "Close All");

        let remaining = cx.update(|_, cx| held(&area, &ids, cx));
        assert_eq!(remaining, vec![ids[0]], "the pinned page is never closed");
    }

    #[gpui_kit::test]
    fn a_tab_menu_closes_documents_left_of_the_click(cx: &mut TestAppContext) {
        let (area, ids, cx) = open_menu_case(cx);

        pick(cx, 2, "Close Left");

        let remaining = cx.update(|_, cx| held(&area, &ids, cx));
        assert_eq!(
            remaining,
            vec![ids[0], ids[2], ids[3]],
            "the pinned page to the left stays"
        );
    }

    #[gpui_kit::test]
    fn a_tab_menu_on_a_pinned_tab_never_closes_that_tab(cx: &mut TestAppContext) {
        let (area, ids, cx) = open_menu_case(cx);

        pick(cx, 0, "Close All");

        let remaining = cx.update(|_, cx| held(&area, &ids, cx));
        assert_eq!(
            remaining,
            vec![ids[0]],
            "the pinned tab keeps its place while documents close"
        );
    }

    #[gpui_kit::test]
    fn a_lone_document_can_be_closed_from_its_title_row_menu(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let slot: Rc<RefCell<Option<Entity<DockArea>>>> = Rc::default();
        let slot_for_build = Rc::clone(&slot);
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let (area, skin) = DockSkin::dock_area("title-menu", None, window, cx);
            skin.set_tab_menu(test_tab_menu(), cx);
            slot_for_build.borrow_mut().replace(area.clone());

            Host { area }
        });

        let area = slot
            .borrow_mut()
            .take()
            .expect("the window built the dock area");
        let (pinned_id, document_id) = cx.update(|window, cx| {
            let pinned = panel_handle(Probe::pinned(cx));
            let document = panel_handle(Probe::new(cx));
            let ids = (pinned.panel_id(cx), document.panel_id(cx));

            let layout = DockLayout::h_split()
                .child(DockLayout::tabs().panel_view(pinned, cx), None)
                .child(DockLayout::tabs().panel_view(document, cx), None);
            area.update(cx, |area, cx| area.set_center(layout, window, cx));

            ids
        });

        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        let rows = cx.update(|window, _| window.find_all("tab-title"));
        let [_, document_row] = rows.as_slice() else {
            panic!("both groups draw a title row");
        };
        let press = document_row.bounds().center();
        cx.simulate_mouse_down(press, MouseButton::Right, Modifiers::default());
        cx.simulate_mouse_up(press, MouseButton::Right, Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        let item = cx.update(|window, _| window.find_by_label("Close").bounds().center());
        cx.simulate_click(item, Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        let remaining = cx.update(|_, cx| held(&area, &[pinned_id, document_id], cx));
        assert_eq!(
            remaining,
            vec![pinned_id],
            "a lone document closes from its title row menu"
        );
    }

    #[gpui_kit::test]
    fn a_tab_menu_closes_documents_right_of_the_click(cx: &mut TestAppContext) {
        let (area, ids, cx) = open_menu_case(cx);

        pick(cx, 2, "Close Right");

        let remaining = cx.update(|_, cx| held(&area, &ids, cx));
        assert_eq!(remaining, vec![ids[0], ids[1], ids[2]]);
    }
}
