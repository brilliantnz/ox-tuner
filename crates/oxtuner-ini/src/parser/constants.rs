//! `[MegaTune]`, `[TunerStudio]`, `[Constants]` and `[PcVariables]`.
//!
//! `[Constants]` is the hardest section in the dialect: it mixes protocol
//! settings, page declarations, per-page command blocks and calibration entries
//! in one flat list. The parser therefore decides per
//! line whether it is an entry (`scalar, U08, …`) or a setting (`nPages = 15`).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::fields::{CommandTemplate, split_fields, split_fields_preserving_empty};
use crate::model::{
    BitOption, CommsSettings, Constant, ConstantClass, ConstantFlags, DataType, Definition,
    Dimension, Endianness, Number, Offset, Page, PcVariable, Shape, Text,
};
use crate::preprocess::{Expander, Fields, SourcePos};

use super::{SectionParser, SectionSink};

/// Communication keys that are recognised but not modelled yet. Their value
/// is kept verbatim in [`CommsSettings::raw`] rather than being dropped.
const PRESERVED_COMMS_KEYS: &[&str] = &[
    "validatearraybounds",
    "uselegacyftempunits",
    "restrictsquirtrelationship",
    "fastfileserialread",
    "tableblockingfactor",
    "tablewritecommand",
    "tablecrccommand",
    "readsdcompressed",
    "fulltimeturboenabled",
    "timedpagerefresh",
    "triggeredpagerefresh",
    "refreshlocalstoreonactivity",
    "helpmanualdownloadroot",
];

/// `[MegaTune]` and `[TunerStudio]`: identification and file-level attributes.
pub(crate) fn parse_identification(
    definition: &mut Definition,
    section: &mut SectionParser,
    lines: &[(SourcePos, &str)],
) {
    for (line, text) in lines {
        let Some((key, value)) = super::entry_line(section, *line, text) else {
            continue;
        };

        match key.to_ascii_lowercase().as_str() {
            "signature" => {
                crate::fields::unquote(value).clone_into(&mut definition.signature);
                definition.signature_section.clone_from(&section.name);
                section.understand(*line);
            }
            "querycommand" => {
                definition.query_command = Some(CommandTemplate::parse(value));
                section.understand(*line);
            }
            "versioninfo" => {
                definition.version_info = Some(crate::fields::unquote(value).to_owned());
                section.understand(*line);
            }
            "iniversion" => {
                definition.ini_version = Some(crate::fields::unquote(value).to_owned());
                section.understand(*line);
            }
            "inispecversion" => {
                match crate::fields::parse_f64(value) {
                    Some(version) => definition.spec_version = Some(version),
                    None => section.warn(
                        "bad-spec-version",
                        format!("`iniSpecVersion` is not a number: {value}"),
                        *line,
                    ),
                }
                section.understand(*line);
            }
            _ => {
                // Everything else is a tunable the model keeps verbatim. Its
                // declaration is remembered so a page-local spelling cannot
                // silently win over the header one.
                let lowered = key.to_ascii_lowercase();
                definition
                    .comms_sources
                    .entry(lowered.clone())
                    .or_default()
                    .push(crate::model::CommsSource {
                        key: key.to_owned(),
                        value: value.to_owned(),
                        section: section.name.clone(),
                        line: line.line,
                    });
                definition.comms.raw.insert(lowered, value.to_owned());
                section.understand(*line);
            }
        }
    }
}

/// Where the running offset cursor is on the current page.
///
/// The cursor never derives an address it cannot measure. A page starts at
/// offset 0, so the first `nextOffset` after a `page =` is 0. After an entry
/// whose address is unknown, both `next` and `last` are cleared: a following
/// derived offset has no address to reuse. An entry whose address is known but
/// whose size is not still updates `last`, so `lastOffset` remains usable. A
/// boolean "poisoned" flag would have to be kept in sync with those values; an
/// `Option` cannot drift.
#[derive(Debug)]
struct Cursor {
    /// Address the next entry starts at, when both the previous address and
    /// its size are known.
    next: Option<u32>,
    /// The most recent known address, for `lastOffset`.
    last: Option<u32>,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            next: Some(0),
            last: Some(0),
        }
    }
}

impl Cursor {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Drops both derived offsets without starting a new page.
    ///
    /// A failed page declaration has no page start to measure from, so neither
    /// `nextOffset` nor `lastOffset` may resolve after it.
    fn forget(&mut self) {
        self.next = None;
        self.last = None;
    }

    /// Moves the cursor past one entry.
    ///
    /// An entry whose address is unknown breaks both derived offsets: `next`
    /// cannot be measured and `last` must not point at an older, unrelated
    /// entry. A known address with an unknown size still updates `last`, so
    /// `lastOffset` stays usable there.
    fn advance(&mut self, address: Option<u32>, size: Option<u32>) {
        let Some(address) = address else {
            self.next = None;
            self.last = None;
            return;
        };

        self.last = Some(address);
        self.next = size.and_then(|size| address.checked_add(size));
    }
}

/// Command template blocks declared inside a single `page = k` block (iniSpec 3.77).
#[derive(Debug, Default, Clone)]
struct PageCommands {
    identifier: Option<CommandTemplate>,
    read: Option<CommandTemplate>,
    burn: Option<CommandTemplate>,
    value_write: Option<CommandTemplate>,
    chunk_write: Option<CommandTemplate>,
    crc: Option<CommandTemplate>,
}

/// The page table as it is collected from `[Constants]`.
#[derive(Debug, Default)]
struct PageTable {
    n_pages: Option<u32>,
    /// One slot per position in `pageSize`. `None` keeps the written position
    /// without inventing a size, so a later value never shifts into it.
    sizes: Vec<Option<u32>>,
    identifiers: Vec<CommandTemplate>,
    reads: Vec<CommandTemplate>,
    burns: Vec<CommandTemplate>,
    value_writes: Vec<CommandTemplate>,
    chunk_writes: Vec<CommandTemplate>,
    crcs: Vec<CommandTemplate>,
    /// One slot per position in `parameterStartOffset`, for the same reason.
    start_offsets: Vec<Option<u32>>,
    overrides: BTreeMap<u8, PageCommands>,
}

/// Which per-page list a command key belongs to.
#[derive(Clone, Copy)]
enum CommandKind {
    Identifier,
    Read,
    Burn,
    ValueWrite,
    ChunkWrite,
    Crc,
}

impl PageTable {
    /// A single command declared inside a `page = k` block belongs to that
    /// page; anything else is the parallel list for every page.
    fn set_commands(&mut self, page: u8, kind: CommandKind, value: &str) {
        let commands: Vec<CommandTemplate> = split_fields_preserving_empty(value)
            .iter()
            .map(|field| CommandTemplate::parse(field))
            .collect();

        if page != 0 && commands.len() == 1 {
            let entry = self.overrides.entry(page).or_default();
            let command = commands.into_iter().next();
            match kind {
                CommandKind::Identifier => entry.identifier = command,
                CommandKind::Read => entry.read = command,
                CommandKind::Burn => entry.burn = command,
                CommandKind::ValueWrite => entry.value_write = command,
                CommandKind::ChunkWrite => entry.chunk_write = command,
                CommandKind::Crc => entry.crc = command,
            }
            return;
        }

        let target = match kind {
            CommandKind::Identifier => &mut self.identifiers,
            CommandKind::Read => &mut self.reads,
            CommandKind::Burn => &mut self.burns,
            CommandKind::ValueWrite => &mut self.value_writes,
            CommandKind::ChunkWrite => &mut self.chunk_writes,
            CommandKind::Crc => &mut self.crcs,
        };
        *target = commands;
    }

