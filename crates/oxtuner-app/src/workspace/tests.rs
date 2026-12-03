#![expect(
    clippy::unwrap_used,
    reason = "UI tests may unwrap; a failed frame is a failed test"
)]

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, Entity, IntoElement, Modifiers, MouseButton, Point,
    Render, TestAppContext, Window, WindowBounds, WindowOptions, div, px, size,
};
use oxtuner_core::{FailureCode, GateState, MenuNode, MenuNodeKind};
use oxtuner_ui::dock::{BasePanel as _, PaneRef};

use super::*;

struct Host {
    workspace: Entity<WorkspaceDock>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.workspace.clone())
    }
}

fn node(id: &str, label: &str) -> MenuNode {
    MenuNode {
        id: id.to_owned(),
        label: label.to_owned(),
        kind: MenuNodeKind::Table,
        detail: None,
        target: Some(id.to_owned()),
        embedded: None,
        enable_expression: None,
        visibility_expression: None,
        gates: GateState::default(),
        children: Vec::new(),
    }
}

/// Every document the workspace reported as in front.
type Seen = Rc<RefCell<Vec<Option<String>>>>;

/// Opens the workspace and records every document it reports as in front.
fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<WorkspaceDock>, Seen) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        CoreService::install_without_core(cx);

        let seen: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
        let sink = Rc::clone(&seen);
        let opened: Rc<RefCell<Option<Entity<WorkspaceDock>>>> = Rc::default();
        let slot = Rc::clone(&opened);

        let (handle, _) = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(1200.), px(800.)),
                ))),
                ..Default::default()
            },
            cx,
            move |window, cx| {
                let workspace = cx.new(|cx| WorkspaceDock::new(window, cx));
                slot.replace(Some(workspace.clone()));

                cx.subscribe(&workspace, move |_, event: &ActiveDocument, _| {
                    sink.borrow_mut().push(event.0.clone());
                })
                .detach();

                cx.new(|_| Host {
                    workspace: workspace.clone(),
                })
            },
        )
        .expect("open test window");

        let workspace = opened
            .borrow()
            .clone()
            .expect("the window built the workspace");
        (handle, workspace, seen)
    })
}

/// The panels of the center region's first tab group, in tab order.
fn tabs(workspace: &Entity<WorkspaceDock>, cx: &App) -> Vec<PanelId> {
    let area = workspace.read(cx).area.clone();
    let area = area.read(cx);
    let tree = area
        .layout(DockPlacement::Center)
        .expect("the center region is installed");

    let mut panels = Vec::new();
    tree.root().walk(&mut |node| {
        if let PaneRef::Tabs { panels: held, .. } = node.kind() {
            panels = held.to_vec();
        }
    });
    panels
}

fn pinned(workspace: &Entity<WorkspaceDock>, cx: &App) -> Vec<PanelId> {
    let workspace = workspace.read(cx);
    vec![
        PanelId::from(workspace.cluster.entity_id()),
        PanelId::from(workspace.realtime.entity_id()),
    ]
}

