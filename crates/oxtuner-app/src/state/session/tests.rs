use serde_json::json;

use super::*;

#[test]
fn forget_sent_layout_clears_the_record() {
    SENT_LAYOUT.with(|last| {
        *last.borrow_mut() = Some((PathBuf::from("/project"), ProjectLayout::default()));
    });

    forget_sent_layout();

    assert!(
        SENT_LAYOUT.with(|last| last.borrow().is_none()),
        "a layout the core did not store is offered again"
    );
}

#[test]
fn state_round_trips_through_json() {
    let data = AppStateData {
        schema_version: STATE_SCHEMA_VERSION,
        window: WindowState {
            bounds: Some(WindowRect {
                x: 80.,
                y: 60.,
                width: 1280.,
                height: 800.,
            }),
            maximized: false,
        },
        layout: LayoutState {
            primary_sidebar_width: 300.,
            secondary_sidebar_width: 320.,
            bottom_panel_height: 220.,
            primary_sidebar_visible: true,
            secondary_sidebar_visible: false,
            bottom_panel_visible: false,
            table_low_at_top: true,
        },
        last_project: Some(PathBuf::from("/projects/roadster")),
    };

    let encoded = serde_json::to_string(&data).expect("serialize");
    let decoded: AppStateData = serde_json::from_str(&encoded).expect("deserialize");

    // The table orientation is per project, so it is the one field the
    // global file does not carry.
    assert!(
        !encoded.contains("table_low_at_top"),
        "the table orientation is not global: {encoded}"
    );
    assert!(!decoded.layout.table_low_at_top);
    assert_eq!(
        AppStateData {
            layout: LayoutState {
                table_low_at_top: false,
                ..data.layout
            },
            ..data
        },
        decoded
    );
}

#[test]
fn the_state_file_names_the_layout_panels() {
    let encoded = serde_json::to_string(&LayoutState::default()).expect("serialize");

    for key in [
        "\"primary_sidebar_width\"",
        "\"secondary_sidebar_width\"",
        "\"bottom_panel_height\"",
        "\"primary_sidebar_visible\"",
        "\"secondary_sidebar_visible\"",
        "\"bottom_panel_visible\"",
    ] {
        assert!(encoded.contains(key), "{key} is written: {encoded}");
    }
    for key in [
        "\"primary_width\"",
        "\"secondary_width\"",
        "\"bottom_height\"",
        "\"primary_visible\"",
        "\"secondary_visible\"",
        "\"bottom_visible\"",
        "\"table_low_at_top\"",
    ] {
        assert!(
            !encoded.contains(key),
            "{key} must not be written: {encoded}"
        );
    }
}

#[test]
fn a_file_without_a_schema_version_is_migrated() {
    let value = json!({
        "window": { "maximized": true },
        "last_project": "/projects/roadster"
    });

    let data = AppStateData::from_json_value(value).expect("migrate");

    assert_eq!(data.schema_version, STATE_SCHEMA_VERSION);
    assert!(data.window.maximized);
    assert_eq!(data.last_project, Some(PathBuf::from("/projects/roadster")));
    assert_eq!(
        data.layout.primary_sidebar_width,
        ProjectLayout::DEFAULT_PRIMARY_SIDEBAR_WIDTH
    );
    assert_eq!(
        data.layout.secondary_sidebar_width,
        ProjectLayout::DEFAULT_SECONDARY_SIDEBAR_WIDTH
    );
    // Panels are open by default; a file that predates them must not open a
    // window with everything hidden.
    assert!(data.layout.primary_sidebar_visible);
    assert!(data.layout.secondary_sidebar_visible);
    assert!(data.layout.bottom_panel_visible);
    assert!(
        !data.layout.table_low_at_top,
        "the chart orientation is the default for files that predate the toggle"
    );
}

#[test]
fn a_newer_schema_is_rejected() {
    let value = json!({ "schema_version": STATE_SCHEMA_VERSION + 1 });
    assert!(AppStateData::from_json_value(value).is_err());
}

#[test]
fn layout_sizes_are_clamped_on_read() {
    let layout = LayoutState {
        primary_sidebar_width: 5.,
        secondary_sidebar_width: 10_000.,
        bottom_panel_height: 50.,
        ..LayoutState::default()
    };

    assert_eq!(
        layout.primary_sidebar(),
        px(PRIMARY_SIDEBAR_WIDTH_RANGE.start)
    );
    assert_eq!(
        layout.secondary_sidebar(),
        px(SECONDARY_SIDEBAR_WIDTH_RANGE.end)
    );
    assert_eq!(layout.bottom_panel(), px(BOTTOM_PANEL_HEIGHT_RANGE.start));
}