    fn at(
        list: &[CommandTemplate],
        page: u8,
        per_page: Option<&CommandTemplate>,
    ) -> Option<CommandTemplate> {
        if let Some(command) = per_page {
            return Some(command.clone());
        }
        let index = usize::from(page).checked_sub(1)?;
        list.get(index).cloned()
    }

    fn build(self, highest_page: u8, section: &mut SectionParser) -> Vec<Page> {
        let declared = self.n_pages.unwrap_or(0);
        let highest_override = self.overrides.keys().copied().max().map_or(0, u32::from);
        let listed = u32::try_from(self.sizes.len()).unwrap_or(u32::MAX);
        let count = declared
            .max(u32::from(highest_page))
            .max(listed)
            .max(highest_override);

        if declared != 0 && listed != declared {
            section.note_section(
                "page-size-count",
                format!(
                    "`nPages` is {declared} but `pageSize` lists {} entries",
                    self.sizes.len()
                ),
            );
        }

        let mut pages = Vec::new();
        for number in 1..=count {
            let Ok(number) = u8::try_from(number) else {
                break;
            };
            let overrides = self.overrides.get(&number);
            let index = usize::from(number).saturating_sub(1);
            pages.push(Page {
                number,
                size: self.sizes.get(index).copied().flatten().unwrap_or(0),
                start_offset: self
                    .start_offsets
                    .get(index)
                    .copied()
                    .flatten()
                    .unwrap_or(0),
                identifier: Self::at(
                    &self.identifiers,
                    number,
                    overrides.and_then(|entry| entry.identifier.as_ref()),
                ),
                read_command: Self::at(
                    &self.reads,
                    number,
                    overrides.and_then(|entry| entry.read.as_ref()),
                ),
                burn_command: Self::at(
                    &self.burns,
                    number,
                    overrides.and_then(|entry| entry.burn.as_ref()),
                ),
                value_write: Self::at(
                    &self.value_writes,
                    number,
                    overrides.and_then(|entry| entry.value_write.as_ref()),
                ),
                chunk_write: Self::at(
                    &self.chunk_writes,
                    number,
                    overrides.and_then(|entry| entry.chunk_write.as_ref()),
                ),
                crc_command: Self::at(
                    &self.crcs,
                    number,
                    overrides.and_then(|entry| entry.crc.as_ref()),
                ),
            });
        }
        pages
    }
}

/// What page the constants and page-local commands belong to.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum PageContext {
    /// No `page =` has been declared yet: section-wide command lists are the
    /// dialect's parallel lists for every page.
    #[default]
    Unset,
    /// A valid page declaration.
    Known(u8),
    /// A failed declaration. The context is unknown until a valid one, so a
    /// page-local command must not fall back to the previous page.
    Lost,
}

impl PageContext {
    /// The page a constant belongs to, or `None` when no page is in effect.
    fn number(self) -> Option<u8> {
        match self {
            Self::Known(page) => Some(page),
            Self::Unset | Self::Lost => None,
        }
    }
}

/// `[Constants]`. The cursor, page table and option tables survive a repeated
/// header so a second block continues the same builder.
#[derive(Default)]
pub(crate) struct ConstantsSink {
    cursor: Cursor,
    table: PageTable,
    option_tables: OptionTables,
    /// The page a constant or page-local command belongs to.
    page: PageContext,
    highest_page: u8,
}

impl SectionSink for ConstantsSink {
    fn feed(
        &mut self,
        definition: &mut Definition,
        section: &mut SectionParser,
        lines: &[(SourcePos, &str)],
        expander: &Expander<'_>,
    ) {
        for (line, text) in lines {
            section.count_entry();

            let Some((key, value)) = crate::fields::split_assignment(text) else {
                section.unrecognized_line(*line, text);
                continue;
            };
            let lowered = key.to_ascii_lowercase();

            if lowered == "page" {
                // Page numbers are 1-based. Page 0 is the model's "no page"
                // value, so accepting it here would silently turn page-local
                // commands into section-wide ones.
                if let Some(page) = crate::fields::parse_u32(value)
                    .and_then(|page| u8::try_from(page).ok())
                    .filter(|page| *page != 0)
                {
                    // `nextOffset` / `lastOffset` restart at a page boundary,
                    // not when a repeated header restates the current page.
                    if self.page != PageContext::Known(page) {
                        self.cursor.reset();
                    }
                    self.page = PageContext::Known(page);
                    self.highest_page = self.highest_page.max(page);
                } else {
                    // A failed declaration leaves the page unknown. Keeping
                    // the previous page would place the following constants
                    // in a memory map the file never declared.
                    self.page = PageContext::Lost;
                    self.cursor.forget();
                    section.warn(
                        "bad-page",
                        format!(
                            "`page = {value}` is not a page number; the current page is \
                             unknown until a valid declaration"
                        ),
                        *line,
                    );
                }
                section.understand(*line);
                continue;
            }

            let raw_fields = split_fields(value);
            let fields = expander.expand(&raw_fields);
            if fields.truncated() {
                section.warn(
                    "fields-truncated",
                    format!(
                        "`{key}` expands past the field cap; the list is kept short and reported"
                    ),
                    *line,
                );
            }
            if is_constant_entry(&fields) {
                let entry = Entry {
                    line: *line,
                    key,
                    raw: value,
                    raw_fields: &raw_fields,
                    fields,
                    page: self.page.number(),
                };
                if parse_constant(
                    definition,
                    section,
                    entry,
                    &mut self.cursor,
                    &mut self.option_tables,
                ) {
                    section.record_origin(key, *line);
                    section.understand(*line);
                }
                continue;
            }

            let parsed = parse_comms_key(
                definition,
                &mut self.table,
                self.page,
                &lowered,
                CommsOrigin {
                    spelling: key,
                    line: *line,
                },
                value,
                section,
            );
            if parsed {
                section.understand(*line);
            } else {
                section.unrecognized_key(key, *line);
                definition.comms.raw.insert(lowered, value.to_owned());
            }
        }
    }

    fn finish(&mut self, definition: &mut Definition, section: &mut SectionParser) {
        definition.pages = std::mem::take(&mut self.table).build(self.highest_page, section);
    }
}

/// Whether the expanded field list is a calibration entry rather than a section
/// setting. Both a known class and a known data type are required, so a typo'd
/// key with a scalar value stays a setting instead of becoming a bogus constant.
fn is_constant_entry(fields: &Fields<'_>) -> bool {
    match (fields.get(0), fields.get(1)) {
        (Some(class), Some(data_type)) => {
            ConstantClass::parse(class).is_some() && DataType::parse(data_type).is_some()
        }
        _ => false,
    }
}

/// The written spelling and line of a communication key, kept together so the
/// parser can report which declaration won without a long argument list.
#[derive(Clone, Copy)]
struct CommsOrigin<'a> {
    spelling: &'a str,
    line: SourcePos,
}