#[gpui_kit::test]
fn a_tab_menu_shows_all_commands_with_disabled_states(cx: &mut TestAppContext) {
    let (handle, _, _) = open(cx);
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);

    visual.update(gpui_kit::test::TestWindowExt::render_frame);
    let press = visual.update(|window, _| window.find(0usize).bounds().center());
    visual.simulate_mouse_down(press, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(press, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    visual.update(gpui_kit::test::TestWindowExt::render_frame);

    // Only the pinned cluster and realtime pages exist, so none of the
    // commands has a target. They are still shown, all disabled.
    let states = visual.update(|window, _| {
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
            ("Close All", Some(true)),
            ("Close Left", Some(true)),
            ("Close Right", Some(true)),
        ],
        "the app shows every tab command and disables the ones with no target"
    );

    let item_width =
        visual.update(|window, _| window.find_by_label("Close All").bounds().size.width);
    // The menu's 176px floor is inset by up to 16px of horizontal padding.
    assert!(
        item_width >= px(176.) - px(16.),
        "the tab menu keeps its wide floor: {item_width:?}"
    );
}

#[gpui_kit::test]
fn the_pinned_tabs_are_first_and_cannot_be_closed(cx: &mut TestAppContext) {
    let (handle, workspace, _) = open(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    assert_eq!(
        cx.update(|cx| tabs(&workspace, cx)),
        cx.update(|cx| pinned(&workspace, cx))
    );

    assert!(
        !cx.update(|cx| workspace.read(cx).cluster.read(cx).closable(cx)),
        "the cluster is not a document and must not offer a close command"
    );
    assert!(
        !cx.update(|cx| workspace.read(cx).realtime.read(cx).closable(cx)),
        "the charts are not a document and must not offer a close command"
    );
}

#[gpui_kit::test]
fn the_realtime_standard_entry_focuses_the_charts(cx: &mut TestAppContext) {
    let (_, workspace, _seen) = open(cx);

    let mut realtime = node("std_realtime", "Realtime Display");
    realtime.kind = MenuNodeKind::Standard;
    realtime.target = Some("std_realtime".to_owned());

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| workspace.open_node(realtime, cx));
    });

    assert!(
        cx.update(|cx| workspace.read(cx).editors.is_empty()),
        "std_realtime is a pinned tab, not a document"
    );
    assert_eq!(
        cx.update(|cx| tabs(&workspace, cx)),
        cx.update(|cx| pinned(&workspace, cx)),
        "opening std_realtime adds no tab"
    );
}

// `debug_bounds` is only recorded when the renderer is built with debug
// assertions, so a release test build has nothing to assert here.
#[cfg(debug_assertions)]
#[gpui_kit::test]
fn the_tab_strip_draws_one_tab_per_panel(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(CoreService::install_without_core);

    let (_, cx) = cx.add_window_view(|window, cx| {
        let workspace = cx.new(|cx| WorkspaceDock::new(window, cx));
        Host { workspace }
    });

    cx.run_until_parked();

    assert!(
        cx.debug_bounds("oxtuner-tab-0").is_some(),
        "the workspace draws a folder tab strip"
    );
    assert!(
        cx.debug_bounds("oxtuner-tab-1").is_some(),
        "the charts are the second pinned tab"
    );
}

// `debug_bounds` is only recorded when the renderer is built with debug
// assertions, so a release test build has nothing to assert here.
#[cfg(debug_assertions)]
#[gpui_kit::test]
fn a_modified_document_shows_a_dot_instead_of_its_close_button(cx: &mut TestAppContext) {
    let (handle, workspace, _) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });

        // The tab asks the core; a view test can plant the answer.
        CoreService::mark_dirty(cx, "menu:0/0");
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    visual.update(gpui_kit::test::TestWindowExt::render_frame);

    assert!(
        visual.debug_bounds("oxtuner-tab-dirty").is_some(),
        "an unsaved document marks its tab"
    );
}

#[gpui_kit::test]
fn closing_an_unsaved_document_asks_first(cx: &mut TestAppContext) {
    let (handle, workspace, _) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });
        CoreService::mark_dirty(cx, "menu:0/0");
    });

    let panel = cx.update(|cx| PanelId::from(workspace.read(cx).editors[0].panel.entity_id()));
    let proceed = cx
        .update_window(handle, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.confirm_close(panel, window, cx)
            })
        })
        .unwrap();

    assert!(!proceed, "unsaved work must not be dropped unasked");
    assert!(
        cx.update_window(handle, |_, window, cx| window.has_active_dialog(cx))
            .unwrap(),
        "the confirmation is the answer to a close the dock asked for"
    );
    assert_eq!(
        cx.update(|cx| workspace.read(cx).editors.len()),
        1,
        "the document stays open until the dialog is answered"
    );
}

#[gpui_kit::test]
fn closing_a_clean_document_does_not_ask(cx: &mut TestAppContext) {
    let (handle, workspace, _) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });
    });

    let panel = cx.update(|cx| PanelId::from(workspace.read(cx).editors[0].panel.entity_id()));
    let proceed = cx
        .update_window(handle, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.confirm_close(panel, window, cx)
            })
        })
        .unwrap();

    assert!(proceed, "a tab with nothing to lose closes at once");
}

