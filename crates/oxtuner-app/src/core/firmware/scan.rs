//! Starting and advancing a firmware probe scan.

use super::*;

/// The host a download prompt names, for the consent text.
pub(crate) fn host_of(url: &str) -> String {
    url.split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or(url)
        .to_owned()
}

/// Starts a scan across the ports the core last published, newest appearance first.
///
/// The core publishes its list sorted by name, so the order says nothing about
/// when a device was plugged in. This keeps the appearance order the port
/// events carry and sorts it newest first: the ECU the user just connected is
/// usually the newest port, and meeting it first is what keeps a scan short on
/// a machine with several serial adapters. The first sample carries no
/// appearance history yet, so its order is the published name order and the
/// scan walks it from the last name to the first. The list is the core's
/// pushed snapshot; when no sample arrived yet the scan waits for it instead of
/// reporting a portless machine. The request hurries the baseline along, and
/// the next Detect press scans it.
pub(crate) fn start_scan(cx: &mut App) {
    // A scan already owns the core's probe path; a second one would drop the
    // op of the attempt in flight and leave its answer unattributed.
    if cx.global::<CoreService>().status.firmware_scan.is_some() {
        return;
    }

    let Some(published) = crate::core::ports(cx) else {
        crate::core::refresh_ports(cx);
        let status = &mut cx.global_mut::<CoreService>().status;
        clear_detection(status);
        status.scan_after_ports = true;
        status.firmware_error = Some(t!("app.new_project.scan_ports_pending").to_string());
        cx.refresh_windows();
        return;
    };
    let ports = scan_order(published, &cx.global::<CoreService>().status.port_order);

    let status = &mut cx.global_mut::<CoreService>().status;
    clear_detection(status);
    status.scan_after_ports = false;
    status.firmware_error = None;

    if ports.is_empty() {
        status.firmware_error = Some(t!("app.new_project.scan_no_ports").to_string());
        cx.refresh_windows();
        return;
    }

    let attempts = attempts_for(&ports);
    let total = attempts.len();
    status.firmware_scan = Some(FirmwareScan {
        attempts,
        next: 0,
        sent: 0,
        current: 0,
        op: None,
    });
    tracing::info!(
        ports = ports.len(),
        attempts = total,
        "firmware scan started"
    );

    send_current(cx);
    cx.refresh_windows();
}

/// The order a scan walks the ports in: newest appearance first, then name.
///
/// The appearance order itself is kept by [`CoreStatus::note_ports`]. A port
/// the order does not know sorts as the oldest, which is only reachable when a
/// list arrived without passing through that method.
pub(crate) fn scan_order(ports: &[PortView], appeared: &[String]) -> Vec<String> {
    let mut names: Vec<&str> = ports.iter().map(|port| port.name.as_str()).collect();
    names.sort_by_cached_key(|name| (Reverse(rank(appeared, name)), *name));

    names.into_iter().map(str::to_owned).collect()
}

/// How recently a port appeared: a later index is newer.
pub(crate) fn rank(appeared: &[String], name: &str) -> Option<usize> {
    appeared.iter().position(|seen| seen == name)
}

/// Clears the answers a scan produced, so starting over never shows them.
///
/// Both branches of [`start_scan`] run this: a new scan is a new attempt,
/// whether the last one found an ECU, found nothing, or never started. An
/// in-flight download is dropped with it: its progress handle is what decides
/// whether the answer still belongs to a live detection.
pub(crate) fn clear_detection(status: &mut CoreStatus) {
    status.firmware_scan = None;
    status.detected_firmware = None;
    status.download_declined = None;
    status.clear_download();
}