/// Handles the communication and page-table keys that appear inside `[Constants]`.
fn parse_comms_key(
    definition: &mut Definition,
    table: &mut PageTable,
    page: PageContext,
    key: &str,
    origin: CommsOrigin<'_>,
    value: &str,
    section: &mut SectionParser,
) -> bool {
    // Page geometry and per-page commands are page-local by nature, so they
    // never compete with a header spelling.
    match key {
        "npages" => {
            table.n_pages = crate::fields::parse_u32(value);
            return true;
        }
        "pagesize" => {
            set_positional_numbers(
                &mut table.sizes,
                value,
                "pageSize",
                "bad-page-size",
                origin.line,
                section,
            );
            return true;
        }
        "parameterstartoffset" => {
            set_positional_numbers(
                &mut table.start_offsets,
                value,
                "parameterStartOffset",
                "bad-page-offset",
                origin.line,
                section,
            );
            return true;
        }
        "pageidentifier" | "pagereadcommand" | "burncommand" | "pagevaluewrite"
        | "pagechunkwrite" | "crc32checkcommand" | "pagecrccommand" => {
            let kind = match key {
                "pageidentifier" => CommandKind::Identifier,
                "pagereadcommand" => CommandKind::Read,
                "burncommand" => CommandKind::Burn,
                "pagevaluewrite" => CommandKind::ValueWrite,
                "pagechunkwrite" => CommandKind::ChunkWrite,
                _ => CommandKind::Crc,
            };
            // A command declared before any `page =` is one of the dialect's
            // parallel lists for every page. After a failed declaration the
            // intent is unknown, so the command is reported and ignored rather
            // than silently becoming a global protocol setting.
            match page {
                PageContext::Known(page) => table.set_commands(page, kind, value),
                PageContext::Unset => table.set_commands(0, kind, value),
                PageContext::Lost => section.warn(
                    "bad-page-command",
                    format!(
                        "`{key}` follows an invalid `page =` declaration; the command is ignored"
                    ),
                    origin.line,
                ),
            }
            return true;
        }
        _ => {}
    }

    definition
        .comms_sources
        .entry(key.to_owned())
        .or_default()
        .push(crate::model::CommsSource {
            key: origin.spelling.to_owned(),
            value: value.to_owned(),
            section: section.name.clone(),
            line: origin.line.line,
        });

    // An unreadable numeric value keeps the dialect default and is reported
    // here, where the source line is available.
    if matches!(key, "outputchannelstartoffset" | "maxunusedruntimerange")
        && crate::fields::parse_u32(value).is_none()
    {
        section.warn(
            "bad-number",
            format!("`{key}` is not a number: {value}; keeping the dialect default"),
            origin.line,
        );
        return true;
    }

    apply_comms_value(definition, key, value)
}

/// Applies one communication key to the typed model. Shared with the final
/// header-wins pass so a value read from a page block can be replaced by the
/// header's value without running the per-line diagnostics again.
pub(crate) fn apply_comms_value(definition: &mut Definition, key: &str, value: &str) -> bool {
    let comms: &mut CommsSettings = &mut definition.comms;
    match key {
        "endianness" => {
            // An unreadable value keeps the dialect default instead of guessing.
            if let Some(endianness) = Endianness::parse(value) {
                definition.endianness = endianness;
            }
        }
        "blockingfactor" => comms.blocking_factor = crate::fields::parse_u32(value),
        "interwritedelay" => comms.inter_write_delay_ms = crate::fields::parse_u32(value),
        "writeblocks" | "tswriteblocks" => comms.write_blocks = crate::fields::is_true(value),
        "blockreadtimeout" => comms.block_read_timeout_ms = crate::fields::parse_u32(value),
        "pageactivationdelay" => comms.page_activation_delay_ms = crate::fields::parse_u32(value),
        "delayafterportopen" => comms.delay_after_port_open_ms = crate::fields::parse_u32(value),
        "nocommreaddelay" => comms.no_comm_read_delay = crate::fields::is_true(value),
        "messageenvelopeformat" => comms.envelope = Some(crate::fields::unquote(value).to_owned()),
        "forcebigendianprotocol" => comms.force_big_endian_protocol = crate::fields::is_true(value),
        "outputchannelstartoffset" => {
            if let Some(offset) = crate::fields::parse_u32(value) {
                comms.output_channel_start_offset = offset;
            }
        }
        "defaultruntimerecordpersec" => {
            comms.default_runtime_record_per_sec = crate::fields::parse_u32(value);
        }
        "maxunusedruntimerange" => {
            if let Some(range) = crate::fields::parse_u32(value) {
                comms.max_unused_runtime_range = range;
            }
        }
        "retrieveconfigerror" => comms.retrieve_config_error = Some(CommandTemplate::parse(value)),
        "ochgetcommand" => comms.och_get_command = Some(CommandTemplate::parse(value)),
        "ochblocksize" => comms.och_block_size = crate::fields::parse_u32(value),
        other if PRESERVED_COMMS_KEYS.contains(&other) => {
            comms.raw.insert(other.to_owned(), value.to_owned());
        }
        _ => return false,
    }
    true
}

/// One positional number list (`pageSize`, `parameterStartOffset`).
///
/// Every written position keeps its slot, so element 3 always belongs to page
/// 3 even when element 2 could not be read. Dropping an invalid field would
/// shift every later page onto the wrong geometry.
struct NumberList {
    /// One slot per written position; `None` where the field is empty or not a
    /// number.
    slots: Vec<Option<u32>>,
    /// The positions that could not be read, 1-based, with their written text.
    problems: Vec<(usize, String)>,
}

fn number_list(value: &str) -> NumberList {
    let mut fields = split_fields_preserving_empty(value);

    // A trailing comma continues the list on the next physical line; the empty
    // slot it leaves is not a page with a missing value.
    while fields
        .last()
        .is_some_and(|field| field.trim_ascii().is_empty())
    {
        fields.pop();
    }

    let mut slots = Vec::with_capacity(fields.len());
    let mut problems = Vec::new();
    for (index, field) in fields.iter().enumerate() {
        if let Some(number) = crate::fields::parse_u32(field) {
            slots.push(Some(number));
        } else {
            slots.push(None);
            problems.push((index + 1, (*field).to_owned()));
        }
    }

    NumberList { slots, problems }
}

/// Stores one positional list and reports every slot that stayed empty.
fn set_positional_numbers(
    slots: &mut Vec<Option<u32>>,
    value: &str,
    key: &str,
    code: &'static str,
    line: SourcePos,
    section: &mut SectionParser,
) {
    let parsed = number_list(value);

    for (position, text) in parsed.problems {
        let detail = if text.is_empty() {
            "is empty".to_owned()
        } else {
            format!("is not a number: {text}")
        };
        section.warn(
            code,
            format!(
                "`{key}` position {position} {detail}; that page keeps its position and has no value"
            ),
            line,
        );
    }

    *slots = parsed.slots;
}

/// One calibration entry, bundled so the parser keeps a readable signature.
struct Entry<'a> {
    line: SourcePos,
    key: &'a str,
    raw: &'a str,
    /// The entry's fields as written, before `$define` expansion. Only the
    /// option list needs them: it is what identifies a shared table.
    raw_fields: &'a [&'a str],
    fields: Fields<'a>,
    /// The page in effect, or `None` when the file has no valid `page =`.
    page: Option<u8>,
}

