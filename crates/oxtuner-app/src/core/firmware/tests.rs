use super::*;

#[test]
fn a_group_is_every_query_left_on_one_port_and_baud() {
    let attempts = attempts_for(&["/dev/ecu".to_owned()]);
    let per_baud = FirmwareProbe::ALL.len() * PROBE_FRAMINGS.len();

    let first = query_group(&attempts, 0);
    assert_eq!(first.len(), per_baud);
    // Every framed query comes before any bare one: a bare query can leave
    // an envelope firmware waiting for a length and swallow what follows.
    assert_eq!(
        first[0],
        ProbeQuery::new(FirmwareProbe::Speeduino, LinkMode::Envelope)
    );
    assert_eq!(
        first[1],
        ProbeQuery::new(FirmwareProbe::Rusefi, LinkMode::Envelope)
    );
    assert_eq!(
        first[2],
        ProbeQuery::new(FirmwareProbe::Speeduino, LinkMode::Legacy)
    );

    // A partial group keeps only the queries left on that baud.
    assert_eq!(query_group(&attempts, per_baud - 1).len(), 1);

    // The next baud starts its own group.
    assert_ne!(attempts[per_baud].baud, attempts[0].baud);
    assert_eq!(query_group(&attempts, per_baud).len(), per_baud);
}

#[test]
fn the_scan_tries_every_baud_and_family_per_port() {
    let attempts = attempts_for(&["first".to_owned(), "second".to_owned()]);

    assert_eq!(
        attempts.len(),
        2 * COMMON_PROBE_BAUD_RATES.len() * FirmwareProbe::ALL.len() * 2
    );
    assert_eq!(
        attempts[0],
        ProbeAttempt {
            port: "first".to_owned(),
            baud: 115_200,
            probe: FirmwareProbe::Speeduino,
            framing: LinkMode::Envelope,
        }
    );
    assert_eq!(attempts[1].framing, LinkMode::Envelope);
    assert_eq!(attempts[1].probe, FirmwareProbe::Rusefi);
    assert_eq!(attempts[2].framing, LinkMode::Legacy);
    assert_eq!(attempts[2].probe, FirmwareProbe::Speeduino);
    assert_eq!(attempts[4].baud, COMMON_PROBE_BAUD_RATES[1]);
    assert_eq!(attempts.last().expect("attempts").port, "second");
}

/// A published port row, with the label the UI shows.
fn port(name: &str) -> PortView {
    PortView {
        name: name.to_owned(),
        label: name.to_owned(),
        vid: None,
        pid: None,
        serial: None,
    }
}

#[test]
fn the_scan_starts_with_the_newest_port_not_the_last_name() {
    // Neither ascending nor descending: only the appearance order produces
    // this sequence, so a name sort cannot pass in its place.
    let ports = [
        port("/dev/cu.aaa"),
        port("/dev/cu.mmm"),
        port("/dev/cu.zzz"),
    ];
    let appeared = ["/dev/cu.zzz", "/dev/cu.aaa", "/dev/cu.mmm"].map(str::to_owned);

    assert_eq!(
        scan_order(&ports, &appeared),
        ["/dev/cu.mmm", "/dev/cu.aaa", "/dev/cu.zzz"]
    );
}

#[test]
fn a_port_the_order_does_not_know_is_scanned_after_a_known_one() {
    let ports = [port("/dev/cu.aaa"), port("/dev/cu.zzz")];

    assert_eq!(
        scan_order(&ports, &["/dev/cu.zzz".to_owned()]),
        ["/dev/cu.zzz", "/dev/cu.aaa"]
    );
    assert_eq!(
        scan_order(&ports, &[]),
        ["/dev/cu.aaa", "/dev/cu.zzz"],
        "with no appearance at all the name keeps the order stable"
    );
}