/// Opens one document and arms a close that waits for its save.
fn open_and_arm_save(cx: &mut TestAppContext, workspace: &Entity<WorkspaceDock>) {
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });
    });

    let panel = cx.update(|cx| PanelId::from(workspace.read(cx).editors[0].panel.entity_id()));
    let (saved, failure_serial) = cx.update(|cx| {
        let status = CoreService::status(cx);
        (status.last_save.clone(), status.failure_serial)
    });

    cx.update(|cx| {
        workspace.update(cx, |workspace, _| {
            workspace.pending_closes.push(PendingClose {
                panel,
                saved,
                failure_serial,
            });
        });
    });
}

#[gpui_kit::test]
fn a_successful_save_closes_the_tab_that_asked(cx: &mut TestAppContext) {
    let (_handle, workspace, _) = open(cx);
    open_and_arm_save(cx, &workspace);

    cx.update(CoreService::save_for_test);
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| workspace.read(cx).editors.len()),
        0,
        "a landed save closes the tab that asked for it"
    );
    assert_eq!(
        cx.update(|cx| tabs(&workspace, cx)),
        cx.update(|cx| pinned(&workspace, cx))
    );
}

#[gpui_kit::test]
fn a_failed_save_keeps_the_tab_open(cx: &mut TestAppContext) {
    let (_handle, workspace, _) = open(cx);
    open_and_arm_save(cx, &workspace);

    // A save can fail with more than one code: no project, a read-only
    // tune, or a write that never reached the core. Any new failure keeps
    // the tab rather than leaving the request armed forever.
    cx.update(|cx| CoreService::fail_for_test(cx, FailureCode::NothingToSave));
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| workspace.read(cx).editors.len()),
        1,
        "a refused save leaves its document open to retry"
    );
    assert!(
        cx.update(|cx| workspace.read(cx).pending_closes.is_empty()),
        "the answered request is dropped"
    );
}

// `debug_bounds` is only recorded when the renderer is built with debug
// assertions, so a release test build has nothing to assert here.
#[cfg(debug_assertions)]
#[gpui_kit::test]
fn a_reopened_document_keeps_its_unsaved_mark(cx: &mut TestAppContext) {
    let (handle, workspace, _) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });
        CoreService::mark_dirty(cx, "menu:0/0");
    });

    let panel = cx.update(|cx| workspace.read(cx).editors[0].panel.clone());
    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            let area = workspace.area.clone();
            area.update(cx, |area, cx| area.remove_panel(panel, window, cx));
        });
    })
    .unwrap();

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    visual.update(gpui_kit::test::TestWindowExt::render_frame);

    assert!(
        visual.debug_bounds("oxtuner-tab-dirty").is_some(),
        "reopening a document must restore its unsaved mark"
    );
}

// `debug_bounds` is only recorded when the renderer is built with debug
// assertions, so a release test build has nothing to assert here.
#[cfg(debug_assertions)]
#[gpui_kit::test]
fn a_strip_wider_than_the_window_gets_a_scroll_rail(cx: &mut TestAppContext) {
    let (handle, workspace, _) = open(cx);

    let nodes: Vec<MenuNode> = (0..40)
        .map(|ix| node(&format!("menu:0/{ix}"), &format!("Table Number {ix}")))
        .collect();
    cx.update(|cx| {
        for node in nodes {
            workspace.update(cx, |workspace, cx| workspace.open_node(node, cx));
        }
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    for _ in 0..4 {
        visual.run_until_parked();
        visual.update(gpui_kit::test::TestWindowExt::render_frame);
    }

    assert!(
        visual.debug_bounds("oxtuner-tab-rail").is_some(),
        "a strip wider than the window must show its scroll rail"
    );
}

#[gpui_kit::test]
fn a_document_opens_directly_after_the_pinned_tabs(cx: &mut TestAppContext) {
    let (handle, workspace, _) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let mut expected = cx.update(|cx| pinned(&workspace, cx));
    expected.push(cx.update(|cx| {
        workspace
            .read(cx)
            .editors
            .first()
            .map(|document| PanelId::from(document.panel.entity_id()))
            .expect("the document opened a tab")
    }));

    assert_eq!(cx.update(|cx| tabs(&workspace, cx)), expected);
}

#[gpui_kit::test]
fn documents_keep_the_order_they_were_opened_in(cx: &mut TestAppContext) {
    let (_, workspace, _) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
            workspace.open_node(node("menu:0/1", "Spark Table"), cx);
        });
    });

    let mut expected = cx.update(|cx| pinned(&workspace, cx));
    expected.extend(cx.update(|cx| {
        workspace
            .read(cx)
            .editors
            .iter()
            .map(|document| PanelId::from(document.panel.entity_id()))
            .collect::<Vec<_>>()
    }));

    assert_eq!(cx.update(|cx| tabs(&workspace, cx)), expected);
}

