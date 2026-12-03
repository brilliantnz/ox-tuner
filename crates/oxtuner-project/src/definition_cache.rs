//! A persistent cache for the parsed ECU definition.
//!
//! Parsing is deterministic: the definition bytes, the `#include` files they
//! pull in and the settings context decide the result and nothing else. The
//! cache is therefore pure memoization — a derived artifact that may be
//! deleted at any time without changing what a project opens with.
//!
//! The envelope is written atomically (`temp` + rename, without the tune file's
//! `fsync`) and every failure is non-fatal: a missing, unreadable, corrupt or
//! incompatible cache falls back to the parser. A read-only project is not
//! special because the cache lives in the application's cache directory, never
//! inside the project.
//!
//! # `TuneLayout`
//!
//! ```text
//! magic[8] | header_len u32-le | header (postcard) | entry payloads (postcard)
//! ```
//!
//! The header carries the whole key and one entry per include variant: the
//! `#include` fingerprints, the payload length and an FNV-1a payload checksum,
//! so a stale, corrupt or foreign file is rejected before the definition is
//! deserialized. One key keeps its newest [`KEEP_VARIANTS`] variants, so
//! switching an include file between two contents hits instead of re-parsing.
//!
//! The payload holds the definition with its option tables lifted out, the
//! distinct tables, and one index per entry. `serde` writes an
//! `Arc<[BitOption]>` by value at every reference, so a table shared by many
//! entries was stored once per entry: Speeduino points nineteen entries at one
//! 65 536 label CAN address list, which made the file 14.4 MiB for 1.2 MiB of
//! data and made a warm open slower than parsing. Tables are interned by
//! content rather than by allocation, so two separately allocated tables with
//! the same labels are stored once too.
//!
//! # Invalidation
//!
//! [`CACHE_FORMAT_VERSION`] covers the envelope layout and the serialized
//! model, [`oxtuner_ini::PARSER_VERSION`] covers the parser's output contract,
//! and [`oxtuner_ini::MAX_SPEC_VERSION`] covers the dialect ceilings this build
//! understands. They stay at their initial values while the app is
//! experimental. A change to the envelope or the serialized model does not
//! bump them: delete the cache folder and let the app write a fresh entry. An
//! old entry that no longer decodes is a miss and is overwritten on the next
//! store.

use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use oxtuner_ini::{
    BitOption, Definition, Include, IncludeRequest, PARSER_VERSION, SettingsContext,
};
use serde::{Deserialize, Serialize};

use crate::hash;
use crate::include::{IncludeBases, normalize_include_name};

/// Identifies the definition cache envelope. Keep it at its initial value while
/// the app is experimental: the serialized model is expected to change, so
/// delete the cache folder instead of bumping this constant. The parser has its
/// own [`PARSER_VERSION`] for the same reason.
pub const CACHE_FORMAT_VERSION: u32 = 1;

/// Identifies a cache file as ours before any byte is interpreted. The suffix
/// changed with the multi-entry envelope, so a file from an older build misses
/// immediately instead of being half-decoded.
const MAGIC: &[u8; 8] = b"OXDEFN02";

/// How many definition entries the cache keeps before pruning older ones.
///
/// A definition is edited many times over a project's life, and each distinct
/// content is a distinct entry. The cap keeps a long-lived cache directory
/// from growing without bound; the cost of a miss is one parse.
const KEEP_ENTRIES: usize = 32;

/// How many include variants one key keeps before dropping the oldest.
///
/// Editing an include file produces a new variant. The cap is small because
/// the useful case is switching between two known states (`git switch`), not
/// keeping every intermediate edit.
const KEEP_VARIANTS: usize = 4;

/// Refuse to interpret a header longer than this.
///
/// A corrupt length prefix must not make the loader allocate before it has
/// read anything; real headers carry a handful of include names.
const MAX_HEADER_BYTES: usize = 1024 * 1024;

/// Refuse to load a cache file larger than this.
///
/// A large definition is a few megabytes at most; the cap only stops a stray
/// or hostile file from being read whole.
const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Whether the reader's size cap accepts a file of this length.
fn cache_file_size_fits(bytes: &[u8]) -> bool {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_CACHE_BYTES
}

/// Where a definition came from on this open.
#[expect(
    clippy::exhaustive_enums,
    reason = "a definition was either parsed or loaded from the cache"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefinitionSource {
    /// Preprocessing and parsing ran for this open.
    Parsed,
    /// A valid cache entry was loaded; parsing was skipped.
    Cache,
}

/// One `#include` input and the fingerprint the parser actually saw.
///
/// `None` records a file that did not resolve: the preprocessor turns that into
/// a diagnostic, so the *absence* is an input too. If the file appears later,
/// the recorded `None` no longer matches and the entry is a miss.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IncludeFingerprint {
    /// Index of the search base that supplied the file; `u16::MAX` when the
    /// name resolved in none of them.
    pub(crate) base: u16,
    /// Normalized written name, so a symlinked alias keeps its own identity.
    pub(crate) path: String,
    /// Canonical base-relative identity, so retargeting an alias is a miss even
    /// when the two files hold the same bytes.
    pub(crate) identity: String,
    pub(crate) sha256: Option<[u8; 32]>,
}

impl IncludeFingerprint {
    /// Fingerprints one resolver answer.
    pub(crate) fn new(base: u16, path: &str, identity: &str, content: Option<&str>) -> Self {
        Self {
            base,
            path: path.to_owned(),
            identity: identity.to_owned(),
            sha256: content.map(|text| hash::sha256(text.as_bytes())),
        }
    }

    /// Whether the same base and file still win with the same bytes.
    fn matches(&self, bases: &IncludeBases) -> bool {
        match (bases.resolve(&self.path), self.sha256) {
            (None, None) => true,
            (Some(resolved), Some(expected)) => {
                resolved.base == self.base
                    && resolved.requested == self.path
                    && resolved.path == self.identity
                    && hash::sha256(resolved.text.as_bytes()) == expected
            }
            _ => false,
        }
    }
}

