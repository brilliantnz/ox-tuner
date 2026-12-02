//! Opening a `TunerStudio` project **in place** and saving its tune.
//!
//! A project folder is recognised by `projectCfg/`. The definition is
//! `projectCfg/mainController.ini` (or the only `.ini` there), resolved with
//! `#include` files relative to `projectCfg/`; the tune is `CurrentTune.msq`.
//! Two optional files sit beside them: `projectCfg/project.properties` selects
//! definition flags (`ecuSettings=...`) and `projectCfg/pcVariableValues.msq`
//! carries the application-level PC variable values. Nothing is copied or
//! restructured (ADR-0007), and the only writes inside the project are:
//!
//! - `CurrentTune.msq` — and only the constants whose values changed;
//! - `.oxtuner/project.json` — which INI was used, plus the project's device and UI state.
//!
//! A caller may additionally pass a cache directory; the parsed definition is
//! then memoized there, never inside the project (ADR-0026).
//!
//! Consistency is the S1 gate ([`crate::check()`]): a mismatch opens the tune
//! **read-only** and [`Project::save`] refuses with the reasons. There is no
//! bypass (ADR-0011).
//!
//! # Standalone
//!
//! A bare `.msq` plus a user-picked INI opens through
//! [`Project::open_standalone`]. In both modes the tune's `<settings>` snapshot
//! is the settings context: it records which INI feature flags (`CELSIUS`,
//! `LAMBDA`, …) the tune was written with, and the definition must be parsed
//! the same way to interpret its values. The INI's own `#set`/`#unset`
//! directives remain the defaults for flags the snapshot does not mention.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use oxtuner_ini::{Definition, IniError, SettingsContext};
use oxtuner_tune::{TuneError, TuneImages};

use crate::check::LoadReport;
use crate::definition_cache::DefinitionSource;
use crate::load::FileValueError;
use crate::msq::{Msq, MsqError};
use crate::sidecar::ProjectState;

/// The tune file inside a project.
pub const TUNE_FILE: &str = "CurrentTune.msq";
/// The definition directory inside a project.
pub const CONFIG_DIR: &str = "projectCfg";
/// The definition a `TunerStudio` project normally uses.
pub const MAIN_DEFINITION: &str = "mainController.ini";
/// Project-level PC variable values, written beside the definition.
pub const PC_VALUES_FILE: &str = "pcVariableValues.msq";
/// Project settings snapshot (`ecuSettings=...`).
pub const PROPERTIES_FILE: &str = "project.properties";

/// What a path looks like before opening it.
#[expect(
    clippy::exhaustive_enums,
    reason = "a path is either a project folder or a standalone tune file"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectKind {
    /// A `TunerStudio` project folder.
    Folder(PathBuf),
    /// A bare `.msq` file opened with a separate INI.
    TuneFile(PathBuf),
}

/// Why a project could not be opened or saved.
#[non_exhaustive]
#[derive(Debug)]
pub enum ProjectError {
    /// The path is neither a project folder nor a `.msq`.
    NotAProject {
        /// The path that was inspected.
        path: PathBuf,
    },
    /// `projectCfg/` exists but holds no `.ini`.
    MissingDefinition {
        /// The directory that was searched.
        directory: PathBuf,
    },
    /// `projectCfg/` holds several `.ini` files and none is `mainController.ini`.
    AmbiguousDefinition {
        /// The directory that was searched.
        directory: PathBuf,
        /// The candidates, sorted.
        candidates: Vec<String>,
    },
    /// The project has no `CurrentTune.msq`.
    MissingTune {
        /// The expected path.
        path: PathBuf,
    },
    /// The project name is not usable as a folder name.
    InvalidName {
        /// The name that was rejected.
        name: String,
        /// Why the name was rejected.
        reason: &'static str,
    },
    /// The target path is already taken, by a folder or by a file.
    TargetExists {
        /// The path that was inspected.
        path: PathBuf,
    },
    /// The definition's signature differs from the ECU's.
    SignatureMismatch {
        /// The signature the ECU reported.
        expected: String,
        /// The signature the definition declares.
        found: String,
    },
    /// The chosen definition is not a `.ini` file.
    DefinitionNotIni {
        /// The path that was picked.
        path: PathBuf,
    },
    /// The definition names `#include` files that cannot be resolved beside it
    /// or in its `inc/` folder.
    DefinitionNeedsIncludes {
        /// Include names that could not be resolved.
        names: Vec<String>,
    },
    /// A file could not be read or written.
    Io {
        /// The file involved.
        path: PathBuf,
        /// The operating-system error.
        source: io::Error,
    },
    /// The `.msq` is not readable.
    Msq(MsqError),
    /// The INI could not be parsed.
    Ini(IniError),
    /// The tune opened read-only; the reasons are the blockers.
    ReadOnly {
        /// Why saving is refused.
        reasons: Vec<String>,
    },
    /// Creation wrote a tune the definition refuses to load writable.
    ScaffoldRejected {
        /// The blockers the created project opened with.
        reasons: Vec<String>,
    },
    /// A value cannot be represented in a `.msq`.
    Unrepresentable {
        /// The variable involved.
        name: String,
        /// Why.
        source: FileValueError,
    },
    /// The tune model rejected an operation.
    Tune(TuneError),
    /// The sidecar could not be written.
    Sidecar {
        /// The path involved.
        path: PathBuf,
        /// The operating-system error.
        source: io::Error,
    },
}

