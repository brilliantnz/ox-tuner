//! The editor workspace: the dock that holds the cluster, the realtime charts
//! and every open document.
//!
//! The center region is one dock. Its first two tabs are the cluster and the
//! realtime charts: neither is a document, both are pinned, and neither can be
//! closed. Documents open to their right and close when the reader is done with
//! them. Splits come from the dock itself (drag a tab to an edge), so this
//! module only decides what opens and where a new tab lands.
//!
//! Tabs are per document, not per selection: [`open_node`](WorkspaceDock::open_node)
//! finds the tab already showing a node before it creates one, and each tab owns
//! its editors so two tables never share a cursor or an edit in progress.
//!
//! Whichever tab the dock raises is reported as [`ActiveDocument`], so the
//! navigation tree can point at the same document instead of its own last click.
//!
//! Switching to another project keeps the open tabs. A tab whose target the new
//! definition does not declare shows its own failure, which is the honest
//! answer: the document the reader opened is gone, not silently replaced.

mod cluster;
mod editor;
mod realtime;

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::v_flex;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, EntityId, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, div, px,
};
use oxtuner_core::{MenuNode, MenuNodeKind, SaveReport};
use oxtuner_ui::dock::{
    BasePanelView, DockArea, DockEvent, DockLayout, DockPlacement, DockSkin, InsertTarget, Panel,
    PanelId, PanelStyle, TabMenuContext, panel_handle,
};
use oxtuner_ui::tabs::TabVariant;

use self::{cluster::ClusterPanel, editor::EditorPanel, realtime::RealtimePanel};
use crate::{core::CoreService, i18n::t};

/// Tabs that belong to the workspace itself rather than to a document.
///
/// The cluster and the realtime charts are pinned, and they are always the
/// first two. A new document lands immediately after them, so opening one never
/// pushes them out of the way and never buries the new tab at the far end of a
/// long strip.
const PINNED_TABS: usize = 2;

/// The tab the workspace starts on cluster page.
const STARTUP_TAB: usize = 0;

/// The document the dock just raised.
///
/// A panel emits it when the dock displays it, and the workspace relays it, so
/// the window hears about a tab click without reading the dock's private state.
/// `None` means the front tab is the cluster or the charts: neither is a
/// document, so nothing in the navigation tree is showing in front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveDocument(pub(crate) Option<String>);

/// The dock of open documents, plus the two tabs it is always pinned to.
pub(crate) struct WorkspaceDock {
    /// The dock area draws the tabs, the splits and the drag behavior.
    area: Entity<DockArea>,
    /// The window the dock needs for a layout edit. Stored rather than captured
    /// per call so a command handled from the menu can still reach a window.
    window: AnyWindowHandle,
    /// The pinned cluster tab.
    cluster: Entity<ClusterPanel>,
    /// The pinned charts tab.
    realtime: Entity<RealtimePanel>,
    /// Open document tabs, in the order they were opened. The dock is the
    /// authority on what is on screen; this list only remembers the entity
    /// behind each tab and the subscription that follows it, and it is pruned
    /// when the dock reports a close.
    editors: Vec<OpenDocument>,
    /// Tabs that close when their save lands. Saving is a core command, so the
    /// answer arrives later; a refused save keeps the tab and its edits.
    pending_closes: Vec<PendingClose>,
    /// Keeps the core observer alive so a project or definition change repaints
    /// the tab strip.
    _core: Subscription,
    /// Keeps the dock observer alive so a closed tab's editor is dropped.
    _layout: Subscription,
    /// The pinned tabs' activation subscriptions.
    _pinned: Vec<Subscription>,
}

/// One open document and the subscription that follows it.
struct OpenDocument {
    panel: Entity<EditorPanel>,
    /// Kept alive so the workspace hears when this tab takes the front.
    _active: Subscription,
}

