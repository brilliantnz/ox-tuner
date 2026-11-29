use super::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Point, Render,
    Styled as _, TestAppContext, Window, WindowBounds, WindowOptions, div, px, size,
};
use oxtuner_core::{DialogFieldTone, GateState};

fn row(kind: DialogFieldKind, value: Option<f64>, options: usize) -> DialogField {
    DialogField {
        label: String::new(),
        variable: String::new(),
        value,
        text: None,
        units: String::new(),
        digits: 0,
        changed: false,
        display_only: false,
        writable: true,
        kind,
        section: String::new(),
        tone: DialogFieldTone::Normal,
        options: vec![
            oxtuner_core::DialogSelectOption {
                value: 0,
                label: String::new(),
            };
            options
        ]
        .into(),
        visibility_expression: None,
        enable_expression: None,
        gates: GateState::open(),
        help: None,
        minimum: None,
        maximum: None,
        index: None,
        hex: false,
        flip: false,
        power_cycle: false,
    }
}

#[test]
fn definition_labels_choose_a_select_and_raw_values_choose_an_input() {
    let mut labelled = row(DialogFieldKind::Select, Some(2.0), 0);
    labelled.options = vec![oxtuner_core::DialogSelectOption {
        value: 2,
        label: "On".to_owned(),
    }]
    .into();

    assert_eq!(widget_kind(&labelled), Some(WidgetKind::Select));
    assert_eq!(
        widget_kind(&row(DialogFieldKind::Value, Some(2.0), 0)),
        Some(WidgetKind::Number)
    );
    assert_eq!(
        widget_kind(&row(DialogFieldKind::Value, None, 0)),
        Some(WidgetKind::Text)
    );
    assert_eq!(
        widget_kind(&row(DialogFieldKind::Toggle, Some(1.0), 0)),
        None
    );
    assert_eq!(widget_kind(&row(DialogFieldKind::Note, None, 0)), None);
    assert_eq!(
        widget_kind(&row(DialogFieldKind::Select, Some(2.0), 3)),
        Some(WidgetKind::Number),
        "an option list without labels is shown as the raw number"
    );
}

fn command(known: bool, enabled: bool, flags: &[&str]) -> DialogAction {
    DialogAction {
        label: "Reboot".to_owned(),
        command: "cmdReboot".to_owned(),
        visibility_expression: None,
        enable_expression: None,
        gates: GateState {
            visible: true,
            enabled,
            unresolved: false,
        },
        known,
        flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
    }
}

#[test]
fn a_command_button_names_why_it_cannot_run() {
    assert!(
        command_block_reason(&command(false, true, &[]), true, true, true)
            .is_some_and(|reason| reason.contains("does not declare"))
    );
    assert!(
        command_block_reason(&command(true, false, &[]), true, true, true)
            .is_some_and(|reason| reason.contains("disabled"))
    );
    assert!(
        command_block_reason(&command(true, true, &[]), false, true, true)
            .is_some_and(|reason| reason.contains("Read-only"))
    );
    assert!(
        command_block_reason(&command(true, true, &[]), true, false, true)
            .is_some_and(|reason| reason.contains("Connect"))
    );
    assert!(
        command_block_reason(&command(true, true, &[]), true, true, false)
            .is_some_and(|reason| reason.contains("Enable writes"))
    );
    assert_eq!(
        command_block_reason(&command(true, true, &[]), true, true, true),
        None
    );
}

#[test]
fn a_message_flag_carries_the_text_after_it() {
    let row = command(true, true, &["showMessageOnClick", "Controller restarted"]);

    assert_eq!(
        controller_message_from_flags(&row).as_deref(),
        Some("Controller restarted")
    );
    assert_eq!(
        controller_message_from_flags(&command(true, true, &[])),
        None
    );
    assert_eq!(
        controller_message_from_flags(&command(true, true, &["closeDialogOnClick"])),
        None
    );
}

#[test]
fn hex_rows_display_and_parse_their_value() {
    let mut row = row(DialogFieldKind::Value, Some(31.0), 0);
    row.hex = true;
    assert_eq!(
        super::constant::value_text(&row, Some(31.0)).as_ref(),
        "0x1F"
    );
    assert_eq!(edited_value_with_hex(0.0, "0x1F", true), Some(31.0));
    assert_eq!(edited_value_with_hex(10.0, "+2", true), Some(12.0));
}

#[test]
fn a_typed_value_stays_inside_the_definition_range() {
    assert_eq!(clamp(30.0, Some(0.0), Some(25.5)), 25.5);
    assert_eq!(clamp(-1.0, Some(0.0), None), 0.0);
    assert_eq!(clamp(12.3, None, None), 12.3);
}

