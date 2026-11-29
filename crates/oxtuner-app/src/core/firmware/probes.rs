//! Classifying probe answers and deciding the next attempt.

use super::*;

/// Stops a scan the user walked away from.
///
/// A probe already in flight still answers, but its miss is dropped: nothing is
/// left to advance, and a probe miss is never a notification. A Detect press
/// still waiting for the first port sample is cancelled with it, so closing the
/// dialog cannot start a scan nobody is watching.
pub(crate) fn cancel_scan(cx: &mut App) {
    let status = &mut cx.global_mut::<CoreService>().status;
    status.scan_after_ports = false;

    if status.firmware_scan.take().is_some() {
        tracing::debug!("the firmware scan was cancelled");
    }

    cx.refresh_windows();
}

/// Clears every detection answer the wizard rendered.
///
/// The dialog owns no detection state itself: the scan, the signature, the
/// download prompt and inspected preview, and the last connection test all
/// live in the core status, so closing or reopening the wizard must wipe them
/// or the next open shows the previous session. The inspect serial is reset
/// to the failure serial with them: with no definition pending, no stored
/// failure may read as this session's answer. An in-flight download still
/// finishes, but without a stored download it cannot attach to a detection
/// and its answer is dropped.
pub(crate) fn reset_detection(cx: &mut App) {
    cancel_scan(cx);
    let status = &mut cx.global_mut::<CoreService>().status;
    status.detected_firmware = None;
    status.firmware_error = None;
    status.inspected = None;
    status.clear_download();
    status.test = None;
    status.testing = None;
    status.inspect_serial = status.failure_serial;
    status.inspect_pending = None;
    cx.refresh_windows();
}

/// Handles a probe that answered with a signature.
///
/// The core reports any answer long enough to be a signature, so the registry
/// decides what the text is before the scan acts on it. A served definition is
/// the detection, a family no source serves stops the scan for a manual INI,
/// and anything the registry does not recognise is a miss that leaves the scan
/// looking.
pub(crate) fn probed(
    op: OpId,
    port: String,
    baud: Option<u32>,
    framing: LinkMode,
    probe: FirmwareProbe,
    signature: &str,
    cx: &mut App,
) {
    let in_flight = cx
        .global::<CoreService>()
        .status
        .firmware_scan
        .as_ref()
        .is_some_and(|scan| scan.op == Some(op));
    if !in_flight {
        return;
    }

    match classify(signature) {
        Verdict::Noise => {
            // The port answered, but not with firmware. The queries the core
            // asked before this one were silent, so the scan resumes right
            // after it and asks what is left of the group; that reopens the
            // port, which is the price of an answer only the app can judge.
            let done = completed_query_count(cx, framing, probe);
            advance(cx, done, Miss::Noise);
        }
        Verdict::Unserved(reason) => {
            // Real firmware nobody serves a definition for. Scanning on would
            // replace a known answer with a worse one, so the detection stays
            // and the user supplies the INI by hand.
            let status = &mut cx.global_mut::<CoreService>().status;
            status.firmware_scan = None;
            status.detected_firmware = Some(detected(port, baud, framing, signature));
            status.firmware_error = Some(unsupported_message(signature));

            tracing::info!(baud, ?framing, %signature, %reason, "firmware detected without a definition source");
            cx.refresh_windows();
        }
        Verdict::Served(resolved) => {
            let status = &mut cx.global_mut::<CoreService>().status;
            status.firmware_scan = None;
            status.firmware_error = None;
            status.detected_firmware = Some(detected(port, baud, framing, signature));

            tracing::info!(baud, ?framing, %signature, ?probe, "firmware detected");
            serve(resolved, signature, cx);
            cx.refresh_windows();
        }
    }
}

/// The detection one probe answer describes, before its definition is found.
pub(crate) fn detected(
    port: String,
    baud: Option<u32>,
    framing: LinkMode,
    signature: &str,
) -> DetectedFirmware {
    DetectedFirmware {
        port,
        baud: baud.unwrap_or(0),
        framing,
        signature: signature.to_owned(),
        definition: None,
    }
}

/// What the wizard says about firmware no source serves.
pub(crate) fn unsupported_message(signature: &str) -> String {
    t!(
        "app.new_project.scan_unsupported",
        signature = signature.to_owned()
    )
    .to_string()
}

/// What the registry makes of a probed signature.
#[derive(Debug)]
pub(crate) enum Verdict {
    /// The registry serves a definition for this ECU.
    Served(ResolvedDefinition),
    /// The text names a firmware family no source serves yet.
    Unserved(String),
    /// The text is not a firmware signature at all.
    Noise,
}