/// Parses one calibration entry. Returns whether it became model data.
fn parse_constant(
    definition: &mut Definition,
    section: &mut SectionParser,
    entry: Entry<'_>,
    cursor: &mut Cursor,
    option_tables: &mut OptionTables,
) -> bool {
    let Entry {
        line,
        key,
        raw,
        raw_fields,
        fields,
        page,
    } = entry;
    let Some(class) = fields.get(0).and_then(ConstantClass::parse) else {
        return false;
    };
    let Some(data_type) = fields.get(1).and_then(DataType::parse) else {
        return false;
    };

    // A `string` entry may omit its offset entirely (`string, ASCII, 20`), so
    // the offset decision is made per class.
    let (offset, index) = if class == ConstantClass::String && fields.len() == 3 {
        (Offset::Next, 2usize)
    } else {
        match fields.get(2) {
            Some(field) if looks_like_offset(field) => {
                (parse_offset(section, line, key, field), 3usize)
            }
            _ => (Offset::Next, 2usize),
        }
    };

    let offset = resolve_derived_offset(section, line, key, offset, cursor);

    let mut context = AttributeContext {
        fields: &fields,
        raw_fields,
        key,
        line,
        index,
        flags: ConstantFlags::default(),
    };
    let Some(attributes) = parse_entry_attributes(class, &mut context, option_tables, section)
    else {
        return false;
    };
    let EntryAttributes {
        shape,
        options,
        units,
        scale,
        translate,
        minimum,
        maximum,
        digits,
        flags,
    } = attributes;

    let address = match &offset {
        Offset::Fixed(value) => Some(*value),
        Offset::Next => cursor.next,
        Offset::Last => cursor.last,
        // An expression resolves at load time; an unknown offset has none.
        // Both must stay address-less so they can never be mistaken for a
        // real (and therefore writable) ECU address.
        Offset::Expression(_) | Offset::Unknown => None,
    };

    if matches!(offset, Offset::Expression(_)) {
        section.note(
            "dynamic-offset",
            format!("`{key}` has an offset expression; it resolves at load time"),
            line,
        );
    }

    let constant = Constant {
        name: key.to_owned(),
        class,
        data_type,
        // Page 0 is the model's "no page" value, which is what an unknown
        // context has to be: it must not look like a declared page.
        page: page.unwrap_or(0),
        offset,
        address,
        shape,
        units,
        scale,
        translate,
        minimum,
        maximum,
        digits,
        options,
        flags,
        line: line.line,
        raw: raw.to_owned(),
    };

    let size = constant.byte_size();
    cursor.advance(address, size);

    if definition.constants.insert(key, constant).is_some() {
        section.error(
            "duplicate-name",
            format!("`{key}` is defined more than once; the later entry wins"),
            line,
        );
    }
    true
}

/// Resolves a `nextOffset` / `lastOffset` against the cursor.
///
/// A derived offset is only an address when the cursor can measure it. When
/// the preceding entry's address (for `nextOffset`, also its size) is unknown,
/// the constant has no memory location: `Offset::Unknown` keeps it from
/// looking writable.
fn resolve_derived_offset(
    section: &mut SectionParser,
    line: SourcePos,
    key: &str,
    offset: Offset,
    cursor: &Cursor,
) -> Offset {
    let derived = match &offset {
        Offset::Next => cursor.next,
        Offset::Last => cursor.last,
        _ => return offset,
    };

    if derived.is_some() {
        return offset;
    }

    // `lastOffset` only needs the previous address; `nextOffset` also needs
    // that entry's size to measure past it.
    let cause = if matches!(&offset, Offset::Last) {
        "address"
    } else {
        "address or size"
    };
    section.note(
        "bad-offset",
        format!(
            "`{key}` derives its offset from a previous entry whose {cause} is unknown; its \
             memory location is recorded as unknown"
        ),
        line,
    );
    Offset::Unknown
}

/// The class-specific attributes of one calibration entry.
struct EntryAttributes {
    shape: Shape,
    options: Arc<[BitOption]>,
    units: Text,
    scale: Option<Number>,
    translate: Option<Number>,
    minimum: Option<Number>,
    maximum: Option<Number>,
    digits: Option<Number>,
    flags: ConstantFlags,
}

/// The fields and cursor shared while reading one entry's attributes.
struct AttributeContext<'a, 'b> {
    fields: &'a Fields<'b>,
    raw_fields: &'a [&'a str],
    key: &'a str,
    line: SourcePos,
    index: usize,
    flags: ConstantFlags,
}

/// Reads the shape, units and numeric attributes for one entry class.
fn parse_entry_attributes(
    class: ConstantClass,
    context: &mut AttributeContext<'_, '_>,
    option_tables: &mut OptionTables,
    section: &mut SectionParser,
) -> Option<EntryAttributes> {
    let mut attributes = EntryAttributes {
        shape: Shape::Scalar,
        options: Arc::from([]),
        units: Text::empty(),
        scale: None,
        translate: None,
        minimum: None,
        maximum: None,
        digits: None,
        flags: ConstantFlags::default(),
    };

    match class {
        ConstantClass::Bits => {
            let (shape, options) = parse_bit_attributes(context, option_tables, section)?;
            attributes.shape = shape;
            attributes.options = options;
        }
        ConstantClass::Array | ConstantClass::OddArray => {
            let Some(raw_shape) = context.fields.get(context.index) else {
                section.warn(
                    "missing-shape",
                    format!("`{}` has no array shape", context.key),
                    context.line,
                );
                return None;
            };
            context.index += 1;
            let Some(shape) = parse_array_shape(raw_shape) else {
                section.warn(
                    "bad-shape",
                    format!("`{}` has array shape {raw_shape:?}", context.key),
                    context.line,
                );
                return None;
            };
            let (units, numbers) = split_numbers(
                context.fields.iter().skip(context.index),
                &mut context.flags,
                context.key,
                context.line,
                section,
            );
            attributes.shape = shape;
            attributes.units = units;
            attributes.scale = numbers.first().cloned();
            attributes.translate = numbers.get(1).cloned();
            attributes.minimum = numbers.get(2).cloned();
            attributes.maximum = numbers.get(3).cloned();
            attributes.digits = numbers.get(4).cloned();
        }
        ConstantClass::String => {
            let (shape, _) = parse_string_shape(
                context.fields.iter().skip(context.index),
                context.key,
                context.line,
                section,
            )?;
            for field in context.fields.iter().skip(context.index) {
                if is_keyword(field) {
                    apply_keyword(&mut context.flags, field);
                }
            }
            attributes.shape = shape;
        }
        ConstantClass::Scalar => {
            let (units, numbers) = split_numbers(
                context.fields.iter().skip(context.index),
                &mut context.flags,
                context.key,
                context.line,
                section,
            );
            attributes.units = units;
            attributes.scale = numbers.first().cloned();
            attributes.translate = numbers.get(1).cloned();
            attributes.minimum = numbers.get(2).cloned();
            attributes.maximum = numbers.get(3).cloned();
            attributes.digits = numbers.get(4).cloned();
        }
    }

    attributes.flags = context.flags;
    Some(attributes)
}