#[test]
fn a_typed_edit_applies_its_operation() {
    assert_eq!(edited_value(10.0, "12"), Some(12.0));
    assert_eq!(edited_value(10.0, "+2"), Some(12.0));
    assert_eq!(edited_value(10.0, "*3"), Some(30.0));
    assert_eq!(edited_value(10.0, "/4"), Some(2.5));
    assert_eq!(edited_value(10.0, ""), None);
    assert_eq!(edited_value(10.0, "nope"), None);
    assert_eq!(
        edited_value(10.0, "/0"),
        None,
        "division by zero is refused"
    );

    let percent = edited_value(10.0, "+10%").expect("a percentage is an edit");
    assert!((percent - 11.0).abs() < 1e-9);
}

#[test]
fn a_flipped_switch_stores_its_inverse() {
    // A flipped row shows checked on raw zero and stores zero on checked.
    assert_eq!(switch_raw_value(true, true), 0.0);
    assert_eq!(switch_raw_value(true, false), 1.0);
    assert_eq!(switch_raw_value(false, true), 1.0);
    assert_eq!(switch_raw_value(false, false), 0.0);
}

#[test]
fn panels_keep_document_order_and_split_repeated_titles() {
    let mut first = row(DialogFieldKind::Value, Some(1.0), 0);
    first.section = "Alpha".to_owned();
    let mut note = row(DialogFieldKind::Note, None, 0);
    note.section = "Alpha".to_owned();
    let mut second = row(DialogFieldKind::Value, Some(2.0), 0);
    second.section = "Beta".to_owned();
    let mut hidden = row(DialogFieldKind::Value, Some(3.0), 0);
    hidden.section = "Alpha".to_owned();
    hidden.gates.visible = false;
    let mut third = row(DialogFieldKind::Value, Some(4.0), 0);
    third.section = "Alpha".to_owned();

    let groups = sections("Title", &[first, note, second, hidden, third]);

    assert_eq!(groups.len(), 3, "a repeated title starts a new card");
    assert_eq!(groups[0].title, "Alpha");
    assert_eq!(groups[0].items, vec![0, 1]);
    assert_eq!(groups[1].title, "Beta");
    assert_eq!(groups[2].title, "Alpha");
    assert_eq!(groups[2].items, vec![4], "the hidden row is left out");
}

#[test]
fn rows_at_the_dialog_top_take_the_dialog_title() {
    let mut top = row(DialogFieldKind::Value, Some(1.0), 0);
    top.section = String::new();

    let groups = sections("Engine Constants", &[top]);

    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].title, "Engine Constants");
    assert_eq!(groups[0].items, vec![0]);
}

#[gpui_kit::test]
fn the_embed_gate_comes_from_the_open_dialog(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        CoreService::install_without_core(cx);

        let mut dialog = summary();
        dialog.tables.push(oxtuner_core::DialogEmbed {
            id: "veTable1Tbl".to_owned(),
            section: String::new(),
            visibility_expression: Some("useVVT".to_owned()),
            enable_expression: None,
            gates: GateState {
                visible: false,
                enabled: true,
                unresolved: false,
            },
        });
        CoreService::show_dialog(cx, dialog);
    });

    let editor = cx.update(|cx| cx.new(DialogEditor::new));
    cx.update(|cx| {
        editor.update(cx, |editor, cx| {
            editor.show(
                SharedString::from("Engine Constants"),
                Some("engine_constants"),
                cx,
            );
        });
    });

    let gates = cx
        .update(|cx| editor.read(cx).embed_state("vetable1tbl"))
        .expect("the embed is found by id, case-insensitively");
    assert!(!gates.visible, "the hidden panel withdraws its grid");
    assert!(
        cx.update(|cx| editor.read(cx).embed_state("other"))
            .is_none(),
        "an embed the dialog does not carry keeps the grid available"
    );
}

#[gpui_kit::test]
fn a_rejected_edit_drops_the_optimistic_value(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        CoreService::install_without_core(cx);
        CoreService::show_dialog(cx, summary());
    });

    let editor = cx.update(|cx| cx.new(DialogEditor::new));
    cx.update(|cx| {
        editor.update(cx, |editor, cx| {
            editor.show(
                SharedString::from("Engine Constants"),
                Some("engine_constants"),
                cx,
            );
            editor.pending.insert("reqFuel".to_owned(), 99.0);
        });
    });

    cx.update(|cx| CoreService::fail_for_test(cx, FailureCode::DialogEditRejected));
    cx.run_until_parked();

    assert!(
        cx.update(|cx| editor.read(cx).pending.is_empty()),
        "a refused edit must not stay optimistic"
    );
    assert!(
        cx.update(|cx| editor.read(cx).force_sync),
        "the next frame redraws the stored value"
    );

    // A later status change still carries the same rejection. It must not
    // overwrite a keystroke the user made after that rejection.
    cx.update(|cx| {
        editor.update(cx, |editor, _| {
            editor.force_sync = false;
            editor.pending.insert("reqFuel".to_owned(), 42.0);
        });
    });
    cx.update(|cx| CoreService::show_dialog(cx, summary()));
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| editor.read(cx).pending.get("reqFuel").copied()),
        Some(42.0),
        "a stale rejection must not clear a newer edit"
    );
    assert!(
        !cx.update(|cx| editor.read(cx).force_sync),
        "a stale rejection must not force another sync"
    );
}

