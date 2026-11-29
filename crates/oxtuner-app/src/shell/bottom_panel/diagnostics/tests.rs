use super::filters::{LevelFilter, SUBSYSTEMS, SubsystemFilter, field_matches, subsystem_of};
use super::rows::{ROW_HEIGHT_ONE, ROW_HEIGHT_TWO, row_height_for, subsystem_label, time_label};
use super::*;
use gpui_kit::Point;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity};
use tracing::Level;

#[test]
fn time_labels_keep_the_clock_part() {
    assert_eq!(time_label("2026-11-01T05:20:55.123456Z"), "05:20:55.123");
    assert_eq!(time_label("2026-11-01T13:20:55+08:00"), "13:20:55");
}

#[test]
fn a_filter_can_match_a_whole_field_pair() {
    assert!(field_matches("op", "op-42", "op=op-42"));
    assert!(field_matches("op", "op-42", "op"));
    assert!(!field_matches("op", "op-42", "op=op-7"));
}

#[test]
fn row_heights_follow_wrapped_content() {
    let viewport = px(775.);
    let long = "x".repeat(200);

    assert_eq!(
        row_height_for("short", "core", "main", viewport),
        ROW_HEIGHT_ONE
    );
    assert_eq!(
        row_height_for(&long, "core", "main", viewport),
        ROW_HEIGHT_TWO
    );
    assert_eq!(
        row_height_for("short", "app · state · session", "main", viewport),
        ROW_HEIGHT_TWO
    );
}

#[test]
fn a_level_filter_keeps_the_more_severe_records() {
    let info = LevelFilter::AtMost(Level::INFO);

    assert!(info.allows(Level::ERROR));
    assert!(info.allows(Level::WARN));
    assert!(info.allows(Level::INFO));
    assert!(!info.allows(Level::DEBUG));
    assert!(!info.allows(Level::TRACE));
    assert!(LevelFilter::All.allows(Level::TRACE));
}

#[test]
fn subsystem_mapping_separates_workspace_crates_from_dependencies() {
    assert_eq!(subsystem_of("oxtuner_core::service"), "core");
    assert_eq!(subsystem_of("oxtuner_app::platform::logging"), "app");
    assert_eq!(subsystem_of("oxtuner_log::init"), "log");
    assert_eq!(subsystem_of("oxtuner_unknown::thing"), "other");
    assert_eq!(subsystem_of("serial2::port"), "deps");
}

#[test]
fn subsystem_labels_strip_the_workspace_prefix() {
    assert_eq!(subsystem_label("oxtuner_core::service"), "core · service");
    assert_eq!(subsystem_label("serial2::port"), "serial2 · port");
}

#[test]
fn a_subsystem_pick_matches_only_its_own_crate() {
    let core = SubsystemFilter::from_index(1);
    let deps = SubsystemFilter::from_index(SUBSYSTEMS.len());

    assert!(core.matches("oxtuner_core::service"));
    assert!(!core.matches("oxtuner_app::core"));
    assert!(deps.matches("serial2::port"));
    assert!(!deps.matches("oxtuner_core::service"));
}

struct Host {
    view: Entity<DiagnosticsView>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.view.clone())
    }
}

fn open(
    cx: &mut gpui_kit::TestAppContext,
) -> (
    gpui_kit::AnyWindowHandle,
    Entity<Host>,
    Entity<DiagnosticsView>,
) {
    use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};

    cx.update(gpui_kit::init);

    cx.update(|cx| {
        let (handle, host) = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(900.), px(600.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| {
                let view = cx.new(|cx| DiagnosticsView::new(window, cx));
                cx.new(|_| Host { view })
            },
        )
        .expect("open test window");

        let view = host.read(cx).view.clone();
        (handle, host, view)
    })
}

/// The tab has to build from a real window: the text filter and both
/// pickers are stateful components. Without a logging handle it falls back
/// to the unavailable state rather than failing to render.
#[gpui_kit::test]
fn the_view_renders_without_logging(cx: &mut gpui_kit::TestAppContext) {
    let (handle, _host, _view) = open(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .expect("render the diagnostics tab");
}

/// A wheel event must move the virtual list, not just repaint it.
#[gpui_kit::test]
fn the_view_renders_and_scrolls_records_from_the_ring(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::InputEvent as _;
    use gpui_kit::{ScrollDelta, point};
    use oxtuner_log::{FilePolicy, LogConfig};

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or_default(|elapsed| elapsed.as_nanos());
    let directory = std::env::temp_dir().join(format!(
        "oxtuner-diagnostics-scroll-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("create the log directory");

    let handle = oxtuner_log::init(&LogConfig::new(&directory).with_file(FilePolicy::Off))
        .expect("install logging");
    cx.update(|cx| crate::platform::logging::install(cx, handle));

    for index in 0..100 {
        tracing::info!(
            target: "oxtuner_core",
            "record {index}"
        );
    }

    let (window, _host, view) = open(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| view.set_active(true, cx));
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .expect("render the populated diagnostics tab");

    let count = view.read_with(cx, |view, _| view.records.len());
    assert!(count >= 100, "expected at least 100 records, got {count}");

    let (offset, max) = view.read_with(cx, |view, _| {
        let handle = view.scroll.base_handle();
        (handle.offset().y, handle.max_offset().y)
    });
    assert_eq!(
        offset, -max,
        "follow must start pinned to the newest record"
    );

    tracing::info!(target: "oxtuner_core", "record after follow");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .expect("render the new record");
    let (offset, max) = view.read_with(cx, |view, _| {
        let handle = view.scroll.base_handle();
        (handle.offset().y, handle.max_offset().y)
    });
    assert_eq!(
        offset, -max,
        "follow must stay pinned while the diagnostics tab stays open"
    );

    let (before, position) = view.read_with(cx, |view, _| {
        let handle = view.scroll.base_handle();
        (handle.offset().y, handle.bounds().center())
    });
    cx.update_window(window, |_, window, cx| {
        window.dispatch_event(
            gpui_kit::ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), px(120.))),
                modifiers: window.modifiers(),
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    })
    .expect("scroll the diagnostics list");
    let (after, follow) = view.read_with(cx, |view, _| {
        (view.scroll.base_handle().offset().y, view.follow)
    });

    assert!(
        after > before,
        "the wheel must move the list up: {before} -> {after}"
    );
    assert!(!follow, "a manual scroll away must turn Follow off");

    let _ = std::fs::remove_dir_all(&directory);
}