/// Splits the trailing fields of a scalar/array entry into units and the numeric
/// attributes, collecting storage keywords as it goes.
///
/// Units must be quoted. An unquoted text token is still read as a number slot,
/// because the dialect has files that do it, but it is warned about: every
/// later field then sits one slot to the left of where the file meant it.
fn split_numbers<'a>(
    fields: impl IntoIterator<Item = &'a str>,
    flags: &mut ConstantFlags,
    key: &str,
    line: SourcePos,
    section: &mut SectionParser,
) -> (Text, Vec<Number>) {
    let mut units = Text::empty();
    let mut numbers = Vec::new();
    let mut seen_units = false;

    for field in fields {
        if is_keyword(field) {
            apply_keyword(flags, field);
            continue;
        }
        if !seen_units && (field.starts_with('"') || crate::fields::is_expression_field(field)) {
            units = Text::parse(field);
            seen_units = true;
            continue;
        }
        // Units must be quoted; an unquoted text token still takes a numeric
        // slot so the dialect's sloppier files keep parsing, but it shifts
        // every later field and is worth a warning. Parsing once here keeps
        // that warning from costing a second parse.
        let number = Number::parse(field);
        if matches!(number, Number::Expression { .. }) && !crate::fields::is_expression_field(field)
        {
            section.warn(
                "unquoted-units",
                format!(
                    "`{key}` has the unquoted text {field:?} where a numeric attribute was expected; quote units so the fields keep their positions"
                ),
                line,
            );
        }
        numbers.push(number);
    }

    (units, numbers)
}

/// Loose on purpose: `[Constants]` always writes an offset, so any bare token
/// there is one. `[PcVariables]` declares none, so its stricter
/// [`is_offset_field`] decides whether a field is an offset or a unit.
fn looks_like_offset(field: &str) -> bool {
    let field = field.trim_ascii();
    !field.starts_with('"') && !field.starts_with('[')
}

fn parse_offset(section: &mut SectionParser, line: SourcePos, key: &str, field: &str) -> Offset {
    let lowered = field.trim_ascii().to_ascii_lowercase();
    match lowered.as_str() {
        "nextoffset" => return Offset::Next,
        "lastoffset" => return Offset::Last,
        _ => {}
    }
    if let Some(value) = crate::fields::parse_u32(field) {
        return Offset::Fixed(value);
    }
    match crate::expr::Expr::parse(crate::fields::expression_body(field).unwrap_or(field)) {
        Ok(expression) => {
            // An expression offset has no known address. The caller moves the
            // cursor past it only when its byte size is known, so a following
            // `nextOffset` stays unknown rather than reusing a stale address.
            Offset::Expression(expression)
        }
        Err(error) => {
            // The offset decides where this constant lives in ECU memory, so a
            // failed parse must never become a fabricated — and therefore
            // writable — address. `Offset::Unknown` marks the constant's
            // layout as unresolved; the warning names the constant so
            // consumers can filter for definitions with unknown layout.
            section.warn(
                "bad-offset",
                format!(
                    "`{key}` has offset {field:?}: {error}; the constant's memory location is \
                     recorded as unknown"
                ),
                line,
            );
            Offset::Unknown
        }
    }
}

fn parse_bit_shape(field: &str) -> Option<Shape> {
    let inner = field.trim_ascii().strip_prefix('[')?.strip_suffix(']')?;
    let (range, shift) = match inner.split_once('+') {
        Some((range, shift)) => (range, shift.trim_ascii().parse::<u8>().ok()?),
        None => (inner, 0),
    };
    let (low, high) = range.split_once(':')?;
    let low: u8 = low.trim_ascii().parse().ok()?;
    let high: u8 = high.trim_ascii().parse().ok()?;
    (low <= high).then_some(Shape::Bits { low, high, shift })
}

fn parse_array_shape(field: &str) -> Option<Shape> {
    let inner = field.trim_ascii().strip_prefix('[')?.strip_suffix(']')?;
    match inner.split_once(['x', 'X']) {
        Some((cols, rows)) => Some(Shape::Table {
            cols: parse_dimension(cols)?,
            rows: parse_dimension(rows)?,
        }),
        None => Some(Shape::List(parse_dimension(inner)?)),
    }
}

fn parse_dimension(field: &str) -> Option<Dimension> {
    let field = field.trim_ascii();
    if let Some(value) = crate::fields::parse_u32(field) {
        return Some(Dimension::Fixed(value));
    }
    let source = crate::fields::expression_body(field).unwrap_or(field);
    crate::expr::Expr::parse(source)
        .ok()
        .map(|parsed| Dimension::Expression {
            source: source.to_owned(),
            parsed,
        })
}

/// Reads a `string` entry's length and optional display-column count.
///
/// The length is required and must be interpretable. A missing or unreadable
/// length drops the entry with `bad-string-length` / `missing-string-length`
/// instead of synthesizing a zero-length model. An explicit `0` is a written
/// length and is kept. The column count is display-only: a written invalid
/// value is reported but does not discard the entry.
fn parse_string_shape<'a>(
    fields: impl IntoIterator<Item = &'a str>,
    key: &str,
    line: SourcePos,
    section: &mut SectionParser,
) -> Option<(Shape, usize)> {
    let mut fields = fields.into_iter();

    let Some(length_field) = fields.next() else {
        section.warn(
            "missing-string-length",
            format!("`{key}` has no string length"),
            line,
        );
        return None;
    };
    let Some(length) = parse_dimension(length_field) else {
        section.warn(
            "bad-string-length",
            format!("`{key}` has string length {length_field:?}"),
            line,
        );
        return None;
    };

    // A storage keyword after the length belongs to the entry, not to the
    // optional display-column count.
    let columns_field = fields.next().filter(|field| !is_keyword(field));
    let columns = columns_field.and_then(|field| {
        let columns = parse_dimension(field);
        if columns.is_none() {
            section.warn(
                "bad-string-columns",
                format!("`{key}` has string column count {field:?}; only the length is kept"),
                line,
            );
        }
        columns
    });
    let used = 1 + usize::from(columns_field.is_some());

    Some((Shape::Text { length, columns }, used))
}

/// Reads the bit range, storage keywords and option table of a `bits` entry.
fn parse_bit_attributes(
    context: &mut AttributeContext<'_, '_>,
    option_tables: &mut OptionTables,
    section: &mut SectionParser,
) -> Option<(Shape, Arc<[BitOption]>)> {
    let Some(raw_shape) = context.fields.get(context.index) else {
        section.warn(
            "missing-shape",
            format!("`{}` has no bit range", context.key),
            context.line,
        );
        return None;
    };
    context.index += 1;
    let Some(shape) = parse_bit_shape(raw_shape) else {
        section.warn(
            "bad-bit-range",
            format!("`{}` has bit range {raw_shape:?}", context.key),
            context.line,
        );
        return None;
    };
    // The option list can hold 65k expanded fields. Storage keywords are
    // written literally after it, so read them from the short raw fields.
    apply_keyword_fields(
        context.raw_fields.iter().copied().skip(context.index),
        &mut context.flags,
    );
    let options = option_tables.table(
        shared_define(context.raw_fields, context.index),
        context.fields,
        context.index,
    );

    Some((shape, options))
}

/// Collects the storage keywords written after a label list or a shape.
fn apply_keyword_fields<'a>(fields: impl IntoIterator<Item = &'a str>, flags: &mut ConstantFlags) {
    for field in fields {
        if is_keyword(field) {
            apply_keyword(flags, field);
        }
    }
}

