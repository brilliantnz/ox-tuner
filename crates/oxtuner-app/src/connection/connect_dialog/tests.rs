use super::*;

fn ports() -> Vec<PortView> {
    vec![
        PortView {
            name: "/dev/cu.first".to_owned(),
            label: "first".to_owned(),
            vid: Some(0x2341),
            pid: Some(0x0042),
            serial: Some("A".to_owned()),
        },
        PortView {
            name: "/dev/cu.second".to_owned(),
            label: "second".to_owned(),
            vid: Some(0x1A86),
            pid: Some(0x7523),
            serial: None,
        },
    ]
}

fn serial_model(selected: Option<&str>) -> ConnectionChoices {
    ConnectionChoices {
        mode: Mode::Serial,
        selected_port: selected.map(str::to_owned),
    }
}

#[test]
fn a_remembered_port_is_kept_when_the_scan_still_lists_it() {
    let choice = serial_model(Some("/dev/cu.second"))
        .port_choice(&ports(), 115_200)
        .expect("a port");

    assert!(matches!(
        choice,
        PortChoice::Serial { ref port, baud } if port == "/dev/cu.second" && baud == 115_200
    ));
}

#[test]
fn a_remembered_port_that_is_gone_leaves_no_selection() {
    // Falling back to the first scanned port would point Connect at a board
    // the user never chose, which is what a moved cable would trigger.
    let choice = serial_model(Some("/dev/cu.missing")).port_choice(&ports(), 57_600);

    assert!(choice.is_none());
}

#[test]
fn no_scanned_port_means_no_serial_choice() {
    assert!(serial_model(None).port_choice(&[], 115_200).is_none());
    assert!(
        serial_model(Some("/dev/cu.first"))
            .port_choice(&[], 115_200)
            .is_none()
    );
}

#[test]
fn simulator_mode_ignores_the_scanned_ports() {
    let model = ConnectionChoices {
        mode: Mode::Simulator,
        selected_port: None,
    };

    let choice = model.port_choice(&[], 115_200).expect("the simulator link");

    assert!(!choice.is_serial());
    assert_eq!(choice.label(), crate::connection::simulator().label());
}
