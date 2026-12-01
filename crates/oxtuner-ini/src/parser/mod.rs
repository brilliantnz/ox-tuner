//! Pass 2–4: sections → resolved model → frozen [`Definition`].
//!
//! Sections are dispatched in document order, line by line, because the
//! dialect is order sensitive: a constant referenced in another constant's
//! expression must be declared earlier, and `[PcVariables]` load before
//! `[Constants]` on purpose (reference §Section load order).
//!
//! A second header with the same name continues the open section builder. Its
//! lines are read where they sit in the document, not moved up to the first
//! block. That keeps order-sensitive readings honest: a block between the two
//! headers sees the model the first one left behind. The `merged-section` note
//! is written on the repeated header and names both header lines.
//!
//! Diagnostics are flushed after each block, and a sink's final work runs
//! after that section's last block, so the report follows source order instead
//! of being grouped by section name. Parse-stage diagnostics carry the source
//! path from their [`SourcePos`]. Final validation resolves the file through a
//! `(section, line)` map built while parsing, leaving it unset only when that
//! line is ambiguous between included files. Coverage is recorded once, in
//! first-appearance order.
//!
//! Nothing here panics. A section this build does not model is kept verbatim in
//! [`Definition::unsupported`]; a key inside a known section that we do not
//! understand is reported once and left out of the model.

mod channels;
mod constants;
mod dashboard;
mod dialogs;
mod editors;
mod misc;
mod sections;
mod validation;

use std::collections::{BTreeSet, HashMap, hash_map::Entry};
use std::sync::Arc;

use crate::error::{Diagnostic, IniError, Severity, extend_bounded, push_bounded};
use crate::model::{Coverage, Definition, SectionCoverage};
use crate::preprocess::{Expander, IncludeResolver, LogicalLine, SourceFile, SourceId, SourcePos};
use crate::settings::SettingsContext;
use crate::source;

/// The highest `iniSpecVersion` this build can read.
///
/// A file that declares a newer spec must fail loudly rather than be
/// half-parsed, the way the reference application refuses it.
pub const MAX_SPEC_VERSION: f64 = 3.80;

/// Version of the parser's output contract.
///
/// Part of the definition cache key, pinned at its initial value while the app
/// is experimental. A grammar fix, a new section or a changed default does not
/// bump it: delete the cache folder and let the app re-parse instead.
pub const PARSER_VERSION: u32 = 1;

/// Parses bytes into a frozen definition.
///
/// # Errors
///
/// Returns [`IniError`] when the definition has a structural problem, such as a
/// missing signature or an unbalanced conditional block.
pub fn parse_bytes(bytes: &[u8], settings: &SettingsContext) -> Result<Definition, IniError> {
    let decoded = source::decode(bytes);
    assemble(
        &decoded.text,
        settings,
        None,
        None,
        decoded.diagnostic.into_iter().collect(),
    )
}

/// Parses text into a frozen definition.
///
/// # Errors
///
/// Returns [`IniError`] when the definition has a structural problem, such as a
/// missing signature or an unbalanced conditional block.
pub fn parse_str(text: &str, settings: &SettingsContext) -> Result<Definition, IniError> {
    assemble(text, settings, None, None, Vec::new())
}

/// Parses text, inlining `#include` files through `resolver`.
///
/// # Errors
///
/// Returns [`IniError`] when the definition has a structural problem, or when
/// an included file cannot be preprocessed.
pub fn parse_str_with_includes(
    text: &str,
    settings: &SettingsContext,
    resolver: IncludeResolver<'_>,
) -> Result<Definition, IniError> {
    assemble(text, settings, None, Some(resolver), Vec::new())
}

/// Parses named text, inlining `#include` files through `resolver`.
///
/// `source_name` appears in diagnostics from the top file and seeds the include
/// cycle stack. Include resolution stays root-relative through the resolver;
/// see [`crate::preprocess`]. The unnamed entry points above keep the original
/// diagnostic text.
///
/// # Errors
///
/// Returns [`IniError`] when the definition has a structural problem, or when
/// an included file cannot be preprocessed.
pub fn parse_str_with_source(
    text: &str,
    settings: &SettingsContext,
    source_name: &str,
    resolver: IncludeResolver<'_>,
) -> Result<Definition, IniError> {
    assemble(
        text,
        settings,
        Some(source_name),
        Some(resolver),
        Vec::new(),
    )
}

/// Drops this parse's literal intern table when `assemble` leaves, on both the
/// success and error paths. The `Arc<str>` values it handed out stay alive in
/// the returned definition.
struct TextScope;

impl Drop for TextScope {
    fn drop(&mut self) {
        crate::model::clear_text_cache();
    }
}

fn assemble(
    text: &str,
    settings: &SettingsContext,
    source_name: Option<&str>,
    includes: Option<IncludeResolver<'_>>,
    extra_diagnostics: Vec<Diagnostic>,
) -> Result<Definition, IniError> {
    let _text_scope = TextScope;

    let preprocessed = {
        let _span = tracing::debug_span!("ini_preprocess").entered();
        crate::preprocess::preprocess_with_source(text, settings, source_name, includes)?
    };

    let mut definition = Definition::empty();
    definition.defines = preprocessed.defines.clone();
    definition
        .tested_flags
        .clone_from(preprocessed.settings.tested_flags());
    definition.active_flags = preprocessed.settings.active_flags();
    extend_bounded(&mut definition.diagnostics, extra_diagnostics);
    extend_bounded(
        &mut definition.diagnostics,
        preprocessed.diagnostics.iter().cloned(),
    );

    let expander = Expander::new(&preprocessed.defines);
    for name in expander.truncated_defines() {
        push_bounded(
            &mut definition.diagnostics,
            Diagnostic::whole_file(
                Severity::Warning,
                "fields-truncated",
                format!(
                    "`#define {name}` expands past the field cap; references to it are left unexpanded"
                ),
            ),
        );
    }

    let (coverage, origins) = {
        let _span = tracing::debug_span!("ini_parse_sections").entered();
        parse_sections(
            &mut definition,
            &preprocessed.lines,
            &preprocessed.sources,
            &expander,
        )
    };
    definition.coverage = coverage;

    let _span = tracing::debug_span!("ini_resolve_validate").entered();

    if definition.signature.is_empty() {
        return Err(IniError::new(vec![Diagnostic::whole_file(
            Severity::Error,
            "missing-signature",
            "the definition has no `signature` in `[MegaTune]` or `[TunerStudio]`",
        )]));
    }

    if let Some(version) = definition.spec_version
        && version > MAX_SPEC_VERSION
    {
        return Err(IniError::new(vec![Diagnostic::whole_file(
            Severity::Error,
            "unsupported-spec",
            format!(
                "the definition declares iniSpecVersion {version}; this build supports up to \
                 {MAX_SPEC_VERSION} — update ox-tuner instead of reading it partially"
            ),
        )]));
    }

    finalize(&mut definition, &preprocessed.sources, &origins);
    Ok(definition)
}

/// Source positions of the entries that validation reports on.
///
/// Frozen model entries keep only a local line number, and an included file
/// restarts its own numbering, so a diagnostic built after the parse needs the
/// position the parser saw. This map lives for one parse: a definition loaded
/// from the cache already carries the diagnostics it produced.
#[derive(Default)]
struct ValidationOrigins {
    constants: HashMap<String, SourcePos>,
    pc_variables: HashMap<String, SourcePos>,
    tables: HashMap<String, SourcePos>,
    curves: HashMap<String, SourcePos>,
    /// The file of every understood line, keyed by the lowercased section name
    /// and the local line. Final validation still names entries only by
    /// `(section, line)`, so this is what keeps an include's file identity.
    ///
    /// Two files can write the same section on the same local line. The entry
    /// then holds `None`, and a diagnostic falls back to no source rather than
    /// naming a file that may be the wrong one.
    lines: HashMap<(String, u32), Option<SourceId>>,
}

impl ValidationOrigins {
    /// Records the file of every understood line in one section.
    ///
    /// Only a parse that can mix files needs this: with one source the line is
    /// unambiguous, and `locate_entry` falls back to that file directly.
    fn add_lines(&mut self, section: &str, understood: &BTreeSet<SourcePos>) {
        let key = section.to_ascii_lowercase();

        for position in understood {
            match self.lines.entry((key.clone(), position.line)) {
                Entry::Vacant(entry) => {
                    entry.insert(Some(position.source));
                }
                Entry::Occupied(mut entry) => {
                    if *entry.get() != Some(position.source) {
                        entry.insert(None);
                    }
                }
            }
        }
    }

    /// Adds the positions one section parser recorded, if validation reads them.
    fn add_section(&mut self, section: &str, origins: HashMap<String, SourcePos>) {
        let target = match section.to_ascii_lowercase().as_str() {
            "constants" => &mut self.constants,
            "pcvariables" => &mut self.pc_variables,
            "tableeditor" => &mut self.tables,
            "curveeditor" => &mut self.curves,
            _ => return,
        };

        target.extend(origins);
    }

    /// The path of the file a section-and-line pair came from, when it is
    /// unambiguous.
    fn source<'a>(&self, sources: &'a [SourceFile], section: &str, line: u32) -> Option<&'a str> {
        // A single-source parse cannot be ambiguous, and a named one still
        // knows its file even though no line map was built.
        if let [file] = sources {
            return file.path.as_deref();
        }

        let key = (section.to_ascii_lowercase(), line);
        let source = self.lines.get(&key).copied().flatten()?;

        sources
            .get(source.index())
            .and_then(|file| file.path.as_deref())
    }
}

