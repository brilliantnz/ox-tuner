//! Firmware detection and definition lookup for the new-project wizard.
//!
//! The scan sends one probe at a time through the core and advances when the
//! port stays silent or answers with text that is not a firmware signature, so
//! the UI stays responsive and can show progress. A signature that resolves in
//! the registry is served from the cache; a miss waits for the user's consent
//! before the background download starts.

use std::cmp::Reverse;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::{App, AppContext as _, AsyncApp};
use oxtuner_core::{
    COMMON_PROBE_BAUD_RATES, FirmwareProbe, LinkMode, OpId, PortChoice, PortView, ProbeQuery,
};
use oxtuner_registry::{BlockingClient, CacheStore, ErrorKind, Registry, ResolvedDefinition};
use rust_i18n::t;

use super::status::{
    CoreStatus, DefinitionDownload, DetectedFirmware, DownloadProgress, FirmwareScan, ProbeAttempt,
};
use super::{CoreService, inspect_definition};
use crate::platform::paths::AppPaths;

/// How long one download may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// How often the dialog repaints while a definition downloads.
///
/// The fetch runs on a background executor, so nothing else tells the UI a
/// new byte count arrived; the tick stops with the download.
const PROGRESS_TICK: Duration = Duration::from_millis(100);

/// How long one probe group may stay unanswered before the scan moves on.
///
/// This bounds the UI, not the core: the core bounds its own wait and releases a
/// wedged thread, but a started group still takes its settle, its open and every
/// query's reply deadline. The wait also covers the group a cancelled scan
/// leaves on the core, so the next Detect cannot expire before the core reaches
/// it; pressing Detect through several cancels can still queue more, and a
/// skipped attempt there is a miss, never a wrong detection. After this the
/// group counts as a miss and the scan tries the next one; a late answer is
/// ignored by the op check.
const PROBE_DEADLINE: Duration = Duration::from_secs(15);
/// The framings a scan tries, in order.
///
/// Both shipped definitions declare `msEnvelope_1.0`, so the modern framing is
/// asked first and the legacy query second. A family that answers only the
/// plain query costs one extra query per port and rate, never a miss.
const PROBE_FRAMINGS: [LinkMode; 2] = [LinkMode::Envelope, LinkMode::Legacy];

pub(crate) mod probes;
pub(crate) mod registry;
pub(crate) mod scan;

pub(crate) use probes::{
    Miss, Verdict, cancel_scan, classify, missed, probe_started, probed, reset_detection,
    unsupported_message,
};
pub(crate) use registry::{
    download, drop_download, inspect_detected, note_inspect_sent, serve, skip_download,
};
pub(crate) use scan::{fail_scan, host_of, send_current, start_scan};

#[cfg(test)]
pub(crate) use probes::miss_message;
#[cfg(test)]
pub(crate) use scan::{attempts_for, query_group, scan_order};

#[cfg(test)]
mod tests;