#[test]
fn the_published_lists_decide_the_first_attempt() {
    // The seam a Detect press runs: record the samples, then expand the
    // ordered ports. The port that appeared between two samples is asked
    // first, even though it is not the last name or the first one.
    let ports = [
        port("/dev/cu.aaa"),
        port("/dev/cu.mmm"),
        port("/dev/cu.zzz"),
    ];
    let mut status = CoreStatus::default();
    status.note_ports(&[port("/dev/cu.aaa"), port("/dev/cu.zzz")]);
    status.note_ports(&ports);

    let attempts = attempts_for(&scan_order(&ports, &status.port_order));

    assert_eq!(
        attempts[0].port, "/dev/cu.mmm",
        "the just-plugged port is tried first"
    );
    assert_eq!(attempts[0].baud, COMMON_PROBE_BAUD_RATES[0]);
    assert_eq!(attempts.last().expect("attempts").port, "/dev/cu.aaa");
}

#[test]
fn a_lost_attempt_keeps_its_own_verdict() {
    assert_eq!(
        miss_message(Miss::Silent),
        t!("app.new_project.scan_no_answer").to_string()
    );
    assert_eq!(
        miss_message(Miss::Noise),
        t!("app.new_project.scan_not_ecu").to_string()
    );
    assert_eq!(
        miss_message(Miss::Expired),
        t!("app.new_project.scan_timed_out").to_string()
    );
    assert_eq!(
        miss_message(Miss::Stopped),
        t!("app.new_project.scan_core_stopped").to_string()
    );
    assert_eq!(miss_message(Miss::Refused("port busy")), "port busy");
}

#[test]
fn a_host_is_read_from_the_download_url() {
    assert_eq!(
        host_of("https://speeduino.com/fw/202501.7.ini"),
        "speeduino.com"
    );
    assert_eq!(host_of("not a url"), "not a url");
}

/// An NMEA sentence: long enough for the core's signature floor, and not
/// firmware text.
const NMEA: &str = "$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47";

/// A signature the registry models but no source serves yet.
const FOME: &str = "rusEFI (FOME) .2026.06.03.proteus_h7.3416487136";

#[test]
fn a_probe_answer_is_served_unsupported_or_noise() {
    assert!(matches!(classify(NMEA), Verdict::Noise));
    assert!(matches!(
        classify("garbage from a chatty adapter"),
        Verdict::Noise
    ));

    let Verdict::Served(resolved) = classify("speeduino 202501.7") else {
        panic!("a shipped definition is served");
    };
    assert_eq!(resolved.id.family(), oxtuner_registry::Family::Speeduino);

    let Verdict::Unserved(_) = classify(FOME) else {
        panic!("a modeled family without a source is unsupported");
    };
}

/// Installs a core for the scan to send through, and the paths it reads.
fn start_core(cx: &mut gpui_kit::TestAppContext) -> oxtuner_core::CoreThread {
    // A counter as well as the pid: plain `cargo test` runs every test in
    // one process, and a future test that seeds a cache file here must not
    // read what another one wrote.
    static NEXT_ROOT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let serial = NEXT_ROOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "oxtuner-probe-scan-{}-{serial}",
        std::process::id()
    ));

    cx.update(|cx| {
        cx.set_global(crate::platform::paths::AppPaths {
            config_dir: root.join("config"),
            cache_dir: root.join("cache"),
            logs_dir: root.join("logs"),
            projects_dir: root.join("OxTunerProjects"),
        });
        CoreService::install_with_core(cx)
    })
}

