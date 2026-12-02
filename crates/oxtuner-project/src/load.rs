//! Loading `.msq` values into a [`Tune`], and formatting them back.
//!
//! The file stores **user-unit values keyed by name**; the tune stores raw
//! values. This module is the only place that crosses that boundary:
//!
//! - load: user text → [`VariableSpec::to_raw`] → [`Tune`];
//! - save: raw → [`VariableSpec::to_user`] → text.
//!
//! Bit fields are the exception: the file writes their **label**
//! (`"TPS"`), not a number, so the definition's option list is the mapping.
//! A quoted label is always looked up, even when it reads as a number, because
//! Speeduino names options `"1"`, `"30"` and `"2.0"`.
//! Text constants keep their quotes in the file and lose them in the tune.
//!
//! Presentation attributes are expressions over the file's own values, so a
//! scale such as `{fuelLoadRes}` resolves through computed channels, arrays and
//! the definition's channel-offset builtins before the layout is frozen.
//!
//! Every value that cannot be converted is skipped and reported; the working
//! tune keeps its definition default and the original text stays in the
//! document, so a save cannot silently lose it. A `<pageData>` block written by
//! another tool is cross-checked against the decoded constants and reported as
//! a warning, never used as a value source.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use oxtuner_ini::expr::EvalContext;
use oxtuner_ini::{ChannelKind, DataType, Definition, Shape};
use oxtuner_tune::{EntryShape, Owner, PageRebuild, Tune, TuneLayout, Values, VariableSpec};

use crate::check::{IssueKind, LoadReport, check_page_data};
use crate::msq::{Msq, MsqEntry};

/// A tune loaded from a `.msq`, with its frozen layout and the load report.
#[derive(Debug)]
pub struct LoadedTune {
    /// The working image, values in raw units.
    pub tune: Tune,
    /// The layout every value was interpreted through.
    pub layout: Arc<TuneLayout>,
    /// What the load gate found.
    pub report: LoadReport,
    /// The variables the file carried, in the order the file lists them.
    ///
    /// An import applies only these onto the working image, so a constant the
    /// file omits keeps the value the ECU gave it. A derived bit alias that the
    /// writer leaves out is the common case.
    pub applied: Vec<String>,
}

/// Why a tune value cannot be written back to text.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum FileValueError {
    /// A bit value has no label in the definition.
    NoLabel {
        /// Variable name.
        name: String,
        /// The raw value with no option.
        raw: f64,
    },
    /// The declared shape and the stored values disagree.
    WrongElementCount {
        /// Variable name.
        name: String,
        /// Values present in the tune.
        found: usize,
        /// Values the shape declares.
        expected: usize,
    },
    /// A text value cannot be written as it stands.
    Text {
        /// Variable name.
        name: String,
        /// Why.
        reason: String,
    },
    /// A bit label cannot be written as it stands.
    Label {
        /// Variable name.
        name: String,
        /// The raw value whose label it is.
        raw: f64,
        /// Why the label cannot be written.
        reason: String,
    },
}

impl fmt::Display for FileValueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLabel { name, raw } => {
                write!(formatter, "`{name}`: no option label for value {raw}")
            }
            Self::WrongElementCount {
                name,
                found,
                expected,
            } => write!(
                formatter,
                "`{name}`: {found} values in the tune, {expected} declared"
            ),
            Self::Text { name, reason } => write!(formatter, "`{name}`: {reason}"),
            Self::Label { name, raw, reason } => write!(
                formatter,
                "`{name}`: the label for value {raw} cannot be written: {reason}"
            ),
        }
    }
}

impl std::error::Error for FileValueError {}

impl FileValueError {
    /// The variable the value belongs to, or the page for a page-level error.
    pub fn name(&self) -> String {
        match self {
            Self::NoLabel { name, .. }
            | Self::WrongElementCount { name, .. }
            | Self::Text { name, .. }
            | Self::Label { name, .. } => name.clone(),
        }
    }
}

/// Loads every value the definition and the file agree about.
pub fn load(msq: &Msq, definition: &Definition) -> LoadedTune {
    let mut report = crate::check::check(msq, definition);

    // Presentation expressions (`{fuelLoadRes}`, `{idleRes}`, …) are resolved
    // against the user-unit values in the file, so collect those before
    // building the layout.
    //
    // Two things the old code missed:
    // - bit fields are stored as labels (`"MAP"`), not numbers, so the
    //   definition's option list is the mapping back to a value;
    // - computed output channels (`fuelLoadRes`, `idleRes`, …) are expressions
    //   over those values, so a scale like `{fuelLoadRes}` needs one level of
    //   recursion, not just the raw file values.
    let values = collect_file_values(msq, definition);
    let resolver = Resolver::new(
        definition,
        &values.constants,
        &values.pc_values,
        &values.arrays,
    );
    let mut context = ExprContext {
        resolver: &resolver,
    };

    let layout = Arc::new(TuneLayout::build_with_context(definition, &mut context));
    if let Some(chain) = resolver.take_too_deep() {
        report.warn(
            IssueKind::Definition,
            format!(
                "computed channel chain `{chain}` is deeper than {MAX_EXPR_DEPTH}; \
                 the value stays unresolved"
            ),
        );
    }
    for issue in layout.issues() {
        report.warn(IssueKind::Definition, issue.to_string());
    }

    crate::check::drop_derived_missing(&mut report, |name| layout.is_alias(name));

    let mut tune = Tune::new(Arc::clone(&layout));
    // An array default the definition declares per cell is not in the layout,
    // so a tune that omits the array would otherwise open on zeros and then
    // save those zeros over the declared values.
    crate::msq::apply_definition_defaults(&mut tune, definition);

    let mut applied = Vec::new();
    for entry in msq.entries() {
        if entry.is_nameless() {
            continue;
        }
        let Some(index) = layout.index(&entry.name) else {
            // Orphans were reported once by the check layer.
            report.skipped += 1;
            continue;
        };
        let spec = &layout.variables()[index];

        match load_entry(&mut tune, spec, definition, &entry, &mut report) {
            Ok(()) => {
                report.loaded += 1;
                applied.push(spec.name.clone());
            }
            Err(reason) => {
                report.skipped += 1;
                report.warn(
                    IssueKind::ValueSkipped,
                    format!("`{}`: {reason}; the definition default is used", entry.name),
                );
            }
        }
    }

    reconcile_pages(&layout, &mut tune, &applied, &mut report);
    check_page_data(msq, definition, &layout, &tune, &mut report);

    LoadedTune {
        tune,
        layout,
        report,
        applied,
    }
}

/// Rebuilds each page from the values the file carried and decodes it back.
///
/// A tune file is not a whole image: it leaves derived constants out. Encoding
/// the page from the values it did carry and decoding every variable back makes
/// a constant that shares bytes follow the variable that owns them, instead of
/// keeping a default the file never wrote.
fn reconcile_pages(
    layout: &Arc<TuneLayout>,
    tune: &mut Tune,
    applied: &[String],
    report: &mut LoadReport,
) {
    for page in layout.pages() {
        let names = layout.page_patch_names(applied, page.page);

        // A page with nothing the file wrote and no view to derive has nothing
        // to reconcile; this is the common page and keeps an open cheap.
        let has_alias = page
            .variables
            .iter()
            .any(|index| layout.is_alias_at(*index));
        if names.is_empty() && !has_alias {
            continue;
        }
        // The one answer to "can the codec rebuild this page at all", shared
        // with the settle path. Such a page keeps the values it has, but a view
        // is not a value of its own: it follows the bytes its owner holds, so
        // it is derived either way and only the numbers and text stand still.
        let verdict = layout.page_rebuild(page.page);
        if verdict != PageRebuild::Allowed {
            if let Err(error) = layout.derive_views(page.page, tune, applied) {
                report.warn(
                    IssueKind::ValueSkipped,
                    format!("page {}: {error}", page.page),
                );
            }
            match verdict {
                // The page cannot be rebuilt without declaration order choosing
                // a winner, so the file's values stand.
                PageRebuild::Ambiguous => tracing::debug!(
                    page = page.page.get(),
                    "constants share bytes with no owner; the page is not reconciled"
                ),
                // A definition quirk, not a user problem: the page keeps the
                // file's values instead of being rebuilt through the overlap.
                PageRebuild::TextOverlap => tracing::debug!(
                    page = page.page.get(),
                    "a text field overlaps another value; the page is not reconciled"
                ),
                PageRebuild::Allowed => {}
            }
            continue;
        }

        // Two values for one set of bytes have no single answer to give.
        // Rebuilding the page would pick one by the order the file lists them
        // in, so the page is left as loaded and the caller decides what to do
        // about it. That is the file stating two answers (or user-unit
        // rounding splitting one into two); the message names the pair because
        // the caller treats them the same.
        let carried = |name: &str| applied.iter().any(|other| other.eq_ignore_ascii_case(name));
        let clash = layout
            .value_conflicts(page.page, tune)
            .into_iter()
            .find(|conflict| carried(&conflict.first) && carried(&conflict.second));
        if let Some(conflict) = clash {
            report.warn(
                IssueKind::ValueSkipped,
                format!(
                    "page {}: the values for `{}` and `{}` cannot both stand over the bytes \
                     they share, so the page is left as loaded",
                    page.page, conflict.first, conflict.second
                ),
            );
            tracing::debug!(
                page = page.page.get(),
                "the file carries values the shared bytes cannot both hold; the page is not reconciled"
            );
            continue;
        }

        let outcome = (|| {
            let base = oxtuner_tune::encode_page(layout, page.page, tune)?;
            let patched = oxtuner_tune::patch_page(layout, page.page, &base, tune, &names)?;

            // Decode into a scratch that already holds the tune: a page also
            // carries values the file did not write, and a value the codec
            // refuses keeps what the tune held instead of falling to zero.
            let mut decoded = tune.fork_values();
            oxtuner_tune::decode_page(layout, page.page, &patched, &mut decoded)?;

            // The values the file wrote, the owners whose bytes a view wrote,
            // every view on the page, and every constant that shares bytes with
            // any of those follow the decoded result. Moving one constant moves
            // the bytes its neighbours also claim, and a neighbour left behind
            // would hold a value the rebuild just replaced.
            let mut moved: Vec<&str> = layout.names_sharing_bytes_with(&names);
            for name in &names {
                if let Some(owner) = layout.alias_owner(name)
                    && !moved.contains(&owner)
                {
                    moved.push(owner);
                }
            }
            for index in &page.variables {
                if layout.is_alias_at(*index) {
                    let name = layout.variables()[*index].name.as_str();
                    if !moved.contains(&name) {
                        moved.push(name);
                    }
                }
            }

            tune.replace_named_values(&decoded, &moved)
        })();

        if let Err(error) = outcome {
            report.warn(
                IssueKind::ValueSkipped,
                format!("page {}: {error}", page.page),
            );
        }
    }
}