#[gpui_kit::test]
fn closing_a_document_drops_its_editor(cx: &mut TestAppContext) {
    let (handle, workspace, _) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });
    });
    let panel = cx.update(|cx| workspace.read(cx).editors[0].panel.clone());

    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            let area = workspace.area.clone();
            area.update(cx, |area, cx| area.remove_panel(panel, window, cx));
        });
    })
    .unwrap();

    assert_eq!(
        cx.update(|cx| workspace.read(cx).editors.len()),
        0,
        "a closed document must not keep reading the core"
    );
    assert_eq!(
        cx.update(|cx| tabs(&workspace, cx)),
        cx.update(|cx| pinned(&workspace, cx))
    );
}

#[gpui_kit::test]
fn a_split_reports_the_tab_that_was_picked(cx: &mut TestAppContext) {
    let (handle, workspace, seen) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
            workspace.open_node(node("menu:0/1", "Spark Table"), cx);
        });
    });

    // Put the second document in a group of its own, the way a drag to the
    // right edge would. Each group now displays a document at the same
    // time, which is the case the dock cannot report on its own.
    let second = cx
        .update_window(handle, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let second = workspace.editors[1].panel.entity_id();
                let area = workspace.area.clone();
                let pin = PanelId::from(workspace.cluster.entity_id());

                area.update(cx, |area, cx| {
                    let Some(group) = area
                        .layout(DockPlacement::Center)
                        .and_then(|tree| tree.find_panel_node(pin))
                    else {
                        return;
                    };

                    area.move_panel(
                        PanelId::from(second),
                        InsertTarget::Split {
                            node: group,
                            placement: gpui_kit::base::Placement::Right,
                            size: None,
                        },
                        window,
                        cx,
                    );
                });

                second
            })
        })
        .unwrap();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Picking a tab that its group already displays raises nothing in the
    // dock, so the strip reports the pick itself.
    seen.borrow_mut().clear();
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.follow_panel(PanelId::from(second), cx);
        });
    });

    assert_eq!(
        seen.borrow().last().cloned(),
        Some(Some("menu:0/1".to_owned())),
        "a split has a displayed document per group, so the pick decides"
    );
}

#[gpui_kit::test]
fn opening_the_same_node_twice_keeps_one_tab(cx: &mut TestAppContext) {
    let (_, workspace, _) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });
    });

    assert_eq!(cx.update(|cx| workspace.read(cx).editors.len()), 1);
    assert_eq!(cx.update(|cx| tabs(&workspace, cx)).len(), PINNED_TABS + 1);
}

#[gpui_kit::test]
fn a_document_tells_the_window_which_node_is_in_front(cx: &mut TestAppContext) {
    let (handle, workspace, seen) = open(cx);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_node(node("menu:0/0", "VE Table"), cx);
        });
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    // The dock announces activation from a task queued for the end of the
    // frame, so the test has to let that task run.
    cx.run_until_parked();

    assert!(
        seen.borrow()
            .iter()
            .any(|node| node.as_deref() == Some("menu:0/0")),
        "the dock must report the document it raised"
    );
}