#[gpui_kit::test]
fn a_changed_power_cycle_setting_raises_a_notification(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        CoreService::install_without_core(cx);
        notifications::init(cx);
    });

    let dialog = power_summary();
    cx.update(|cx| CoreService::show_dialog(cx, dialog));

    let editor = cx.update(|cx| cx.new(DialogEditor::new));
    cx.update(|cx| {
        editor.update(cx, |editor, cx| {
            editor.show(
                SharedString::from("Engine Constants"),
                Some("engine_constants"),
                cx,
            );
        });
    });
    cx.run_until_parked();

    cx.update(|cx| CoreService::show_dialog(cx, power_summary()));
    cx.run_until_parked();

    let records = cx.update(|cx| notifications::records(cx));

    assert_eq!(records.len(), 1, "the dialog raises one notice");
    assert_eq!(records[0].severity(), NotificationSeverity::Warning);
    assert_eq!(records[0].title(), "Power cycle");
    assert_eq!(records[0].count(), 1, "a repeated status does not stack");
}

// `debug_bounds` is only recorded when the renderer is built with debug
// assertions, so a release test build has nothing to assert here.
#[cfg(debug_assertions)]
#[gpui_kit::test]
fn a_dialog_renders_a_card_for_each_panel(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        CoreService::install_without_core(cx);
        CoreService::show_dialog(cx, summary());
    });

    let (handle, _) = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(1200.), px(800.)),
                ))),
                ..Default::default()
            },
            cx,
            |_window, cx| {
                let editor = cx.new(|cx| {
                    let mut editor = DialogEditor::new(cx);
                    editor.show(
                        SharedString::from("Engine Constants"),
                        Some("engine_constants"),
                        cx,
                    );
                    editor
                });

                cx.new(|_| Host { editor })
            },
        )
        .expect("open test window")
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .expect("render the dialog frame");
    cx.run_until_parked();

    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    visual.update(gpui_kit::test::TestWindowExt::render_frame);

    assert!(
        visual.debug_bounds("constant-board").is_some(),
        "the constants board scrolls the cards"
    );
    assert!(
        visual.debug_bounds("constant-row-0").is_some(),
        "the numeric row draws"
    );
    assert!(
        visual.debug_bounds("constant-row-1").is_none(),
        "the note draws as an alert, not as a row"
    );
    assert!(
        visual.debug_bounds("constant-row-2").is_some(),
        "the select row draws"
    );
    assert!(
        visual.debug_bounds("constant-row-3").is_some(),
        "the second panel's switch row draws"
    );
}

struct Host {
    editor: Entity<DialogEditor>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.editor.clone())
    }
}

fn option(value: u32, label: &str) -> oxtuner_core::DialogSelectOption {
    oxtuner_core::DialogSelectOption {
        value,
        label: label.to_owned(),
    }
}

fn summary() -> DialogView {
    let mut fuel = row(DialogFieldKind::Value, Some(12.3), 0);
    fuel.label = "Required fuel".to_owned();
    fuel.variable = "reqFuel".to_owned();
    fuel.units = "ms".to_owned();
    fuel.digits = 1;
    fuel.section = "Injection".to_owned();
    fuel.minimum = Some(0.0);
    fuel.maximum = Some(25.5);
    fuel.help = Some("Fuel delivered per cycle.".to_owned());

    let mut note = row(DialogFieldKind::Note, None, 0);
    note.label = "Outputs will not work if the wrong board is selected.".to_owned();
    note.text = Some(note.label.clone());
    note.tone = DialogFieldTone::Danger;
    note.section = "Injection".to_owned();

    let mut mode = row(DialogFieldKind::Select, Some(1.0), 0);
    mode.label = "Injection mode".to_owned();
    mode.variable = "injMode".to_owned();
    mode.section = "Injection".to_owned();
    mode.options = vec![
        option(0, "Off"),
        option(1, "Sequential"),
        option(2, "Batch"),
    ]
    .into();

    let mut sensor = row(DialogFieldKind::Toggle, Some(1.0), 0);
    sensor.label = "Flex fuel sensor".to_owned();
    sensor.variable = "flexEnabled".to_owned();
    sensor.section = "Flex fuel".to_owned();

    DialogView {
        id: "engine_constants".to_owned(),
        title: "Engine Constants".to_owned(),
        layout: None,
        fields: vec![fuel, note, mode, sensor],
        changed: 0,
        writable: true,
        unavailable: Vec::new(),
        topic_help: None,
        help_links: Vec::new(),
        presets: Vec::new(),
        actions: Vec::new(),
        widgets: Vec::new(),
        tables: Vec::new(),
        curves: Vec::new(),
        unmodeled: Vec::new(),
    }
}

fn power_summary() -> DialogView {
    let mut dialog = summary();
    dialog.fields[0].power_cycle = true;
    dialog.fields[0].changed = true;
    dialog
}