/// The source path and line a validation diagnostic names.
///
/// Falls back to the entry's local line when the parser recorded no position.
/// A single-source parse has no ambiguity: the line belongs to that file, so
/// no position had to be recorded. A multi-source fallback keeps the shape a
/// diagnostic had before provenance was kept.
fn locate_entry<'a>(
    sources: &'a [SourceFile],
    position: Option<&SourcePos>,
    line: u32,
) -> (Option<&'a str>, u32) {
    if let Some(position) = position {
        let path = sources
            .get(position.source.index())
            .and_then(|file| file.path.as_deref());

        return (path, position.line);
    }

    if sources.len() == 1 {
        return (sources[0].path.as_deref(), line);
    }

    (None, line)
}

/// Dispatches every section block in document order and returns its coverage.
fn parse_sections(
    definition: &mut Definition,
    lines: &[LogicalLine],
    sources: &[SourceFile],
    expander: &Expander<'_>,
) -> (Coverage, ValidationOrigins) {
    let blocks = section_blocks(lines);
    // A parse with one source file needs no provenance map: every local line
    // belongs to that file. Only an included chain can make a line ambiguous.
    let record_origins = sources.len() > 1;
    let sources: Arc<[SourceFile]> = Arc::from(sources);

    // A sink's final work can itself emit diagnostics, so run it after that
    // section's last block rather than after every other section is fed. That
    // keeps those notes in source order too. Coverage is still recorded once,
    // in first-appearance order.
    let mut last_blocks: HashMap<String, usize> = HashMap::new();
    for (index, block) in blocks.iter().enumerate().rev() {
        last_blocks
            .entry(block.name.to_ascii_lowercase())
            .or_insert(index);
    }

    let mut coverage = Coverage::default();
    let mut slots: HashMap<String, SectionSlot> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for (block_index, block) in blocks.iter().enumerate() {
        let key = block.name.to_ascii_lowercase();
        let (slot, is_last_block) = match slots.entry(key) {
            Entry::Occupied(entry) => {
                let last = last_blocks.get(entry.key()).copied().unwrap_or(block_index);
                (entry.into_mut(), last == block_index)
            }
            Entry::Vacant(entry) => {
                let last = last_blocks.get(entry.key()).copied().unwrap_or(block_index);
                let first_pos = block.header.unwrap_or_default();
                let slot =
                    SectionSlot::new(block.name, &sources, first_pos, entry.key(), record_origins);
                order.push(entry.key().clone());
                (entry.insert(slot), last == block_index)
            }
        };

        if slot.headers >= 1 {
            // The first header may live in another file, where line numbers
            // restart. Name that file so the reference is unambiguous.
            let first = match slot.parser.path(slot.first_pos) {
                Some(path) => format!("line {} in {path}", slot.first_pos.line),
                None => format!("line {}", slot.first_pos.line),
            };
            slot.parser.note(
                "merged-section",
                format!(
                    "`[{}]` is declared again here; its entries continue the block at {first}",
                    block.name
                ),
                block.header.unwrap_or(slot.first_pos),
            );
        }
        slot.headers += 1;

        slot.sink
            .feed(definition, &mut slot.parser, &block.lines, expander);
        slot.parser.flush_diagnostics(definition);

        if is_last_block {
            slot.sink.finish(definition, &mut slot.parser);
            slot.parser.flush_diagnostics(definition);
        }
    }

    for key in &order {
        let slot = slots.get(key).expect("every ordered name has a slot");
        slot.parser.finish_coverage(&mut coverage);
    }

    let mut origins = ValidationOrigins::default();
    for (section, mut slot) in slots {
        // The understood set is consumed before the name-keyed origins so the
        // two borrows do not overlap.
        let understood = std::mem::take(&mut slot.parser.understood);
        if record_origins {
            origins.add_lines(&section, &understood);
        }
        let named = slot.parser.take_origins();
        origins.add_section(&section, named);
    }

    (coverage, origins)
}

/// One `[section]` header and the lines that follow it, in document order.
///
/// Text before the first header is the preamble and has no header line. Real
/// files use one block per section, but a repeated header gets its own block so
/// its lines are read at their document position. The slot below keeps the
/// builder alive across all blocks with the same name.
struct SectionBlock<'a> {
    name: &'a str,
    header: Option<SourcePos>,
    lines: Vec<(SourcePos, &'a str)>,
}

fn section_blocks(lines: &[LogicalLine]) -> Vec<SectionBlock<'_>> {
    let mut blocks = vec![SectionBlock {
        name: "",
        header: None,
        lines: Vec::new(),
    }];

    for line in lines {
        if let Some(name) = section_header(&line.text) {
            blocks.push(SectionBlock {
                name,
                header: Some(line.pos),
                lines: Vec::new(),
            });
            continue;
        }
        blocks
            .last_mut()
            .expect("the preamble block is always present")
            .lines
            .push((line.pos, line.text.as_str()));
    }

    blocks
}

fn section_header(text: &str) -> Option<&str> {
    let text = text.trim_ascii();
    let inner = text.strip_prefix('[')?.strip_suffix(']')?;
    Some(inner.trim_ascii())
}

/// The persistent builder for one section name.
struct SectionSlot {
    parser: SectionParser,
    sink: Box<dyn SectionSink>,
    headers: usize,
    first_pos: SourcePos,
}

impl SectionSlot {
    fn new(
        name: &str,
        sources: &Arc<[SourceFile]>,
        first_pos: SourcePos,
        key: &str,
        record_origins: bool,
    ) -> Self {
        Self {
            parser: SectionParser::new(name, sources, record_origins),
            sink: new_sink(name, key),
            headers: 0,
            first_pos,
        }
    }
}

/// The per-block half of a section parser. State that must survive a repeated
/// header lives here, not in the parser, so the dispatch loop can keep one
/// builder per section name.
pub(crate) trait SectionSink {
    fn feed(
        &mut self,
        definition: &mut Definition,
        section: &mut SectionParser,
        lines: &[(SourcePos, &str)],
        expander: &Expander<'_>,
    );

    /// Runs once, after the last block with this section name.
    fn finish(&mut self, _definition: &mut Definition, _section: &mut SectionParser) {}
}