/// Asks the registry what a probe answer is.
///
/// The core cannot tell an ECU from a chatty adapter, an echoed query or an
/// NMEA sentence: any text long enough to be a signature is reported as one.
/// This is the lookup that tells them apart, and it is pure, so the scan can
/// ask it before it acts on an answer.
pub(crate) fn classify(signature: &str) -> Verdict {
    match Registry::with_defaults().resolve(signature) {
        Ok(resolved) => Verdict::Served(resolved),
        Err(error) if error.kind() == ErrorKind::Unsupported => {
            Verdict::Unserved(error.to_string())
        }
        Err(error) => {
            // `unsupported` is the only verdict that says the firmware is real
            // but has no source. An invalid signature names no firmware, and
            // any other failure leaves the answer unexplained, so the scan
            // keeps looking either way.
            tracing::debug!(%signature, reason = %error, "the probe answer did not resolve");
            Verdict::Noise
        }
    }
}

/// Why an attempt produced no usable detection.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Miss<'a> {
    /// The port stayed silent.
    Silent,
    /// Something answered, but the text was not a firmware signature.
    Noise,
    /// The core refused to run the probe; the message says why.
    Refused(&'a str),
    /// No answer arrived before the deadline.
    Expired,
    /// The core stopped before answering.
    Stopped,
}

/// Handles a probe that did not detect firmware.
///
/// A miss that belongs to no scan (cancelled, or a stale op) is still not a
/// visible failure: a scan step is never news on its own. Any failure that
/// answers the attempt in flight counts as a miss, so a refusal such as "a
/// session is connected" cannot leave the scan spinning on the same step.
///
/// Returns whether the failure belonged to the scan.
pub(crate) fn missed(op: OpId, miss: Miss<'_>, cx: &mut App) -> bool {
    let done = {
        let status = &cx.global::<CoreService>().status;
        match status.firmware_scan.as_ref() {
            Some(scan) if scan.op == Some(op) => scan.sent.max(1),
            _ => return false,
        }
    };

    advance(cx, done, miss)
}

/// How many queries of the in-flight group the scan is done with.
///
/// A noise answer ends the command at the query that answered, with the ones
/// before it already silent; a query the scan cannot place spent the whole
/// group by default.
pub(crate) fn completed_query_count(cx: &App, framing: LinkMode, probe: FirmwareProbe) -> usize {
    let status = &cx.global::<CoreService>().status;
    let Some(scan) = status.firmware_scan.as_ref() else {
        return 1;
    };

    scan.offset_of(probe, framing)
        .map_or(scan.sent.max(1), |offset| offset + 1)
}

/// Moves the scan past `done` queries and asks what is left.
///
/// `done` is the whole group for a miss, and the answered query plus the silent
/// ones before it for a noise answer. Returns whether a scan was running.
pub(crate) fn advance(cx: &mut App, done: usize, miss: Miss<'_>) -> bool {
    let more = {
        let status = &mut cx.global_mut::<CoreService>().status;
        let Some(scan) = status.firmware_scan.as_mut() else {
            return false;
        };

        scan.next += done.clamp(1, scan.sent.max(1));
        scan.op = None;

        if scan.next < scan.attempts.len() {
            true
        } else {
            let attempts = scan.attempts.len();
            status.firmware_scan = None;
            status.firmware_error = Some(miss_message(miss));
            tracing::info!(attempts, "the firmware scan found no ECU");
            false
        }
    };

    if more {
        send_current(cx);
    }
    cx.refresh_windows();

    true
}

/// Moves the progress line to the query the core is asking.
///
/// One command asks several queries over the same open port, so the answer's
/// family and framing are what say which attempt is on the wire.
pub(crate) fn probe_started(op: OpId, framing: LinkMode, probe: FirmwareProbe, cx: &mut App) {
    let moved = {
        let status = &mut cx.global_mut::<CoreService>().status;
        status.firmware_scan.as_mut().and_then(|scan| {
            if scan.op != Some(op) {
                return None;
            }

            let offset = scan.offset_of(probe, framing)?;
            scan.current = scan.next + offset;

            Some(())
        })
    };

    if moved.is_some() {
        cx.refresh_windows();
    }
}

/// The sentence a scan that found no ECU ends with.
///
/// A refusal keeps the core's own reason; everything else is the UI's own
/// wording for what happened.
pub(crate) fn miss_message(miss: Miss<'_>) -> String {
    match miss {
        Miss::Refused(reason) => reason.to_owned(),
        Miss::Silent => t!("app.new_project.scan_no_answer").to_string(),
        Miss::Noise => t!("app.new_project.scan_not_ecu").to_string(),
        Miss::Expired => t!("app.new_project.scan_timed_out").to_string(),
        Miss::Stopped => t!("app.new_project.scan_core_stopped").to_string(),
    }
}