/// The values a `.msq` carries, in user units, keyed by lowercased name.
#[derive(Debug, Default)]
struct FileValues {
    /// Definition constants and bit fields, which shadow nothing.
    constants: HashMap<String, f64>,
    /// `[PcVariables]` settings, which a computed channel of the same name
    /// shadows: the channel describes what the value means, the file only
    /// holds the controller's copy of it.
    pc_values: HashMap<String, f64>,
    /// Numeric arrays for `arrayValue`, including one-cell arrays written with
    /// a single token.
    arrays: HashMap<String, Vec<f64>>,
}

/// Builds a layout whose presentation expressions resolve against `tune`.
///
/// A creation seeded from a controller changes the values those expressions
/// read: a scale written as `{0.1 / stoich}` means one thing with the
/// definition's default and another with the ECU's `stoich`. Reloading the
/// written file resolves them against the file's values, so the scaffold has to
/// use that same context or its text would read back as different bytes.
pub(crate) fn layout_for_tune(definition: &Definition, tune: &Tune) -> Arc<TuneLayout> {
    let values = collect_tune_values(tune);
    let resolver = Resolver::new(
        definition,
        &values.constants,
        &values.pc_values,
        &values.arrays,
    );
    let mut context = ExprContext {
        resolver: &resolver,
    };

    Arc::new(TuneLayout::build_with_context(definition, &mut context))
}

/// Collects the user-unit values a presentation expression can read.
///
/// It mirrors [`collect_file_values`], but reads the tune instead of a
/// document. A value whose own scale cannot be resolved falls back to its raw
/// form; the expression then sees the same number the tune holds.
fn collect_tune_values(tune: &Tune) -> FileValues {
    let mut values = FileValues::default();

    for spec in tune.layout().variables() {
        let Some(raw) = tune.value(&spec.name) else {
            continue;
        };
        let Values::Numbers(numbers) = raw else {
            continue;
        };

        let user: Vec<f64> = numbers
            .iter()
            .map(|number| spec.to_user(*number).unwrap_or(*number))
            .collect();
        let key = spec.name.to_ascii_lowercase();

        if user.len() > 1 {
            if user.iter().all(|value| value.is_finite()) {
                values.arrays.insert(key, user);
            }
            continue;
        }

        // A declared one-cell array is still an array for an element lookup.
        if matches!(spec.shape, EntryShape::Array { .. })
            && let Some(first) = user.first()
            && first.is_finite()
        {
            values.arrays.insert(key.clone(), vec![*first]);
        }

        if spec.ini_page().is_none()
            && let Some(first) = user.first()
            && first.is_finite()
        {
            values.pc_values.insert(key.clone(), *first);
        }

        if let Some(first) = user.first()
            && first.is_finite()
        {
            values.constants.insert(key, *first);
        }
    }

    values
}

/// Whether the definition declares `name` as a numeric array.
///
/// A one-cell array is written with one token, which looks just like a scalar
/// in the file. The declared shape is the only way to tell the two apart.
fn is_declared_array(definition: &Definition, name: &str) -> bool {
    let is_array = |shape: &Shape| matches!(shape, Shape::List(_) | Shape::Table { .. });

    definition
        .constant(name)
        .is_some_and(|constant| is_array(&constant.shape))
        || definition
            .pc_variables
            .get_ignore_case(name)
            .is_some_and(|variable| is_array(&variable.shape))
}

/// Collects the file values that presentation expressions can read.
///
/// Bit fields are stored as labels, so they are mapped back through the
/// definition's option list, the same way [`load_entry`] maps them on the way
/// into the tune. Multi-token values feed `arrayValue()` and `name[index]`; a
/// declared one-cell array also feeds them with its single token, while still
/// answering a plain name reference as a scalar.
fn collect_file_values(msq: &Msq, definition: &Definition) -> FileValues {
    let mut values = FileValues::default();

    for entry in msq.entries() {
        if entry.is_nameless() {
            continue;
        }

        let key = entry.name.to_ascii_lowercase();
        let written = entry.value.trim();

        // A quoted value is one value, never an array, even when its label
        // contains spaces (`"Open Loop"`). Only an unquoted multi-token value
        // can be an array.
        if !is_quoted(written) {
            let mut tokens = written.split_whitespace();
            let Some(first) = tokens.next() else {
                continue;
            };
            let second = tokens.next();

            if second.is_some() {
                let mut array = Vec::new();
                let mut valid = true;

                for token in std::iter::once(first).chain(second).chain(tokens) {
                    match token.parse::<f64>() {
                        Ok(value) if value.is_finite() => array.push(value),
                        _ => {
                            valid = false;
                            break;
                        }
                    }
                }

                if valid {
                    values.arrays.insert(key, array);
                }

                continue;
            }
        }

        let text = unquote(&entry.value);

        // Only a PcVariable the definition lists is a controller setting. A
        // constant keeps its old precedence, and so does a name the
        // definition does not list at all: neither can be the file's copy of
        // a computed channel.
        let is_pc = definition
            .pc_variables
            .get_ignore_case(&entry.name)
            .is_some();
        let map = if is_pc {
            &mut values.pc_values
        } else {
            &mut values.constants
        };

        if let Ok(value) = text.trim().parse::<f64>() {
            if value.is_finite() {
                // A scalar number, or a bit field written as a bare number.
                map.insert(key.clone(), value);

                // Expressions read the written text, including a quoted
                // number; the loader may still reject that spelling and keep
                // its default.
                if is_declared_array(definition, &entry.name) {
                    values.arrays.insert(key, vec![value]);
                }
            }

            continue;
        }

        let options = match definition.constant(&entry.name) {
            Some(constant) => Some(&constant.options),
            None => definition
                .pc_variables
                .get_ignore_case(&entry.name)
                .map(|variable| &variable.options),
        };

        if let Some(options) = options {
            let trimmed = text.trim();

            if let Some(option) = options.iter().find(|option| option.label.trim() == trimmed) {
                let raw = f64::from(option.value);
                map.insert(key, raw);
            }
        }
    }

    values
}

/// The deepest computed-channel chain the resolver follows.
///
/// Real definitions chain a scale through one or two channels
/// (`{fuelLoadRes}` -> `algorithm`); the cap keeps a broken definition from
/// recursing without bound. The cycle guard catches a channel that names
/// itself, this cap catches a genuinely long chain.
const MAX_EXPR_DEPTH: usize = 4;

/// The lowercase form of `name`, borrowed when it already is lowercase.
///
/// Definitions spell identifiers in lower case most of the time, so this keeps
/// the common path allocation-free.
fn lower_key<'a>(name: &'a str, buffer: &'a mut String) -> &'a str {
    if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
        buffer.clear();
        buffer.extend(name.chars().map(|character| character.to_ascii_lowercase()));
        buffer.as_str()
    } else {
        name
    }
}

/// Files values plus the definition's computed channels, resolved on demand.
struct Resolver<'a> {
    definition: &'a Definition,
    /// Constants and bit fields, which shadow nothing.
    constants: &'a HashMap<String, f64>,
    /// Controller settings, which a computed channel of the same name shadows.
    pc_values: &'a HashMap<String, f64>,
    /// File arrays, keyed by lowercased name, for `arrayValue`.
    arrays: &'a HashMap<String, Vec<f64>>,
    /// The channels currently being resolved, outermost first.
    stack: std::cell::RefCell<Vec<String>>,
    /// The first chain that ran past [`MAX_EXPR_DEPTH`], for one warning.
    too_deep: std::cell::RefCell<Option<String>>,
}

impl<'a> Resolver<'a> {
    fn new(
        definition: &'a Definition,
        constants: &'a HashMap<String, f64>,
        pc_values: &'a HashMap<String, f64>,
        arrays: &'a HashMap<String, Vec<f64>>,
    ) -> Self {
        Self {
            definition,
            constants,
            pc_values,
            arrays,
            stack: std::cell::RefCell::new(Vec::new()),
            too_deep: std::cell::RefCell::new(None),
        }
    }

    /// Resolves one identifier: a constant first, then a computed channel,
    /// then a controller setting.
    ///
    /// A `[PcVariables]` scalar that shares a name with an `[OutputChannels]`
    /// channel is the controller's copy of a computed value (Speeduino's
    /// `fuelLoadMax` is 255 in the file while the channel computes 511), so
    /// the channel wins and the file value only answers when no channel
    /// claims the name.
    fn resolve(&self, name: &str) -> Option<f64> {
        let mut lowered = String::new();
        let key = lower_key(name, &mut lowered);

        if let Some(value) = self.constants.get(key) {
            return Some(*value);
        }

        {
            let mut stack = self.stack.borrow_mut();

            if stack.iter().any(|seen| seen == key) {
                return None;
            }

            if stack.len() >= MAX_EXPR_DEPTH {
                let chain = stack
                    .iter()
                    .map(String::as_str)
                    .chain(std::iter::once(key))
                    .collect::<Vec<&str>>()
                    .join(" -> ");
                self.too_deep.borrow_mut().get_or_insert(chain);
                return None;
            }

            stack.push(key.to_owned());
        }

        let value = self.definition.channel(name).and_then(|channel| {
            let ChannelKind::Computed(expression) = &channel.kind else {
                return None;
            };

            expression.evaluate_with(&mut ExprContext { resolver: self })
        });

        self.stack.borrow_mut().pop();

        // A controller setting answers only when no computed channel claims
        // the name: it is the ECU's copy of a value the definition derives.
        value.or_else(|| self.pc_values.get(key).copied())
    }

    fn take_too_deep(&self) -> Option<String> {
        self.too_deep.borrow_mut().take()
    }