/// The definition cache key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CacheKey {
    definition: [u8; 32],
    settings: [u8; 32],
    source: [u8; 32],
    spec_version: u64,
    parser_version: u32,
    format_version: u32,
}

/// One include variant, before its payload.
#[derive(Debug, Serialize, Deserialize)]
struct CacheEntryHeader {
    includes: Vec<IncludeFingerprint>,
    /// FNV-1a over this entry's payload bytes.
    payload: u64,
    /// Payload length in bytes.
    length: u32,
}

/// Everything the cache stores before the payloads.
///
/// Entries are newest first and their payloads follow in the same order.
#[derive(Debug, Serialize, Deserialize)]
struct CacheHeader {
    key: CacheKey,
    entries: Vec<CacheEntryHeader>,
}

/// The payload as it is written: the definition with its tables lifted out.
#[derive(Serialize)]
struct CachePayloadRef<'a> {
    definition: &'a Definition,
    tables: &'a [Arc<[BitOption]>],
    constants: &'a [Option<u32>],
    variables: &'a [Option<u32>],
}

/// The payload as it is read back.
#[derive(Deserialize)]
struct CachePayload {
    definition: Definition,
    tables: Vec<Arc<[BitOption]>>,
    constants: Vec<Option<u32>>,
    variables: Vec<Option<u32>>,
}

/// The option tables taken out of a definition before it is written.
#[derive(Debug)]
struct LiftedTables {
    constants: Vec<Arc<[BitOption]>>,
    variables: Vec<Arc<[BitOption]>>,
}

/// A definition with its option tables lifted out, restored on drop.
///
/// `store` borrows the caller's definition mutably for the encode. The guard
/// puts every table back even when encoding fails, so a cache write can never
/// leave the project's definition without its option lists.
#[derive(Debug)]
struct LiftedDefinition<'a> {
    definition: &'a mut Definition,
    lifted: Option<LiftedTables>,
}

impl<'a> LiftedDefinition<'a> {
    fn take(definition: &'a mut Definition) -> Self {
        let lifted = lift_tables(definition);
        Self {
            definition,
            lifted: Some(lifted),
        }
    }

    fn lifted(&self) -> &LiftedTables {
        self.lifted
            .as_ref()
            .expect("lifted tables are present until the guard drops")
    }

    fn definition(&self) -> &Definition {
        self.definition
    }
}

impl Drop for LiftedDefinition<'_> {
    fn drop(&mut self) {
        if let Some(lifted) = self.lifted.take() {
            restore_tables(self.definition, lifted);
        }
    }
}

/// Takes every option table out of `definition`, leaving empty tables behind.
///
/// Taking rather than cloning keeps a definition cache write from copying the
/// whole model; the guard puts the same tables back once the payload is
/// encoded.
fn lift_tables(definition: &mut Definition) -> LiftedTables {
    let mut constants = Vec::with_capacity(definition.constants.len());
    for (_, constant) in definition.constants.iter_mut() {
        constants.push(std::mem::replace(&mut constant.options, Arc::from([])));
    }

    let mut variables = Vec::with_capacity(definition.pc_variables.len());
    for (_, variable) in definition.pc_variables.iter_mut() {
        variables.push(std::mem::replace(&mut variable.options, Arc::from([])));
    }

    LiftedTables {
        constants,
        variables,
    }
}

/// Puts the tables `lift_tables` removed back where they came from.
fn restore_tables(definition: &mut Definition, lifted: LiftedTables) {
    let LiftedTables {
        constants,
        variables,
    } = lifted;

    for ((_, constant), options) in definition.constants.iter_mut().zip(constants) {
        constant.options = options;
    }

    for ((_, variable), options) in definition.pc_variables.iter_mut().zip(variables) {
        variable.options = options;
    }
}

/// The distinct tables of a lifted definition, and one index per entry.
struct InternedTables {
    tables: Vec<Arc<[BitOption]>>,
    constants: Vec<Option<u32>>,
    variables: Vec<Option<u32>>,
}

/// Collects each distinct table once and records which entries use it.
///
/// Two tables are the same when their contents are the same, regardless of
/// allocation. Keying on the `Arc` pointer alone would store separately
/// allocated but identical tables twice and bring back the file bloat this
/// format exists to avoid.
fn intern_tables(lifted: &LiftedTables) -> Result<InternedTables, String> {
    let mut interner = TableInterner::default();

    let constants = lifted
        .constants
        .iter()
        .map(|options| interner.intern(options))
        .collect::<Result<Vec<_>, _>>()?;
    let variables = lifted
        .variables
        .iter()
        .map(|options| interner.intern(options))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(InternedTables {
        tables: interner.tables,
        constants,
        variables,
    })
}

/// Content-addressed table storage for one encode.
#[derive(Debug, Default)]
struct TableInterner {
    tables: Vec<Arc<[BitOption]>>,
    /// Table indices keyed by content digest. A digest may collide, so each
    /// candidate is compared in full before it is reused.
    by_digest: HashMap<u64, Vec<usize>>,
}

impl TableInterner {
    /// The stored index for `options`, adding a new table when its contents
    /// were not stored yet. `Ok(None)` means an empty table.
    fn intern(&mut self, options: &Arc<[BitOption]>) -> Result<Option<u32>, String> {
        if options.is_empty() {
            return Ok(None);
        }

        let digest = table_digest(options);
        if let Some(candidates) = self.by_digest.get(&digest) {
            for &index in candidates {
                if self.tables[index].as_ref() == options.as_ref() {
                    return u32::try_from(index).map(Some).map_err(|_| table_limit());
                }
            }
        }

        let index = self.tables.len();
        let encoded = u32::try_from(index).map_err(|_| table_limit())?;
        self.tables.push(Arc::clone(options));
        self.by_digest.entry(digest).or_default().push(index);

        Ok(Some(encoded))
    }
}