/// Adapts a section parser with no cross-block state to [`SectionSink`].
struct FnSink(fn(&mut Definition, &mut SectionParser, &[(SourcePos, &str)], &Expander<'_>));

impl SectionSink for FnSink {
    fn feed(
        &mut self,
        definition: &mut Definition,
        section: &mut SectionParser,
        lines: &[(SourcePos, &str)],
        expander: &Expander<'_>,
    ) {
        (self.0)(definition, section, lines, expander);
    }
}

/// An unknown section: raw lines accumulate across repeated headers and become
/// one [`UnsupportedSection`] at the end of the document.
struct UnknownSink {
    name: String,
    lines: Vec<String>,
}

impl SectionSink for UnknownSink {
    fn feed(
        &mut self,
        _definition: &mut Definition,
        section: &mut SectionParser,
        lines: &[(SourcePos, &str)],
        _expander: &Expander<'_>,
    ) {
        for (_, text) in lines {
            section.total = section.total.saturating_add(1);
            self.lines.push((*text).to_owned());
        }
        section.kept_raw = true;
    }

    fn finish(&mut self, definition: &mut Definition, _section: &mut SectionParser) {
        definition
            .unsupported
            .push(crate::model::UnsupportedSection {
                name: self.name.clone(),
                lines: std::mem::take(&mut self.lines),
            });
    }
}

/// Preamble attributes before the first header, which some definitions have.
fn parse_preamble(
    definition: &mut Definition,
    section: &mut SectionParser,
    lines: &[(SourcePos, &str)],
    _expander: &Expander<'_>,
) {
    for (line, text) in lines {
        section.count_entry();
        if let Some((key, value)) = crate::fields::split_assignment(text) {
            definition.comms.raw.insert(
                key.trim_ascii().to_ascii_lowercase(),
                value.trim_ascii().to_owned(),
            );
            section.understand(*line);
        } else {
            section.unrecognized_line(*line, text);
        }
    }
}

/// Builds the sink for a section name. Stateless parsers share `FnSink`; only
/// builders with cross-block state get their own type.
fn new_sink(name: &str, key: &str) -> Box<dyn SectionSink> {
    match key {
        "constants" => Box::new(constants::ConstantsSink::default()),
        "pcvariables" => Box::new(constants::PcVariablesSink::default()),
        "tableeditor" => Box::new(editors::TablesSink::default()),
        "curveeditor" => Box::new(editors::CurvesSink::default()),
        "settinggroups" => Box::new(dialogs::SettingGroupsSink::default()),
        "userdefined" | "uidialogs" => Box::new(dialogs::DialogsSink::default()),
        "menu" => Box::new(dialogs::MenuSink::default()),
        "gaugeconfigurations" => Box::new(dashboard::GaugesSink::default()),
        "referencetables" => Box::new(misc::ReferenceTablesSink::default()),
        "datalog" => Box::new(misc::DatalogSink::default()),
        "loggerdefinition" => Box::new(sections::LoggersSink::default()),
        "porteditor" | "ftpbrowser" | "veanalyze" | "wueanalyze" | "gammae" | "datalogviews"
        | "tools" => Box::new(sections::ConfigSectionSink::new(name)),
        "" => Box::new(FnSink(parse_preamble)),
        "megatune" | "tunerstudio" => Box::new(FnSink(|definition, section, lines, _| {
            constants::parse_identification(definition, section, lines);
        })),
        "constantsextensions" | "constantextensions" | "defaults" => {
            Box::new(FnSink(|definition, section, lines, _| {
                misc::parse_extensions(definition, section, lines);
            }))
        }
        "outputchannels" => Box::new(FnSink(channels::parse_channels)),
        "burstmode" => Box::new(FnSink(|definition, section, lines, _| {
            channels::parse_burst_mode(definition, section, lines);
        })),
        "frontpage" => Box::new(FnSink(|definition, section, lines, _| {
            dashboard::parse_front_page(definition, section, lines);
        })),
        "settingcontexthelp" => Box::new(FnSink(|definition, section, lines, _| {
            dialogs::parse_context_help(definition, section, lines);
        })),
        "keyactions" => Box::new(FnSink(|definition, section, lines, _| {
            dialogs::parse_key_actions(definition, section, lines);
        })),
        "controllercommands" => Box::new(FnSink(|definition, section, lines, _| {
            misc::parse_controller_commands(definition, section, lines);
        })),
        _ => Box::new(UnknownSink {
            name: name.to_owned(),
            lines: Vec::new(),
        }),
    }
}

/// Counts what one section understood.
pub(crate) struct SectionParser {
    /// Section name as written.
    pub(crate) name: String,
    /// Source table shared by the whole parse, indexed by [`SourcePos::source`].
    sources: Arc<[SourceFile]>,
    /// Positions turned into model data. A position, not just a line number,
    /// because included files restart their own line numbering.
    understood: BTreeSet<SourcePos>,
    /// Where each entry that later validation may name was written, keyed by
    /// the name the model stores it under.
    origins: HashMap<String, SourcePos>,
    /// Whether this parse can mix files. A single-source parse needs no map:
    /// every local line belongs to the one file.
    record_origins: bool,
    /// Lines seen.
    pub(crate) total: usize,
    /// Keys reported as unrecognized, so each is logged once per source file.
    /// Included files have their own line numbering and their own namespace.
    reported_keys: BTreeSet<(SourceId, String)>,
    /// Diagnostics for this section.
    pub(crate) diagnostics: Vec<Diagnostic>,
    /// Whether the whole section was kept as raw data.
    pub(crate) kept_raw: bool,
}

impl SectionParser {
    pub(crate) fn new(name: &str, sources: &Arc<[SourceFile]>, record_origins: bool) -> Self {
        Self {
            name: name.to_owned(),
            sources: Arc::clone(sources),
            understood: BTreeSet::new(),
            origins: HashMap::new(),
            record_origins,
            total: 0,
            reported_keys: BTreeSet::new(),
            diagnostics: Vec::new(),
            kept_raw: false,
        }
    }

    /// Records that another entry was seen.
    pub(crate) fn count_entry(&mut self) {
        self.total = self.total.saturating_add(1);
    }

    /// Records that this line became model data.
    pub(crate) fn understand(&mut self, pos: SourcePos) {
        self.understood.insert(pos);
    }

    /// Records where an entry that validation may later report on was written.
    ///
    /// The frozen model keeps only a local line number, so this position is
    /// what lets a validation diagnostic name its file. A single-source parse
    /// skips the map because the line is unambiguous.
    #[inline]
    pub(crate) fn record_origin(&mut self, name: &str, pos: SourcePos) {
        if !self.record_origins {
            return;
        }

        self.origins.insert(name.to_owned(), pos);
    }

    /// Hands the recorded positions to validation, once the section is done.
    fn take_origins(&mut self) -> HashMap<String, SourcePos> {
        std::mem::take(&mut self.origins)
    }

    /// Adds one diagnostic through the file-wide bound.
    fn record(&mut self, diagnostic: Diagnostic) {
        push_bounded(&mut self.diagnostics, diagnostic);
    }

    /// The path a position belongs to, when the caller named its file.
    fn path(&self, pos: SourcePos) -> Option<&str> {
        self.sources
            .get(pos.source.index())
            .and_then(|file| file.path.as_deref())
    }

    /// Records a warning tied to a line.
    pub(crate) fn warn(&mut self, code: &'static str, message: impl Into<String>, pos: SourcePos) {
        let diagnostic = Diagnostic::at(
            Severity::Warning,
            code,
            message,
            self.path(pos),
            pos.line,
            &self.name,
        );
        self.record(diagnostic);
    }

    /// Records an informational note tied to a line.
    pub(crate) fn note(&mut self, code: &'static str, message: impl Into<String>, pos: SourcePos) {
        let diagnostic = Diagnostic::at(
            Severity::Note,
            code,
            message,
            self.path(pos),
            pos.line,
            &self.name,
        );
        self.record(diagnostic);
    }

    /// Records an informational note about the section as a whole, for a fact
    /// that belongs to no single line.
    pub(crate) fn note_section(&mut self, code: &'static str, message: impl Into<String>) {
        self.record(Diagnostic::section_wide(
            Severity::Note,
            code,
            message,
            &self.name,
        ));
    }

    /// Records an error tied to a line.
    pub(crate) fn error(&mut self, code: &'static str, message: impl Into<String>, pos: SourcePos) {
        let diagnostic = Diagnostic::at(
            Severity::Error,
            code,
            message,
            self.path(pos),
            pos.line,
            &self.name,
        );
        self.record(diagnostic);
    }

    /// A line inside a known section that is not an assignment and has no
    /// meaning here.
    pub(crate) fn unrecognized_line(&mut self, pos: SourcePos, text: &str) {
        self.note(
            "unrecognized-line",
            format!("unrecognized line `{}`", text.trim_ascii()),
            pos,
        );
    }

    /// A key this build does not model. Reported once per key per file.
    pub(crate) fn unrecognized_key(&mut self, key: &str, pos: SourcePos) {
        let lowered = key.to_ascii_lowercase();
        if self.reported_keys.insert((pos.source, lowered)) {
            self.note(
                "unrecognized-key",
                format!("`{key}` is not modelled yet; the entry is kept out of the model"),
                pos,
            );
        }
    }

    /// Moves this block's diagnostics into the file-wide report. Called after
    /// every block so the report follows source order instead of grouping by
    /// section name.
    fn flush_diagnostics(&mut self, definition: &mut Definition) {
        let diagnostics = std::mem::take(&mut self.diagnostics);
        extend_bounded(&mut definition.diagnostics, diagnostics);
    }

    /// Records coverage once the document is complete, using the totals
    /// accumulated across every block with this name.
    fn finish_coverage(&self, coverage: &mut Coverage) {
        let understood = self.understood.len();
        let entries = self.total;
        let unsupported = entries.saturating_sub(understood);
        if !self.name.is_empty() || entries > 0 {
            coverage.sections.push(SectionCoverage {
                name: if self.name.is_empty() {
                    "preamble".to_owned()
                } else {
                    self.name.clone()
                },
                entries,
                understood,
                unsupported,
            });
        }
    }
}

/// Convenience used by every section parser: count the entry, then decide.
pub(crate) fn entry_line<'a>(
    section: &mut SectionParser,
    pos: SourcePos,
    text: &'a str,
) -> Option<(&'a str, &'a str)> {
    section.count_entry();
    if let Some((key, value)) = crate::fields::split_assignment(text) {
        Some((key, value))
    } else {
        section.unrecognized_line(pos, text);
        None
    }
}

/// Cross-section validation and reference resolution.
fn finalize(definition: &mut Definition, sources: &[SourceFile], origins: &ValidationOrigins) {
    resolve_comms_keys(definition, sources, origins);
    apply_extension_flags(definition);
    validation::promote_live_cursors(definition);
    validation::resolve_dynamic_shapes(definition);
    validate_pages(definition, sources, origins);
    validate_references(definition, sources, origins);
    validation::validate_expression_calls(definition, sources, origins);
}

/// Resolves communication keys that appear in more than one section.
///
/// A header declaration wins over a page-local one, whichever order the file
/// wrote them in. The note names the winning key spelling and both locations so
/// a changed `blockingFactor` can be traced without re-reading the whole file.
fn resolve_comms_keys(
    definition: &mut Definition,
    files: &[SourceFile],
    origins: &ValidationOrigins,
) {
    let sources = std::mem::take(&mut definition.comms_sources);
    let mut notes = Vec::new();

    for (lower, candidates) in sources {
        // A header still outranks a page-local spelling, but the last live
        // declaration of the winning class wins, as the sequential reader did.
        let Some(winner) = candidates
            .iter()
            .rfind(|source| {
                source.section.eq_ignore_ascii_case("MegaTune")
                    || source.section.eq_ignore_ascii_case("TunerStudio")
            })
            .or_else(|| candidates.last())
        else {
            continue;
        };

        if candidates.len() > 1 {
            let loser = candidates
                .iter()
                .find(|source| !std::ptr::eq(*source, winner));
            let other = loser.map_or_else(
                || format!("{} other declaration(s)", candidates.len() - 1),
                |source| format!("[{}] line {}", source.section, source.line),
            );
            notes.push(Diagnostic::at(
                Severity::Note,
                "comms-key-winner",
                format!(
                    "`{}` from [{}] line {} wins over {other}",
                    winner.key, winner.section, winner.line
                ),
                origins.source(files, &winner.section, winner.line),
                winner.line,
                &winner.section,
            ));
        }

        definition
            .comms
            .raw
            .insert(lower.clone(), winner.value.clone());
        constants::apply_comms_value(definition, &lower, &winner.value);
    }

    extend_bounded(&mut definition.diagnostics, notes);
}

fn apply_extension_flags(definition: &mut Definition) {
    // The lists live beside the constants, not inside them: destructuring
    // borrows each field once, so the sets are read in place instead of being
    // cloned (`readOnly` can name every constant in the file).
    //
    // The same lists also name PC variables, so both collections are walked.
    let Definition {
        extensions,
        constants,
        pc_variables,
        ..
    } = definition;

    for (name, constant) in constants.iter_mut() {
        if extensions.is_read_only(name) || extensions.is_controller_priority(name) {
            constant.flags.controller_priority = true;
        }
    }

    for (name, variable) in pc_variables.iter_mut() {
        if extensions.is_read_only(name) || extensions.is_controller_priority(name) {
            variable.flags.controller_priority = true;
        }
    }
}

/// The page-geometry checks for one file's constants.
fn validate_constant_pages(
    definition: &Definition,
    sources: &[SourceFile],
    origins: &ValidationOrigins,
    problems: &mut Vec<Diagnostic>,
) {
    for (name, constant) in definition.constants.iter() {
        if constant.byte_size().is_none() && !constant.shape.is_dynamic() {
            let unit = if constant.shape.element_count().is_none() {
                "elements"
            } else {
                "bytes"
            };
            let (source, line) = locate_entry(sources, origins.constants.get(name), constant.line);
            problems.push(Diagnostic::at(
                Severity::Error,
                "shape-too-large",
                format!("`{name}` declares more {unit} than a 32-bit size can hold"),
                source,
                line,
                "Constants",
            ));
        }

        let page_number = constant.page;
        if page_number == 0 {
            continue;
        }
        let Some(page) = definition.page(page_number) else {
            let (source, line) = locate_entry(sources, origins.constants.get(name), constant.line);
            problems.push(Diagnostic::at(
                Severity::Warning,
                "unknown-page",
                format!(
                    "`{name}` is declared on page {page_number}, which the file does not define"
                ),
                source,
                line,
                "Constants",
            ));
            continue;
        };

        if let (Some(address), Some(size)) = (constant.address, constant.byte_size())
            && size > 0
            && address.saturating_add(size) > page.size
        {
            let (source, line) = locate_entry(sources, origins.constants.get(name), constant.line);
            problems.push(Diagnostic::at(
                Severity::Error,
                "offset-outside-page",
                format!(
                    "`{name}` needs bytes {address}..{} on page {page_number} of {} bytes",
                    address.saturating_add(size),
                    page.size
                ),
                source,
                line,
                "Constants",
            ));
        }

        if let Some(scale) = &constant.scale
            && scale.literal() == Some(0.0)
        {
            let (source, line) = locate_entry(sources, origins.constants.get(name), constant.line);
            problems.push(Diagnostic::at(
                Severity::Warning,
                "zero-scale",
                format!("`{name}` has a scale of 0, so no user value can be computed"),
                source,
                line,
                "Constants",
            ));
        }
    }
}

fn validate_pages(
    definition: &mut Definition,
    sources: &[SourceFile],
    origins: &ValidationOrigins,
) {
    let mut problems = Vec::new();

    validate_constant_pages(definition, sources, origins, &mut problems);

    // A table or curve may be completed by a later block, so these checks run
    // against the final model rather than a partially read one.
    for (_, table) in definition.tables.iter() {
        if table.z_bins.is_none() {
            let (source, line) = locate_entry(sources, origins.tables.get(&table.id), table.line);
            problems.push(Diagnostic::at(
                Severity::Warning,
                "table-without-cells",
                format!("table `{}` has no `zBins` cell array", table.id),
                source,
                line,
                "TableEditor",
            ));
        }
    }

    for (_, curve) in definition.curves.iter() {
        if curve.x_bins.is_none() || curve.y_bins.is_empty() {
            let (source, line) = locate_entry(sources, origins.curves.get(&curve.name), curve.line);
            problems.push(Diagnostic::at(
                Severity::Warning,
                "curve-without-arrays",
                format!(
                    "curve `{}` needs an X array and at least one Y array",
                    curve.name
                ),
                source,
                line,
                "CurveEditor",
            ));
        }
    }

    for (name, variable) in definition.pc_variables.iter() {
        // PC variables never become controller memory, so only the element
        // count has to be representable. There is no byte size to exceed.
        if variable.shape.element_count().is_none() && !variable.shape.is_dynamic() {
            let (source, line) =
                locate_entry(sources, origins.pc_variables.get(name), variable.line);
            problems.push(Diagnostic::at(
                Severity::Error,
                "shape-too-large",
                format!("`{name}` declares more elements than a 32-bit size can hold"),
                source,
                line,
                "PcVariables",
            ));
        }
    }

    extend_bounded(&mut definition.diagnostics, problems);
}

fn validate_references(
    definition: &mut Definition,
    sources: &[SourceFile],
    origins: &ValidationOrigins,
) {
    let mut problems = Vec::new();

    for (id, table) in definition.tables.iter() {
        // Axis and cell arrays live in either `[Constants]` or `[PcVariables]`:
        // rusEFI keeps its axis arrays as PC variables (they are user
        // preferences, not controller memory).
        let array_exists = |name: &str| {
            definition.constants.contains(name) || definition.pc_variables.contains(name)
        };

        for (axis_name, axis) in [("x", &table.x_bins), ("y", &table.y_bins)] {
            let Some(axis) = axis else { continue };
            if !array_exists(&axis.array) {
                let (source, line) = locate_entry(sources, origins.tables.get(id), table.line);
                problems.push(Diagnostic::at(
                    Severity::Warning,
                    "missing-bins-array",
                    format!(
                        "table `{id}` names {axis_name}-axis array `{}`, which no constant defines",
                        axis.array
                    ),
                    source,
                    line,
                    "TableEditor",
                ));
            }
            if let Some(channel) = &axis.channel
                && !definition.channels.contains(channel)
            {
                let (source, line) = locate_entry(sources, origins.tables.get(id), table.line);
                problems.push(Diagnostic::at(
                    Severity::Note,
                    "missing-axis-channel",
                    format!(
                        "table `{id}` tracks channel `{channel}`, which is not an output channel"
                    ),
                    source,
                    line,
                    "TableEditor",
                ));
            }
        }
        if let Some(z) = &table.z_bins
            && !array_exists(z)
        {
            let (source, line) = locate_entry(sources, origins.tables.get(id), table.line);
            problems.push(Diagnostic::at(
                Severity::Warning,
                "missing-table-array",
                format!("table `{id}` names cell array `{z}`, which no constant defines"),
                source,
                line,
                "TableEditor",
            ));
        }
    }

    extend_bounded(&mut definition.diagnostics, problems);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preprocess::{Include, IncludeRequest};

    fn minimal() -> String {
        "[MegaTune]\nsignature = \"test 1\"\nqueryCommand = \"Q\"\n\n[Constants]\nnPages = 1\npageSize = 288\npage = 1\nx = scalar, U08, 0, \"ms\", 1.0, 0, 0, 255, 0\n".to_owned()
    }

    fn parse(text: &str) -> Definition {
        parse_str(text, &SettingsContext::new()).expect("parses")
    }

    #[test]
    fn a_minimal_definition_parses_into_a_frozen_model() {
        let definition = parse_str(&minimal(), &SettingsContext::new()).expect("parses");

        assert_eq!(definition.signature, "test 1");
        assert_eq!(definition.signature_section, "MegaTune");
        assert_eq!(definition.pages.len(), 1);
        assert_eq!(definition.constants.len(), 1);
        assert_eq!(definition.constant("x").map(|c| c.page), Some(1));
    }

    #[test]
    fn a_quoted_bit_option_keeps_the_equals_signs_in_its_label() {
        let text = "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 288\n\
                    page = 1\n\
                    #define comparator_def = \"== (equal)\",  \"!= (different)\",  \
                    \">= (greater/equal)\"\n\
                    compare = bits, U08, 82, [0:2], $comparator_def\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let labels: Vec<&str> = definition
            .constant("compare")
            .expect("the constant parses")
            .options
            .iter()
            .map(|option| option.label.as_str())
            .collect();
        assert_eq!(
            labels,
            ["== (equal)", "!= (different)", ">= (greater/equal)"],
            "an `=` inside a quoted label is part of the label, not an index"
        );
    }

    #[test]
    fn a_label_list_separated_by_periods_keeps_its_option_indexes() {
        // The reference Speeduino definition writes the first three labels of
        // `secondarySerialProtocol` as
        // `"Generic (Fixed List)". "Generic (ini File)". "CAN"`.
        let text = "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 64\n\
                    page = 1\n\
                    serial = bits, U08, 0, [3:6], \"Generic (Fixed List)\"\
                    . \"Generic (ini File)\". \"CAN\", \"msDroid\"\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let options: Vec<(&str, u32)> = definition
            .constant("serial")
            .expect("the constant parses")
            .options
            .iter()
            .map(|option| (option.label.as_str(), option.value))
            .collect();
        assert_eq!(
            options,
            [
                ("Generic (Fixed List)", 0),
                ("Generic (ini File)", 1),
                ("CAN", 2),
                ("msDroid", 3),
            ]
        );
    }

    #[test]
    fn a_scaled_pc_variable_keeps_its_numeric_attributes() {
        let text = "[MegaTune]\nsignature = \"x\"\n[PcVariables]\n\
                    wueAFR = array, S16, [10], \"AFR\", 0.1, 0.0, -4.0, 4.0, 1\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let variable = definition
            .pc_variables
            .get("wueAFR")
            .expect("the variable parses");
        let literal =
            |number: &Option<crate::Number>| number.as_ref().and_then(crate::Number::literal);
        assert_eq!(literal(&variable.scale), Some(0.1));
        assert_eq!(literal(&variable.translate), Some(0.0));
        assert_eq!(literal(&variable.minimum), Some(-4.0));
        assert_eq!(literal(&variable.maximum), Some(4.0));
        assert_eq!(literal(&variable.digits), Some(1.0));
    }

    #[test]
    fn a_pc_scalar_with_an_offset_keeps_its_units() {
        let text = "[MegaTune]\nsignature = \"x\"\n[PcVariables]\n\
                    v = scalar, U16, 2, \"u\", 1.0, 0.0\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let variable = definition
            .pc_variables
            .get("v")
            .expect("the variable parses");
        assert_eq!(variable.units.literal(), Some("u"));
        assert_eq!(
            variable.scale.as_ref().and_then(crate::Number::literal),
            Some(1.0)
        );
        assert!(
            !definition
                .diagnostics
                .iter()
                .any(|issue| issue.code == "pc-offset-guess"),
            "an unambiguous offset needs no warning"
        );
    }

    #[test]
    fn a_pc_bits_variable_with_an_offset_keeps_its_options() {
        let text = "[MegaTune]\nsignature = \"x\"\n[PcVariables]\n\
                    v = bits, U08, 2, [0:1], \"Off\", \"On\"\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let variable = definition
            .pc_variables
            .get("v")
            .expect("the variable parses");
        assert!(matches!(
            variable.shape,
            crate::Shape::Bits {
                low: 0,
                high: 1,
                ..
            }
        ));
        assert_eq!(variable.options.len(), 2);
    }

    #[test]
    fn two_numeric_fields_before_the_units_warn_about_the_offset_guess() {
        let text = "[MegaTune]\nsignature = \"x\"\n[PcVariables]\n\
                    v = scalar, U16, 2, 7, 1.0, 0.0\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        assert!(
            definition
                .diagnostics
                .iter()
                .any(|issue| issue.code == "pc-offset-guess"),
            "an ambiguous entry is reported instead of guessed in silence"
        );
    }

    #[test]
    fn the_extension_lists_reach_pc_variables_too() {
        let text = "[MegaTune]\nsignature = \"x\"\n[PcVariables]\n\
                    gearCount = scalar, U08, 0, \"\", 1.0, 0.0\n\
                    bias = scalar, U08, 1, \"\", 1.0, 0.0\n\
                    [ConstantsExtensions]\n\
                    readOnly = gearcount\n\
                    controllerPriority = BIAS\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        assert!(
            definition
                .pc_variables
                .get("gearCount")
                .is_some_and(|variable| variable.flags.controller_priority),
            "readOnly names a PC variable in another case"
        );
        assert!(
            definition
                .pc_variables
                .get("bias")
                .is_some_and(|variable| variable.flags.controller_priority),
            "controllerPriority names a PC variable"
        );
    }

    #[test]
    fn a_storage_keyword_after_a_bit_list_is_a_flag_not_an_option() {
        let text = "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 64\n\
                    page = 1\n\
                    field = bits, U08, 0, [0:2], \"Off\", \"On\", noMsqSave\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let field = definition.constant("field").expect("the constant parses");
        assert_eq!(field.options.len(), 2, "the keyword is not an option");
        assert!(field.flags.no_msq_save);
    }

    #[test]
    fn a_storage_keyword_on_a_pc_variable_is_a_flag() {
        let text = "[MegaTune]\nsignature = \"x\"\n[PcVariables]\n\
                    bits_value = bits, U08, [0:1], \"Off\", \"On\", noMsqSave\n\
                    alias = string, ASCII, 8, noMsqSave\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let bits_value = definition
            .pc_variables
            .get("bits_value")
            .expect("the bits variable parses");
        assert_eq!(bits_value.options.len(), 2, "the keyword is not an option");
        assert!(bits_value.flags.no_msq_save);

        let alias = definition
            .pc_variables
            .get("alias")
            .expect("the string variable parses");
        assert!(alias.flags.no_msq_save);
    }

    #[test]
    fn a_string_pc_variable_keeps_its_length() {
        let text = "[MegaTune]\nsignature = \"x\"\n[PcVariables]\nAlias = string, ASCII, 20\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let variable = definition
            .pc_variables
            .get("Alias")
            .expect("the variable parses");
        assert_eq!(
            variable.shape,
            crate::Shape::Text {
                length: crate::Dimension::Fixed(20),
                columns: None,
            },
            "a string PC variable is text, not a scalar to parse as a number"
        );
    }

    #[test]
    fn a_file_without_a_signature_is_rejected() {
        let error = parse_str("[Constants]\npage = 1\n", &SettingsContext::new())
            .expect_err("must be rejected");

        assert_eq!(error.diagnostics()[0].code, "missing-signature");
    }

    #[test]
    fn a_newer_spec_version_fails_loudly() {
        let text = "[MegaTune]\nsignature = \"x\"\n[TunerStudio]\niniSpecVersion = 9.99\n";

        let error = parse_str(text, &SettingsContext::new()).expect_err("must be rejected");

        assert_eq!(error.diagnostics()[0].code, "unsupported-spec");
    }

    #[test]
    fn a_definition_with_a_deeply_nested_condition_returns_an_error() {
        let condition = format!("{}FLAG{}", "(".repeat(10_000), ")".repeat(10_000));
        let text = format!("[MegaTune]\nsignature = \"x\"\n#if {condition}\n#endif\n");

        let error = parse_str(&text, &SettingsContext::new()).expect_err("must be rejected");

        assert_eq!(error.diagnostics()[0].code, "condition-too-deep");
    }

    #[test]
    fn a_deeply_nested_field_is_reported_without_aborting() {
        let expression = format!("{}1{}", "(".repeat(1_000), ")".repeat(1_000));
        let text = format!(
            "[MegaTune]\nsignature = \"x\"\n[OutputChannels]\nderived = {{ {expression} }}, \"u\"\n"
        );

        let definition = parse_str(&text, &SettingsContext::new()).expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "bad-channel")
            .expect("the deep field is reported");
        assert!(diagnostic.message.contains("nests too deeply"));
    }

    #[test]
    fn an_unknown_section_is_kept_as_data_not_an_error() {
        let text = format!("{}\n[EventTriggers]\n  trigger = something\n", minimal());

        let definition = parse_str(&text, &SettingsContext::new()).expect("parses");

        assert_eq!(definition.unsupported.len(), 1);
        assert_eq!(definition.unsupported[0].name, "EventTriggers");
        assert_eq!(definition.unsupported[0].lines, vec!["trigger = something"]);
    }

    #[test]
    fn a_repeated_unknown_header_keeps_one_section_with_all_its_lines() {
        let text = "\
[MegaTune]
signature = \"x\"
[EventTriggers]
first = 1
[Constants]
page = 1
[EventTriggers]
second = 2
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        assert_eq!(definition.unsupported.len(), 1);
        let section = &definition.unsupported[0];
        assert_eq!(section.name, "EventTriggers");
        assert_eq!(section.lines, ["first = 1", "second = 2"]);
    }

    #[test]
    fn an_entry_outside_its_page_is_an_error_with_a_line_number() {
        let text = "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 4\npage = 1\nwide = array, U16, 3, [4], \"x\", 1.0, 0\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let error = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "offset-outside-page")
            .expect("reported");
        assert_eq!(error.line, Some(7));
    }

    #[test]
    fn an_overflowing_table_shape_has_no_size_and_is_reported() {
        // 65 536 x 65 536 is 2^32, one past what a u32 element count can hold.
        let text = "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 1024\npage = 1\nx = array, U08, 0, [65536x65536], \"x\", 1.0, 0\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let constant = definition.constant("x").expect("x");
        assert_eq!(constant.shape.element_count(), None);
        assert!(
            !constant.shape.is_dynamic(),
            "the dimensions are fixed; only the product overflows"
        );
        assert_eq!(constant.byte_size(), None);

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "shape-too-large")
            .expect("an unrepresentable shape must be reported, not silently accepted");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(diagnostic.line, Some(7));
        assert!(diagnostic.message.contains("more elements than"));
    }

    #[test]
    fn a_constant_whose_byte_size_overflows_is_reported_in_bytes() {
        // 2 200 000 000 elements of U16 is 4.4e9 bytes, past a u32 byte count,
        // while the element count itself still fits.
        let text = "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 1024\npage = 1\nx = array, U16, 0, [2200000000], \"x\", 1.0, 0\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let constant = definition.constant("x").expect("x");
        assert!(constant.shape.element_count().is_some());
        assert_eq!(constant.byte_size(), None);

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "shape-too-large")
            .expect("reported");
        assert!(diagnostic.message.contains("more bytes than"));
    }

    #[test]
    fn an_overflowing_pc_variable_shape_is_reported() {
        let text = "[MegaTune]\nsignature = \"x\"\n[PcVariables]\nx = array, U08, [65536x65536], \"x\", 1.0, 0\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "shape-too-large")
            .expect("reported");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(diagnostic.section.as_deref(), Some("PcVariables"));
    }

    #[test]
    fn coverage_counts_are_per_section() {
        let definition = parse_str(&minimal(), &SettingsContext::new()).expect("parses");

        let constants = definition.coverage.section("Constants").expect("row");
        assert_eq!(constants.understood, constants.entries);
        assert_eq!(definition.coverage.percent(), 100.0);
    }

    #[test]
    fn a_page_count_mismatch_has_no_line_and_keeps_its_section() {
        let text =
            "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 2\npageSize = 288\npage = 1\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "page-size-count")
            .expect("the mismatch is reported");
        assert_eq!(diagnostic.line, None);
        assert_eq!(diagnostic.section.as_deref(), Some("Constants"));
        assert!(!diagnostic.to_string().contains("0: "));
    }

    #[test]
    fn a_repeated_table_or_curve_header_merges_and_names_the_line() {
        let text = "\
[MegaTune]
signature = \"x\"

[TableEditor]
table = t, m, \"T\"
zBins = z
table = t, m, \"T\"
zBins = z

[CurveEditor]
curve = c, \"C\"
xBins = x
yBins = y
curve = c, \"C\"
xBins = x
yBins = y
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        assert_eq!(definition.tables.len(), 1);
        assert_eq!(definition.curves.len(), 1);
        let lines: Vec<Option<u32>> = definition
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                matches!(diagnostic.code.as_ref(), "merged-table" | "merged-curve")
            })
            .map(|diagnostic| diagnostic.line)
            .collect();
        assert_eq!(lines, vec![Some(7), Some(14)]);
    }

    #[test]
    fn a_split_section_reports_diagnostics_in_source_order() {
        let text = "\
[MegaTune]
signature = \"x\"
[Constants]
page = nope
[OutputChannels]
maxUnusedRuntimeRange = nope
[Constants]
page = nope
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        // The second `[Constants]` block sits after `[OutputChannels]` in the
        // file, so its warning must be reported after the channel one. Grouping
        // diagnostics by section name used to produce [4, 8, 6].
        let lines: Vec<u32> = definition
            .diagnostics
            .iter()
            .filter(|diagnostic| matches!(diagnostic.code.as_ref(), "bad-page" | "bad-number"))
            .filter_map(|diagnostic| diagnostic.line)
            .collect();
        assert_eq!(lines, vec![4, 6, 8]);
    }

    #[test]
    fn a_final_table_merge_note_precedes_later_sections() {
        let text = "\
[MegaTune]
signature = \"x\"
[TableEditor]
table = t, m, \"T\"
table = t, m, \"T\"
[Constants]
page = nope
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        // The merge note is emitted by the sink's final work, but its line is
        // before the constants warning. It must not be pushed behind it.
        let lines: Vec<u32> = definition
            .diagnostics
            .iter()
            .filter(|diagnostic| matches!(diagnostic.code.as_ref(), "merged-table" | "bad-page"))
            .filter_map(|diagnostic| diagnostic.line)
            .collect();
        assert_eq!(lines, vec![5, 7]);
    }

    #[test]
    fn a_split_constants_block_keeps_the_page_cursor() {
        let text = "\
[MegaTune]
signature = \"x\"
[Constants]
nPages = 1
pageSize = 64
page = 1
a = scalar, U08, 0, \"u\", 1, 0, 0, 255, 0
[OutputChannels]
c = scalar, U08, 0, \"u\", 1, 0
[Constants]
page = 1
b = scalar, U08, nextOffset, \"u\", 1, 0, 0, 255, 0
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        // Restating `page = 1` continues the same page instead of starting a
        // new one, so `nextOffset` follows the cursor left by `a`.
        assert_eq!(
            definition
                .constant("b")
                .and_then(|constant| constant.address),
            Some(1)
        );
        assert!(
            !definition
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "offset-outside-page")
        );
    }

    #[test]
    fn a_split_constants_keeps_constant_order() {
        let text = "\
[MegaTune]
signature = \"x\"
[Constants]
nPages = 1
pageSize = 64
page = 1
a = scalar, U08, 0, \"u\", 1, 0, 0, 255, 0
[OutputChannels]
[Constants]
b = scalar, U08, nextOffset, \"u\", 1, 0, 0, 255, 0
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let names: Vec<&str> = definition.constants.iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(definition.constant("a").and_then(|c| c.address), Some(0));
        assert_eq!(definition.constant("b").and_then(|c| c.address), Some(1));
    }

    #[test]
    fn a_split_dialog_continues_its_row_list() {
        let text = "\
[MegaTune]
signature = \"x\"
[UiDialogs]
dialog = d, \"Title\", yAxis
 field = \"A\", a
[UiDialogs]
dialog = d, \"Title 2\", yAxis
 field = \"B\", b
 field = \"C\", c
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        assert_eq!(definition.dialogs.len(), 1);
        let dialog = definition.dialogs.get("d").expect("the merged dialog");
        assert_eq!(dialog.title.as_deref(), Some("Title 2"));
        let fields: Vec<&str> = dialog
            .rows
            .iter()
            .map(|row| row.fields[1].as_str())
            .collect();
        assert_eq!(fields, ["a", "b", "c"]);

        let merged = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "merged-section")
            .expect("the repeated header is reported");
        assert_eq!(merged.line, Some(6));
        assert!(
            merged
                .message
                .contains("its entries continue the block at line 3")
        );
    }

    #[test]
    fn a_split_table_editor_continues_the_same_table() {
        let text = "\
[MegaTune]
signature = \"x\"
[TableEditor]
table = t, m, \"T\"
xBins = x
[CurveEditor]
curve = c, \"C\"
xBins = cx
yBins = cy
[TableEditor]
table = t, m, \"T\"
yBins = y
zBins = z
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        assert_eq!(definition.tables.len(), 1);
        let table = definition.tables.get("t").expect("the merged table");
        assert_eq!(
            table.x_bins.as_ref().map(|axis| axis.array.as_str()),
            Some("x")
        );
        assert_eq!(
            table.y_bins.as_ref().map(|axis| axis.array.as_str()),
            Some("y")
        );
        assert_eq!(table.z_bins.as_deref(), Some("z"));

        let merged = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "merged-table")
            .expect("the repeated declaration is reported");
        assert_eq!(merged.line, Some(11));
    }

    #[test]
    fn doubled_constants_sections_merge_into_one_page_table() {
        let text = "\
[MegaTune]
signature = \"x\"
[Constants]
nPages = 1
pageSize = 64
page = 1
a = scalar, U08, 0, \"u\", 1, 0, 0, 255, 0
[Constants]
page = 1
b = scalar, U08, 1, \"u\", 1, 0, 0, 255, 0
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        assert_eq!(definition.pages.len(), 1);
        assert_eq!(definition.constants.len(), 2);
        assert_eq!(definition.constant("a").and_then(|c| c.address), Some(0));
        assert_eq!(definition.constant("b").and_then(|c| c.address), Some(1));
        assert!(
            definition
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "merged-section")
        );
        assert!(
            !definition
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "offset-outside-page")
        );
    }

    #[test]
    fn doubled_dialog_sections_continue_the_same_dialog() {
        let text = "\
[MegaTune]
signature = \"x\"
[UiDialogs]
dialog = d, \"Title\", yAxis
 field = \"A\", a
[UiDialogs]
dialog = d, \"Title 2\", yAxis
 field = \"B\", b
 field = \"C\", c
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        assert_eq!(definition.dialogs.len(), 1);
        let dialog = definition.dialogs.get("d").expect("the merged dialog");
        assert_eq!(dialog.title.as_deref(), Some("Title 2"));
        assert_eq!(dialog.rows.len(), 3);
        assert_eq!(dialog.rows[0].fields[1], "a");
        assert_eq!(dialog.rows[1].fields[1], "b");
        assert_eq!(dialog.rows[2].fields[1], "c");
        assert!(
            !definition
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "duplicate-name")
        );
        assert!(
            definition
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "merged-dialog")
        );
    }

    #[test]
    fn a_bad_offset_poisons_derived_offsets_until_an_explicit_one() {
        let text = "\
[MegaTune]
signature = \"x\"
[Constants]
nPages = 1
pageSize = 256
page = 1
bad = scalar, U08, bad@offset, \"u\", 1, 0, 0, 255, 0
derived = scalar, U08, nextOffset, \"u\", 1, 0, 0, 255, 0
fixed = scalar, U08, 10, \"u\", 1, 0, 0, 255, 0
after = scalar, U08, nextOffset, \"u\", 1, 0, 0, 255, 0
";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let address = |name| definition.constant(name).and_then(|c| c.address);
        assert_eq!(address("bad"), None);
        assert_eq!(address("derived"), None);
        assert_eq!(address("fixed"), Some(10));
        assert_eq!(address("after"), Some(11));
        assert_eq!(
            definition.constant("derived").map(|c| &c.offset),
            Some(&crate::Offset::Unknown)
        );
        let bad_offsets: Vec<u32> = definition
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "bad-offset")
            .filter_map(|diagnostic| diagnostic.line)
            .collect();
        assert_eq!(bad_offsets, vec![7, 8]);
    }

    #[test]
    fn pure_builtins_fold_while_the_expression_source_is_kept() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[Constants]