    /// Resolves `arrayValue(array.name, index)` and `name[index]`.
    ///
    /// The dialect prefixes the reference with `array.`; both spellings land on
    /// the same file array. A fraction index or a name the file does not carry
    /// stays unresolved. Element lookups read the file/tune copy directly; a
    /// computed channel of the same name shadows only a plain-name reference.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::as_conversions,
        reason = "the index is checked non-negative and integral before the cast"
    )]
    fn array_value(&self, name: &str, index: f64) -> Option<f64> {
        if index < 0.0 || index.fract() != 0.0 {
            return None;
        }
        let index = usize::try_from(index as i64).ok()?;

        let mut lowered = String::new();
        let key = lower_key(name, &mut lowered);
        let key = key.strip_prefix("array.").unwrap_or(key);

        self.arrays.get(key)?.get(index).copied()
    }

    /// The `getChannel*ByOffset` builtins.
    ///
    /// A definition uses them so a curve adopts the scaling of whichever load
    /// channel the tuner picked. The value is the metadata of the scalar
    /// channel declared at that byte offset in the realtime block. An offset
    /// with no scalar channel stays unresolved, never guessed.
    ///
    /// Min and max are the channel's encodable physical range, and digits is
    /// zero, because the realtime grammar carries neither.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::as_conversions,
        reason = "the offset is checked non-negative and integral before the cast"
    )]
    fn channel_builtin(&self, name: &str, arguments: &[f64]) -> Option<f64> {
        let [offset] = arguments else {
            return None;
        };
        if *offset < 0.0 || offset.fract() != 0.0 {
            return None;
        }
        let offset = u32::try_from(*offset as i64).ok()?;

        let channel =
            self.definition
                .channels
                .iter()
                .find_map(|(_, channel)| match &channel.kind {
                    ChannelKind::Measured {
                        offset: at,
                        data_type,
                        bits: None,
                        ..
                    } if *at == offset => Some((channel, *data_type)),
                    _ => None,
                })?;
        let (channel, data_type) = channel;

        let scale = channel.scale.literal()?;
        let translate = channel.translate.literal()?;
        let (raw_min, raw_max) = raw_range(data_type)?;
        let (low, high) = ((raw_min + translate) * scale, (raw_max + translate) * scale);

        match name.to_ascii_lowercase().as_str() {
            "getchannelscalebyoffset" => Some(scale),
            "getchanneltranslatebyoffset" => Some(translate),
            "getchannelminbyoffset" => Some(low.min(high)),
            "getchannelmaxbyoffset" => Some(low.max(high)),
            "getchanneldigitsbyoffset" => Some(0.0),
            _ => None,
        }
    }
}

/// An [`EvalContext`] over a [`Resolver`].
struct ExprContext<'a, 'r> {
    resolver: &'r Resolver<'a>,
}

impl EvalContext for ExprContext<'_, '_> {
    fn value(&mut self, name: &str) -> Option<f64> {
        self.resolver.resolve(name)
    }

    fn array_value(&mut self, name: &str, index: f64) -> Option<f64> {
        self.resolver.array_value(name, index)
    }

    fn element(&mut self, name: &str, index: f64) -> Option<f64> {
        self.resolver.array_value(name, index)
    }

    fn function(&mut self, name: &str, arguments: &[f64]) -> Option<f64> {
        self.resolver.channel_builtin(name, arguments)
    }
}

/// The raw values a realtime storage type can hold.
fn raw_range(data_type: DataType) -> Option<(f64, f64)> {
    Some(match data_type {
        DataType::U08 | DataType::M08 => (0.0, 255.0),
        DataType::S08 => (-128.0, 127.0),
        DataType::U16 => (0.0, 65_535.0),
        DataType::S16 => (-32_768.0, 32_767.0),
        DataType::U32 => (0.0, 4_294_967_295.0),
        DataType::S32 => (-2_147_483_648.0, 2_147_483_647.0),
        DataType::F32 => (f64::from(f32::MIN), f64::from(f32::MAX)),
        DataType::U64 => (0.0, 18_446_744_073_709_551_615.0),
        DataType::S64 => (-9_223_372_036_854_775_808.0, 9_223_372_036_854_775_807.0),
        DataType::Ascii => return None,
    })
}

/// Applies the project's stored PC variable values on top of the loaded tune.
///
/// `pcVariableValues.msq` holds application-level values that live beside the
/// tune. Only names the layout owns as PC variables are applied; a calibration
/// constant written there is ignored, because the tune file is its source.
pub fn apply_pc_overrides(
    tune: &mut Tune,
    layout: &TuneLayout,
    definition: &Definition,
    values: &Msq,
    report: &mut LoadReport,
) {
    for entry in values.entries() {
        if entry.is_nameless() {
            continue;
        }

        let Some(index) = layout.index(&entry.name) else {
            continue;
        };
        let spec = &layout.variables()[index];

        if spec.owner != Owner::Pc {
            continue;
        }

        if let Err(reason) = load_entry(tune, spec, definition, &entry, report) {
            report.warn(
                IssueKind::ValueSkipped,
                format!(
                    "`{}`: the project override was skipped ({reason}); the tune value is kept",
                    entry.name
                ),
            );
        }
    }
}

fn load_entry(
    tune: &mut Tune,
    spec: &VariableSpec,
    definition: &Definition,
    entry: &MsqEntry,
    report: &mut LoadReport,
) -> Result<(), String> {
    match spec.shape {
        EntryShape::Text { len } => {
            let text = unquote(&entry.value);
            if text.chars().count() > len {
                return Err(format!(
                    "the text is {} characters, the definition allows {len}",
                    text.chars().count()
                ));
            }
            tune.set_image_text(&spec.name, &text)
                .map_err(|error| error.to_string())
        }
        EntryShape::Bits { .. } => {
            let raw = label_to_raw(spec, definition, entry)?;
            tune.set_image_raw(&spec.name, 0, raw)
                .map_err(|error| error.to_string())
        }
        EntryShape::Scalar | EntryShape::Array { .. } => load_numbers(tune, spec, entry, report),
    }
}

/// Loads a scalar or array value: parse, convert, then write.
///
/// Every token is parsed and converted before any cell is written, so a bad
/// value halfway through a list leaves the variable entirely at its default.
#[expect(
    clippy::float_cmp,
    reason = "a clamp that fits returns its input unchanged, which is the question here"
)]
fn load_numbers(
    tune: &mut Tune,
    spec: &VariableSpec,
    entry: &MsqEntry,
    report: &mut LoadReport,
) -> Result<(), String> {
    let tokens = entry.tokens();
    let expected = spec.element_count();
    if tokens.len() != expected {
        return Err(format!(
            "the file has {} values, the definition declares {expected}",
            tokens.len()
        ));
    }

    // Parse every token before converting or writing any cell: a bad value
    // halfway through a list must leave the variable at its default, not half
    // from the file.
    let mut users = Vec::with_capacity(tokens.len());
    for (index, token) in tokens.iter().enumerate() {
        let user = match token.parse::<f64>() {
            Ok(value) if value.is_finite() => value,
            Ok(_) => return Err(format!("`{token}` at {index} is not a finite number")),
            Err(_) => return Err(format!("`{token}` at {index} is not a number")),
        };
        users.push(user);
    }

    let mut out_of_range: Option<(f64, f64, f64)> = None;
    let mut out_of_storage: Option<(usize, f64, f64)> = None;
    let mut raws = Vec::with_capacity(users.len());

    for (index, user) in users.into_iter().enumerate() {
        // The declared range bounds an edit and the display; it does not make a
        // file value wrong. A controller can hold a byte its definition's range
        // does not cover, and rewriting it would lose what the file states.
        let low = spec.minimum.unwrap_or(f64::NEG_INFINITY);
        let high = spec.maximum.unwrap_or(f64::INFINITY);
        let (low, high) = (low.min(high), low.max(high));
        if user < low || user > high {
            out_of_range.get_or_insert((user, low, high));
        }

        let conversion = spec.to_raw(user).map_err(|error| error.to_string())?;
        if !conversion.raw.is_finite() {
            return Err(format!(
                "`{}`[{index}] = {user} has no finite raw value",
                spec.name
            ));
        }

        // The storage type is the one hard boundary: a byte the type cannot
        // hold has to be clamped, and the report says so.
        let raw = spec.clamp_storage(conversion.raw);
        if raw != conversion.raw {
            out_of_storage.get_or_insert((index, user, raw));
        }
        raws.push(raw);
    }

    // Every cell converted before any is written, so a refused value leaves
    // the variable entirely at its default.
    for (index, raw) in raws.into_iter().enumerate() {
        tune.set_image_raw(&spec.name, index, raw)
            .map_err(|error| error.to_string())?;
    }

    if let Some((index, value, raw)) = out_of_storage {
        let cell = if matches!(spec.shape, EntryShape::Array { .. }) {
            format!("`{}`[{index}]", spec.name)
        } else {
            format!("`{}`", spec.name)
        };
        report.warn(
            IssueKind::ValueOutOfRange,
            format!(
                "{cell} = {value} does not fit the declared storage type; it was clamped to \
                 raw {raw}"
            ),
        );
    }

    if let Some((found, low, high)) = out_of_range {
        let range = match (low.is_finite(), high.is_finite()) {
            (true, true) => format!("{low}..{high}"),
            (true, false) => format!("the declared minimum {low}"),
            (false, true) => format!("the declared maximum {high}"),
            (false, false) => "its declared range".to_owned(),
        };

        report.warn(
            IssueKind::ValueOutOfRange,
            format!(
                "`{}` = {found} is outside {range}; the value is kept as written",
                spec.name
            ),
        );
    }

    Ok(())
}