/// A tab whose Save was answered.
struct PendingClose {
    panel: PanelId,
    /// The save already seen when the button was clicked. A different
    /// [`CoreService`] save means this one finished.
    saved: Option<SaveReport>,
    /// The failure serial seen when the button was clicked. A different value
    /// means a command failed after the save was asked for.
    failure_serial: u64,
}

impl EventEmitter<ActiveDocument> for WorkspaceDock {}

impl WorkspaceDock {
    /// Builds the dock with the cluster and the charts as its only tabs.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let handle = window.window_handle();
        let cluster = cx.new(ClusterPanel::new);
        let realtime = cx.new(RealtimePanel::new);

        let workspace = cx.weak_entity();
        let (area, skin) = DockSkin::dock_area("workspace", None, window, cx);

        // Every group keeps its strip, even with a single document in it: a
        // split puts one document per group, and a plain title would give no
        // way back to the other tabs of that group.
        skin.set_panel_style(PanelStyle::TabBar, cx);
        skin.set_tab_variant(TabVariant::Folder, cx);
        skin.set_close_button_visible(true, cx);

        // The skin reports every pick, because a split shows one document per
        // group and picking the one already displayed changes nothing the dock
        // would announce.
        skin.set_tab_picked(Rc::new(move |panel, cx| {
            workspace
                .update(cx, |workspace, cx| workspace.follow_panel(panel, cx))
                .ok();
        }));

        // A tab with unsaved work asks first; every other tab closes at once.
        let closer = cx.weak_entity();
        skin.set_close_request(Rc::new(move |panel, window, cx| {
            closer
                .update(cx, |workspace, cx| {
                    workspace.confirm_close(panel, window, cx)
                })
                .unwrap_or(true)
        }));

