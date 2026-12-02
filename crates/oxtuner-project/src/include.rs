//! Ordered, confined `#include` search bases for user-supplied definitions.
//!
//! A project searches `projectCfg/` first and its own `inc/` second. A
//! standalone definition searches its directory first and that directory's
//! `inc/` second. Resolution stays root-relative: a fragment never resolves
//! next to the include that mentioned it.

use std::path::{Path, PathBuf};

use crate::project::CONFIG_DIR;

/// Project-local include directory. No install-wide fallback is bundled.
pub(crate) const INCLUDE_DIR: &str = "inc";

/// One include file creation copies into the new project's `inc/`.
#[derive(Debug, Clone)]
pub(crate) struct IncludeFile {
    /// Normalized written name, copied under this name in the new project's
    /// `inc/` folder.
    pub(crate) path: String,
    pub(crate) bytes: Vec<u8>,
}

/// One resolved include request.
#[derive(Debug)]
pub(crate) struct ResolvedInclude {
    /// Index of the search base that supplied the file.
    pub(crate) base: u16,
    /// Canonical identity used for cycle detection and source ids.
    pub(crate) path: String,
    /// Normalized written name used for cache fingerprints and copied files.
    pub(crate) requested: String,
    /// Decoded text the parser reads.
    pub(crate) text: String,
    /// Original bytes, for creation copying the tree verbatim.
    pub(crate) bytes: Vec<u8>,
}

/// Canonicalized directories searched in priority order, first hit wins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IncludeBases {
    dirs: Vec<PathBuf>,
}

impl IncludeBases {
    /// Builds the ordered list, canonicalizing each directory that exists.
    ///
    /// A directory that does not exist yet canonicalizes its nearest existing
    /// ancestor and appends the missing tail, so a later `inc/` gets the same
    /// identity instead of a stale cache entry.
    pub(crate) fn new(paths: &[PathBuf]) -> Self {
        // A fingerprint stores the winning base as u16; the invariant belongs
        // here instead of at the conversion site inside `resolve`.
        assert!(
            paths.len() < usize::from(u16::MAX),
            "an include base list is tiny"
        );
        let dirs = paths
            .iter()
            .map(|path| canonical_or_absolute(path))
            .collect();
        Self { dirs }
    }

    /// The bases of an opened project folder.
    pub(crate) fn project(root: &Path) -> Self {
        Self::new(&[root.join(CONFIG_DIR), root.join(INCLUDE_DIR)])
    }

    /// The bases of a definition the user picked by path.
    pub(crate) fn beside(definition: &Path) -> Self {
        let directory = definition.parent().unwrap_or(Path::new("."));
        Self::new(&[directory.to_path_buf(), directory.join(INCLUDE_DIR)])
    }

    pub(crate) fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// Resolves one name against the bases in order.
    pub(crate) fn resolve(&self, name: &str) -> Option<ResolvedInclude> {
        let requested = normalize_include_name(name).unwrap_or_else(|| name.replace('\\', "/"));

        for (index, base) in self.dirs.iter().enumerate() {
            if let Some((path, bytes)) = read_include_canonical(base, name) {
                let text = oxtuner_ini::source::decode(&bytes).text;
                let base = u16::try_from(index).expect("the base count is checked in new");
                return Some(ResolvedInclude {
                    base,
                    path,
                    requested,
                    text,
                    bytes,
                });
            }
        }

        None
    }

    /// Identity of the ordered base list for the definition cache key.
    pub(crate) fn digest(&self) -> [u8; 32] {
        let mut bytes = Vec::new();
        for dir in &self.dirs {
            bytes.extend_from_slice(dir.as_os_str().as_encoded_bytes());
            bytes.push(0);
        }
        crate::hash::sha256(&bytes)
    }
}