/// The bit value a label stands for.
///
/// A **quoted** label is always looked up in the definition's option list, even
/// when it reads as a number: Speeduino names options `"1"`, `"30"` and `"2.0"`,
/// and their values are list positions, not the text. A bare number is taken as
/// the field value directly. The option's index is its value when the dialect
/// did not spell one out, matching `TunerStudio`'s list semantics.
fn label_to_raw(
    spec: &VariableSpec,
    definition: &Definition,
    entry: &MsqEntry,
) -> Result<f64, String> {
    let written = entry.value.trim();
    // `TunerStudio` writes the chosen label back with the separator that
    // followed it in the definition (`"Generic (Fixed List)".`), so a quoted
    // label may carry one trailing period. A label that ends in a period of its
    // own keeps it: there the quote is still the last character.
    let written = written
        .strip_suffix('.')
        .filter(|stripped| stripped.ends_with('"'))
        .unwrap_or(written);

    let text = unquote(written);

    if !is_quoted(written)
        && let Ok(number) = text.trim().parse::<f64>()
        && number.is_finite()
    {
        return Ok(number);
    }

    let options = match definition.constant(&spec.name) {
        Some(constant) => &constant.options,
        None => match definition.pc_variables.get(&spec.name) {
            Some(variable) => &variable.options,
            None => return Err("the definition has no bit options for this value".to_owned()),
        },
    };

    // A bit field without labels is a raw value; the file quotes it (`"0"`).
    if options.is_empty() {
        return text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .ok_or_else(|| {
                format!(
                    "`{text}` is not a finite number, and the definition labels none of its bits"
                )
            });
    }

    options
        .iter()
        .find(|option| option.label.trim() == text.trim())
        .or_else(|| {
            // A writer that split the label list on commas only stored the
            // whole first field, several labels joined by the separator
            // (`Generic (Fixed List)". "Generic (ini File)". "CAN`). That
            // field always starts at the first option, so selecting the option
            // whose label it starts with is right; a later chunk would not be
            // stored by any writer seen so far.
            options.iter().find(|option| {
                let label = option.label.trim();

                !label.is_empty()
                    && text
                        .trim()
                        .strip_prefix(label)
                        .is_some_and(|rest| rest.starts_with("\"."))
            })
        })
        .map(|option| f64::from(option.value))
        .ok_or_else(|| format!("`{text}` is not one of the definition's labels"))
}

/// Why a character cannot be written into a `.msq` string.
fn not_latin1_reason(character: char) -> String {
    format!("`{character}` is not in ISO-8859-1, the encoding a .msq string uses")
}

/// Whether the value text is wrapped in double quotes.
fn is_quoted(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'
}

fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Formats a text value, quoting it when a bare write would not read back.
fn format_text(spec: &VariableSpec, text: &str, len: usize) -> Result<String, FileValueError> {
    if text.chars().count() > len {
        return Err(FileValueError::Text {
            name: spec.name.clone(),
            reason: format!(
                "the text is {} characters, the definition allows {len}",
                text.chars().count()
            ),
        });
    }
    if let Some(character) = oxtuner_encoding::first_non_latin1(text) {
        return Err(FileValueError::Text {
            name: spec.name.clone(),
            reason: not_latin1_reason(character),
        });
    }

    // A string value is the element's text, not a quoted token:
    // `TunerStudio` writes `<pcVariable name="alias">Aux0</pcVariable>`.
    // Reading still accepts quotes, so a file written by a tool that quotes the
    // value keeps working. The reverse holds too: a value the reader would trim
    // or mistake for a quoted token is written quoted, so it reads back exactly
    // as it was saved.
    let needs_quotes = text != text.trim() || is_quoted(text);

    Ok(if needs_quotes {
        format!("\"{text}\"")
    } else {
        text.to_owned()
    })
}

/// Whitespace an array entry puts around its cells.
///
/// A file written by this build indents the cells one level inside the entry
/// and lines the closing tag up with the opening tag. A file from another
/// writer keeps whatever it already uses, which [`Self::of_text`] reads back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CellIndent {
    cells: String,
    close: String,
}

impl CellIndent {
    /// The layout a written entry uses: cells one level inside the entry.
    pub(crate) fn for_depth(depth: usize) -> Self {
        Self::inside(&"    ".repeat(depth))
    }

    /// Cells one level inside a tag indented with `tag_indent`.
    pub(crate) fn inside(tag_indent: &str) -> Self {
        Self {
            cells: format!("{tag_indent}    "),
            close: tag_indent.to_owned(),
        }
    }

    /// Whitespace before each line of cells.
    pub(crate) fn cells(&self) -> &str {
        &self.cells
    }

    /// Whitespace before the closing tag.
    pub(crate) fn close(&self) -> &str {
        &self.close
    }

    /// The reference writer's flat layout, for a caller that wants its text.
    fn reference() -> Self {
        Self {
            cells: "         ".to_owned(),
            close: "      ".to_owned(),
        }
    }

    /// The whitespace the entry's own text already uses, when it is multi-line.
    ///
    /// A one-line value has no layout to follow, and a line that is not
    /// whitespace before the closing tag is not an indented entry.
    pub(crate) fn of_text(text: &str) -> Option<Self> {
        let mut lines = text.split('\n');
        let before = lines.next()?;
        // A blank line between the opening tag and the first row is not an
        // indentation anyone wrote; skip it rather than read an empty one.
        let cells = lines.find(|line| !line.trim().is_empty())?;
        let close = text.rsplit('\n').next()?;
        if !before.trim().is_empty() || !close.trim().is_empty() {
            return None;
        }

        Some(Self {
            cells: leading_whitespace(cells).to_owned(),
            close: close.to_owned(),
        })
    }
}

/// The spaces or tabs that start `line`.
fn leading_whitespace(line: &str) -> &str {
    let end = line
        .char_indices()
        .find_map(|(index, character)| (character != ' ' && character != '\t').then_some(index))
        .unwrap_or(line.len());
    &line[..end]
}

/// Formats a variable's stored values as the text a `.msq` carries.
///
/// A `.msq` declares ISO-8859-1 and stores text as bytes, so a character with
/// no byte in that set is refused rather than escaped. Scalars, bit labels and
/// strings stay inline; an array is laid out with `indent`, one cell per line
/// or one row per line when it has more than one column.
///
/// # Errors
///
/// Returns [`FileValueError`] when text is too long or outside ISO-8859-1, a
/// bit label is outside ISO-8859-1, a bit field with no option list holds a
/// fractional value, or the shape and stored values disagree.
#[expect(
    clippy::float_cmp,
    reason = "a bit option matches its exact integer raw value"
)]
pub(crate) fn format_values_with(
    spec: &VariableSpec,
    definition: &Definition,
    values: &Values,
    indent: &CellIndent,
) -> Result<String, FileValueError> {
    match (&spec.shape, values) {
        (EntryShape::Text { len }, Values::Text(text)) => format_text(spec, text, *len),
        (EntryShape::Bits { .. }, Values::Numbers(numbers)) => {
            let raw = numbers.first().copied().unwrap_or(0.0);
            let options = definition
                .constant(&spec.name)
                .map(|constant| &constant.options)
                .or_else(|| {
                    definition
                        .pc_variables
                        .get_ignore_case(&spec.name)
                        .map(|variable| &variable.options)
                });
            let option = options
                .and_then(|options| options.iter().find(|option| f64::from(option.value) == raw));
            match option {
                Some(option) => {
                    // A label carries the value only when reading it back lands
                    // on this option. Hidden options all spell `"INVALID"`, so
                    // the reader resolves the label to the first one; writing
                    // the label for a later hidden value would change the byte
                    // on the next open. Write the number instead: a reader
                    // takes a bare number as the field value.
                    let label_round_trips = options.is_some_and(|options| {
                        options
                            .iter()
                            .find(|candidate| candidate.label.trim() == option.label.trim())
                            .is_some_and(|candidate| candidate.value == option.value)
                    });
                    if !label_round_trips {
                        return Ok(raw.to_string());
                    }

                    let label = option.label.as_str();
                    if let Some(character) = oxtuner_encoding::first_non_latin1(label) {
                        return Err(FileValueError::Label {
                            name: spec.name.clone(),
                            raw,
                            reason: not_latin1_reason(character),
                        });
                    }
                    Ok(format!("\"{label}\""))
                }
                // A bits field with no option list is a count-up list: the
                // value is its own label, and the file carries it quoted.
                None if options.is_some_and(|options| options.is_empty()) => {
                    if raw.fract() != 0.0 {
                        return Err(FileValueError::NoLabel {
                            name: spec.name.clone(),
                            raw,
                        });
                    }
                    Ok(format!("\"{raw:.0}\""))
                }
                // A bits field whose option list misses the value is written
                // as the raw number: the reader takes a number wherever it
                // takes a label, so an incomplete option list cannot drop the
                // value.
                None => Ok(raw.to_string()),
            }
        }
        (shape, Values::Numbers(numbers)) => {
            let expected = shape.element_count();
            if numbers.len() != expected {
                return Err(FileValueError::WrongElementCount {
                    name: spec.name.clone(),
                    found: numbers.len(),
                    expected,
                });
            }
            let mut tokens = Vec::with_capacity(numbers.len());
            for raw in numbers {
                let text = spec
                    .format_file(*raw)
                    .map_err(|error| FileValueError::Text {
                        name: spec.name.clone(),
                        reason: error.to_string(),
                    })?;
                tokens.push(text);
            }
            if shape.is_scalar() {
                Ok(tokens.into_iter().next().unwrap_or_default())
            } else {
                // A table carries one row per line; a list is one column of
                // rows, so it lands one cell per line.
                let cols = crate::msq::written_shape(spec, definition)
                    .map_or(1, |shape| shape.cols)
                    .max(1);
                let mut text = String::new();
                for (index, token) in tokens.iter().enumerate() {
                    if index % cols == 0 {
                        text.push('\n');
                        text.push_str(&indent.cells);
                    } else {
                        text.push(' ');
                    }
                    text.push_str(token);
                }
                text.push('\n');
                text.push_str(&indent.close);
                Ok(text)
            }
        }
        (_, Values::Text(_)) => Err(FileValueError::Text {
            name: spec.name.clone(),
            reason: "the definition expects a number".to_owned(),
        }),
    }
}

/// Formats one variable's value in the reference writer's flat layout.
///
/// Project files written by this build follow the document's own indentation
/// through [`format_values_with`]; this wrapper keeps the reference spacing for
/// callers that only need the tokens.
///
/// # Errors
///
/// Returns [`FileValueError`] for the same reasons as [`format_values_with`].
pub fn format_values(
    spec: &VariableSpec,
    definition: &Definition,
    values: &Values,
) -> Result<String, FileValueError> {
    format_values_with(spec, definition, values, &CellIndent::reference())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "unit tests may unwrap; a failed call is a failed test"
    )]
    use std::sync::OnceLock;

    use oxtuner_ini::{SettingsContext, parse_str};
    use oxtuner_tune::{CellMark, TuneImages};

    use super::*;

    const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
reqFuel = scalar, U08, 0, "ms", 0.1, 0, 0, 25.5, 1
aeMode = bits, U08, 1, [0:7], "TPS", "MAP", "Alpha-N"
note = string, ASCII, 8
table = array, U08, 16, [2x2], "", 1, 0, 0, 255, 0
canAddress = bits, U16, 10, [0:15], 256="0x100", 300="0x12C"
numbered = bits, U08, 12, [0:7], "1", "2", "3"