#[gpui_kit::test]
fn a_noisy_port_does_not_end_the_scan(cx: &mut gpui_kit::TestAppContext) {
    let core = start_core(cx);

    // Send the first attempt the way Detect does, so the scan owns a real
    // op id to answer. The scan walks this list in order, so the noisy
    // port comes first and the ECU port is what it must still reach.
    cx.update(|cx| {
        cx.global_mut::<CoreService>().status.firmware_scan = Some(FirmwareScan {
            attempts: attempts_for(&["/dev/noise".to_owned(), "/dev/ecu".to_owned()]),
            next: 0,
            sent: 0,
            current: 0,
            op: None,
        });
        send_current(cx);
    });

    let noisy_attempts = cx.update(|cx| {
        cx.global::<CoreService>()
            .status
            .firmware_scan
            .as_ref()
            .expect("the scan runs")
            .attempts
            .iter()
            .filter(|attempt| attempt.port == "/dev/noise")
            .count()
    });
    assert!(noisy_attempts > 0, "the noisy port has attempts to answer");

    // Port 1 answers every attempt with an NMEA sentence. The core reports
    // any long enough answer as a signature, so the scan is what must
    // reject it and work through the rest of the port's attempts.
    let mut noise_answers = 0;
    loop {
        let attempt = cx.update(|cx| {
            let scan = cx
                .global::<CoreService>()
                .status
                .firmware_scan
                .as_ref()
                .expect("the scan runs");
            let attempt = scan
                .attempts
                .get(scan.next)
                .cloned()
                .expect("the scan never left the noisy port");
            (attempt, scan.op.expect("an attempt is in flight"))
        });

        let (attempt, op) = attempt;
        if attempt.port != "/dev/noise" {
            break;
        }

        cx.update(|cx| {
            probed(
                op,
                attempt.port.clone(),
                Some(attempt.baud),
                attempt.framing,
                attempt.probe,
                NMEA,
                cx,
            );
        });

        noise_answers += 1;
        assert!(
            noise_answers <= noisy_attempts,
            "the scan never left the noisy port"
        );
    }

    let (ecu, ecu_op) = cx.update(|cx| {
        let status = &cx.global::<CoreService>().status;
        assert!(
            status.detected_firmware.is_none(),
            "noise is not a detection"
        );
        assert!(status.firmware_error.is_none(), "a miss is not an error");

        let scan = status.firmware_scan.as_ref().expect("the scan continues");
        let attempt = scan
            .attempts
            .get(scan.next)
            .cloned()
            .expect("the scan continues past the noisy port");

        (attempt, scan.op.expect("the second port is being probed"))
    });
    assert_eq!(
        noise_answers, noisy_attempts,
        "every attempt on the noisy port ran"
    );
    assert_eq!(ecu.port, "/dev/ecu");

    // Port 2 answers with a Speeduino signature: this is ECU #2.
    cx.update(|cx| {
        probed(
            ecu_op,
            ecu.port.clone(),
            Some(ecu.baud),
            ecu.framing,
            ecu.probe,
            "speeduino 202501.7",
            cx,
        );
    });

    cx.update(|cx| {
        let status = &cx.global::<CoreService>().status;
        assert!(status.firmware_scan.is_none(), "the scan found its ECU");
        assert!(status.firmware_error.is_none());

        let detected = status.detected_firmware.as_ref().expect("ECU #2");
        assert_eq!(detected.port, "/dev/ecu");
        assert_eq!(detected.signature, "speeduino 202501.7");
    });

    core.join();
}

#[gpui_kit::test]
fn a_scan_that_only_heard_noise_ends_not_an_ecu(cx: &mut gpui_kit::TestAppContext) {
    let core = start_core(cx);

    // One attempt on one port, so answering it with noise exhausts the scan
    // and runs the terminal path the advance test never reaches.
    let op = cx.update(|cx| {
        let mut attempts = attempts_for(&["/dev/noise".to_owned()]);
        attempts.truncate(1);

        cx.global_mut::<CoreService>().status.firmware_scan = Some(FirmwareScan {
            attempts,
            next: 0,
            sent: 0,
            current: 0,
            op: None,
        });
        send_current(cx);

        cx.global::<CoreService>()
            .status
            .firmware_scan
            .as_ref()
            .and_then(|scan| scan.op)
            .expect("the only attempt was sent")
    });

    cx.update(|cx| {
        probed(
            op,
            "/dev/noise".to_owned(),
            Some(115_200),
            LinkMode::Envelope,
            FirmwareProbe::Speeduino,
            NMEA,
            cx,
        );
    });

    cx.update(|cx| {
        let status = &cx.global::<CoreService>().status;
        assert!(
            status.firmware_scan.is_none(),
            "the scan has nowhere left to go"
        );
        assert!(
            status.detected_firmware.is_none(),
            "noise is not a detection"
        );
        assert_eq!(
            status.firmware_error.clone(),
            Some(t!("app.new_project.scan_not_ecu").to_string())
        );
    });

    core.join();
}