nPages = 1
pageSize = 64
page = 1
x = scalar, U08, 0, \"u\", { min(4, 2) }, 0, 0, 255, { abs(-3) }
",
        );

        let constant = definition.constant("x").expect("the constant parses");
        let scale = constant.scale.as_ref().expect("scale");
        assert_eq!(scale.evaluate(&|_| None), Some(2.0));
        assert_eq!(scale.normalized(), "2");
        assert_eq!(scale.to_string(), "{min(4, 2)}");
        let digits = constant.digits.as_ref().expect("digits");
        assert_eq!(digits.evaluate(&|_| None), Some(3.0));
    }

    #[test]
    fn an_unknown_call_keeps_its_source_and_gets_a_fold_deferred_note() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[Constants]
nPages = 1
pageSize = 64
page = 1
x = scalar, U08, 0, \"u\", { someFutureBuiltin(1) }, 0, 0, 255, 1
",
        );

        let scale = definition
            .constant("x")
            .and_then(|constant| constant.scale.as_ref())
            .expect("scale");
        assert_eq!(scale.to_string(), "{someFutureBuiltin(1)}");
        let note = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "fold-deferred")
            .expect("the unknown call is reported");
        assert!(note.message.contains("someFutureBuiltin"));
    }

    #[test]
    fn string_functions_parse_into_the_expression_ast() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[Constants]