        // The dock supplies the visible tabs behind a right-click; the app owns
        // the labels and shows every command, disabling the ones with no target.
        skin.set_tab_menu(
            Rc::new(|targets: TabMenuContext, menu, _cx| {
                // Wider than the component's 8rem (128px) floor, so the scoped
                // labels read as one column without stretching across the window.
                let menu = menu.min_w(px(176.));
                let clicked = targets.clicked();
                let all = targets.all().to_vec();
                let left = targets.left().to_vec();
                let right = targets.right().to_vec();

                menu.item(
                    PopupMenuItem::new(t!("app.tab_menu.close"))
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
                    PopupMenuItem::new(t!("app.tab_menu.close_all"))
                        .disabled(all.is_empty())
                        .on_click({
                            let targets = targets.clone();
                            move |_, window, cx| targets.close(&all, window, cx)
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("app.tab_menu.close_left"))
                        .disabled(left.is_empty())
                        .on_click({
                            let targets = targets.clone();
                            move |_, window, cx| targets.close(&left, window, cx)
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("app.tab_menu.close_right"))
                        .disabled(right.is_empty())
                        .on_click(move |_, window, cx| targets.close(&right, window, cx)),
                )
            }),
            cx,
        );

        let layout = DockLayout::tabs()
            .panel_view(panel_handle(cluster.clone()), cx)
            .panel_view(panel_handle(realtime.clone()), cx)
            .active_index(STARTUP_TAB);
        area.update(cx, |area, cx| area.set_center(layout, window, cx));

        // A panel tells the dock which document is in front; the workspace
        // repeats it for the window.
        let cluster_active = cx.subscribe(&cluster, |_, _, event, cx| relay(event, cx));
        let realtime_active = cx.subscribe(&realtime, |_, _, event, cx| relay(event, cx));

        // The workspace repaints when the core publishes a definition or a
        // read-only reason; a frame repaint is the window's job, not this one.
        // The dock is a child entity, so the tab strip needs its own nudge to
        // pick up a modified flag that moved.
        let core = cx.observe_global::<CoreService>(|this, cx| {
            this.finish_pending_closes(cx);
            this.area.update(cx, |_, cx| cx.notify());
            cx.notify();
        });

        // The dock reports a layout change from inside its own update, so the
        // borrow it holds on the area is still alive when the event fires.
        // Pruning is deferred past that update instead of reading the area now.
        let layout = cx.subscribe(&area, |_, _, event, cx| {
            if !matches!(event, DockEvent::LayoutChanged) {
                return;
            }

            let workspace = cx.entity().downgrade();
            cx.defer(move |cx| {
                workspace.update(cx, WorkspaceDock::prune).ok();
            });
        });

        Self {
            area,
            window: handle,
            cluster,
            realtime,
            editors: Vec::new(),
            pending_closes: Vec::new(),
            _core: core,
            _layout: layout,
            _pinned: vec![cluster_active, realtime_active],
        }
    }

    /// Opens `node` in a tab, or shows the tab it already has.
    pub(crate) fn open_node(&mut self, node: MenuNode, cx: &mut Context<'_, Self>) {
        self.prune(cx);

        // The realtime display is a pinned tab, not a document. The Speeduino
        // menu names it `std_realtime`; focus the existing charts instead of
        // opening a placeholder tab that would outlive the menu entry.
        if node.kind == MenuNodeKind::Standard && node.target.as_deref() == Some("std_realtime") {
            self.reveal(self.realtime.entity_id(), cx);
            return;
        }

        if let Some(existing) = self
            .editors
            .iter()
            .find(|document| document.panel.read(cx).node_id() == node.id)
        {
            let panel = existing.panel.entity_id();
            self.reveal(panel, cx);
            return;
        }

        let panel = cx.new(|cx| EditorPanel::new(node, cx));
        let handle = panel_handle(panel.clone());
        self.add_tab(handle, PINNED_TABS + self.editors.len(), cx);

        // Every open tab keeps its own listener; the workspace relays what the
        // dock tells each panel so the window can follow the front document.
        let active = cx.subscribe(&panel, |_, _, event, cx| relay(event, cx));
        self.editors.push(OpenDocument {
            panel,
            _active: active,
        });
        cx.notify();
    }

    /// Asks before closing a tab that holds unsaved work.
    ///
    /// Returns whether the dock may close the panel now. A modified document
    /// gets a Save / Don't Save / Cancel dialog instead; the two closing
    /// choices close this tab themselves, after sending the command.
    fn confirm_close(
        &mut self,
        panel: PanelId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let Some(document) = self
            .editors
            .iter()
            .find(|document| PanelId::from(document.panel.entity_id()) == panel)
        else {
            return true;
        };

        if !document.panel.read(cx).modified(cx) {
            return true;
        }

        let label = SharedString::from(document.panel.read(cx).label().to_owned());
        let target = document.panel.read(cx).target().map(str::to_owned);
        let workspace = cx.weak_entity();

        crate::app::dialog::open(window, cx, move |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            let save = workspace.clone();
            let discard = workspace.clone();
            let target = target.clone();
            let has_target = target.is_some();

            dialog
                .title(t!("app.close_unsaved.title"))
                .width(px(460.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .child(t!("app.close_unsaved.body", name = label.clone())),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(t!("app.close_unsaved.detail")),
                        ),
                )
                .footer(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            Button::new("close-unsaved-save")
                                .label(t!("app.close_unsaved.save"))
                                .primary()
                                .w_full()
                                .on_click(move |_, window, cx| {
                                    // Snapshot before the command goes out, so
                                    // a refusal that never reaches the core
                                    // still counts as this save's answer.
                                    let (saved, failure_serial) = {
                                        let status = CoreService::status(cx);
                                        (status.last_save.clone(), status.failure_serial)
                                    };

                                    crate::core::save_tune(cx);
                                    window.close_dialog(cx);

                                    // The tab waits for the core's answer, so a
                                    // refused save leaves it open to retry.
                                    if has_target {
                                        save.update(cx, |workspace, _| {
                                            workspace.pending_closes.push(PendingClose {
                                                panel,
                                                saved,
                                                failure_serial,
                                            });
                                        })
                                        .ok();
                                    } else {
                                        save.update(cx, |workspace, cx| {
                                            workspace.close_panel(panel, window, cx);
                                        })
                                        .ok();
                                    }
                                }),
                        )
                        .child(
                            Button::new("close-unsaved-discard")
                                .label(t!("app.close_unsaved.discard"))
                                .danger()
                                .w_full()
                                .on_click(move |_, window, cx| {
                                    // A modified tab always has a target; when
                                    // it does not, closing discards nothing
                                    // rather than reverting the whole tune.
                                    if let Some(target) = target.as_deref() {
                                        crate::core::revert_target(target, cx);
                                    }
                                    window.close_dialog(cx);
                                    discard
                                        .update(cx, |workspace, cx| {
                                            workspace.close_panel(panel, window, cx);
                                        })
                                        .ok();
                                }),
                        )
                        .child(
                            Button::new("close-unsaved-cancel")
                                .label(t!("app.close_unsaved.cancel"))
                                .ghost()
                                .w_full()
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                )
        });

        false
    }

