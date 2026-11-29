//! Small display-value formatters shared by the tune views.

/// Formats `value` with `digits` decimal places.
///
/// The definition decides the digits; the caller decides where the text goes.
pub fn fixed(value: f64, digits: u8) -> String {
    format!("{value:.digits$}", digits = usize::from(digits))
}