/// Dragging a layout handle is the one path that panicked in the field, so
/// the mapping from reported sizes to state is covered directly.
#[test]
fn dragging_the_primary_handle_records_the_navigation_width() {
    let mut layout = LayoutState::default();

    layout.apply_primary_sidebar(&[px(260.), px(800.)]);

    assert_eq!(layout.primary_sidebar_width, 260.);
    // The editor absorbs the rest; it is never stored.
    assert_eq!(
        layout.bottom_panel_height,
        ProjectLayout::DEFAULT_BOTTOM_PANEL_HEIGHT
    );
}

#[test]
fn dragging_the_secondary_handle_records_the_inspector_width() {
    let mut layout = LayoutState::default();

    layout.apply_secondary_sidebar(&[px(900.), px(320.)]);

    assert_eq!(layout.secondary_sidebar_width, 320.);
    assert_eq!(
        layout.primary_sidebar_width,
        ProjectLayout::DEFAULT_PRIMARY_SIDEBAR_WIDTH
    );
}

#[test]
fn size_mapping_tolerates_an_empty_or_short_list() {
    let mut layout = LayoutState::default();
    layout.apply_primary_sidebar(&[]);
    layout.apply_secondary_sidebar(&[px(900.)]);
    layout.apply_bottom_panel(&[px(600.)]);
    assert_eq!(layout, LayoutState::default());
}

#[test]
fn dragging_the_bottom_handle_records_the_panel_height() {
    let mut layout = LayoutState::default();

    layout.apply_bottom_panel(&[px(600.), px(240.)]);
    assert_eq!(layout.bottom_panel_height, 240.);
}

/// The reference window helper cannot be built without a platform, so the
/// stored shape is what these tests pin: flags survive a round trip, and a
/// maximize flag is never inferred from a rectangle.
#[test]
fn a_maximized_window_keeps_its_restore_rectangle() {
    let mut data = AppStateData::default();
    data.window.maximized = true;
    data.window.bounds = Some(WindowRect {
        x: 120.,
        y: 80.,
        width: 1100.,
        height: 760.,
    });

    let encoded = serde_json::to_string(&data).expect("serialize");
    let decoded: AppStateData = serde_json::from_str(&encoded).expect("deserialize");

    assert!(decoded.window.maximized);
    assert_eq!(
        decoded.window.bounds.map(|rect| rect.width),
        Some(1100.),
        "the windowed size is what un-maximizing returns to"
    );
}

#[test]
fn a_saved_rectangle_round_trips_through_bounds() {
    let rect = WindowRect {
        x: 120.,
        y: 80.,
        width: 1440.,
        height: 900.,
    };

    assert_eq!(WindowRect::from_bounds(&rect.to_bounds()), rect);
}

/// The first frame is created at the default bounds and the platform's
/// minimum size is applied at the same time. They must request the same
/// rectangle, or the window visibly grows on the first frame and the
/// restored geometry disagrees with what the user sees.
#[gpui_kit::test]
fn the_default_window_is_the_minimum_size_the_platform_keeps(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);

    cx.update(|cx| {
        cx.set_global(AppState::with(AppStateData::default()));

        let bounds = WindowState::default().windowed_bounds(cx);
        let minimum = crate::app::window::options(cx)
            .window_min_size
            .expect("the main window declares a minimum size");

        // The literal pins the designed size; the equality below is what
        // keeps the two code paths from drifting apart.
        assert_eq!(minimum, size(px(1600.), px(980.)));
        assert_eq!(
            bounds.size, minimum,
            "the first frame must already be the size the platform keeps"
        );
    });
}

/// The stored rectangle is restored untouched — never shrunk to the screen.
/// Resizing it would change the window size the platform compares against
/// when it answers "is this window maximized", which is what decides whether
/// a session reopens maximized.
#[test]
fn a_screen_sized_rectangle_keeps_its_size() {
    let rect = WindowRect {
        x: 0.,
        y: 39.,
        width: 1793.,
        height: 1123.,
    };

    let restored = rect.to_bounds();

    assert_eq!(restored.size.width, px(1793.));
    assert_eq!(restored.size.height, px(1123.));
    assert_eq!(restored.origin, point(px(0.), px(39.)));
}