/// The cache cannot index more distinct tables than a `u32`.
fn table_limit() -> String {
    "the definition has more distinct option tables than the cache can index".to_owned()
}

/// Reattaches the stored tables to a definition read back from the cache.
///
/// Returns `None` when an index is out of range or the counts disagree, which
/// means the payload does not describe this definition; the caller treats that
/// as a miss rather than showing a definition with the wrong option tables.
fn attach_tables(
    definition: &mut Definition,
    tables: &[Arc<[BitOption]>],
    constants: &[Option<u32>],
    variables: &[Option<u32>],
) -> Option<()> {
    if constants.len() != definition.constants.len()
        || variables.len() != definition.pc_variables.len()
    {
        return None;
    }

    for ((_, constant), index) in definition.constants.iter_mut().zip(constants) {
        constant.options = match index {
            Some(index) => Arc::clone(tables.get(usize::try_from(*index).ok()?)?),
            None => Arc::from([]),
        };
    }

    for ((_, variable), index) in definition.pc_variables.iter_mut().zip(variables) {
        variable.options = match index {
            Some(index) => Arc::clone(tables.get(usize::try_from(*index).ok()?)?),
            None => Arc::from([]),
        };
    }

    Some(())
}

/// One cache location and the key this open would look up.
pub(crate) struct DefinitionCache {
    directory: PathBuf,
    path: PathBuf,
    bases: IncludeBases,
    key: CacheKey,
}

impl DefinitionCache {
    /// Builds the lookup for one definition, or `None` when the key cannot be
    /// encoded (which would mean a bug in a fixed-size key). Used by tests
    /// that hand over non-canonical paths.
    #[cfg(test)]
    pub(crate) fn new(
        directory: &Path,
        base: &Path,
        definition_digest: [u8; 32],
        settings: &SettingsContext,
    ) -> Option<Self> {
        Self::with_canonical_base(
            directory,
            &IncludeBases::new(&[base.to_path_buf()]),
            definition_digest,
            settings,
        )
    }

    /// Same as [`Self::new`] when the caller already has the canonical bases,
    /// so one project open resolves the directories only once.
    pub(crate) fn with_canonical_base(
        directory: &Path,
        bases: &IncludeBases,
        definition_digest: [u8; 32],
        settings: &SettingsContext,
    ) -> Option<Self> {
        let key = CacheKey {
            definition: definition_digest,
            settings: settings_digest(settings)?,
            source: bases.digest(),
            spec_version: oxtuner_ini::MAX_SPEC_VERSION.to_bits(),
            parser_version: PARSER_VERSION,
            format_version: CACHE_FORMAT_VERSION,
        };
        let digest = postcard::to_allocvec(&key)
            .ok()
            .map(|bytes| hash::sha256(&bytes))?;
        let path = directory.join(format!("{}.defcache", hash::hex(&digest)));

        Some(Self {
            directory: directory.to_owned(),
            path,
            bases: bases.clone(),
            key,
        })
    }

    /// The file this key maps to, for logs and tests.
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Loads the newest valid entry whose includes still match, or `None`.
    ///
    /// Every rejection is a normal miss: the caller parses and may overwrite
    /// the file. Nothing here is allowed to make opening a project fail.
    pub(crate) fn load(&self) -> Option<Definition> {
        let bytes = self.read_file()?;
        let (header, payloads) = decode(&bytes)?;

        if header.key != self.key {
            tracing::debug!(
                path = %self.path.display(),
                "the definition cache key does not match"
            );
            return None;
        }

        let payloads = split_entries(&header, payloads)?;
        for (entry, payload) in header.entries.iter().zip(payloads) {
            if !self.includes_match(&entry.includes) {
                continue;
            }

            if checksum(payload) != entry.payload {
                tracing::debug!(
                    path = %self.path.display(),
                    "the definition cache payload is corrupt"
                );
                continue;
            }

            if let Some(definition) = decode_payload(payload, &self.path) {
                return Some(definition);
            }
        }

        tracing::debug!(
            path = %self.path.display(),
            "no definition cache entry matches the current include files"
        );
        None
    }

    /// Stores a freshly parsed definition, best effort.
    ///
    /// The newest include variant replaces any stored copy of the same include
    /// files and pushes the oldest variant out past [`KEEP_VARIANTS`]. The
    /// caller's definition is borrowed mutably only for the encode; a guard
    /// puts every table back before this returns, including when a
    /// serialization or write step fails.
    pub(crate) fn store(&self, definition: &mut Definition, includes: &[IncludeFingerprint]) {
        match self.write(definition, includes) {
            Ok(prune_needed) => {
                tracing::debug!(path = %self.path.display(), "the definition cache was written");

                // An existing usable file keeps its place in the directory, so
                // only a new key or a replaced unusable file can leave the
                // directory over the entry cap.
                if prune_needed {
                    prune(&self.directory);
                }
            }
            Err(error) => {
                tracing::debug!(
                    error = %error,
                    path = %self.path.display(),
                    "the definition cache was not written"
                );
            }
        }
    }

