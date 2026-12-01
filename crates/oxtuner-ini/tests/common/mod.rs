//! Helpers shared by the integration tests.
//!
//! The corpus suite reads local-only definitions; the fixture suite uses the
//! same report against a checked-in synthetic dialect so the diagnostic
//! snapshot path also runs in CI.

use std::collections::BTreeMap;

use oxtuner_ini::{Definition, Severity};

/// The diagnostics as `severity|code|count`, sorted.
///
/// Messages are deliberately excluded: a changed message should not churn the
/// snapshot, while a new, missing or reclassified code should.
pub(crate) fn diagnostic_report(definition: &Definition) -> String {
    let mut counts: BTreeMap<(&str, Severity), usize> = BTreeMap::new();
    for diagnostic in &definition.diagnostics {
        *counts
            .entry((diagnostic.code.as_ref(), diagnostic.severity))
            .or_default() += 1;
    }

    let mut lines: Vec<String> = counts
        .into_iter()
        .map(|((code, severity), count)| format!("{}|{code}|{count}", severity.as_str()))
        .collect();
    lines.sort();
    lines.join("\n")
}
