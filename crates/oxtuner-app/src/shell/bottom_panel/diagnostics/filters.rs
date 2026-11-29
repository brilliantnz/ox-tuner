//! Level, subsystem and text filters for log records.

use oxtuner_log::LogRecord;
use tracing::Level;

/// The workspace crates, in the order the subsystem picker shows them.
pub(super) const SUBSYSTEMS: [&str; 13] = [
    "core",
    "app",
    "ini",
    "tune",
    "project",
    "protocol",
    "transport",
    "sim",
    "datalog",
    "ui",
    "log",
    "other",
    "deps",
];

/// Which levels the view shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LevelFilter {
    All,
    AtMost(Level),
}

impl LevelFilter {
    pub(super) fn from_index(index: usize) -> Self {
        match index {
            1 => Self::AtMost(Level::ERROR),
            2 => Self::AtMost(Level::WARN),
            3 => Self::AtMost(Level::INFO),
            4 => Self::AtMost(Level::DEBUG),
            5 => Self::AtMost(Level::TRACE),
            _ => Self::All,
        }
    }

    pub(super) fn allows(self, level: Level) -> bool {
        match self {
            Self::All => true,
            Self::AtMost(max) => level <= max,
        }
    }
}

/// Which subsystem the view shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SubsystemFilter {
    All,
    Named(usize),
}

impl SubsystemFilter {
    pub(super) fn from_index(index: usize) -> Self {
        if index == 0 || index > SUBSYSTEMS.len() {
            Self::All
        } else {
            Self::Named(index - 1)
        }
    }

    pub(super) fn matches(self, target: &str) -> bool {
        match self {
            Self::All => true,
            Self::Named(index) => SUBSYSTEMS
                .get(index)
                .is_some_and(|name| subsystem_of(target) == *name),
        }
    }
}

pub(super) fn record_matches(record: &LogRecord, query: &str) -> bool {
    if record.message.to_lowercase().contains(query) {
        return true;
    }

    if record.target.to_lowercase().contains(query) {
        return true;
    }

    if record
        .thread
        .as_deref()
        .is_some_and(|thread| thread.to_lowercase().contains(query))
    {
        return true;
    }

    record
        .fields
        .iter()
        .any(|(name, value)| field_matches(name, value, query))
}

pub(super) fn field_matches(name: &str, value: &str, query: &str) -> bool {
    // A notification links to a record with `op=op-42`. The field is stored
    // as a name and a value, so matching them separately would never see the
    // pair the user searched for.
    let name = name.to_lowercase();
    let value = value.to_lowercase();

    name.contains(query) || value.contains(query) || format!("{name}={value}").contains(query)
}

pub(super) fn subsystem_of(target: &str) -> &'static str {
    let Some(rest) = target.strip_prefix("oxtuner_") else {
        return "deps";
    };

    match rest.split("::").next().unwrap_or(rest) {
        "core" => "core",
        "app" => "app",
        "ini" => "ini",
        "tune" => "tune",
        "project" => "project",
        "protocol" => "protocol",
        "transport" => "transport",
        "sim" => "sim",
        "datalog" => "datalog",
        "ui" => "ui",
        "log" => "log",
        _ => "other",
    }
}