    /// Closes one document tab after its confirmation answered.
    ///
    /// The window is the one the dialog button was clicked in, so the dock edit
    /// runs inside it rather than round-tripping through the stored handle.
    fn close_panel(&mut self, panel: PanelId, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(document) = self
            .editors
            .iter()
            .find(|document| PanelId::from(document.panel.entity_id()) == panel)
        else {
            return;
        };

        let document = document.panel.clone();
        let area = self.area.clone();

        area.update(cx, |area, cx| area.remove_panel(document, window, cx));
    }

    /// Closes the tabs whose saves finished, and drops the requests that a
    /// failure answered.
    ///
    /// The save is a core command, so the button cannot close the tab itself.
    /// A new `last_save` means the write landed and the tab may go; a new
    /// failure serial means a command failed after the save was asked for, so
    /// the tab stays and the reader can retry. New failures are compared by
    /// serial rather than code, because a save can be refused with more than
    /// `TuneSaveFailed` and the failure on screen may predate this request.
    ///
    /// A failure from a command unrelated to the save therefore cancels the
    /// close too. The tab stays open: if its save then lands it is clean and
    /// closes without a prompt, and if the save failed the edits are still
    /// there to retry. That is the safe direction, because an unanswered save
    /// is never assumed to have landed.
    fn finish_pending_closes(&mut self, cx: &mut Context<'_, Self>) {
        if self.pending_closes.is_empty() {
            return;
        }

        let mut closed = Vec::new();
        let mut waiting = Vec::new();

        {
            let status = CoreService::status(cx);
            for pending in self.pending_closes.drain(..) {
                if status.last_save.as_ref() != pending.saved.as_ref() {
                    closed.push(pending.panel);
                } else if status.failure_serial != pending.failure_serial {
                    // The save (or a command just before it) failed. Keep the
                    // tab and its edits; the reader can ask again.
                } else {
                    waiting.push(pending);
                }
            }
        }

        self.pending_closes = waiting;

        for panel in closed {
            self.close_saved_panel(panel, cx);
        }
    }

    /// Removes one saved document through the window the workspace stores.
    fn close_saved_panel(&mut self, panel: PanelId, cx: &mut Context<'_, Self>) {
        let Some(document) = self
            .editors
            .iter()
            .find(|document| PanelId::from(document.panel.entity_id()) == panel)
            .map(|document| document.panel.clone())
        else {
            return;
        };

        let area = self.area.clone();
        let window = self.window;

        let _ = window.update(cx, |_, window, cx| {
            area.update(cx, |area, cx| area.remove_panel(document, window, cx));
        });
    }