/// The attempts a scan makes, in order: the ports as given, then common baud,
/// then framing, then family.
///
/// The caller passes the ports already in scan order, so this stays a pure
/// expansion and the ordering rule lives in one place. Framing comes before
/// family because a group holds one open port: a bare query puts an
/// envelope-speaking firmware's parser into a length-wait state, and a framed
/// query after it is swallowed. Asking every framed query first means that can
/// only ever hit the bare queries that follow, never a framed one.
pub(crate) fn attempts_for(ports: &[String]) -> Vec<ProbeAttempt> {
    let mut attempts = Vec::with_capacity(
        ports.len()
            * COMMON_PROBE_BAUD_RATES.len()
            * FirmwareProbe::ALL.len()
            * PROBE_FRAMINGS.len(),
    );

    for port in ports {
        for baud in COMMON_PROBE_BAUD_RATES {
            for framing in PROBE_FRAMINGS {
                for probe in FirmwareProbe::ALL {
                    attempts.push(ProbeAttempt {
                        port: port.clone(),
                        baud,
                        probe,
                        framing,
                    });
                }
            }
        }
    }

    attempts
}

/// Sends the queries left on the group at `scan.next`.
///
/// A group is every attempt left on the same port at the same baud. The core
/// opens and settles the port once per group, so a silent family and the second
/// framing ride on the same open instead of paying a settle each.
pub(crate) fn send_current(cx: &mut App) {
    let Some((attempt, queries)) = ({
        let status = &cx.global::<CoreService>().status;
        status.firmware_scan.as_ref().and_then(|scan| {
            let attempt = scan.attempts.get(scan.next)?.clone();

            Some((attempt, query_group(&scan.attempts, scan.next)))
        })
    }) else {
        // The scan has no attempt at this index; leaving it set would disable
        // Detect with no timer armed to advance it.
        fail_scan(cx, t!("app.new_project.scan_no_attempt").as_ref());
        return;
    };

    let Some(handle) = CoreService::handle(cx) else {
        fail_scan(cx, t!("app.new_project.scan_core_stopped").as_ref());
        return;
    };

    let sent = queries.len();
    match handle.probe_firmware(
        PortChoice::serial(attempt.port.clone(), attempt.baud),
        queries,
    ) {
        Ok(op) => {
            if let Some(scan) = cx.global_mut::<CoreService>().status.firmware_scan.as_mut() {
                scan.sent = sent;
                scan.current = scan.next;
                scan.op = Some(op);
            }

            // An answer that never arrives must not leave the step scanning
            // forever. The deadline calls the same miss path, so a real answer
            // that already advanced the scan makes it a no-op.
            cx.spawn(async move |cx| {
                cx.background_executor().timer(PROBE_DEADLINE).await;
                cx.update(|cx| {
                    crate::core::firmware::missed(op, Miss::Expired, cx);
                });
            })
            .detach();

            tracing::debug!(
                port = %attempt.port,
                baud = attempt.baud,
                queries = sent,
                %op,
                "firmware probe sent"
            );
        }
        Err(error) => {
            tracing::warn!(%error, "the core refused the firmware probe");
            fail_scan(
                cx,
                t!(
                    "app.new_project.scan_probe_refused",
                    message = error.to_string()
                )
                .as_ref(),
            );
        }
    }
}

/// The queries one command sends: every attempt left on the same port at the
/// same baud, starting at `next`.
pub(crate) fn query_group(attempts: &[ProbeAttempt], next: usize) -> Vec<ProbeQuery> {
    let Some(first) = attempts.get(next) else {
        return Vec::new();
    };

    attempts[next..]
        .iter()
        .take_while(|attempt| attempt.port == first.port && attempt.baud == first.baud)
        .map(|attempt| ProbeQuery::new(attempt.probe, attempt.framing))
        .collect()
}

/// Ends the scan with a visible reason.
pub(crate) fn fail_scan(cx: &mut App, message: &str) {
    let status = &mut cx.global_mut::<CoreService>().status;
    status.firmware_scan = None;
    status.scan_after_ports = false;
    status.firmware_error = Some(message.to_owned());
    cx.refresh_windows();
}