nPages = 1
pageSize = 64
page = 1
x = scalar, U08, 0, { bitStringValue(units, algo) }, 1, 0, 0, 255, 1
",
        );

        let units = &definition.constant("x").expect("the constant parses").units;
        let crate::model::Text::Expression {
            parsed: Some(crate::expr::Expr::Call(name, arguments)),
            ..
        } = units
        else {
            panic!("the string function is parsed as a call");
        };
        assert_eq!(name, "bitStringValue");
        assert_eq!(arguments.len(), 2);
    }

    #[test]
    fn an_unquoted_units_field_is_warned_about() {
        let text = "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 288\npage = 1\nx = scalar, U08, 0, ms, 1.0, 0, 0, 255, 0\n";

        let definition = parse_str(text, &SettingsContext::new()).expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "unquoted-units")
            .expect("the shifted field is reported");
        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(diagnostic.line, Some(7));
        assert!(diagnostic.message.contains("\"ms\""));
    }

    #[test]
    fn an_include_that_cannot_be_resolved_is_reported_on_the_definition() {
        let text = format!("{}\n#include missing.inc\n", minimal());
        let resolver = |_: IncludeRequest<'_>| None;

        let definition =
            parse_str_with_includes(&text, &SettingsContext::new(), &resolver).expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "include-not-found")
            .expect("the unresolved include reaches the frozen definition");
        assert_eq!(diagnostic.severity, Severity::Note);
        assert_eq!(diagnostic.line, Some(11));
        assert!(diagnostic.message.contains("missing.inc"));
    }

    #[test]
    fn repeated_units_and_help_text_share_one_allocation() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[Constants]