    /// Writes one include variant, keeping the variants already stored for
    /// this key.
    ///
    /// Returns whether the directory should be pruned: this write created the
    /// file or replaced one this build could not reuse.
    fn write(
        &self,
        definition: &mut Definition,
        includes: &[IncludeFingerprint],
    ) -> Result<bool, String> {
        let payload = {
            let lifted = LiftedDefinition::take(definition);
            let interned = intern_tables(lifted.lifted())?;

            postcard::to_allocvec(&CachePayloadRef {
                definition: lifted.definition(),
                tables: &interned.tables,
                constants: &interned.constants,
                variables: &interned.variables,
            })
            .map_err(|error| error.to_string())?
        };

        let existing = self.read_file();
        let created = existing.is_none();
        let kept = existing
            .as_deref()
            .and_then(|bytes| self.existing_variants(bytes));
        // A file from another build or a corrupt one is replaced here, so the
        // directory may already be over the entry cap even though no new file
        // appears.
        let replaced_unusable = !created && kept.is_none();
        let mut variants = kept.unwrap_or_default();

        variants.retain(|(stored, _)| stored != includes);
        variants.truncate(KEEP_VARIANTS.saturating_sub(1));
        variants.insert(0, (includes.to_vec(), payload));

        // Never write a file `load` would refuse as implausibly large: drop the
        // oldest variants until it fits, and refuse a single payload that does
        // not. A header over its own cap is retried the same way, so an
        // include-heavy key can still store its newest variant.
        let mut encoded = encode_variants(&self.key, &variants);
        while variants.len() > 1
            && !encoded
                .as_ref()
                .is_ok_and(|bytes| cache_file_size_fits(bytes))
        {
            variants.pop();
            encoded = encode_variants(&self.key, &variants);
        }
        let encoded = encoded?;
        if !cache_file_size_fits(&encoded) {
            return Err("the cache file would exceed the reader's size limit".to_owned());
        }

        fs::create_dir_all(&self.directory).map_err(|error| error.to_string())?;
        crate::atomic::write_derived(&self.path, &encoded).map_err(|error| error.to_string())?;

        Ok(created || replaced_unusable)
    }

    /// The include variants already stored under this key, newest first.
    ///
    /// A variant whose payload no longer matches its checksum is dropped: it
    /// cannot be served, and copying it forward would occupy one of the few
    /// variant slots.
    fn existing_variants(&self, bytes: &[u8]) -> Option<Vec<(Vec<IncludeFingerprint>, Vec<u8>)>> {
        let (header, payloads) = decode(bytes)?;
        if header.key != self.key {
            return None;
        }

        let payloads = split_entries(&header, payloads)?;
        Some(
            header
                .entries
                .into_iter()
                .zip(payloads)
                .filter(|(entry, payload)| checksum(payload) == entry.payload)
                .map(|(entry, payload)| (entry.includes, payload.to_vec()))
                .collect(),
        )
    }

    /// One bounded read, so a stray large file is never held in memory.
    fn read_file(&self) -> Option<Vec<u8>> {
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::debug!(
                        %error,
                        path = %self.path.display(),
                        "the definition cache could not be read"
                    );
                }
                return None;
            }
        };

        let mut bytes = Vec::with_capacity(64 * 1024);
        if file
            .take(MAX_CACHE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            tracing::debug!(path = %self.path.display(), "the definition cache could not be read");
            return None;
        }

        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CACHE_BYTES {
            tracing::debug!(
                path = %self.path.display(),
                bytes = bytes.len(),
                "the definition cache file is implausibly large"
            );
            return None;
        }

        Some(bytes)
    }

    fn includes_match(&self, includes: &[IncludeFingerprint]) -> bool {
        includes.iter().all(|include| include.matches(&self.bases))
    }
}

/// Deserializes one entry payload and validates it.
fn decode_payload(payload: &[u8], path: &Path) -> Option<Definition> {
    let decoded: CachePayload = match postcard::from_bytes(payload) {
        Ok(decoded) => decoded,
        Err(error) => {
            tracing::debug!(
                %error,
                path = %path.display(),
                "the definition cache payload is undecodable"
            );
            return None;
        }
    };

    let CachePayload {
        mut definition,
        tables,
        constants,
        variables,
    } = decoded;

    if attach_tables(&mut definition, &tables, &constants, &variables).is_none() {
        tracing::debug!(
            path = %path.display(),
            "the definition cache payload does not match the model it was written from"
        );
        return None;
    }

    if !definition.is_usable() {
        tracing::debug!(
            path = %path.display(),
            "the definition cache payload failed validation"
        );
        return None;
    }

    Some(definition)
}

/// A deterministic fingerprint of everything in the settings context.
///
/// The context is a `BTreeMap`/`BTreeSet` struct, so postcard emits its keys in
/// sorted order regardless of insertion order. Two contexts that resolve the
/// same flags therefore hash the same, and changing any override or INI
/// declaration changes the digest.
fn settings_digest(settings: &SettingsContext) -> Option<[u8; 32]> {
    postcard::to_allocvec(settings)
        .ok()
        .map(|bytes| hash::sha256(&bytes))
}

/// The offset basis of FNV-1a.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// The FNV-1a prime.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// One FNV-1a step.
fn fnv1a_step(hash: u64, byte: u8) -> u64 {
    (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME)
}

/// FNV-1a over the payload, for corruption detection.
fn checksum(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &byte in bytes {
        hash = fnv1a_step(hash, byte);
    }
    hash
}

/// Content digest for table interning.
///
/// A collision only costs one full comparison, so FNV-1a is enough.
fn table_digest(options: &[BitOption]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for option in options {
        for byte in option.value.to_le_bytes() {
            hash = fnv1a_step(hash, byte);
        }
        hash = fnv1a_step(hash, u8::from(option.hidden));

        for &byte in option.label.as_bytes() {
            hash = fnv1a_step(hash, byte);
        }

        // Separate labels so ("ab", "c") and ("a", "bc") differ; UTF-8 never
        // contains 0xff.
        hash = fnv1a_step(hash, 0xff);
    }
    hash
}

/// Encodes the header and concatenates the payloads in variant order.
fn encode_variants(
    key: &CacheKey,
    variants: &[(Vec<IncludeFingerprint>, Vec<u8>)],
) -> Result<Vec<u8>, String> {
    let mut entries = Vec::with_capacity(variants.len());
    for (includes, payload) in variants {
        entries.push(CacheEntryHeader {
            includes: includes.clone(),
            payload: checksum(payload),
            length: u32::try_from(payload.len())
                .map_err(|_| "the cache payload is larger than the envelope allows".to_owned())?,
        });
    }

    let mut encoded = encode(&CacheHeader {
        key: key.clone(),
        entries,
    })?;
    for (_, payload) in variants {
        encoded.extend_from_slice(payload);
    }

    Ok(encoded)
}

