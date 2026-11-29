//! Row text and measured heights for the log list.

use gpui_kit::{Pixels, px};
use oxtuner_log::LogRecord;

/// Short rows stay compact; only rows whose content wraps take the taller
/// height. The virtual list needs the height before the row is laid out.
pub(super) const ROW_HEIGHT_ONE: Pixels = px(30.);
pub(super) const ROW_HEIGHT_TWO: Pixels = px(52.);
const ROW_FIXED_WIDTH: Pixels = px(440.);

/// The date is the same for a session, so the table shows the clock part.
/// The full RFC 3339 timestamp stays on the record for copy and export.
pub(super) fn time_label(timestamp: &str) -> &str {
    let time = timestamp
        .split_once('T')
        .map_or(timestamp, |(_, time)| time);
    let end = time.find(['Z', '+', '-']).unwrap_or(time.len());
    let time = &time[..end];

    time.get(..12).unwrap_or(time)
}

pub(super) fn record_text(record: &LogRecord) -> String {
    let thread = record.thread.as_deref().unwrap_or("-");

    format!(
        "{} {:5} {} {} {}",
        record.local_timestamp,
        record.level,
        record.target,
        thread,
        record_body(record),
    )
}

pub(super) fn record_body(record: &LogRecord) -> String {
    let fields = record
        .fields
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join(" ");

    if fields.is_empty() {
        record.message.to_string()
    } else {
        format!("{} {fields}", record.message)
    }
}

pub(super) fn row_height(record: &LogRecord, viewport: Pixels) -> Pixels {
    row_height_for(
        &record_body(record),
        &subsystem_label(&record.target),
        record.thread.as_deref().unwrap_or("-"),
        viewport,
    )
}

pub(super) fn row_height_for(
    message: &str,
    subsystem: &str,
    thread: &str,
    viewport: Pixels,
) -> Pixels {
    if content_wraps(message, subsystem, thread, viewport) {
        ROW_HEIGHT_TWO
    } else {
        ROW_HEIGHT_ONE
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    reason = "a positive pixel width divided by the glyph width is a row count"
)]
fn content_wraps(message: &str, subsystem: &str, thread: &str, viewport: Pixels) -> bool {
    // A small over-estimate of glyph width keeps a row that actually wraps
    // from being laid out at the one-line height and clipping.
    let per_line = |width: Pixels| (width / px(8.0)).max(1.0) as usize;
    let message_width = (viewport - ROW_FIXED_WIDTH).max(px(120.));

    message.chars().count() > per_line(message_width)
        || subsystem.chars().count() > per_line(px(140.))
        || thread.chars().count() > per_line(px(100.))
}

pub(super) fn subsystem_label(target: &str) -> String {
    target
        .strip_prefix("oxtuner_")
        .unwrap_or(target)
        .replace("::", " · ")
}