nPages = 1
pageSize = 64
page = 1
a = scalar, U08, 0, \"rpm\", 1, 0, 0, 255, 0
b = scalar, U08, 1, \"rpm\", 1, 0, 0, 255, 0
[SettingContextHelp]
a = \"Shared help\"
b = \"Shared help\"
",
        );

        let crate::model::Text::Literal(first) = &definition.constant("a").expect("a").units else {
            panic!("units are literal text");
        };
        let crate::model::Text::Literal(second) = &definition.constant("b").expect("b").units
        else {
            panic!("units are literal text");
        };
        assert!(std::sync::Arc::ptr_eq(first, second));

        let first_help = definition.context_help.get("a").expect("a help");
        let second_help = definition.context_help.get("b").expect("b help");
        assert!(std::sync::Arc::ptr_eq(first_help, second_help));
    }

    #[test]
    fn a_header_communication_key_wins_over_a_page_local_spelling() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
blockingFactor = 240
[Constants]
nPages = 1
pageSize = 288
page = 1
blockingFactor = 251
x = scalar, U08, 0, \"u\", 1, 0, 0, 255, 0
",
        );

        assert_eq!(definition.comms.blocking_factor, Some(240));
        assert_eq!(
            definition
                .comms
                .raw
                .get("blockingfactor")
                .map(String::as_str),
            Some("240")
        );
        let note = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "comms-key-winner")
            .expect("the conflicting spellings are reported");
        assert!(note.message.contains("blockingFactor"));
        assert_eq!(note.line, Some(3));
    }

    #[test]
    fn the_last_declaration_wins_within_one_comms_section() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[Constants]