[PcVariables]
rpmhigh = scalar, U16, 0, "rpm", 1, 0, 0, 20000, 0
"#;

    const MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page>
        <pcVariable name="rpmhigh">12000.0</pcVariable>
    </page>
    <page number="0" size="64">
        <constant name="reqFuel" units="ms">15.4</constant>
        <constant name="aeMode">"MAP"</constant>
        <constant name="note">"NO2C"</constant>
        <constant cols="2" rows="2" name="table">1.0 2.0 3.0 4.0</constant>
        <constant name="canAddress">"0x12C"</constant>
        <constant name="numbered">"2"</constant>
    </page>
</msq>"#;

    /// A definition whose scale is a computed channel, so the layout can only
    /// resolve it from the file's own values.
    const CHAINED_DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
algorithm = bits, U08, 0, [0:2], "MAP", "TPS", "MAF"
fuelLoadBins = array, U08, 1, [4], "kPa", {fuelLoadRes}, 0.0, 0.0, {fuelLoadMax}, 0

[OutputChannels]
ochGetCommand = "r\$tsCanId\x30%2o%2c"
ochBlockSize = 16
fuelLoadMax = { (algorithm == 0 || algorithm == 2) ? 511 : 100.0 }
fuelLoadRes = { ((algorithm == 0) || (algorithm == 2)) ? 2.000 : 0.500 }
"#;

    const CHAINED_MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="algorithm">"MAP"</constant>
        <constant cols="1" rows="4" name="fuelLoadBins">20 26 30 36</constant>
    </page>
</msq>"#;

    fn chained_definition() -> &'static Definition {
        static PARSED: OnceLock<Definition> = OnceLock::new();
        PARSED.get_or_init(|| {
            parse_str(CHAINED_DEFINITION, &SettingsContext::new()).expect("definition parses")
        })
    }

    #[test]
    fn a_file_that_states_two_values_for_one_byte_keeps_them_as_written() {
        // `first` and `second` cover the same byte and the file gives them
        // different values. Rebuilding the page would drop one of them in
        // favour of the other by the order the file lists them in, so the page
        // is left as the file wrote it and the caller decides what to do.
        let definition = parse_str(
            "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
nPages = 1
pageSize = 8
page = 1
first = scalar, U08, 0, \"x\", 1, 0, 0, 255, 0
second = scalar, U08, 0, \"x\", 1, 0, 0, 255, 0
",
            &SettingsContext::new(),
        )
        .expect("parses");
        let msq = Msq::parse(
            r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="8">
        <constant name="first">100.0</constant>
        <constant name="second">200.0</constant>
    </page>
</msq>"#
                .as_bytes(),
        )
        .expect("the tune parses");

        let loaded = load(&msq, &definition);

        assert_eq!(
            loaded.tune.raw_at("first", 0).expect("the file wrote it"),
            100.0
        );
        assert_eq!(
            loaded.tune.raw_at("second", 0).expect("the file wrote it"),
            200.0
        );
    }

    #[test]
    fn a_bit_label_feeds_the_expressions_that_read_it() {
        // The file stores `"MAP"`, not `0`. Without the option-list mapping the
        // channel expressions see nothing and every axis bin falls back to its
        // definition default.
        let loaded = load(
            &Msq::parse(CHAINED_MSQ.as_bytes()).unwrap(),
            chained_definition(),
        );

        assert_eq!(loaded.tune.scalar_raw("algorithm").unwrap(), 0.0);
        assert!(
            loaded
                .report
                .warnings
                .iter()
                .all(|issue| { !issue.message.contains("presentation attribute") }),
            "the scale must resolve from the file values: {:?}",
            loaded.report.warnings
        );
    }

    #[test]
    fn a_computed_channel_scale_resolves_one_level_deep() {
        // `fuelLoadBins` is scaled by `{fuelLoadRes}`, which is a computed
        // channel over `algorithm`, which is a file value. The user value
        // `20` is raw `20 / 2 = 10`.
        let loaded = load(
            &Msq::parse(CHAINED_MSQ.as_bytes()).unwrap(),
            chained_definition(),
        );

        assert_eq!(loaded.tune.raw_at("fuelLoadBins", 0).unwrap(), 10.0);
        assert_eq!(loaded.tune.raw_at("fuelLoadBins", 1).unwrap(), 13.0);
        assert_eq!(loaded.tune.raw_at("fuelLoadBins", 3).unwrap(), 18.0);
    }

    #[test]
    fn a_computed_channel_scale_follows_the_file_choice() {
        let msq = CHAINED_MSQ.replace("\"MAP\"", "\"TPS\"");
        let loaded = load(&Msq::parse(msq.as_bytes()).unwrap(), chained_definition());

        assert_eq!(loaded.tune.scalar_raw("algorithm").unwrap(), 1.0);
        // TPS selects the 0.5 scale, so user `20` is raw `40`.
        assert_eq!(loaded.tune.raw_at("fuelLoadBins", 0).unwrap(), 40.0);
    }

    #[test]
    fn a_computed_channel_shadows_a_pc_variable_of_the_same_name() {
        // A controller setting can share a name with the channel that
        // describes it. The channel wins: with `algorithm = "MAP"` the max
        // is 511, not the 255 the file carries for the ECU's own copy.
        let definition = parse_str(
            r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
algorithm = bits, U08, 0, [0:2], "MAP", "TPS", "MAF"

[PcVariables]
fuelLoadMax = scalar, U16, 0, "", 1, 0, 0, 1000, 0

[OutputChannels]
fuelLoadMax = { (algorithm == 0 || algorithm == 2) ? 511 : 100.0 }
"#,
            &SettingsContext::new(),
        )
        .expect("definition parses");
        let msq = Msq::parse(
            r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="algorithm">"MAP"</constant>
    </page>
    <page>
        <pcVariable name="fuelLoadMax">255</pcVariable>
    </page>
</msq>"#
                .as_bytes(),
        )
        .expect("msq parses");
        let values = collect_file_values(&msq, &definition);
        let resolver = Resolver::new(
            &definition,
            &values.constants,
            &values.pc_values,
            &values.arrays,
        );

        assert_eq!(values.pc_values.get("fuelloadmax"), Some(&255.0));
        assert_eq!(resolver.resolve("fuelLoadMax"), Some(511.0));
    }

    const DEEP_DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
deep = scalar, U08, 0, "", {chain0}, 0, 0, 255, 0
selfRef = scalar, U08, 1, "", {loop}, 0, 0, 255, 0

[OutputChannels]
ochGetCommand = "r\$tsCanId\x30%2o%2c"
ochBlockSize = 16
chain0 = { chain1 }
chain1 = { chain2 }
chain2 = { chain3 }
chain3 = { chain4 }
chain4 = { 1 }
loop = { loop + 1 }
"#;

    const DEEP_MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="deep">1</constant>
        <constant name="selfRef">1</constant>
    </page>
</msq>"#;

    fn deep_definition() -> &'static Definition {
        static PARSED: OnceLock<Definition> = OnceLock::new();
        PARSED.get_or_init(|| {
            parse_str(DEEP_DEFINITION, &SettingsContext::new()).expect("definition parses")
        })
    }

    fn deep_loaded() -> LoadedTune {
        load(&Msq::parse(DEEP_MSQ.as_bytes()).unwrap(), deep_definition())
    }

    #[test]
    fn a_chain_past_the_depth_cap_is_reported_by_name() {
        let loaded = deep_loaded();

        let warning = loaded
            .report
            .warnings
            .iter()
            .find(|issue| issue.message.contains("deeper than"))
            .unwrap_or_else(|| panic!("no depth warning: {:?}", loaded.report.warnings));

        assert!(
            warning
                .message
                .contains("chain0 -> chain1 -> chain2 -> chain3 -> chain4"),
            "{}",
            warning.message
        );
    }

    #[test]
    fn a_self_referential_channel_is_unresolved_not_a_hang() {
        let loaded = deep_loaded();

        assert!(
            loaded.report.warnings.iter().any(|issue| {
                issue.message.contains("selfRef")
                    && issue.message.contains("presentation attribute")
            }),
            "{:?}",
            loaded.report.warnings
        );
    }

    const OFFSET_DEFINITION: &str = r#"
[MegaTune]
signature = "rusEFI test"

[Constants]
nPages = 1
pageSize = 64
page = 1
scaled = scalar, U08, 0, "", { getChannelScaleByOffset(6) * 2 }, 0, 0, 255, 0

[OutputChannels]
ochGetCommand = "r\$tsCanId\x30%2o%2c"
ochBlockSize = 16
map = scalar, U16, 6, "kPa", 2.000, 0.000
"#;

    const OFFSET_MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="rusEFI test"/>
    <page number="0" size="64">
        <constant name="scaled">8</constant>
    </page>
</msq>"#;

    #[test]
    fn a_channel_offset_builtin_adopts_the_channel_scaling() {
        // A generic curve asks the definition which scaling the load channel at
        // that offset uses. Here that is scale 2, doubled by the expression.
        let definition = parse_str(OFFSET_DEFINITION, &SettingsContext::new()).expect("parses");
        let loaded = load(&Msq::parse(OFFSET_MSQ.as_bytes()).unwrap(), &definition);
        assert_eq!(loaded.tune.raw_at("scaled", 0).unwrap(), 2.0);
        assert!(
            loaded
                .report
                .warnings
                .iter()
                .all(|issue| !issue.message.contains("presentation attribute")),
            "{:?}",
            loaded.report.warnings
        );
    }

    #[test]
    fn a_channel_offset_builtin_with_no_channel_stays_unresolved() {
        // Offset 6 resolves; an offset the definition never declares must not
        // invent a scale, so the constant keeps its definition default.
        let definition = parse_str(
            &OFFSET_DEFINITION.replace("getChannelScaleByOffset(6)", "getChannelScaleByOffset(99)"),
            &SettingsContext::new(),
        )
        .expect("parses");
        let loaded = load(&Msq::parse(OFFSET_MSQ.as_bytes()).unwrap(), &definition);

        assert!(
            loaded
                .report
                .warnings
                .iter()
                .any(|issue| issue.message.contains("presentation attribute")),
            "{:?}",
            loaded.report.warnings
        );
    }

    const ARRAY_DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