fn is_keyword(field: &str) -> bool {
    matches!(
        field.trim_ascii().to_ascii_lowercase().as_str(),
        "nomsqsave" | "controllerpriority" | "readonly"
    )
}

fn apply_keyword(flags: &mut ConstantFlags, field: &str) {
    match field.trim_ascii().to_ascii_lowercase().as_str() {
        "nomsqsave" => flags.no_msq_save = true,
        "controllerpriority" | "readonly" => flags.controller_priority = true,
        _ => {}
    }
}

/// Bit-option tables, shared between entries that use the same `$define`.
///
/// A `bits` entry's option list can be very large: Speeduino spells out all
/// 65 536 CAN addresses in `$CAN_ADDRESS_HEX`, and twenty entries reference
/// it. Parsing the list once per define keeps both the time and the memory
/// proportional to the definition instead of to the number of entries using
/// it, and the [`Arc`] makes the sharing cheap for a [`Definition`] clone.
#[derive(Debug, Default)]
struct OptionTables {
    by_define: BTreeMap<String, Arc<[BitOption]>>,
}

impl OptionTables {
    fn table(
        &mut self,
        define: Option<String>,
        fields: &Fields<'_>,
        index: usize,
    ) -> Arc<[BitOption]> {
        let Some(define) = define else {
            return parse_bit_options(fields.iter().skip(index));
        };
        if let Some(table) = self.by_define.get(&define) {
            return Arc::clone(table);
        }
        let table = parse_bit_options(fields.iter().skip(index));
        self.by_define.insert(define, Arc::clone(&table));
        table
    }
}

/// The define a bit-option list consists of, when it is exactly one `$name`
/// field — the case worth sharing.
///
/// `index` is where the option list starts in the expanded fields. The fields
/// before it expand one-to-one for every entry this applies to, so a `$name` at
/// that position that is followed by nothing but storage keywords means the
/// list is the expansion of that field.
fn shared_define(raw_fields: &[&str], index: usize) -> Option<String> {
    let name = raw_fields
        .get(index)?
        .trim_ascii()
        .strip_prefix('$')?
        .trim_ascii();
    // A storage keyword after the list still leaves it shareable; any other
    // trailing field means the list is part of a longer entry.
    let only_keywords_after = raw_fields
        .get(index + 1..)
        .is_none_or(|tail| tail.iter().all(|field| is_keyword(field)));

    (!name.is_empty() && !name.contains(char::is_whitespace) && only_keywords_after)
        .then(|| name.to_ascii_lowercase())
}

fn parse_bit_options<'a>(fields: impl IntoIterator<Item = &'a str>) -> Arc<[BitOption]> {
    let mut options = Vec::new();
    let mut next_value: u32 = 0;

    for field in fields {
        // The period separator is rare (one reference entry), so the common
        // field keeps its single borrowed slice and no temporary list.
        if field.contains("\".") {
            for part in split_option_field(field) {
                push_bit_option(&mut options, &mut next_value, part);
            }
        } else {
            push_bit_option(&mut options, &mut next_value, field);
        }
    }

    options.into()
}

/// Appends one option field, trimmed, with its index or explicit value.
fn push_bit_option(options: &mut Vec<BitOption>, next_value: &mut u32, field: &str) {
    let field = field.trim_ascii();
    // A storage keyword after the label list belongs to the entry, not to the
    // list: without this it would become an option labelled `noMsqSave`.
    if field.is_empty() || is_keyword(field) {
        return;
    }

    // An explicit value is written `3="Three"`: only a numeric left side is an
    // assignment. A quoted label such as `"== (equal)"` contains `=` characters
    // of its own, and the whole field is the label.
    let (value, label) = match field.split_once('=') {
        Some((value, label)) => match value.trim_ascii().parse::<u32>() {
            Ok(number) => (Some(number), crate::fields::unquote(label).to_owned()),
            Err(_) => (None, crate::fields::unquote(field).to_owned()),
        },
        None => (None, crate::fields::unquote(field).to_owned()),
    };
    let assigned = value.unwrap_or(*next_value);
    *next_value = assigned.saturating_add(1);
    options.push(BitOption {
        value: assigned,
        hidden: label.eq_ignore_ascii_case("INVALID"),
        label,
    });
}

/// Splits one option field at a `.` that follows a closing quote.
///
/// The dialect separates labels with commas. The reference Speeduino definition
/// writes the first three of `secondarySerialProtocol` as
/// `"Generic (Fixed List)". "Generic (ini File)". "CAN"`, a typo
/// `TunerStudio` accepts, and it writes the chosen label back with that
/// trailing period. Honouring `".` as a separator keeps the option indexes
/// aligned with the vendor file instead of folding three labels into one.
fn split_option_field(field: &str) -> Vec<&str> {
    let bytes = field.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;

    for index in 0..bytes.len().saturating_sub(1) {
        if bytes[index] == b'"' && bytes[index + 1] == b'.' {
            parts.push(&field[start..=index]);
            start = index + 2;
        }
    }

    parts.push(&field[start..]);
    parts
}

/// Where a PC variable's shape starts.
///
/// The dialect declares no offset for `[PcVariables]` ("the same as Constants,
/// except there is no offset"), but a file may still write one the way
/// `[Constants]` does. A bare number where a `scalar` has its units is that
/// offset; for a `bits` or `array` entry the shape is the bracket field, so a
/// field before it is an offset.
fn pc_shape_index(
    class: ConstantClass,
    fields: &Fields<'_>,
    section: &mut SectionParser,
    key: &str,
    line: SourcePos,
) -> usize {
    // An offset is a number or `nextOffset`/`lastOffset`; anything else is the
    // units or the shape, and a mis-typed entry keeps its positions so the
    // parser can warn about the token instead of silently eating it.
    let has_offset = class != ConstantClass::String && fields.get(2).is_some_and(is_offset_field);

    if class == ConstantClass::Scalar && has_offset && fields.get(3).is_some_and(is_offset_field) {
        section.warn(
            "pc-offset-guess",
            format!(
                "`{key}` has two numeric fields where the units belong; the first is taken as an \
                 offset"
            ),
            line,
        );
    }

    2 + usize::from(has_offset)
}

/// Whether a field is an offset the way `[Constants]` writes one.
fn is_offset_field(field: &str) -> bool {
    let field = field.trim_ascii();
    let lowered = field.to_ascii_lowercase();
    lowered == "nextoffset" || lowered == "lastoffset" || crate::fields::parse_u32(field).is_some()
}

/// The shape a PC variable declares, and how many fields it used.
///
/// `[PcVariables]` writes the same shapes as `[Constants]`: a `bits` or `array`
/// entry carries one shape field, and a `string` entry carries its length and
/// optional column count (`string, ASCII, 20`). A string entry without a
/// readable length is dropped rather than turned into a zero-length variable.
fn parse_pc_shape(
    class: ConstantClass,
    fields: &Fields<'_>,
    index: usize,
    key: &str,
    line: SourcePos,
    section: &mut SectionParser,
) -> Option<(Shape, usize)> {
    match class {
        ConstantClass::Bits => Some((
            fields
                .get(index)
                .and_then(parse_bit_shape)
                .unwrap_or(Shape::Scalar),
            1,
        )),
        ConstantClass::Array | ConstantClass::OddArray => Some((
            fields
                .get(index)
                .and_then(parse_array_shape)
                .unwrap_or(Shape::Scalar),
            1,
        )),
        ConstantClass::String => parse_string_shape(fields.iter().skip(index), key, line, section),
        ConstantClass::Scalar => Some((Shape::Scalar, 0)),
    }
}