nPages = 1
pageSize = 288
page = 1
blockingFactor = 99
blockingFactor = 77
x = scalar, U08, 0, \"u\", 1, 0, 0, 255, 0
",
        );

        assert_eq!(definition.comms.blocking_factor, Some(77));
        assert_eq!(
            definition
                .comms
                .raw
                .get("blockingfactor")
                .map(String::as_str),
            Some("77")
        );
    }

    #[test]
    fn a_logger_definition_keeps_bit_fields_and_symbolic_conditions() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[LoggerDefinition]
loggerDef = tooth, \"Tooth Logger\", tooth
 startCommand = \"H\"
 stopCommand = \"h\"
 dataReadCommand = \"T\"
 dataReadyCondition = { toothLog1Ready == 1 }
 recordDef = 0, 0, 4
 recordField = toothTime, \"ToothTime\", 0, 32, 1.0, \"uS\"
 calcField = maxTime, \"MaxTime\", \"ms\", { maxValue(refTime) }, hidden
",
        );

        assert_eq!(definition.loggers.len(), 1);
        let logger = &definition.loggers[0];
        assert_eq!(logger.name, "tooth");
        assert_eq!(logger.kind, "tooth");
        assert_eq!(logger.header_len, 0);
        assert_eq!(logger.record_len, 4);
        assert_eq!(logger.start_command.as_deref(), Some("H"));
        assert_eq!(
            logger.data_ready_condition.as_deref(),
            Some("{ toothLog1Ready == 1 }")
        );
        assert_eq!(logger.fields.len(), 1);
        assert_eq!(logger.fields[0].name, "toothTime");
        assert_eq!(logger.fields[0].start_bit, Some(0));
        assert_eq!(logger.fields[0].bit_count, Some(32));
        assert_eq!(logger.fields[0].units.literal(), Some("uS"));
        assert_eq!(logger.calculated.len(), 1);
        assert!(logger.calculated[0].hidden);
    }

    #[test]
    fn named_configuration_sections_keep_typed_entries() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[PortEditor]
pins = 1, 2, 3
 watched = { rpm }, >, 3000
[FTPBrowser]
host = \"192.168.0.1\"
 port = 21
",
        );

        assert_eq!(definition.config_sections.len(), 2);
        let ports = &definition.config_sections[0];
        assert_eq!(ports.name, "PortEditor");
        assert_eq!(ports.entries.len(), 2);
        assert_eq!(ports.entries[0].fields, vec!["1", "2", "3"]);
        assert_eq!(ports.entries[1].fields[1], ">");
        assert_eq!(definition.config_sections[1].name, "FTPBrowser");
        assert_eq!(definition.unsupported.len(), 0);
    }

    #[test]
    fn a_repeated_config_header_appends_to_one_section() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[PortEditor]
pins = 1, 2, 3
[OutputChannels]
[PortEditor]
watched = { rpm }, >, 3000
",
        );

        assert_eq!(definition.config_sections.len(), 1);
        let ports = &definition.config_sections[0];
        assert_eq!(ports.name, "PortEditor");
        assert_eq!(ports.entries.len(), 2);
        assert_eq!(ports.entries[0].fields, vec!["1", "2", "3"]);
        assert_eq!(ports.entries[1].fields[1], ">");
    }

    #[test]
    fn unknown_standard_menu_targets_are_listed_and_marked_unsupported() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[Menu]
