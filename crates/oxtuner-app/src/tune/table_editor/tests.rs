use gpui_kit::TestAppContext;
use oxtuner_core::{AxisView, CellState, TableView};

use super::*;

fn summary() -> TableView {
    TableView {
        id: "veTableTbl".to_owned(),
        name: "veTable".to_owned(),
        title: "VE Table".to_owned(),
        cols: 2,
        rows: 2,
        digits: 0,
        units: "%".to_owned(),
        cells: vec![10.0, 20.0, 30.0, 40.0],
        states: vec![CellState::Unknown; 4],
        changed: vec![false; 4],
        x_axis: AxisView {
            name: "rpmBins".to_owned(),
            label: "RPM".to_owned(),
            units: "rpm".to_owned(),
            channel: None,
            digits: 0,
            minimum: Some(0.0),
            maximum: Some(10_000.0),
            power_cycle: false,
            values: vec![1000.0, 2000.0],
        },
        y_axis: AxisView {
            name: "mapBins".to_owned(),
            label: "MAP".to_owned(),
            units: "kPa".to_owned(),
            channel: None,
            digits: 0,
            minimum: Some(0.0),
            maximum: Some(255.0),
            power_cycle: false,
            values: vec![50.0, 100.0],
        },
        minimum: 10.0,
        maximum: 40.0,
        cell_minimum: Some(0.0),
        cell_maximum: Some(255.0),
        writable: true,
        power_cycle: false,
        curve: None,
    }
}

#[gpui_kit::test]
fn a_disabled_embed_keeps_the_grid_readable_and_closes_its_writes(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        CoreService::install_without_core(cx);
        CoreService::show_table(cx, summary());
    });

    let editor = cx.update(|cx| cx.new(TableEditor::new));
    cx.update(|cx| {
        editor.update(cx, |editor, cx| {
            editor.show(SharedString::from("VE Table"), Some("veTableTbl"), cx);
        });
    });
    assert!(
        cx.update(|cx| editor.read(cx).table.read(cx).model().is_writable()),
        "an ungated embed starts writable"
    );

    cx.update(|cx| {
        editor.update(cx, |editor, cx| editor.set_embed_enabled(false, cx));
    });

    let (writable, cells) = cx.update(|cx| {
        let editor = editor.read(cx);
        let model = editor.table.read(cx).model();

        (
            model.is_writable(),
            model.table().map(|table| table.cells.clone()),
        )
    });
    assert!(
        !writable,
        "a disabled panel leaves the grid readable but not writable"
    );
    assert_eq!(
        cells,
        Some(vec![10.0, 20.0, 30.0, 40.0]),
        "the values stay on screen"
    );

    cx.update(|cx| {
        editor.update(cx, |editor, cx| editor.set_embed_enabled(true, cx));
    });
    assert!(
        cx.update(|cx| editor.read(cx).table.read(cx).model().is_writable()),
        "enabling the panel restores the write path"
    );
}

#[gpui_kit::test]
fn a_new_definition_drops_the_previous_grid(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        CoreService::install_without_core(cx);
        CoreService::show_table(cx, summary());
    });

    let editor = cx.update(|cx| cx.new(TableEditor::new));
    cx.update(|cx| {
        editor.update(cx, |editor, cx| {
            editor.show(SharedString::from("VE Table"), Some("veTableTbl"), cx);
        });
    });

    assert_eq!(
        cx.update(|cx| {
            editor
                .read(cx)
                .table
                .read(cx)
                .model()
                .table()
                .map(|table| table.cells.clone())
        }),
        Some(vec![10.0, 20.0, 30.0, 40.0]),
        "the grid starts on the snapshot it was opened with"
    );

    cx.update(CoreService::next_definition);
    cx.run_until_parked();

    assert!(
        cx.update(|cx| editor.read(cx).table.read(cx).model().table().is_none()),
        "another definition must not leave the previous tune on screen"
    );
}