/// The envelope before the payloads: magic, the header length and the header.
fn encode(header: &CacheHeader) -> Result<Vec<u8>, String> {
    let header = postcard::to_allocvec(header).map_err(|error| error.to_string())?;
    if header.len() > MAX_HEADER_BYTES {
        return Err("the cache header is larger than the envelope format allows".to_owned());
    }

    let header_len = u32::try_from(header.len())
        .map_err(|_| "the cache header is larger than the envelope format allows".to_owned())?;

    let mut bytes = Vec::with_capacity(MAGIC.len() + 4 + header.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&header_len.to_le_bytes());
    bytes.extend_from_slice(&header);

    Ok(bytes)
}

/// The header length field as an index into the cache bytes.
#[expect(
    clippy::as_conversions,
    reason = "a u32 header length fits usize on every supported target"
)]
fn header_length(bytes: [u8; 4]) -> usize {
    u32::from_le_bytes(bytes) as usize
}

/// Splits a cache file into its header and payload region, rejecting bad
/// framing.
fn decode(bytes: &[u8]) -> Option<(CacheHeader, &[u8])> {
    let length_at = MAGIC.len();
    let header_at = length_at + 4;
    if bytes.len() < header_at || bytes.get(..length_at)? != MAGIC {
        return None;
    }

    let length = header_length(bytes[length_at..header_at].try_into().ok()?);
    if length == 0 || length > MAX_HEADER_BYTES {
        return None;
    }
    let header_end = header_at.checked_add(length)?;
    if header_end > bytes.len() {
        return None;
    }

    let header = postcard::from_bytes(&bytes[header_at..header_end]).ok()?;
    Some((header, &bytes[header_end..]))
}

/// The payload slice of each header entry, in header order.
fn split_entries<'a>(header: &CacheHeader, payloads: &'a [u8]) -> Option<Vec<&'a [u8]>> {
    let mut offset = 0usize;
    let mut slices = Vec::with_capacity(header.entries.len());

    for entry in &header.entries {
        let length = usize::try_from(entry.length).ok()?;
        let end = offset.checked_add(length)?;
        slices.push(payloads.get(offset..end)?);
        offset = end;
    }

    // A derived file has no room for trailing data; accepting it would let a
    // partially overwritten file pass as structurally sound.
    if offset != payloads.len() {
        return None;
    }

    Some(slices)
}