/// A windowed rectangle the size of the display is a maximize artifact, and
/// storing it is what made a maximized session reopen smaller: creating the
/// window at that size and then zooming produces a *smaller* frame instead of
/// a larger one.
///
/// Measured on an 1800×1130 usable area (macOS 27, 3024×1964 @2x):
/// `zoom:` fills to 1800×1130, and zooming a window that already fills it
/// gives 1780×1110 — the "standard frame", 20 pt in from the trailing edges.
/// Both are maximize-shaped; a 1700×1000 window is not.
#[test]
fn a_maximize_shaped_rectangle_is_never_stored() {
    let display = Bounds::new(point(px(0.), px(39.)), size(px(1800.), px(1130.)));

    // The rounding a zoomed frame can carry still counts.
    assert!(fills_display(
        &display,
        &Bounds::new(point(px(1.), px(39.)), size(px(1799.), px(1130.)))
    ));
    assert!(fills_display(&display, &display));

    // A frame recorded while the Dock was hidden is taller than the usable
    // area now; it is still maximize-shaped.
    assert!(fills_display(
        &display,
        &Bounds::new(point(px(0.), px(39.)), size(px(1800.), px(1169.)))
    ));

    // AppKit's "standard frame", the one seen in `state.json` and reported as
    // "it comes back smaller every time".
    assert!(fills_display(
        &display,
        &Bounds::new(point(px(0.), px(39.)), size(px(1780.), px(1110.)))
    ));

    // A genuinely windowed rectangle is kept, even a large one.
    assert!(!fills_display(
        &display,
        &Bounds::new(point(px(300.), px(200.)), size(px(1200.), px(800.)))
    ));
    assert!(!fills_display(
        &display,
        &Bounds::new(point(px(50.), px(60.)), size(px(1700.), px(1000.)))
    ));
}

/// A display too small to hold the designed window has no windowed frame
/// that is not display-sized. Reading such a frame as a maximize artifact
/// would mark a small laptop's session maximized and zoom on every launch.
#[test]
fn a_display_smaller_than_the_minimum_never_reads_as_maximized() {
    let designed = Bounds::new(
        point(px(0.), px(0.)),
        size(px(MAIN_WINDOW_MIN_WIDTH), px(MAIN_WINDOW_MIN_HEIGHT)),
    );

    let roomy = Bounds::new(point(px(0.), px(39.)), size(px(1920.), px(1080.)));
    let zoomed = Bounds::new(point(px(0.), px(39.)), size(px(1920.), px(1080.)));
    assert!(maximize_shaped(&roomy, &zoomed, &designed));

    let cramped = Bounds::new(point(px(0.), px(39.)), size(px(1366.), px(768.)));
    assert!(
        fills_display(&cramped, &designed),
        "the fixture must be smaller than the designed window"
    );
    assert!(!maximize_shaped(&cramped, &designed, &designed));
}

/// Detecting a maximize is a different question from storing one: only the
/// exact zoom frame counts, or an oversized window would read as maximized.
///
/// macOS-only, like the helper it covers: Windows and Linux take the answer
/// from the platform, so there is no zoom frame to recognise there.
#[cfg(target_os = "macos")]
#[test]
fn only_the_exact_zoom_frame_reads_as_maximized() {
    let display = Bounds::new(point(px(0.), px(39.)), size(px(1800.), px(1130.)));

    assert!(is_zoom_frame(&display, &display));
    assert!(is_zoom_frame(
        &display,
        &Bounds::new(point(px(1.), px(39.)), size(px(1799.), px(1130.)))
    ));

    assert!(!is_zoom_frame(
        &display,
        &Bounds::new(point(px(0.), px(39.)), size(px(1800.), px(1169.)))
    ));
    assert!(!is_zoom_frame(
        &display,
        &Bounds::new(point(px(300.), px(200.)), size(px(1200.), px(800.)))
    ));
}

#[test]
fn the_global_keeps_the_document_it_was_given() {
    let data = AppStateData::default();
    let global = AppState::with(data.clone());

    assert_eq!(global.session_document(), &data);
}

#[test]
fn a_layout_round_trips_through_the_project_state() {
    let layout = LayoutState {
        primary_sidebar_width: 300.,
        secondary_sidebar_width: 260.,
        bottom_panel_height: 240.,
        primary_sidebar_visible: false,
        secondary_sidebar_visible: true,
        bottom_panel_visible: true,
        table_low_at_top: true,
    };

    let mut restored = LayoutState::default();
    restored.apply_project_layout(&layout.to_project_layout());

    assert_eq!(restored, layout);
}