    /// Reports the document behind `panel` as the one in front.
    ///
    /// The dock only announces a tab change within one group, and a split has a
    /// displayed tab in every group, so picking the tab or the body of the
    /// document a group already shows raises nothing. Both report the pick
    /// instead of waiting for the dock to notice a change.
    pub(super) fn follow_panel(&mut self, panel: PanelId, cx: &mut Context<'_, Self>) {
        let node = self
            .editors
            .iter()
            .find(|document| PanelId::from(document.panel.entity_id()) == panel)
            .map(|document| document.panel.read(cx).node_id().to_owned());

        cx.emit(ActiveDocument(node));
    }

    /// Drops tabs the reader closed.
    ///
    /// The dock removes a closed panel's handle, so membership there is the
    /// only honest answer. Dropping the entity drops its editors and its
    /// listener too, which is why this runs when the dock reports a close
    /// rather than when the next tab opens: a closed document must stop
    /// reading the core.
    fn prune(&mut self, cx: &mut Context<'_, Self>) {
        let area = self.area.clone();
        let held = |panel: PanelId| {
            area.read(cx)
                .layout(DockPlacement::Center)
                .is_some_and(|tree| tree.contains_panel(panel))
        };

        self.editors
            .retain(|document| held(PanelId::from(document.panel.entity_id())));

        debug_assert!(
            held(PanelId::from(self.realtime.entity_id())),
            "the charts tab is pinned and never closes"
        );
    }

    /// Adds a tab and moves it to `ix` in the pinned tabs' group.
    ///
    /// `add_panel_view` appends to the first tab group, which would put a new
    /// document at the far end of the strip. The follow-up move places it, so
    /// documents keep the order they were opened in and the pinned tabs stay
    /// first. An `ix` past the group's length is clamped, so a reader who
    /// dragged the tabs elsewhere still gets the new one beside them.
    fn add_tab(&self, handle: Arc<dyn BasePanelView>, ix: usize, cx: &mut Context<'_, Self>) {
        let id = handle.panel_id(cx);
        let area = self.area.clone();
        let pinned = PanelId::from(self.cluster.entity_id());
        let window = self.window;

        let _ = window.update(cx, |_, window, cx| {
            area.update(cx, |area, cx| {
                area.add_panel_view(handle, DockPlacement::Center, None, window, cx);

                let Some(node) = area
                    .layout(DockPlacement::Center)
                    .and_then(|tree| tree.find_panel_node(pinned))
                else {
                    return;
                };

                area.move_panel(
                    id,
                    InsertTarget::Tabs {
                        node,
                        ix: Some(ix),
                        activate: true,
                    },
                    window,
                    cx,
                );
            });
        });
    }

    /// Displays a panel in the tab group that already holds it.
    fn reveal(&self, panel: EntityId, cx: &mut Context<'_, Self>) {
        let area = self.area.clone();
        let id = PanelId::from(panel);
        let window = self.window;

        let _ = window.update(cx, |_, window, cx| {
            area.update(cx, |area, cx| area.select_panel(id, window, cx));
        });
    }
}

impl Render for WorkspaceDock {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let read_only = CoreService::status(cx)
            .project
            .as_ref()
            .filter(|project| project.read_only)
            .and_then(|project| project.read_only_reason.as_deref())
            .map(|reason| t!("app.editor.read_only", reason = reason));
        let area = self.area.clone();

        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // Background presses release focus; the helper blurs only when the
            // press took focus nowhere.
            .capture_any_mouse_down(crate::ui::release_focus_on_background())
            // A read-only tune is a property of the workspace, not of the tab
            // in front, so it stays visible whichever tab is showing.
            .when_some(read_only, |this, reason| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .px_4()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(reason),
                )
            })
            .child(div().flex_1().min_h_0().child(area))
    }
}

/// Repeats a panel's activation so the window can follow the front document.
fn relay(event: &ActiveDocument, cx: &mut Context<'_, WorkspaceDock>) {
    cx.emit(event.clone());
}

#[cfg(test)]
mod tests;