/// `[PcVariables]`: the same syntax as constants, without an offset.
/// The two PC entries that bind a live channel instead of declaring storage.
fn insert_channel_value(
    definition: &mut Definition,
    section: &mut SectionParser,
    key: &str,
    value: &str,
    fields: &Fields<'_>,
    lowered: &str,
    line: SourcePos,
) {
    let channel = fields
        .get(1)
        .map_or_default(|field| crate::fields::unquote(field).to_owned());
    let is_connect = lowered == "channelvalueonconnect";
    let variable = PcVariable {
        name: key.to_owned(),
        class: ConstantClass::Scalar,
        data_type: DataType::F32,
        shape: Shape::Scalar,
        units: Text::empty(),
        scale: None,
        translate: None,
        minimum: None,
        maximum: None,
        digits: None,
        options: Arc::from([]),
        flags: ConstantFlags::default(),
        channel_value_on_connect: is_connect.then(|| channel.clone()),
        continuous_channel_value: (!is_connect).then_some(channel),
        line: line.line,
        raw: value.to_owned(),
    };
    insert_variable(definition, section, variable, line);
}

/// `[PcVariables]`. The shared option tables survive a repeated header so a
/// second block reuses the same `Arc` per define.
#[derive(Default)]
pub(crate) struct PcVariablesSink {
    option_tables: OptionTables,
}

impl SectionSink for PcVariablesSink {
    fn feed(
        &mut self,
        definition: &mut Definition,
        section: &mut SectionParser,
        lines: &[(SourcePos, &str)],
        expander: &Expander<'_>,
    ) {
        for (line, text) in lines {
            let Some((key, value)) = super::entry_line(section, *line, text) else {
                continue;
            };
            let raw_fields = split_fields(value);
            let fields = expander.expand(&raw_fields);
            if fields.truncated() {
                section.warn(
                    "fields-truncated",
                    format!(
                        "`{key}` expands past the field cap; the list is kept short and reported"
                    ),
                    *line,
                );
            }
            if fields.is_empty() {
                continue;
            }

            let lowered = fields
                .get(0)
                .unwrap_or_default()
                .trim_ascii()
                .to_ascii_lowercase();
            if lowered == "channelvalueonconnect" || lowered == "continuouschannelvalue" {
                insert_channel_value(definition, section, key, value, &fields, &lowered, *line);
                section.understand(*line);
                continue;
            }

            let Some(class) = ConstantClass::parse(&lowered) else {
                section.warn(
                    "unknown-class",
                    format!(
                        "`{key}` starts with {:?}, which is not a PC variable class",
                        fields.get(0).unwrap_or_default()
                    ),
                    *line,
                );
                continue;
            };
            let Some(data_type) = fields.get(1).and_then(DataType::parse) else {
                section.warn(
                    "unknown-type",
                    format!("`{key}` has data type {:?}", fields.get(1).unwrap_or("")),
                    *line,
                );
                continue;
            };

            let mut index = pc_shape_index(class, &fields, section, key, *line);
            let Some((shape, used)) = parse_pc_shape(class, &fields, index, key, *line, section)
            else {
                continue;
            };
            index += used;

            // A PC variable carries the same presentation attributes as a
            // `[Constants]` entry, without an offset: `array, S08, [10], "unit",
            // scale, translate, min, max, digits`. A string or a `bits` entry has
            // no numbers, so its storage keywords are collected here; the option
            // parser skips them.
            let mut flags = ConstantFlags::default();
            if matches!(class, ConstantClass::Bits | ConstantClass::String) {
                apply_keyword_fields(raw_fields.iter().copied().skip(index), &mut flags);
            }

            let options: Arc<[BitOption]> = if class == ConstantClass::Bits {
                self.option_tables
                    .table(shared_define(&raw_fields, index), &fields, index)
            } else {
                Arc::from([])
            };

            let (units, numbers) = if class == ConstantClass::Bits || class == ConstantClass::String
            {
                (Text::empty(), Vec::new())
            } else {
                split_numbers(fields.iter().skip(index), &mut flags, key, *line, section)
            };

            let variable = PcVariable {
                name: key.to_owned(),
                class,
                data_type,
                shape,
                units,
                scale: numbers.first().cloned(),
                translate: numbers.get(1).cloned(),
                minimum: numbers.get(2).cloned(),
                maximum: numbers.get(3).cloned(),
                digits: numbers.get(4).cloned(),
                options,
                flags,
                channel_value_on_connect: None,
                continuous_channel_value: None,
                line: line.line,
                raw: value.to_owned(),
            };
            insert_variable(definition, section, variable, *line);
            section.understand(*line);
        }
    }
}