alpha = array, U08, 0, [3], "", 1, 0, 0, 255, 0
viaFunction = array, U08, 4, [3], "", { arrayValue(array.alpha, 0) }, 0, 0, 255, 0
viaIndex = array, U08, 8, [3], "", { alpha[1] }, 0, 0, 255, 0
"#;

    const ARRAY_MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant cols="1" rows="3" name="alpha">2 5 6</constant>
        <constant cols="1" rows="3" name="viaFunction">10 10 10</constant>
        <constant cols="1" rows="3" name="viaIndex">10 10 10</constant>
    </page>
</msq>"#;

    fn array_loaded() -> LoadedTune {
        let definition = parse_str(ARRAY_DEFINITION, &SettingsContext::new()).expect("parses");
        load(&Msq::parse(ARRAY_MSQ.as_bytes()).unwrap(), &definition)
    }

    #[test]
    fn an_array_value_scale_reads_the_file_array() {
        let loaded = array_loaded();

        // `arrayValue(array.alpha, 0)` is 2, so user `10` is raw `5`.
        assert_eq!(loaded.tune.raw_at("viaFunction", 0).unwrap(), 5.0);
        // `alpha[1]` is 5, so user `10` is raw `2`.
        assert_eq!(loaded.tune.raw_at("viaIndex", 0).unwrap(), 2.0);
        assert!(
            loaded
                .report
                .warnings
                .iter()
                .all(|issue| !issue.message.contains("presentation attribute")),
            "{:?}",
            loaded.report.warnings
        );
    }

    #[test]
    fn a_one_cell_file_array_is_readable_by_both_element_forms() {
        let definition = parse_str(
            r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
alpha = array, U08, 0, [1], "", 1, 0, 0, 255, 0
viaFunction = scalar, U08, 4, "", { arrayValue(array.alpha, 0) }, 0, 0, 255, 0
viaIndex = scalar, U08, 5, "", { alpha[0] }, 0, 0, 255, 0
plainName = scalar, U08, 6, "", { alpha * 2 }, 0, 0, 255, 0
"#,
            &SettingsContext::new(),
        )
        .expect("definition parses");
        let msq = Msq::parse(
            r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="ALPHA">7</constant>
        <constant name="viaFunction">21</constant>
        <constant name="viaIndex">21</constant>
        <constant name="plainName">21</constant>
    </page>
</msq>"#
                .as_bytes(),
        )
        .expect("msq parses");

        let values = collect_file_values(&msq, &definition);
        assert_eq!(values.arrays.get("alpha"), Some(&vec![7.0]));

        let loaded = load(&msq, &definition);

        // Both element forms read the single cell as 7, so user 21 is raw 3.
        assert_eq!(
            loaded.tune.raw_at("viaFunction", 0).expect("viaFunction"),
            3.0
        );
        assert_eq!(loaded.tune.raw_at("viaIndex", 0).expect("viaIndex"), 3.0);
        // The plain name reads the scalar 7, so the scale is 14. User 21 is
        // raw 1.5, which an integer U08 stores as 2.
        assert_eq!(
            loaded.tune.raw_at("plainName", 0).expect("plainName"),
            2.0,
            "a plain name reference still reads the scalar value"
        );
        assert!(
            loaded
                .report
                .warnings
                .iter()
                .all(|issue| !issue.message.contains("presentation attribute")),
            "{:?}",
            loaded.report.warnings
        );
    }

    #[test]
    fn a_one_cell_tune_array_is_readable_when_a_layout_is_rebuilt() {
        let definition = parse_str(
            r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
alpha = array, U08, 0, [1], "", 1, 0, 0, 255, 0
viaIndex = scalar, U08, 4, "", { alpha[0] * 2 }, 0, 0, 255, 0
plain = scalar, U08, 5, "", { alpha + 1 }, 0, 0, 255, 0
"#,
            &SettingsContext::new(),
        )
        .expect("definition parses");

        let mut tune = Tune::from_definition(&definition);
        tune.set_raw_at("alpha", 0, 7.0)
            .expect("alpha has one cell");
        let layout = layout_for_tune(&definition, &tune);

        let spec = layout.variable("viaIndex").expect("viaIndex");
        assert_eq!(spec.scale, Some(14.0));

        let plain = layout.variable("plain").expect("plain");
        assert_eq!(
            plain.scale,
            Some(8.0),
            "a plain name still reads the scalar"
        );
    }

    #[test]
    fn a_one_cell_pc_variable_array_is_found_by_case_and_quotes() {
        let definition = parse_str(
            r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
alpha = array, U08, 0, [1], "", 1, 0, 0, 255, 0
viaPc = scalar, U08, 4, "", { arrayValue(array.gamma, 0) + alpha[0] }, 0, 0, 255, 0

[PcVariables]
gamma = array, U08, [1], "", 1, 0, 0, 255, 0
"#,
            &SettingsContext::new(),
        )
        .expect("definition parses");
        let msq = Msq::parse(
            r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page>
        <pcVariable name="GAMMA">"7"</pcVariable>
    </page>
    <page number="0" size="64">
        <constant name="alpha">7</constant>
        <constant name="viaPc">21</constant>
    </page>
</msq>"#
                .as_bytes(),
        )
        .expect("msq parses");

        let values = collect_file_values(&msq, &definition);
        assert_eq!(values.arrays.get("gamma"), Some(&vec![7.0]));

        let loaded = load(&msq, &definition);
        // Both element forms read 7, so the scale is 14. User 21 is raw 1.5,
        // which an integer U08 stores as 2.
        assert_eq!(loaded.tune.raw_at("viaPc", 0).expect("viaPc"), 2.0);
    }

    #[test]
    fn a_non_finite_one_cell_file_array_does_not_feed_element_lookups() {
        let definition = parse_str(
            r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
alpha = array, U08, 0, [1], "", 1, 0, 0, 255, 0
viaIndex = scalar, U08, 4, "", { alpha[0] * 2 }, 0, 0, 255, 0
"#,
            &SettingsContext::new(),
        )
        .expect("definition parses");
        let msq = Msq::parse(
            r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="alpha">NaN</constant>
        <constant name="viaIndex">10</constant>
    </page>
</msq>"#
                .as_bytes(),
        )
        .expect("msq parses");

        let values = collect_file_values(&msq, &definition);
        assert!(!values.arrays.contains_key("alpha"));
        assert!(!values.constants.contains_key("alpha"));

        let loaded = load(&msq, &definition);
        assert_eq!(
            loaded.tune.raw_at("viaIndex", 0).expect("viaIndex"),
            0.0,
            "an unresolved scale leaves the definition default"
        );
    }

    #[test]
    fn a_non_finite_one_cell_tune_array_does_not_feed_element_lookups() {
        let definition = parse_str(
            r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
alpha = array, U08, 0, [1], "", 1, 0, 0, 255, 0
viaIndex = scalar, U08, 4, "", { alpha[0] * 2 }, 0, 0, 255, 0
"#,
            &SettingsContext::new(),
        )
        .expect("definition parses");

        let mut tune = Tune::from_definition(&definition);
        tune.set_raw_at("alpha", 0, f64::NAN)
            .expect("alpha has one cell");
        let layout = layout_for_tune(&definition, &tune);

        let spec = layout.variable("viaIndex").expect("viaIndex");
        assert_eq!(
            spec.scale, None,
            "an unresolved element scale stays symbolic"
        );
    }

    #[test]
    fn a_non_finite_file_array_token_keeps_the_array_out_of_lookups() {
        let definition = parse_str(
            r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
alpha = array, U08, 0, [2], "", 1, 0, 0, 255, 0
viaIndex = scalar, U08, 4, "", { alpha[0] * 2 }, 0, 0, 255, 0
"#,
            &SettingsContext::new(),
        )
        .expect("definition parses");
        let msq = Msq::parse(
            r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="alpha">7 NaN</constant>
    </page>
</msq>"#
                .as_bytes(),
        )
        .expect("msq parses");

        let values = collect_file_values(&msq, &definition);
        assert!(!values.arrays.contains_key("alpha"));
    }

    #[test]
    fn a_non_finite_tune_array_cell_keeps_the_array_out_of_lookups() {
        let definition = parse_str(
            r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
alpha = array, U08, 0, [2], "", 1, 0, 0, 255, 0
viaIndex = scalar, U08, 4, "", { alpha[0] * 2 }, 0, 0, 255, 0
"#,
            &SettingsContext::new(),
        )
        .expect("definition parses");

        let mut tune = Tune::from_definition(&definition);
        tune.set_raw_at("alpha", 1, f64::NAN)
            .expect("alpha has two cells");
        let layout = layout_for_tune(&definition, &tune);

        let spec = layout.variable("viaIndex").expect("viaIndex");
        assert_eq!(spec.scale, None, "a non-finite cell must not feed a scale");
    }

    /// The page bytes the chained fixture's constants decode to.
    fn chained_page() -> Vec<u8> {
        let mut page = vec![0u8; 64];
        page[1..5].copy_from_slice(&[10, 13, 15, 18]);
        page
    }

    fn with_page_data(msq: &str, bytes: &[u8]) -> String {
        use std::fmt::Write as _;

        let mut hex = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(hex, "{byte:02x}");
        }

        msq.replace(
            "<page number=\"0\" size=\"64\">",
            &format!("<pageData page=\"0\">{hex}</pageData><page number=\"0\" size=\"64\">"),
        )
    }

    #[test]
    fn a_page_data_block_that_agrees_is_silent() {
        let msq = with_page_data(CHAINED_MSQ, &chained_page());
        let definition = parse_str(CHAINED_DEFINITION, &SettingsContext::new()).expect("parses");
        let loaded = load(&Msq::parse(msq.as_bytes()).unwrap(), &definition);

        assert!(
            loaded
                .report
                .warnings
                .iter()
                .all(|issue| issue.kind != IssueKind::PageDataMismatch),
            "{:?}",
            loaded.report.warnings
        );
    }

    #[test]
    fn a_page_data_block_that_disagrees_names_the_values() {
        let mut bytes = chained_page();
        bytes[1] = 99;

        let msq = with_page_data(CHAINED_MSQ, &bytes);
        let definition = parse_str(CHAINED_DEFINITION, &SettingsContext::new()).expect("parses");
        let loaded = load(&Msq::parse(msq.as_bytes()).unwrap(), &definition);

        let warning = loaded
            .report
            .warnings
            .iter()
            .find(|issue| issue.kind == IssueKind::PageDataMismatch)
            .unwrap_or_else(|| panic!("no mismatch warning: {:?}", loaded.report.warnings));

        assert!(
            warning.message.contains("fuelLoadBins"),
            "{}",
            warning.message
        );
    }

    #[test]
    fn an_ambiguous_page_still_reports_a_wrong_page_data_size() {
        // 15 bytes against a pageSize of 16. The value-by-value comparison is
        // skipped for an ambiguous page, but the size itself is still a defect.
        const MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <pageData page="0">000102030405060708090a0b0c0d0e</pageData>
    <page number="0" size="16">
        <constant cols="1" digits="0" name="wide" rows="4">1.0 2.0 3.0 4.0</constant>
        <constant cols="1" digits="0" name="straddle" rows="4">5.0 6.0 7.0 8.0</constant>
    </page>
</msq>
"#;
        let definition = parse_str(AMBIGUOUS_DEFINITION, &SettingsContext::new())
            .expect("the definition parses");
        let loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);

        assert!(
            loaded.report.warnings.iter().any(|issue| {
                issue.kind == IssueKind::PageDataMismatch
                    && issue.message.contains("page-data bytes")
            }),
            "a short block is still reported: {:?}",
            loaded.report.warnings
        );
    }

    fn definition() -> &'static Definition {
        static PARSED: OnceLock<Definition> = OnceLock::new();
        PARSED.get_or_init(|| {
            parse_str(DEFINITION, &SettingsContext::new()).expect("definition parses")
        })
    }

    #[test]
    fn a_string_value_is_the_element_text_not_a_quoted_token() {
        const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
note = string, ASCII, 8
"#;
        const PLAIN: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="note">Aux0</constant>
    </page>
</msq>"#;
        const QUOTED: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="note">"Aux0"</constant>
    </page>
</msq>"#;

        let definition = parse_str(DEFINITION, &SettingsContext::new()).expect("definition parses");

        for source in [PLAIN, QUOTED] {
            let loaded = load(&Msq::parse(source.as_bytes()).unwrap(), &definition);
            assert_eq!(loaded.tune.text("note").unwrap(), "Aux0", "the text loads");

            let spec = loaded
                .layout
                .variables()
                .iter()
                .find(|spec| spec.name == "note")
                .expect("the variable is in the layout");
            let values = loaded.tune.value("note").expect("the value loaded");
            let text = format_values(spec, &definition, values).expect("the value formats");
            assert_eq!(
                text, "Aux0",
                "a string is the element text, not a quoted token"
            );
        }
    }

    #[test]
    fn a_label_less_bit_field_saves_the_count_up_value() {
        const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
unused = bits, U08, 0, [0:2]
"#;
        const MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="unused">"1"</constant>
    </page>
</msq>"#;

        let definition = parse_str(DEFINITION, &SettingsContext::new()).expect("definition parses");
        let mut loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);
        assert_eq!(loaded.tune.raw_at("unused", 0).unwrap(), 1.0);

        loaded.tune.set_raw_at("unused", 0, 2.0).unwrap();
        let spec = loaded
            .layout
            .variables()
            .iter()
            .find(|spec| spec.name == "unused")
            .expect("the variable is in the layout");
        let values = loaded.tune.value("unused").expect("the value loaded");
        let text = format_values(spec, &definition, values).expect("the value formats");

        assert_eq!(
            text, "\"2\"",
            "a count-up list writes the number the field holds"
        );
    }

    #[test]
    fn a_merged_label_field_selects_its_first_option() {
        // A writer that split the definition's label list on commas only
        // stores the whole first field, which is several labels joined by the
        // period separator. It is still the first option.
        const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
serial = bits, U08, 0, [0:3], "Generic (Fixed List)". "Generic (ini File)". "CAN", "msDroid"
"#;
        const MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="serial">"Generic (Fixed List)". "Generic (ini File)". "CAN"</constant>
    </page>
</msq>"#;

        let definition = parse_str(DEFINITION, &SettingsContext::new()).expect("definition parses");
        let loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);

        assert!(
            loaded
                .report
                .warnings
                .iter()
                .all(|issue| issue.kind != crate::check::IssueKind::ValueSkipped),
            "{:?}",
            loaded.report.warnings
        );
        assert_eq!(loaded.tune.raw_at("serial", 0).unwrap(), 0.0);
    }

    #[test]
    fn a_label_that_ends_in_a_period_is_not_trimmed() {
        // Only `"label".` carries the separator's period; a comma-separated
        // label with a period of its own keeps it.
        const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
place = bits, U08, 0, [0:2], "St.", "Ave"
"#;
        const MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="place">"St."</constant>
    </page>
</msq>"#;

        let definition = parse_str(DEFINITION, &SettingsContext::new()).expect("definition parses");
        let loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);

        assert!(
            loaded
                .report
                .warnings
                .iter()
                .all(|issue| issue.kind != crate::check::IssueKind::ValueSkipped),
            "{:?}",
            loaded.report.warnings
        );
        assert_eq!(loaded.tune.raw_at("place", 0).unwrap(), 0.0);
    }

    #[test]
    fn a_string_value_keeps_xml_syntax_out_of_the_text() {
        const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
note = string, ASCII, 16
"#;
        const MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="note">A&amp;B&lt;C"D</constant>
    </page>
</msq>"#;

        let definition = parse_str(DEFINITION, &SettingsContext::new()).expect("definition parses");
        let loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);

        assert_eq!(loaded.tune.text("note").unwrap(), "A&B<C\"D");

        let spec = loaded
            .layout
            .variables()
            .iter()
            .find(|spec| spec.name == "note")
            .expect("the variable is in the layout");
        let values = loaded.tune.value("note").expect("the value loaded");
        let text = format_values(spec, &definition, values).expect("the value formats");
        assert_eq!(text, "A&B<C\"D", "the writer escapes XML, not the value");
    }

    #[test]
    fn a_scaled_pc_variable_keeps_its_fractional_values_through_a_save() {
        // `[PcVariables]` carries the same scale, limits and digits as a
        // constant. Dropping them rounds `-1.5` to `-2.0` on the next save.
        const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[PcVariables]
wueAFR = array, S16, [3], "AFR", 0.1, 0.0, -4.0, 4.0, 1
"#;
        const MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page>
        <pcVariable cols="1" digits="1" name="wueAFR" rows="3" units="AFR">-1.5 -1.2 0.0</pcVariable>
    </page>
</msq>"#;

        let definition = parse_str(DEFINITION, &SettingsContext::new()).expect("definition parses");
        let loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);

        let spec = loaded
            .layout
            .variables()
            .iter()
            .find(|spec| spec.name == "wueAFR")
            .expect("the variable is in the layout");
        let values = loaded.tune.value("wueAFR").expect("the value loaded");
        let text = format_values(spec, &definition, values).expect("the value formats");

        let tokens: Vec<&str> = text.split_whitespace().collect();
        assert_eq!(tokens, ["-1.5", "-1.2", "0.0"]);
    }

    #[test]
    fn a_bit_field_without_labels_and_one_with_period_separated_labels_load() {
        // The shapes a project created by `TunerStudio` carries: a `bits`
        // entry with no option list (the file quotes the raw value), and the
        // `".` separator the reference Speeduino definition uses for
        // `secondarySerialProtocol`, whose chosen label comes back as
        // `"Generic (Fixed List)".`.
        const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
unused = bits, U08, 0, [0:2]
serial = bits, U08, 1, [3:6], "Generic (Fixed List)". "Generic (ini File)". "CAN"
"#;
        const MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="unused">"1"</constant>
        <constant name="serial">"Generic (Fixed List)".</constant>
    </page>
</msq>"#;

        let definition = parse_str(DEFINITION, &SettingsContext::new()).expect("definition parses");
        let loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);

        let skipped: Vec<&str> = loaded
            .report
            .warnings
            .iter()
            .filter(|issue| issue.kind == crate::check::IssueKind::ValueSkipped)
            .map(|issue| issue.message.as_str())
            .collect();
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(loaded.tune.raw_at("unused", 0).unwrap(), 1.0);
        assert_eq!(loaded.tune.raw_at("serial", 0).unwrap(), 0.0);
    }

    fn loaded() -> LoadedTune {
        load(&Msq::parse(MSQ.as_bytes()).unwrap(), definition())
    }

    const ALIASED_DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 8