#[gpui_kit::test]
fn the_progress_follows_the_query_on_the_wire(cx: &mut gpui_kit::TestAppContext) {
    let core = start_core(cx);

    // One group of four queries is sent as one command.
    let (op, third) = cx.update(|cx| {
        cx.global_mut::<CoreService>().status.firmware_scan = Some(FirmwareScan {
            attempts: attempts_for(&["/dev/noise".to_owned()]),
            next: 0,
            sent: 0,
            current: 0,
            op: None,
        });
        send_current(cx);

        let scan = cx
            .global::<CoreService>()
            .status
            .firmware_scan
            .as_ref()
            .expect("the scan runs");
        assert_eq!(scan.sent, 4, "one command carries the baud's queries");

        (
            scan.op.expect("the group is in flight"),
            scan.attempts[2].clone(),
        )
    });

    // The core reports each query as it starts, so the line names the one
    // actually on the wire rather than the group's first.
    cx.update(|cx| probe_started(op, third.framing, third.probe, cx));
    cx.update(|cx| {
        let scan = cx
            .global::<CoreService>()
            .status
            .firmware_scan
            .as_ref()
            .expect("the scan runs");
        assert_eq!(scan.current, 2, "the third query is on the wire");
    });

    // A noise answer there means the two before it were silent: the scan
    // resumes right after it, with only the last query left in the group.
    cx.update(|cx| {
        probed(
            op,
            third.port.clone(),
            Some(third.baud),
            third.framing,
            third.probe,
            NMEA,
            cx,
        );
    });
    cx.update(|cx| {
        let scan = cx
            .global::<CoreService>()
            .status
            .firmware_scan
            .as_ref()
            .expect("the scan continues");
        assert_eq!(scan.next, 3, "the silent queries and this one are done");
        assert_eq!(scan.sent, 1, "only the query after it is left");
        assert_eq!(scan.current, 3, "the line follows the resumed group");
    });

    core.join();
}

#[gpui_kit::test]
fn an_unserved_ecu_stops_the_scan_and_asks_for_the_ini(cx: &mut gpui_kit::TestAppContext) {
    let core = start_core(cx);
    let signature = FOME;

    // Answer the first attempt the scan sends, so the verdict runs through
    // the path a real probe takes, not a hand-built status.
    let op = cx.update(|cx| {
        cx.global_mut::<CoreService>().status.firmware_scan = Some(FirmwareScan {
            attempts: attempts_for(&["/dev/ecu".to_owned()]),
            next: 0,
            sent: 0,
            current: 0,
            op: None,
        });
        send_current(cx);

        cx.global::<CoreService>()
            .status
            .firmware_scan
            .as_ref()
            .and_then(|scan| scan.op)
            .expect("the first attempt was sent")
    });

    cx.update(|cx| {
        probed(
            op,
            "/dev/ecu".to_owned(),
            Some(115_200),
            LinkMode::Envelope,
            FirmwareProbe::Rusefi,
            signature,
            cx,
        );
    });

    cx.update(|cx| {
        let status = &cx.global::<CoreService>().status;
        assert!(status.firmware_scan.is_none(), "a real ECU ends the scan");
        assert_eq!(
            status.firmware_error.clone(),
            Some(unsupported_message(signature))
        );

        let detected = status
            .detected_firmware
            .as_ref()
            .expect("the ECU is remembered");
        assert_eq!(detected.port, "/dev/ecu");
        assert_eq!(detected.signature, signature);
        assert!(
            detected.definition.is_none(),
            "no definition exists for this firmware"
        );
        assert!(
            status.definition_download.is_none(),
            "the registry has nothing to offer"
        );
    });

    core.join();
}

#[gpui_kit::test]
fn an_unserved_detection_keeps_the_upload_hint(cx: &mut gpui_kit::TestAppContext) {
    let signature = FOME;

    cx.update(|cx| {
        CoreService::install_without_core(cx);

        cx.global_mut::<CoreService>().status.detected_firmware = Some(DetectedFirmware {
            port: "/dev/ecu".to_owned(),
            baud: 115_200,
            framing: LinkMode::Envelope,
            signature: signature.to_owned(),
            definition: None,
        });

        // `inspect_detected` is what returning to Auto runs: the detection
        // never had a definition, so re-offering it must land on the same
        // upload hint rather than the registry's internal text.
        inspect_detected(cx);
    });

    cx.update(|cx| {
        assert_eq!(
            cx.global::<CoreService>().status.firmware_error.clone(),
            Some(
                t!(
                    "app.new_project.scan_unsupported",
                    signature = signature.to_owned()
                )
                .to_string()
            )
        );
    });
}