menu = \"Tools\"
subMenu = std_realtime, \"Realtime\"
subMenu = std_ms3SdConsole, \"SD Console\"
",
        );

        assert_eq!(definition.unresolved_targets, vec!["std_ms3SdConsole"]);
        let menu = definition.menus.first().expect("the menu");
        assert!(menu.items[0].supported);
        assert!(!menu.items[1].supported);
        assert_eq!(menu.items[1].kind, crate::MenuTargetKind::Standard);
    }

    #[test]
    fn a_table_and_curve_promote_their_axis_channels_as_live_cursors() {
        let definition = parse(
            "\
[MegaTune]
signature = \"x\"
[TableEditor]
table = t, m, \"T\"
xBins = rpmBins, rpm
yBins = mapBins, map
zBins = veTable
[CurveEditor]
curve = c, \"C\", rpm, map
yBins = curveBins, firstChannel
yBins = otherBins, secondChannel
",
        );

        let table = definition.table("t").expect("the table");
        assert_eq!(table.live_cursor.as_deref(), Some("rpm"));
        let curve = definition.curves.get("c").expect("the curve");
        assert_eq!(curve.live_cursor.as_deref(), Some("firstChannel"));
    }

    #[test]
    fn a_diagnostic_from_an_include_names_the_file() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/config.inc" => Some(Include {
                path: "engine/config.inc".to_owned(),
                text: "[Constants]\nnPages = 1\npageSize = 64\npage = nope\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n#include engine/config.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "bad-page")
            .expect("the included file's bad line is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/config.inc"));
        assert_eq!(diagnostic.line, Some(4));
        assert!(
            diagnostic
                .to_string()
                .starts_with("engine/config.inc:4: warning:")
        );
    }

    #[test]
    fn a_diagnostic_two_includes_deep_names_its_own_file() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/config.inc" => Some(Include {
                path: "engine/config.inc".to_owned(),
                text: "#include engine/pins.inc\n".to_owned(),
            }),
            "engine/pins.inc" => Some(Include {
                path: "engine/pins.inc".to_owned(),
                text: "[Constants]\npage = nope\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n#include engine/config.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "bad-page")
            .expect("the nested file's bad line is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/pins.inc"));
        assert_eq!(diagnostic.line, Some(2));
    }

    #[test]
    fn a_validation_error_in_an_include_names_the_file() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/config.inc" => Some(Include {
                path: "engine/config.inc".to_owned(),
                text: "[Constants]\nwide = array, U08, 0, [16], \"u\", 1, 0\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 4\npage = 1\n#include engine/config.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "offset-outside-page")
            .expect("the included constant's size is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/config.inc"));
        assert_eq!(diagnostic.line, Some(2));
        assert!(
            diagnostic
                .to_string()
                .starts_with("engine/config.inc:2: error:")
        );
    }

    #[test]
    fn a_table_reference_in_an_include_names_the_file() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/tables.inc" => Some(Include {
                path: "engine/tables.inc".to_owned(),
                text: "[TableEditor]\ntable = ve, \"VE\", 1\n    xBins = missingBins, rpm\n"
                    .to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 64\npage = 1\n#include engine/tables.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "missing-bins-array")
            .expect("the table's missing bins array is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/tables.inc"));
        assert_eq!(diagnostic.line, Some(2));
        assert!(
            diagnostic
                .to_string()
                .starts_with("engine/tables.inc:2: warning:")
        );
    }

    #[test]
    fn a_named_single_file_validation_note_names_the_file() {
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n[Constants]\npage = 1\n\
             delayed = scalar, U08, 0, \"u\", { lastValue(rpm) }, 0, 0, 255, 0\n",
            &SettingsContext::new(),
            "main.ini",
            &|_| None,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "fold-deferred")
            .expect("the deferred call is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("main.ini"));
    }

    #[test]
    fn a_deferred_expression_note_in_an_include_names_the_file() {
        let resolver = |request: IncludeRequest<'_>| {
            match request.path {
            "engine/values.inc" => Some(Include {
                path: "engine/values.inc".to_owned(),
                text: "[Constants]\ndelayed = scalar, U08, 0, \"u\", { lastValue(rpm) }, 0, 0, 255, 0\n"
                    .to_owned(),
            }),
            _ => None,
        }
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 64\npage = 1\n#include engine/values.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "fold-deferred")
            .expect("the deferred call is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/values.inc"));
        assert_eq!(diagnostic.line, Some(2));
        assert!(
            diagnostic
                .to_string()
                .starts_with("engine/values.inc:2: note:"),
            "{diagnostic}"
        );
    }

    #[test]
    fn a_comms_key_winner_in_an_include_names_the_file() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/comms.inc" => Some(Include {
                path: "engine/comms.inc".to_owned(),
                // Line 4 is unique to this file: the top file also writes
                // `[MegaTune]` lines 1–3, and a shared local line number would
                // be genuinely ambiguous without per-entry positions.
                text: "[MegaTune]\n\n\nblockingFactor = 64\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\nblockingFactor = 128\n#include engine/comms.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        assert_eq!(definition.comms.blocking_factor, Some(64));
        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "comms-key-winner")
            .expect("the competing declaration is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/comms.inc"));
        assert_eq!(diagnostic.line, Some(4));
    }

    #[test]
    fn a_comms_key_winner_shared_line_is_not_attributed_to_one_file() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/a.inc" => Some(Include {
                path: "engine/a.inc".to_owned(),
                text: "[MegaTune]\n\n\nblockingFactor = 64\n".to_owned(),
            }),
            "engine/b.inc" => Some(Include {
                path: "engine/b.inc".to_owned(),
                text: "[MegaTune]\n\n\nblockingFactor = 128\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n#include engine/a.inc\n#include engine/b.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        assert_eq!(definition.comms.blocking_factor, Some(128));
        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "comms-key-winner")
            .expect("the competing declaration is reported");
        assert_eq!(diagnostic.line, Some(4));
        assert_eq!(
            diagnostic.source, None,
            "two included files share line 4; naming either would be a guess"
        );
    }

    #[test]
    fn a_curve_in_an_include_names_the_file() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/curves.inc" => Some(Include {
                path: "engine/curves.inc".to_owned(),
                text: "[CurveEditor]\ncurve = c, \"C\"\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n#include engine/curves.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "curve-without-arrays")
            .expect("the curve's missing arrays are reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/curves.inc"));
        assert_eq!(diagnostic.line, Some(2));
        assert!(
            diagnostic
                .to_string()
                .starts_with("engine/curves.inc:2: warning:")
        );
    }

    #[test]
    fn a_table_flushed_by_another_header_keeps_its_own_origin() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/tables.inc" => Some(Include {
                path: "engine/tables.inc".to_owned(),
                text: "[TableEditor]\ntable = a, \"A\", 1\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n#include engine/tables.inc\n[TableEditor]\ntable = b, \"B\", 1\n    xBins = missingBins, rpm\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| {
                diagnostic.code == "table-without-cells" && diagnostic.message.contains("`a`")
            })
            .expect("the first table is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/tables.inc"));
        assert_eq!(diagnostic.line, Some(2));
    }

    #[test]
    fn a_curve_flushed_by_another_header_keeps_its_own_origin() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/curves.inc" => Some(Include {
                path: "engine/curves.inc".to_owned(),
                text: "[CurveEditor]\ncurve = c, \"C\"\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n#include engine/curves.inc\n[CurveEditor]\ncurve = d, \"D\"\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| {
                diagnostic.code == "curve-without-arrays" && diagnostic.message.contains("`c`")
            })
            .expect("the first curve is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/curves.inc"));
        assert_eq!(diagnostic.line, Some(2));
    }

    #[test]
    fn a_redefined_constant_reports_the_later_declaration() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/config.inc" => Some(Include {
                path: "engine/config.inc".to_owned(),
                text: "bad = scalar, U08, 0, \"u\", 1, 0\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 4\npage = 1\n#include engine/config.inc\nbad = array, U08, 0, [16], \"u\", 1, 0\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "offset-outside-page")
            .expect("the later declaration's size is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("main.ini"));
        assert_eq!(diagnostic.line, Some(8));
    }

    #[test]
    fn a_merged_table_keeps_the_first_declaration_origin() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "engine/tables.inc" => Some(Include {
                path: "engine/tables.inc".to_owned(),
                text: "[TableEditor]\ntable = ve, \"VE\", 1\n    xBins = missingBins, rpm\n"
                    .to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n#include engine/tables.inc\n[TableEditor]\ntable = ve, \"VE\", 1\n    zBins = cells\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "missing-bins-array")
            .expect("the merged table's missing bins array is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("engine/tables.inc"));
        assert_eq!(diagnostic.line, Some(2));
    }

    #[test]
    fn a_named_single_file_validation_error_names_its_file() {
        let resolver = |_: IncludeRequest<'_>| None;
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 4\npage = 1\nwide = array, U08, 0, [16], \"u\", 1, 0\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "offset-outside-page")
            .expect("the constant's size is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("main.ini"));
        assert_eq!(diagnostic.line, Some(7));
    }

    #[test]
    fn a_named_top_file_appears_in_its_own_diagnostics() {
        let resolver = |_: IncludeRequest<'_>| None;
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n[Constants]\npage = nope\n",
            &SettingsContext::new(),
            "custom.ini",
            &resolver,
        )
        .expect("parses");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "bad-page")
            .expect("the bad line is reported");
        assert_eq!(diagnostic.source.as_deref(), Some("custom.ini"));
        assert_eq!(diagnostic.line, Some(4));
        assert!(diagnostic.to_string().starts_with("custom.ini:4: warning:"));
    }

    #[test]
    fn the_top_level_file_keeps_the_old_diagnostic_shape() {
        let definition = parse("[MegaTune]\nsignature = \"x\"\n[Constants]\npage = nope\n");

        let diagnostic = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "bad-page")
            .expect("the bad line is reported");
        assert_eq!(diagnostic.source, None);
        let line = diagnostic.line.expect("the line is set");
        assert!(diagnostic.to_string().starts_with(&format!("{line}: ")));
    }

    #[test]
    fn a_merged_section_names_the_first_file_when_headers_cross_files() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "extra.inc" => Some(Include {
                path: "extra.inc".to_owned(),
                text: "[Constants]\npage = 1\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n[Constants]\nnPages = 1\npageSize = 64\npage = 1\n#include extra.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let merged = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "merged-section")
            .expect("the repeated header is reported");
        assert_eq!(merged.source.as_deref(), Some("extra.inc"));
        assert!(merged.message.contains("line 3 in main.ini"));
    }

    #[test]
    fn an_unrecognized_key_is_reported_once_per_source_file() {
        let resolver = |request: IncludeRequest<'_>| match request.path {
            "one.inc" => Some(Include {
                path: "one.inc".to_owned(),
                text: "[Constants]\nmystery = 1\n".to_owned(),
            }),
            "two.inc" => Some(Include {
                path: "two.inc".to_owned(),
                text: "[Constants]\nmystery = 2\n".to_owned(),
            }),
            _ => None,
        };
        let definition = parse_str_with_source(
            "[MegaTune]\nsignature = \"x\"\n#include one.inc\n#include two.inc\n",
            &SettingsContext::new(),
            "main.ini",
            &resolver,
        )
        .expect("parses");

        let sources: Vec<&str> = definition
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "unrecognized-key")
            .filter_map(|diagnostic| diagnostic.source.as_deref())
            .collect();
        assert_eq!(sources, ["one.inc", "two.inc"]);
    }
}