page = 1
data = array, U08, 0, [4], "", 1, 0, 0, 255, 0
data0 = bits, U08, 0, [0:7]
data1 = bits, U08, 1, [0:7]
data2 = bits, U08, 2, [0:7]
data3 = bits, U08, 3, [0:7]
"#;

    const AMBIGUOUS_DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 16
page = 1
wide = array, U08, 0, [4], "", 1, 0, 0, 255, 0
wide0 = bits, U08, 0, [0:7]
straddle = array, U08, 2, [4], "", 1, 0, 0, 255, 0
"#;

    #[test]
    fn a_file_without_its_alias_leaves_the_view_to_the_array() {
        // The array only, the way TunerStudio writes it; the aliases are absent.
        const MSQ: &str = r#"<?xml version="1.0" encoding="ISO-8859-1"?>
<msq xmlns="http://www.msefi.com/:msq">
    <versionInfo fileFormat="5.0" firmwareInfo="Speeduino+2025.01.7" nPages="1" signature="speeduino 202501"/>
    <page>
        <constant cols="1" digits="0" name="data" rows="4">255.0 255.0 255.0 255.0</constant>
    </page>
</msq>
"#;
        let definition =
            parse_str(ALIASED_DEFINITION, &SettingsContext::new()).expect("the definition parses");
        let loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);

        assert_eq!(loaded.applied, ["data"], "only the file's variables");
        for index in 0..4 {
            assert_eq!(loaded.tune.raw_at("data", index).unwrap(), 255.0);
            let alias = format!("data{index}");
            assert_eq!(
                loaded.tune.scalar_raw(&alias).unwrap(),
                255.0,
                "the view follows the array's bytes"
            );
        }
    }

    #[test]
    fn a_file_that_carries_only_a_view_reaches_the_owner() {
        // A writer that saved one view but skipped the array it lives in.
        const MSQ: &str = r#"<?xml version="1.0" encoding="ISO-8859-1"?>
<msq xmlns="http://www.msefi.com/:msq">
    <versionInfo fileFormat="5.0" firmwareInfo="Speeduino+2025.01.7" nPages="1" signature="speeduino 202501"/>
    <page>
        <constant name="data1">9.0</constant>
    </page>
</msq>
"#;
        let definition =
            parse_str(ALIASED_DEFINITION, &SettingsContext::new()).expect("the definition parses");
        let loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);

        assert_eq!(loaded.applied, ["data1"]);
        assert_eq!(
            loaded.tune.raw_at("data", 1).unwrap(),
            9.0,
            "the owner takes the byte the view wrote"
        );
        assert_eq!(loaded.tune.scalar_raw("data1").unwrap(), 9.0);
        assert_eq!(
            loaded.tune.raw_at("data", 0).unwrap(),
            0.0,
            "a byte the file did not write stays at the definition default"
        );
    }

    #[test]
    fn an_ambiguous_page_keeps_the_values_the_file_carried() {
        // The two arrays share bytes 2..4 with no owner. Rebuilding the page
        // would overwrite `wide`'s tail with `straddle`'s values, in
        // declaration order.
        const MSQ: &str = r#"<?xml version="1.0" encoding="ISO-8859-1"?>
<msq xmlns="http://www.msefi.com/:msq">
    <versionInfo fileFormat="5.0" firmwareInfo="Speeduino+2025.01.7" nPages="1" signature="speeduino 202501"/>
    <page>
        <constant cols="1" digits="0" name="wide" rows="4">1.0 2.0 3.0 4.0</constant>
        <constant cols="1" digits="0" name="straddle" rows="4">5.0 6.0 7.0 8.0</constant>
    </page>
</msq>
"#;
        let definition = parse_str(AMBIGUOUS_DEFINITION, &SettingsContext::new())
            .expect("the definition parses");
        let loaded = load(&Msq::parse(MSQ.as_bytes()).unwrap(), &definition);

        let wide: Vec<f64> = (0..4)
            .map(|index| loaded.tune.raw_at("wide", index).unwrap())
            .collect();
        let straddle: Vec<f64> = (0..4)
            .map(|index| loaded.tune.raw_at("straddle", index).unwrap())
            .collect();
        assert_eq!(wide, [1.0, 2.0, 3.0, 4.0], "the file's own tail survives");
        assert_eq!(straddle, [5.0, 6.0, 7.0, 8.0]);
        assert_eq!(
            loaded.tune.scalar_raw("wide0").unwrap(),
            1.0,
            "a view the file did not carry follows its owner"
        );
        assert!(
            loaded
                .report
                .warnings
                .iter()
                .any(|issue| issue.message.contains("shares bytes")),
            "the overlap is explained: {:?}",
            loaded.report.warnings
        );
    }

    #[test]
    fn user_units_become_raw_values() {
        let loaded = loaded();
        assert!(
            loaded.report.blockers.is_empty(),
            "{:?}",
            loaded.report.blockers
        );

        assert_eq!(loaded.tune.scalar_raw("reqFuel").unwrap(), 154.0);
        assert_eq!(loaded.tune.text("note").unwrap(), "NO2C");
        assert_eq!(loaded.tune.scalar_raw("rpmhigh").unwrap(), 12_000.0);
        assert_eq!(loaded.tune.raw_at("table", 3).unwrap(), 4.0);
    }

    #[test]
    fn a_bit_label_maps_through_the_option_list() {
        let loaded = loaded();
        assert_eq!(loaded.tune.scalar_raw("aeMode").unwrap(), 1.0);
    }

    #[test]
    fn a_label_past_the_first_byte_keeps_its_value() {
        // `bits` option values are not bytes: Speeduino's CAN address fields
        // use `[0:15]` with a 65 536-label list, so `0x12C` is value 300.
        let loaded = loaded();
        assert_eq!(loaded.tune.scalar_raw("canAddress").unwrap(), 300.0);

        let spec = loaded.layout.variable("canAddress").unwrap();
        let values = loaded.tune.value("canAddress").unwrap();
        assert_eq!(
            format_values(spec, definition(), values).unwrap(),
            "\"0x12C\""
        );
    }

    #[test]
    fn a_quoted_numeric_label_is_a_list_position_not_a_number() {
        // The file writes `"2"`, which is the second option of `"1", "2",
        // "3"`, so its value is 1. Reading the text as a number would pick 2.
        let loaded = loaded();

        assert_eq!(loaded.tune.scalar_raw("numbered").unwrap(), 1.0);
    }

    #[test]
    fn a_hidden_option_after_zero_is_written_as_its_number() {
        // Every hidden option is spelled `"INVALID"`, and the reader resolves
        // that text to the first one. Writing the label for a later hidden
        // value would silently change the byte on the next open, so the
        // formatter writes the number instead.
        const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 16
page = 1
gapped = bits, U08, 0, [0:2], "INVALID", "One", "INVALID", "Three"
"#;
        const EMPTY: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="16">
        <constant name="gapped">"One"</constant>
    </page>
</msq>"#;

        let definition =
            parse_str(DEFINITION, &SettingsContext::new()).expect("the definition parses");
        let mut loaded = load(&Msq::parse(EMPTY.as_bytes()).unwrap(), &definition);

        for (raw, expected) in [
            (0.0, "\"INVALID\""),
            (1.0, "\"One\""),
            (2.0, "2"),
            (3.0, "\"Three\""),
        ] {
            loaded
                .tune
                .set_raw_at("gapped", 0, raw)
                .expect("the value is writable");
            let spec = loaded
                .layout
                .variables()
                .iter()
                .find(|spec| spec.name == "gapped")
                .expect("the variable is in the layout");
            let text = format_values(
                spec,
                &definition,
                loaded.tune.value("gapped").expect("the value is there"),
            )
            .expect("the value formats");
            assert_eq!(text, expected, "raw {raw}");

            let msq = format!(
                r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="16">
        <constant name="gapped">{text}</constant>
    </page>
</msq>"#
            );
            let reloaded = load(&Msq::parse(msq.as_bytes()).unwrap(), &definition);
            assert_eq!(
                reloaded.tune.scalar_raw("gapped").unwrap(),
                raw,
                "the written text must read back as the same byte: {text}"
            );
        }
    }

    #[test]
    fn a_bare_number_is_the_field_value() {
        let msq = MSQ.replace(
            "<constant name=\"numbered\">\"2\"",
            "<constant name=\"numbered\">2",
        );
        let loaded = load(&Msq::parse(msq.as_bytes()).unwrap(), definition());

        assert_eq!(loaded.tune.scalar_raw("numbered").unwrap(), 2.0);
    }

    #[test]
    fn an_unknown_label_is_skipped_and_reported() {
        let msq = MSQ.replace("\"MAP\"", "\"Nope\"");
        let loaded = load(&Msq::parse(msq.as_bytes()).unwrap(), definition());

        assert_eq!(loaded.tune.scalar_raw("aeMode").unwrap(), 0.0);
        assert!(loaded.report.warnings.iter().any(|issue| {
            issue.kind == IssueKind::ValueSkipped && issue.message.contains("aeMode")
        }));
    }

    #[test]
    fn formatting_round_trips_every_shape() {
        let loaded = loaded();
        for name in ["reqFuel", "aeMode", "note", "table"] {
            let spec = loaded.layout.variable(name).unwrap();
            let values = loaded.tune.value(name).unwrap();
            let text = format_values(spec, definition(), values).unwrap();
            assert!(!text.is_empty(), "{name}");
        }
    }

    #[test]
    fn a_loaded_tune_is_the_new_baseline_and_has_no_ecu_state() {
        let loaded = loaded();
        let images = TuneImages::from_working(loaded.tune);
        assert_eq!(images.overall_state(), CellMark::Unknown);
        assert!(images.status().unsaved.is_empty());
    }

    const LIMIT_DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