fn insert_variable(
    definition: &mut Definition,
    section: &mut SectionParser,
    variable: PcVariable,
    line: SourcePos,
) {
    let name = variable.name.clone();
    section.record_origin(&name, line);

    if definition.pc_variables.insert(&name, variable).is_some() {
        section.error(
            "duplicate-name",
            format!("`{name}` is defined more than once; the later entry wins"),
            line,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SettingsContext;

    /// A minimal definition with the given `[Constants]` body.
    fn constants(body: &str) -> Definition {
        let text = format!("[MegaTune]\nsignature = \"test\"\n[Constants]\nnPages = 3\n{body}");
        crate::parse_str(&text, &SettingsContext::new()).expect("parses")
    }

    fn diagnostic_codes(definition: &Definition) -> Vec<&str> {
        definition
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code.as_ref())
            .collect()
    }

    #[test]
    fn page_sizes_keep_their_positions_when_a_field_is_invalid() {
        let definition = constants("pageSize = 128, invalid, 256\n");

        let sizes: Vec<u32> = definition.pages.iter().map(|page| page.size).collect();
        assert_eq!(sizes, [128, 0, 256], "page 3 must not shift into slot 2");
        assert!(
            diagnostic_codes(&definition).contains(&"bad-page-size"),
            "the unreadable slot is reported"
        );
    }

    #[test]
    fn an_empty_page_size_slot_keeps_its_position() {
        let definition = constants("pageSize = 128, , 256\n");

        let sizes: Vec<u32> = definition.pages.iter().map(|page| page.size).collect();
        assert_eq!(sizes, [128, 0, 256]);
        assert!(diagnostic_codes(&definition).contains(&"bad-page-size"));
    }

    #[test]
    fn an_invalid_page_size_at_the_end_still_reports_its_slot() {
        let definition = constants("pageSize = 128, 256, nope\n");

        let sizes: Vec<u32> = definition.pages.iter().map(|page| page.size).collect();
        assert_eq!(sizes, [128, 256, 0]);
        let reported = definition
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "bad-page-size")
            .expect("the bad slot is reported");
        assert!(
            reported.message.contains("position 3"),
            "message names the slot: {}",
            reported.message
        );
    }

    #[test]
    fn parameter_start_offsets_are_positional_too() {
        let definition =
            constants("pageSize = 128, 128, 128\nparameterStartOffset = 0, bad, 300\n");

        let offsets: Vec<u32> = definition
            .pages
            .iter()
            .map(|page| page.start_offset)
            .collect();
        assert_eq!(offsets, [0, 0, 300]);
        assert!(diagnostic_codes(&definition).contains(&"bad-page-offset"));
    }

    #[test]
    fn a_page_list_shorter_than_n_pages_keeps_the_remaining_pages_empty() {
        let definition = constants("pageSize = 128\n");

        assert_eq!(definition.pages.len(), 3, "nPages decides the page count");
        assert_eq!(definition.pages[1].size, 0);
        assert_eq!(definition.pages[2].size, 0);
    }

    #[test]
    fn next_offset_is_unknown_after_an_entry_of_unknown_size() {
        let definition = constants(
            "page = 1\n\
             first = scalar, U08, 0, \"u\", 1, 0, 0, 255, 0\n\
             dynamic = array, U08, 10, [unknownDimension], \"u\", 1, 0\n\
             next = scalar, U08, nextOffset, \"u\", 1, 0, 0, 255, 0\n",
        );

        let dynamic = definition.constant("dynamic").expect("keeps the entry");
        assert_eq!(dynamic.address, Some(10));
        assert_eq!(dynamic.byte_size(), None);

        let next = definition.constant("next").expect("keeps the entry");
        assert_eq!(
            next.address, None,
            "a stale cursor must not fabricate an address"
        );
        assert_eq!(next.offset, Offset::Unknown);
        assert!(diagnostic_codes(&definition).contains(&"bad-offset"));
    }

    #[test]
    fn last_offset_still_names_the_last_known_address() {
        let definition = constants(
            "page = 1\n\
             first = scalar, U16, 0, \"u\", 1, 0, 0, 255, 0\n\
             dynamic = array, U08, 20, [unknownDimension], \"u\", 1, 0\n\
             same = scalar, U08, lastOffset, \"u\", 1, 0, 0, 255, 0\n",
        );

        let same = definition.constant("same").expect("keeps the entry");
        assert_eq!(same.offset, Offset::Last);
        assert_eq!(same.address, Some(20));
    }

    #[test]
    fn last_offset_after_an_unknown_address_stays_unknown() {
        let definition = constants(
            "page = 1\n\
             first = scalar, U16, 0, \"u\", 1, 0, 0, 255, 0\n\
             dynamic = scalar, U08, { someExpr }, \"u\", 1, 0, 0, 255, 0\n\
             same = scalar, U08, lastOffset, \"u\", 1, 0, 0, 255, 0\n",
        );

        let same = definition.constant("same").expect("keeps the entry");
        assert_eq!(
            same.address, None,
            "an older entry's address must not be reused"
        );
        assert_eq!(same.offset, Offset::Unknown);
    }

    #[test]
    fn an_invalid_page_declaration_leaves_the_page_unknown() {
        let definition = constants(
            "page = 1\n\
             a = scalar, U08, 0, \"u\", 1, 0, 0, 255, 0\n\
             page = not-a-page\n\
             b = scalar, U08, nextOffset, \"u\", 1, 0, 0, 255, 0\n",
        );

        assert!(diagnostic_codes(&definition).contains(&"bad-page"));

        let a = definition.constant("a").expect("first entry");
        assert_eq!(a.page, 1);

        let b = definition.constant("b").expect("second entry");
        assert_eq!(b.page, 0, "a failed declaration must not keep page 1");
        assert_eq!(b.offset, Offset::Unknown);
        assert_eq!(
            b.address, None,
            "a lost page has no start to derive an address from"
        );
    }

    #[test]
    fn page_zero_is_not_a_page() {
        let definition = constants(
            "page = 0\n\
             burnCommand = \"Z%2i\"\n\
             x = scalar, U08, nextOffset, \"u\", 1, 0, 0, 255, 0\n",
        );

        assert!(diagnostic_codes(&definition).contains(&"bad-page"));
        assert!(
            definition
                .pages
                .iter()
                .all(|page| page.burn_command.is_none()),
            "page 0 must not become a global command list"
        );
        let x = definition.constant("x").expect("the constant is kept");
        assert_eq!(x.page, 0, "page 0 is the model's no-page value");
        assert_eq!(x.address, None);
    }

    #[test]
    fn a_page_command_after_an_invalid_page_is_ignored() {
        let definition = constants(
            "page = 1\n\
             page = not-a-page\n\
             burnCommand = \"Z%2i\"\n",
        );

        assert!(
            diagnostic_codes(&definition).contains(&"bad-page-command"),
            "the ignored command is reported: {:?}",
            diagnostic_codes(&definition)
        );
        assert!(
            definition
                .pages
                .iter()
                .all(|page| page.burn_command.is_none()),
            "a command with no page context must not become global"
        );
    }

    #[test]
    fn a_command_before_any_page_is_a_section_wide_list() {
        let definition = constants(
            "nPages = 2\n\
             pageReadCommand = \"r1\", \"r2\"\n\
             page = 1\n\
             x = scalar, U08, 0, \"u\", 1, 0\n",
        );

        let commands: Vec<&str> = definition
            .pages
            .iter()
            .filter_map(|page| page.read_command.as_ref())
            .map(|command| command.raw.as_str())
            .collect();
        assert_eq!(commands, ["r1", "r2"]);
    }

    #[test]
    fn a_new_page_restarts_the_offset_cursor() {
        let definition = constants(
            "page = 1\n\
             a = scalar, U16, 0, \"u\", 1, 0, 0, 255, 0\n\
             page = 2\n\
             b = scalar, U08, nextOffset, \"u\", 1, 0, 0, 255, 0\n",
        );

        assert_eq!(definition.constant("a").and_then(|c| c.address), Some(0));
        assert_eq!(
            definition.constant("b").and_then(|c| c.address),
            Some(0),
            "a new page starts at offset 0"
        );
    }

    #[test]
    fn an_invalid_string_length_drops_the_entry_with_a_diagnostic() {
        let definition = constants("page = 1\nbad = string, ASCII, @\n");

        assert!(definition.constant("bad").is_none());
        assert!(diagnostic_codes(&definition).contains(&"bad-string-length"));
    }

    #[test]
    fn a_missing_string_length_is_reported() {
        let definition = constants("page = 1\nbad = string, ASCII\n");

        assert!(definition.constant("bad").is_none());
        assert!(diagnostic_codes(&definition).contains(&"missing-string-length"));
    }

    #[test]
    fn a_valid_string_length_and_column_count_are_kept() {
        let definition = constants("page = 1\ntext = string, ASCII, 32, 8, 4\n");

        let text = definition.constant("text").expect("the entry parses");
        assert!(matches!(
            text.shape,
            Shape::Text {
                length: Dimension::Fixed(8),
                columns: Some(Dimension::Fixed(4)),
            }
        ));
        assert_eq!(text.address, Some(32));
    }

    #[test]
    fn an_invalid_string_column_count_keeps_the_length() {
        let definition = constants("page = 1\ntext = string, ASCII, 32, 8, @\n");

        let text = definition.constant("text").expect("the length is usable");
        assert!(matches!(
            text.shape,
            Shape::Text {
                length: Dimension::Fixed(8),
                columns: None,
            }
        ));
        assert!(diagnostic_codes(&definition).contains(&"bad-string-columns"));
    }
}