impl fmt::Display for ProjectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAProject { path } => write!(
                formatter,
                "{} is not a TunerStudio project (no {CONFIG_DIR}/) or a .msq",
                path.display()
            ),
            Self::MissingDefinition { directory } => write!(
                formatter,
                "{} contains no .ini definition",
                directory.display()
            ),
            Self::AmbiguousDefinition {
                directory,
                candidates,
            } => write!(
                formatter,
                "{} contains several definitions and no {MAIN_DEFINITION}: {}",
                directory.display(),
                candidates.join(", ")
            ),
            Self::MissingTune { path } => {
                write!(
                    formatter,
                    "the project has no {TUNE_FILE} at {}",
                    path.display()
                )
            }
            Self::InvalidName { name, reason } => {
                write!(formatter, "invalid project name `{name}`: {reason}")
            }
            Self::TargetExists { path } => write!(
                formatter,
                "{} already exists, choose another name or folder",
                path.display()
            ),
            Self::SignatureMismatch { expected, found } => write!(
                formatter,
                "the ECU reports `{expected}`, the definition declares `{found}`"
            ),
            Self::DefinitionNotIni { path } => {
                write!(formatter, "{} is not a .ini definition", path.display())
            }
            Self::DefinitionNeedsIncludes { names } => write!(
                formatter,
                "cannot resolve #include {} beside the definition or in its inc/ folder",
                names.join(", ")
            ),
            Self::Io { path, source } => write!(formatter, "{}: {source}", path.display()),
            Self::Msq(error) => write!(formatter, "{error}"),
            Self::Ini(error) => write!(formatter, "the definition could not be parsed: {error}"),
            Self::ReadOnly { reasons } => {
                write!(formatter, "the tune is read-only: {}", reasons.join("; "))
            }
            Self::ScaffoldRejected { reasons } => write!(
                formatter,
                "the definition and the tune creation wrote for it disagree: {}",
                reasons.join("; ")
            ),
            Self::Unrepresentable { name, source } => write!(formatter, "{name}: {source}"),
            Self::Tune(error) => write!(formatter, "{error}"),
            Self::Sidecar { path, source } => {
                write!(formatter, "cannot write {}: {source}", path.display())
            }
        }
    }
}

impl ProjectError {
    /// A stable code for logs, diagnostics and a future notification policy.
    ///
    /// Never contains user data, so it is safe to group or filter on.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotAProject { .. } => "not-a-project",
            Self::MissingDefinition { .. } => "missing-definition",
            Self::AmbiguousDefinition { .. } => "ambiguous-definition",
            Self::MissingTune { .. } => "missing-tune",
            Self::InvalidName { .. } => "invalid-name",
            Self::TargetExists { .. } => "target-exists",
            Self::SignatureMismatch { .. } => "signature-mismatch",
            Self::DefinitionNotIni { .. } => "definition-not-ini",
            Self::DefinitionNeedsIncludes { .. } => "definition-needs-includes",
            Self::Io { .. } => "io",
            Self::Msq(_) => "msq",
            Self::Ini(_) => "ini",
            Self::ReadOnly { .. } => "read-only",
            Self::ScaffoldRejected { .. } => "scaffold-rejected",
            Self::Unrepresentable { .. } => "unrepresentable",
            Self::Tune(_) => "tune",
            Self::Sidecar { .. } => "sidecar",
        }
    }
}

impl std::error::Error for ProjectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } | Self::Sidecar { source, .. } => Some(source),
            Self::Msq(error) => Some(error),
            Self::Ini(error) => Some(error),
            Self::Unrepresentable { source, .. } => Some(source),
            Self::Tune(error) => Some(error),
            Self::NotAProject { .. }
            | Self::MissingDefinition { .. }
            | Self::AmbiguousDefinition { .. }
            | Self::MissingTune { .. }
            | Self::InvalidName { .. }
            | Self::TargetExists { .. }
            | Self::SignatureMismatch { .. }
            | Self::DefinitionNotIni { .. }
            | Self::DefinitionNeedsIncludes { .. }
            | Self::ReadOnly { .. }
            | Self::ScaffoldRejected { .. } => None,
        }
    }
}

impl From<MsqError> for ProjectError {
    fn from(error: MsqError) -> Self {
        Self::Msq(error)
    }
}

impl From<TuneError> for ProjectError {
    fn from(error: TuneError) -> Self {
        Self::Tune(error)
    }
}

/// What a save wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveOutcome {
    /// The tune file that was rewritten.
    pub path: PathBuf,
    /// Number of values that changed and were written.
    pub cells: usize,
    /// Names that were written, in layout order.
    pub variables: Vec<String>,
}

/// An open project: definition, tune images and the file they came from.
#[derive(Debug)]
pub struct Project {
    root: PathBuf,
    definition_path: PathBuf,
    definition_digest: String,
    /// Shared so the core can hand the same parsed definition to the I/O
    /// thread instead of cloning it for the protocol.
    definition: Arc<Definition>,
    definition_source: DefinitionSource,
    settings: SettingsContext,
    tune_path: PathBuf,
    msq: Msq,
    images: TuneImages,
    report: LoadReport,
    state: ProjectState,
    /// Whether the state file may be written back.
    ///
    /// A sidecar from a newer build reads as the default but is never
    /// overwritten, so a downgrade cannot destroy it.
    state_writable: bool,
    in_folder: bool,
}

mod access;
mod create;
mod detect;
mod open;
mod save;

pub use create::{
    ConnectionSeed, CreateRequest, PreparedProject, accepts_definition, ensure_target_free,
    split_destination, validate_project_name,
};
/// The definition path as stored in the sidecar: relative to the project root.
fn sidecar_definition_path(root: &Path, definition: &Path) -> String {
    definition
        .strip_prefix(root)
        .unwrap_or(definition)
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests;