/// Removes the oldest entries once the directory holds more than the cap.
fn prune(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };

    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "defcache")
        })
        .filter_map(|path| {
            let modified = fs::metadata(&path).ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();

    if files.len() <= KEEP_ENTRIES {
        return;
    }

    files.sort_by_key(|(modified, _)| *modified);
    let excess = files.len() - KEEP_ENTRIES;
    for (_, path) in files.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

/// Collects the `#include` answers while the preprocessor resolves them.
pub(crate) struct IncludeRecorder {
    bases: IncludeBases,
    includes: RefCell<Vec<IncludeFingerprint>>,
}

impl IncludeRecorder {
    /// The caller passes already-canonical bases, so one project open resolves
    /// the directories only once.
    pub(crate) fn new(bases: &IncludeBases) -> Self {
        Self {
            bases: bases.clone(),
            includes: RefCell::new(Vec::new()),
        }
    }

    /// Resolves one include and records what it saw under its resolved path.
    pub(crate) fn resolve(&self, request: IncludeRequest<'_>) -> Option<Include> {
        let resolved = self.bases.resolve(request.path);
        // A missing file is still an input: the preprocessor reports its
        // absence, and a file created later must miss the cache. A refused
        // name keeps a separator-normalized spelling, so both ways of writing
        // it share one cache key.
        let (base, written, canonical) = resolved.as_ref().map_or_else(
            || {
                let written = normalize_include_name(request.path)
                    .unwrap_or_else(|| request.path.replace('\\', "/"));
                (u16::MAX, written.clone(), written)
            },
            |resolved| {
                (
                    resolved.base,
                    resolved.requested.clone(),
                    resolved.path.clone(),
                )
            },
        );
        let fingerprint = IncludeFingerprint::new(
            base,
            &written,
            &canonical,
            resolved.as_ref().map(|resolved| resolved.text.as_str()),
        );

        let mut includes = self.includes.borrow_mut();
        // A file included twice is one input; keeping the first record is
        // enough because both resolutions saw the same bytes.
        if !includes.iter().any(|include| {
            include.base == base && include.path == written && include.identity == canonical
        }) {
            includes.push(fingerprint);
        }

        resolved.map(|resolved| Include {
            path: resolved.path,
            text: resolved.text,
        })
    }

    pub(crate) fn finish(self) -> Vec<IncludeFingerprint> {
        self.includes.into_inner()
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "unit tests may unwrap; a failed call is a failed test"
    )]
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn include(path: &str) -> IncludeRequest<'_> {
        IncludeRequest {
            path,
            from: None,
            depth: 0,
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "oxtuner-defcache-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn settings() -> SettingsContext {
        SettingsContext::new().with_overrides([("CELSIUS", true)])
    }

    fn definition() -> Definition {
        oxtuner_ini::parse_str(
            "[MegaTune]\nsignature = \"cache test\"\nqueryCommand = \"Q\"\n\n[Constants]\nnPages = 1\npageSize = 8\npage = 1\nreqFuel = scalar, U08, 0, \"\", 1, 0, 0, 255, 0\n",
            &SettingsContext::new(),
        )
        .expect("parses")
    }

    fn shared_definition() -> Definition {
        oxtuner_ini::parse_str(
            "[MegaTune]\nsignature = \"cache test\"\nqueryCommand = \"Q\"\n\n[Constants]\nnPages = 1\npageSize = 8\npage = 1\n#define opts = \"A\", \"B\"\nfirst = bits, U08, 0, [0:1], $opts\nsecond = bits, U08, 1, [0:1], $opts\n",
            &SettingsContext::new(),
        )
        .expect("parses")
    }

    /// Rewrites the key of a valid stored file, to model a build change.
    fn rewrite_key(path: &Path, key: CacheKey) {
        let bytes = fs::read(path).unwrap();
        let (header, payloads) = decode(&bytes).unwrap();
        let mut encoded = encode(&CacheHeader {
            key,
            entries: header.entries,
        })
        .unwrap();
        encoded.extend_from_slice(payloads);
        fs::write(path, encoded).unwrap();
    }

    /// Writes one entry with a payload the writer would not normally produce.
    fn write_single_entry(
        cache: &DefinitionCache,
        payload: &[u8],
        includes: &[IncludeFingerprint],
    ) {
        let header = CacheHeader {
            key: cache.key.clone(),
            entries: vec![CacheEntryHeader {
                includes: includes.to_vec(),
                payload: checksum(payload),
                length: u32::try_from(payload.len()).expect("a test payload fits"),
            }],
        };
        let mut encoded = encode(&header).expect("encodes");
        encoded.extend_from_slice(payload);
        fs::write(cache.path(), encoded).unwrap();
    }

    #[test]
    fn a_stored_definition_round_trips() {
        let root = temp_dir("roundtrip");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");

        assert!(cache.load().is_none(), "a first open is a miss");

        let mut definition = definition();
        cache.store(&mut definition, &[]);
        let loaded = cache.load().expect("a second open is a hit");

        assert_eq!(loaded, definition);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_different_parser_or_format_version_is_a_miss() {
        let root = temp_dir("versions");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");
        cache.store(&mut definition(), &[]);

        let changed = CacheKey {
            definition: cache.key.definition,
            settings: cache.key.settings,
            source: cache.key.source,
            spec_version: cache.key.spec_version,
            parser_version: cache.key.parser_version + 1,
            format_version: cache.key.format_version,
        };
        assert_ne!(changed, cache.key);
        rewrite_key(cache.path(), changed);
        assert!(
            cache.load().is_none(),
            "an incompatible cache must not be served"
        );

        let changed = CacheKey {
            definition: cache.key.definition,
            settings: cache.key.settings,
            source: cache.key.source,
            spec_version: cache.key.spec_version,
            parser_version: cache.key.parser_version,
            format_version: cache.key.format_version + 1,
        };
        rewrite_key(cache.path(), changed);
        assert!(
            cache.load().is_none(),
            "an incompatible cache must not be served"
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_corrupt_file_is_a_miss_and_is_replaced() {
        let root = temp_dir("corrupt");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");
        cache.store(&mut definition(), &[]);

        fs::write(cache.path(), b"not a cache").unwrap();
        assert!(cache.load().is_none());

        cache.store(&mut definition(), &[]);
        assert_eq!(cache.load(), Some(definition()));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_changed_include_is_a_miss() {
        let root = temp_dir("include");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("extra.inc"), "included = 1\n").unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n#include extra.inc\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");

        let canonical_base = fs::canonicalize(&base).expect("canonical base");
        let recorder =
            IncludeRecorder::new(&IncludeBases::new(std::slice::from_ref(&canonical_base)));
        assert!(recorder.resolve(include("extra.inc")).is_some());
        assert!(recorder.resolve(include("missing.inc")).is_none());
        let includes = recorder.finish();
        cache.store(&mut definition(), &includes);
        assert!(cache.load().is_some());

        fs::write(base.join("extra.inc"), "included = 2\n").unwrap();
        assert!(cache.load().is_none(), "an include change must invalidate");

        fs::write(base.join("extra.inc"), "included = 1\n").unwrap();
        fs::write(base.join("missing.inc"), "appeared = 1\n").unwrap();
        assert!(
            cache.load().is_none(),
            "an include that was missing is an input too"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn switching_between_include_contents_hits_both_variants() {
        let root = temp_dir("include-variants");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n#include extra.inc\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");

        let canonical_base = fs::canonicalize(&base).expect("canonical base");
        let bases = IncludeBases::new(std::slice::from_ref(&canonical_base));

        let store = |text: &str| {
            fs::write(base.join("extra.inc"), text).unwrap();
            let recorder = IncludeRecorder::new(&bases);
            assert!(recorder.resolve(include("extra.inc")).is_some());
            cache.store(&mut definition(), &recorder.finish());
        };

        store("included = 1\n");
        store("included = 2\n");

        fs::write(base.join("extra.inc"), "included = 1\n").unwrap();
        assert!(cache.load().is_some(), "the first variant must still hit");

        fs::write(base.join("extra.inc"), "included = 2\n").unwrap();
        assert!(cache.load().is_some(), "the second variant must hit");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_oldest_include_variant_is_dropped() {
        let root = temp_dir("include-variant-cap");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n#include extra.inc\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");

        let canonical_base = fs::canonicalize(&base).expect("canonical base");
        let bases = IncludeBases::new(std::slice::from_ref(&canonical_base));

        let store = |index: usize| {
            fs::write(base.join("extra.inc"), format!("included = {index}\n")).unwrap();
            let recorder = IncludeRecorder::new(&bases);
            assert!(recorder.resolve(include("extra.inc")).is_some());
            cache.store(&mut definition(), &recorder.finish());
        };

        for index in 0..=KEEP_VARIANTS {
            store(index);
        }

        fs::write(base.join("extra.inc"), "included = 0\n").unwrap();
        assert!(cache.load().is_none(), "the oldest variant was dropped");

        fs::write(
            base.join("extra.inc"),
            format!("included = {KEEP_VARIANTS}\n"),
        )
        .unwrap();
        assert!(cache.load().is_some(), "the newest variant is kept");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_corrupt_variant_does_not_hide_a_valid_one() {
        let root = temp_dir("corrupt-variant");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");
        cache.store(&mut definition(), &[]);

        // Two entries with the same include set, as `store` never writes: the
        // first one is corrupted so the loader has to reach the second.
        let raw = fs::read(cache.path()).unwrap();
        let (header, payloads) = decode(&raw).unwrap();
        let entry = &header.entries[0];
        let payload = payloads.to_vec();
        let mut encoded = encode(&CacheHeader {
            key: cache.key.clone(),
            entries: vec![
                CacheEntryHeader {
                    includes: entry.includes.clone(),
                    payload: entry.payload,
                    length: entry.length,
                },
                CacheEntryHeader {
                    includes: entry.includes.clone(),
                    payload: entry.payload,
                    length: entry.length,
                },
            ],
        })
        .unwrap();
        encoded.extend_from_slice(&payload);
        encoded.extend_from_slice(&payload);

        let first_payload = encoded.len() - 2 * payload.len();
        encoded[first_payload] ^= 0xff;
        fs::write(cache.path(), encoded).unwrap();

        assert!(
            cache.load().is_some(),
            "a corrupt variant must not hide a valid one"
        );

        fs::remove_dir_all(&root).unwrap();
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_framing_never_panics(
            lengths in proptest::collection::vec(0u32..16, 0..8),
            tail in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..64),
        ) {
            let header = CacheHeader {
                key: CacheKey {
                    definition: [0; 32],
                    settings: [0; 32],
                    source: [0; 32],
                    spec_version: 0,
                    parser_version: 0,
                    format_version: 0,
                },
                entries: lengths
                    .into_iter()
                    .map(|length| CacheEntryHeader {
                        includes: Vec::new(),
                        payload: 0,
                        length,
                    })
                    .collect(),
            };
            let mut bytes = encode(&header).expect("a fixed header encodes");
            bytes.extend_from_slice(&tail);

            if let Some((header, payloads)) = decode(&bytes) {
                let _ = split_entries(&header, payloads);
            }
        }
    }

    #[test]
    fn a_nested_include_change_is_a_cache_miss() {
        let root = temp_dir("nested-include");
        let base = root.join("projectCfg");
        fs::create_dir_all(base.join("engine")).unwrap();
        fs::write(base.join("engine/config.inc"), "#include engine/pins.inc\n").unwrap();
        fs::write(base.join("engine/pins.inc"), "pin = 1\n").unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n#include engine/config.inc\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");

        let canonical_base = fs::canonicalize(&base).expect("canonical base");
        let recorder =
            IncludeRecorder::new(&IncludeBases::new(std::slice::from_ref(&canonical_base)));
        let config_file = recorder
            .resolve(include("engine/config.inc"))
            .expect("the config include resolves");
        assert_eq!(config_file.path, "engine/config.inc");
        // The second file is written root-relative inside the first, so its
        // resolved path stays engine/pins.inc instead of becoming pins.inc.
        let resolver = |request: IncludeRequest<'_>| recorder.resolve(request);
        oxtuner_ini::preprocess(&config_file.text, &SettingsContext::new(), Some(&resolver))
            .expect("the nested include resolves");
        let includes = recorder.finish();
        assert!(
            includes.iter().any(|item| item.path == "engine/pins.inc"),
            "fingerprints use resolved paths: {includes:?}"
        );
        cache.store(&mut definition(), &includes);
        assert!(cache.load().is_some());

        fs::write(base.join("engine/pins.inc"), "pin = 2\n").unwrap();
        assert!(
            cache.load().is_none(),
            "a change to the nested include must invalidate"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_nested_bare_include_is_not_relative_to_its_own_directory() {
        // The supported rule (TunerStudio spec §7.3.2) resolves from the
        // definition base, so `pins.inc` written in engine/config.inc means
        // projectCfg/pins.inc, not projectCfg/engine/pins.inc.
        let root = temp_dir("nested-root-relative");
        let base = root.join("projectCfg");
        fs::create_dir_all(base.join("engine")).unwrap();
        fs::write(base.join("engine/config.inc"), "#include pins.inc\n").unwrap();
        fs::write(base.join("engine/pins.inc"), "pin = 1\n").unwrap();

        let canonical_base = fs::canonicalize(&base).expect("canonical base");
        let recorder =
            IncludeRecorder::new(&IncludeBases::new(std::slice::from_ref(&canonical_base)));
        let resolver = |request: IncludeRequest<'_>| recorder.resolve(request);
        let preprocessed = oxtuner_ini::preprocess(
            "#include engine/config.inc\n",
            &SettingsContext::new(),
            Some(&resolver),
        )
        .expect("preprocesses");

        let diagnostic = preprocessed
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "include-not-found")
            .expect("the bare nested include does not resolve from the includer's directory");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/config.inc"));
        assert_eq!(diagnostic.line, Some(1));

        let includes = recorder.finish();
        assert_eq!(
            includes
                .iter()
                .map(|include| (include.path.as_str(), include.sha256.is_none()))
                .collect::<Vec<_>>(),
            [("engine/config.inc", false), ("pins.inc", true)],
            "the root-relative spelling is the only include input recorded"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_backslash_spelling_is_recorded_as_a_slash_path() {
        let root = temp_dir("backslash-include");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let recorder = IncludeRecorder::new(&IncludeBases::new(&[
            fs::canonicalize(&base).expect("canonical base")
        ]));
        assert!(recorder.resolve(include("engine\\pins.inc")).is_none());
        let includes = recorder.finish();
        assert_eq!(includes.len(), 1);
        assert_eq!(includes[0].path, "engine/pins.inc");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_backslash_include_resolves_and_parses() {
        let root = temp_dir("backslash-parsed");
        let base = root.join("projectCfg");
        fs::create_dir_all(base.join("engine")).unwrap();
        fs::write(
            base.join("engine/pins.inc"),
            "[Constants]\nnPages = 1\npageSize = 64\npage = 1\npinValue = scalar, U08, 0, \"\", 1, 0, 0, 255, 0\n",
        )
        .unwrap();
        let recorder = IncludeRecorder::new(&IncludeBases::new(&[
            fs::canonicalize(&base).expect("canonical base")
        ]));
        let resolver = |request: IncludeRequest<'_>| recorder.resolve(request);

        let definition = oxtuner_ini::parse_str_with_source(
            "[MegaTune]\nsignature = \"cache test\"\n#include engine\\pins.inc\n",
            &settings(),
            "speeduino.ini",
            &resolver,
        )
        .expect("the backslash include parses");

        assert!(
            definition.constants.contains("pinValue"),
            "the included file's constants join the definition"
        );
        let includes = recorder.finish();
        assert_eq!(includes.len(), 1);
        assert_eq!(includes[0].path, "engine/pins.inc");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_oldest_entries_are_pruned() {
        let root = temp_dir("prune");
        for index in 0..KEEP_ENTRIES + 4 {
            let path = root.join(format!("{index}.defcache"));
            fs::write(&path, b"x").unwrap();
            let seconds = u64::try_from(index).unwrap_or(u64::MAX);
            let stamp = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(stamp)
                .unwrap();
        }

        prune(&root);

        let remaining = fs::read_dir(&root).unwrap().count();
        assert_eq!(remaining, KEEP_ENTRIES);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_shared_option_table_is_written_once_and_comes_back_shared() {
        let root = temp_dir("shared-checksum");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");

        let mut definition = shared_definition();
        let first = Arc::clone(&definition.constant("first").expect("first").options);
        let second = Arc::clone(&definition.constant("second").expect("second").options);
        assert!(Arc::ptr_eq(&first, &second), "the parser shares the table");

        cache.store(&mut definition, &[]);
        let loaded = cache.load().expect("a stored definition is a hit");

        let first = Arc::clone(&loaded.constant("first").expect("first").options);
        let second = Arc::clone(&loaded.constant("second").expect("second").options);
        assert!(
            Arc::ptr_eq(&first, &second),
            "the cache must not duplicate a table that the parser shared"
        );
        assert_eq!(
            &*first,
            &*definition.constant("first").expect("first").options
        );
        assert_eq!(loaded, definition, "the rest of the model is unchanged");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn separately_allocated_tables_with_the_same_content_are_stored_once() {
        let root = temp_dir("content-intern");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");

        let mut definition = shared_definition();
        let table = Arc::clone(&definition.constant("first").expect("first").options);
        let separate: Arc<[BitOption]> = table.iter().cloned().collect();
        for (_, constant) in definition.constants.iter_mut() {
            if constant.name == "second" {
                constant.options = Arc::clone(&separate);
            }
        }
        let first = Arc::clone(&definition.constant("first").expect("first").options);
        let second = Arc::clone(&definition.constant("second").expect("second").options);
        assert!(
            !Arc::ptr_eq(&first, &second),
            "the test needs two separate allocations"
        );

        cache.store(&mut definition, &[]);
        let loaded = cache.load().expect("a stored definition is a hit");

        let first = Arc::clone(&loaded.constant("first").expect("first").options);
        let second = Arc::clone(&loaded.constant("second").expect("second").options);
        assert!(
            Arc::ptr_eq(&first, &second),
            "equal tables are stored once and come back shared"
        );
        assert_eq!(loaded, definition, "the model is unchanged");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_payload_that_does_not_describe_the_model_is_a_miss() {
        let root = temp_dir("mismatched-payload");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");

        let mut definition = shared_definition();
        let payload = {
            let lifted = LiftedDefinition::take(&mut definition);
            let interned = intern_tables(lifted.lifted()).expect("interning succeeds");

            // One index short: the payload no longer describes this definition.
            let constants = interned.constants[..interned.constants.len() - 1].to_vec();
            postcard::to_allocvec(&CachePayloadRef {
                definition: lifted.definition(),
                tables: &interned.tables,
                constants: &constants,
                variables: &interned.variables,
            })
            .expect("encodes")
        };
        write_single_entry(&cache, &payload, &[]);

        assert!(
            cache.load().is_none(),
            "a payload whose indices do not match the model must not be served"
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_payload_in_the_previous_format_is_a_miss() {
        // An entry written by the previous build has the old magic and the
        // single-entry layout. It must miss before anything is interpreted.
        #[derive(Serialize)]
        struct PreviousHeader {
            key: CacheKey,
            includes: Vec<IncludeFingerprint>,
            payload: u64,
        }

        let root = temp_dir("old-format");
        let base = root.join("projectCfg");
        fs::create_dir_all(&base).unwrap();
        let bytes = b"[MegaTune]\nsignature = \"cache test\"\n";
        let cache =
            DefinitionCache::new(&root, &base, hash::sha256(bytes), &settings()).expect("key");

        let payload = postcard::to_allocvec(&definition()).expect("encodes");
        let header = postcard::to_allocvec(&PreviousHeader {
            key: cache.key.clone(),
            includes: Vec::new(),
            payload: checksum(&payload),
        })
        .expect("encodes");

        let mut encoded = Vec::new();
        encoded.extend_from_slice(b"OXDEFN01");
        encoded.extend_from_slice(&u32::try_from(header.len()).unwrap().to_le_bytes());
        encoded.extend_from_slice(&header);
        encoded.extend_from_slice(&payload);
        fs::write(cache.path(), encoded).unwrap();

        assert!(
            cache.load().is_none(),
            "an entry in the previous format must not be served"
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn lifting_restores_the_tables_on_every_path() {
        let mut definition = shared_definition();
        {
            let lifted = LiftedDefinition::take(&mut definition);
            let first = lifted.definition().constant("first").expect("first");
            assert!(first.options.is_empty(), "the encode sees lifted tables");
        }

        let first = definition.constant("first").expect("first");
        assert!(
            !first.options.is_empty(),
            "the guard puts the tables back on drop"
        );
    }
}