boostType = bits, U08, 0, [0:0], "Open Loop", "Closed Loop"
boostTable = array, U08, 4, [2x2], "", 2.0, 0.0, 0, {boostTableLimit}, 0

[OutputChannels]
ochGetCommand = "r\$tsCanId\x30%2o%2c"
ochBlockSize = 16
boostTableLimit = { boostType == 0 ? 100.0 : 511 }
"#;

    const LIMIT_MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant name="boostType">"Open Loop"</constant>
        <constant cols="2" rows="2" name="boostTable">8 10 12 14</constant>
    </page>
</msq>"#;

    #[test]
    fn a_limit_channel_over_a_bit_label_resolves() {
        let definition = parse_str(LIMIT_DEFINITION, &SettingsContext::new()).expect("parses");
        let loaded = load(&Msq::parse(LIMIT_MSQ.as_bytes()).unwrap(), &definition);

        assert!(
            loaded
                .report
                .warnings
                .iter()
                .all(|issue| !issue.message.contains("presentation attribute")),
            "{:?}",
            loaded.report.warnings
        );

        let spec = loaded.layout.variable("boostTable").unwrap();
        assert_eq!(spec.maximum, Some(100.0));
    }

    const CLAMP_DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 64
page = 1
bins = array, U08, 0, [2], "", 1, 0, 0, 100, 0
scalarValue = scalar, U08, 2, "", 1, 0, 0, 100, 0
"#;

    const OUT_OF_RANGE_MSQ: &str = r#"<msq>
    <versionInfo fileFormat="5.0" nPages="1" signature="speeduino 202501"/>
    <page number="0" size="64">
        <constant cols="1" rows="2" name="bins">5 150</constant>
        <constant name="scalarValue">150</constant>
    </page>
</msq>"#;

    #[test]
    fn a_file_value_past_the_declared_range_is_kept_and_reported() {
        let definition = parse_str(CLAMP_DEFINITION, &SettingsContext::new()).expect("parses");
        let loaded = load(
            &Msq::parse(OUT_OF_RANGE_MSQ.as_bytes()).unwrap(),
            &definition,
        );

        assert_eq!(loaded.tune.raw_at("bins", 0).unwrap(), 5.0);
        assert_eq!(
            loaded.tune.raw_at("bins", 1).unwrap(),
            150.0,
            "the declared range does not rewrite what the file states"
        );
        assert_eq!(loaded.tune.scalar_raw("scalarValue").unwrap(), 150.0);

        let out_of_range: Vec<&str> = loaded
            .report
            .warnings
            .iter()
            .filter(|issue| issue.kind == IssueKind::ValueOutOfRange)
            .map(|issue| issue.message.as_str())
            .collect();

        assert_eq!(out_of_range.len(), 2, "{out_of_range:?}");
        assert!(
            out_of_range
                .iter()
                .any(|message| message.contains("scalarValue"))
        );
        assert!(out_of_range.iter().any(|message| message.contains("bins")));
        assert!(
            out_of_range
                .iter()
                .all(|message| message.contains("kept as written")),
            "the report says the value was kept"
        );
    }
}