/// Canonicalizes a directory once, so a project open does not repeat the same
/// syscall for every include and every cache fingerprint check.
pub(crate) fn canonical_base(base: &Path) -> Option<PathBuf> {
    let base = if base.as_os_str().is_empty() {
        Path::new(".")
    } else {
        base
    };
    match std::fs::canonicalize(base) {
        Ok(base) => Some(base),
        Err(error) => {
            tracing::debug!(
                base = %base.display(),
                %error,
                "the include base directory could not be resolved"
            );
            None
        }
    }
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

/// Canonicalizes the nearest existing ancestor when the directory itself does
/// not exist yet, so a later `inc/` still resolves under the same identity.
fn canonical_or_absolute(path: &Path) -> PathBuf {
    if let Some(canonical) = canonical_base(path) {
        return canonical;
    }

    let absolute = absolute(path);
    let mut ancestor = absolute.as_path();
    let mut tail = Vec::new();
    while !ancestor.exists() {
        if let Some(name) = ancestor.file_name() {
            tail.push(name.to_os_string());
        }
        let Some(parent) = ancestor.parent() else {
            return absolute;
        };
        ancestor = parent;
    }

    let mut resolved = std::fs::canonicalize(ancestor).unwrap_or_else(|_| ancestor.to_path_buf());
    for component in tail.into_iter().rev() {
        resolved.push(component);
    }
    resolved
}

/// Reads and decodes an include from one base. Kept for the resolver tests
/// that exercise a single directory directly.
#[cfg(test)]
pub(crate) fn read_include(base: &Path, name: &str) -> Option<String> {
    canonical_base(base)
        .and_then(|base| read_include_canonical(&base, name))
        .map(|(_, bytes)| oxtuner_ini::source::decode(&bytes).text)
}

/// Normalizes an `#include` name to a base-relative, `/`-separated path.
///
/// Definition files are written on every platform, so `engine\pins.inc` and
/// `engine/pins.inc` name the same file. Returns `None` for an absolute name or
/// one containing `..`, so the caller can refuse before touching the
/// filesystem.
pub(crate) fn normalize_include_name(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");

    // A drive-relative name (`C:pins.inc`) is absolute enough to leave the
    // base on Windows; `//server/share` is already caught by the root check.
    let drive_relative = name
        .as_bytes()
        .split_first()
        .is_some_and(|(first, rest)| first.is_ascii_alphabetic() && rest.starts_with(b":"));
    if name.starts_with('/') || drive_relative {
        return None;
    }

    let mut components = Vec::new();
    for component in name.split('/') {
        match component {
            "" | "." => {}
            ".." => return None,
            component => components.push(component),
        }
    }

    if components.is_empty() {
        return None;
    }

    Some(components.join("/"))
}

/// Reads an `#include` from an already-canonical base.
///
/// Returns the resolved identity (base-relative, `/`-separated) alongside the
/// original bytes. The identity is what cycle detection and cache fingerprints
/// use; two spellings of one file produce the same key.
pub(crate) fn read_include_canonical(base: &Path, name: &str) -> Option<(String, Vec<u8>)> {
    // Normalize before building the path: on Unix a backslash is an ordinary
    // filename byte, so an unnormalized name would miss a file that exists.
    // The traversal checks therefore see the same components the filesystem
    // will.
    let name = normalize_include_name(name)?;

    // A symlink inside the definition directory can point anywhere, so the
    // lexical normalization alone does not keep the read inside `base`.
    // Resolve both sides and compare.
    let path = match std::fs::canonicalize(base.join(&name)) {
        Ok(path) => path,
        Err(error) => {
            tracing::debug!(include = %name, %error, "an include path could not be resolved");
            return None;
        }
    };
    if !path.starts_with(base) {
        return None;
    }

    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::debug!(
                path = %path.display(),
                %error,
                "an include file could not be read"
            );
            return None;
        }
    };
    let relative = path.strip_prefix(base).ok()?;
    let identity = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    Some((identity, bytes))
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "unit tests may unwrap; a failed call is a failed test"
    )]

    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn sandbox(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "oxtuner-include-bases-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn project_bases_search_config_then_inc() {
        let root = sandbox("order");
        let config = root.join(CONFIG_DIR);
        let inc = root.join(INCLUDE_DIR);
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&inc).unwrap();
        std::fs::write(config.join("page2.ini"), "page = 2\nfromConfig\n").unwrap();
        std::fs::write(inc.join("page2.ini"), "page = 2\nfromInc\n").unwrap();

        let bases = IncludeBases::project(&root);
        let first = bases.resolve("page2.ini").expect("config wins");
        assert_eq!(first.base, 0);
        assert!(first.text.contains("fromConfig"));

        std::fs::remove_file(config.join("page2.ini")).unwrap();
        let second = bases.resolve("page2.ini").expect("inc is the fallback");
        assert_eq!(second.base, 1);
        assert!(second.text.contains("fromInc"));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_inc_directory_is_still_a_future_base() {
        let root = sandbox("future");
        let config = root.join(CONFIG_DIR);
        std::fs::create_dir_all(&config).unwrap();

        let bases = IncludeBases::project(&root);
        assert_eq!(bases.dirs().len(), 2);
        assert!(bases.resolve("page2.ini").is_none());

        let inc = root.join(INCLUDE_DIR);
        std::fs::create_dir_all(&inc).unwrap();
        std::fs::write(inc.join("page2.ini"), "page = 2\n").unwrap();
        let resolved = bases.resolve("page2.ini").expect("the future base is used");
        assert_eq!(resolved.base, 1);

        std::fs::remove_dir_all(root).unwrap();
    }
}
