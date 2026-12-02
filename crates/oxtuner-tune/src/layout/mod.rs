//! The variable layout: what a [`Definition`] says a tune contains.
//!
//! A tune is not a free-form map of names to numbers. Every value is interpreted
//! through one frozen layout entry: its page, its shape, its storage type and
//! its presentation attributes. Building that layout once, up front, is what
//! keeps the rest of the crate cheap:
//!
//! - a value lookup is `O(1)` by name (ASCII-case-insensitive, like INI references);
//! - a table cell is `O(1)` by `row × cols + column`;
//! - a page is a pre-built list of variable indices, so write planning and
//!   state derivation never scan the whole tune.
//!
//! The layout is built from a [`Definition`] plus a lookup of **user-unit
//! values** for presentation attributes that are written as expressions
//! (`{0.1 / stoich}`). Those attributes re-evaluate at runtime in the dialect
//! (see [`oxtuner_ini::Number`]); M3 resolves them once, against the tune being
//! loaded, and reports any it cannot resolve instead of guessing. Re-evaluating
//! them live as the user edits is M4 work.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use oxtuner_ini::expr::EvalContext;
use oxtuner_ini::{ConstantClass, DataType, Definition, Endianness, Number, Shape};

use crate::wire::{Claim, claim_of, offset_of};
use crate::{IniPage, Tune, TuneError};

/// The declared shape of one variable, with every dimension resolved.
#[expect(
    clippy::exhaustive_enums,
    reason = "the INI dialect defines a closed set of storage shapes"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryShape {
    /// One value.
    Scalar,
    /// A bit field inside a larger word.
    Bits {
        /// Lowest bit, inclusive.
        low: u8,
        /// Highest bit, inclusive.
        high: u8,
        /// Added to the presented value (`[0:2+1]`, the `+1`).
        shift: u8,
    },
    /// A 1-D or 2-D array, row-major. A list is `rows == 1`.
    Array {
        /// Number of columns.
        cols: usize,
        /// Number of rows.
        rows: usize,
    },
    /// Fixed-length text.
    Text {
        /// Number of characters the value holds.
        len: usize,
    },
}

impl EntryShape {
    /// Number of stored elements.
    ///
    /// Text is stored as one string cell even when the definition reserves
    /// `len` characters on the wire, so it counts as one here. Counting the
    /// reserved length would make the state and diff layers compare the same
    /// string `len` times.
    pub const fn element_count(self) -> usize {
        match self {
            Self::Scalar | Self::Bits { .. } | Self::Text { .. } => 1,
            Self::Array { cols, rows } => cols.saturating_mul(rows),
        }
    }

    /// Whether the shape holds numbers rather than text.
    pub const fn is_numeric(self) -> bool {
        !matches!(self, Self::Text { .. })
    }

    /// The row/column dimensions, when the shape is an array.
    pub const fn dimensions(self) -> Option<(usize, usize)> {
        match self {
            Self::Array { cols, rows } => Some((cols, rows)),
            _ => None,
        }
    }

    /// Whether a single value is addressed as a cell.
    pub const fn is_scalar(self) -> bool {
        matches!(self, Self::Scalar | Self::Bits { .. })
    }

    /// Offset of `(row, column)` inside the value vector, when in range.
    pub fn offset(self, row: usize, column: usize) -> Option<usize> {
        match self {
            Self::Scalar | Self::Bits { .. } | Self::Text { .. } => {
                (row == 0 && column == 0).then_some(0)
            }
            Self::Array { cols, rows } => {
                (row < rows && column < cols).then_some(row.saturating_mul(cols) + column)
            }
        }
    }
}

/// Who owns a variable's value.
#[expect(
    clippy::exhaustive_enums,
    reason = "a variable is either on an INI page or PC-side"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Owner {
    /// A calibration constant on an INI page (1-based).
    Page(IniPage),
    /// A PC-side variable: stored in the tune file, never sent to the ECU.
    Pc,
}

impl Owner {
    /// The INI page, when the variable is a calibration constant.
    pub const fn page(self) -> Option<IniPage> {
        match self {
            Self::Page(page) => Some(page),
            Self::Pc => None,
        }
    }
}

/// Everything the tune needs to know about one constant or PC variable.
///
/// Presentation attributes are resolved numbers here. `None` for
/// [`Self::scale`] or [`Self::translate`] means the INI wrote an expression
/// this build could not evaluate; conversions then fail loudly instead of
/// pretending the value is unscaled.
///
/// Every field is public and the struct is not `#[non_exhaustive]`, so a
/// caller that builds one owns the invariants: `shape` and `data_type` must
/// agree on numeric versus text storage, and `address` must fit the page it
/// names. The layout builder is the implementation that enforces them.
#[derive(Debug, Clone, PartialEq)]
pub struct VariableSpec {
    /// Name as written in the definition.
    pub name: String,
    /// Where the value lives.
    pub owner: Owner,
    /// Declared shape.
    pub shape: EntryShape,
    /// Wire storage type.
    pub data_type: DataType,
    /// Offset inside the page, when the definition resolved one.
    ///
    /// `None` means the address could not be resolved (an unknown expression
    /// or a malformed offset); such a variable cannot be taken from or written
    /// to a page image, and the page codec reports it rather than guessing.
    pub address: Option<u32>,
    /// Display units (empty when the definition writes a text expression).
    pub units: String,
    /// `user = (raw + translate) × scale`.
    pub scale: Option<f64>,
    /// `user = (raw + translate) × scale`.
    pub translate: Option<f64>,
    /// Minimum user value, when the definition states one.
    pub minimum: Option<f64>,
    /// Maximum user value, when the definition states one.
    pub maximum: Option<f64>,
    /// Decimal digits to display.
    pub digits: u8,
    /// The controller owns the value: the UI must not offer an edit.
    pub controller_owned: bool,
    /// `noMsqSave`: never written to a calibration file.
    pub no_msq_save: bool,
    /// Raw value used when the tune file has no entry for this variable.
    pub default_raw: f64,
}

/// One numeric constant's byte range on a page.
#[derive(Debug, Clone, Copy)]
struct Span {
    /// Index into the layout's variables.
    index: usize,
    /// First byte, inclusive.
    start: u32,
    /// Number of bytes covered.
    len: u32,
}

impl Span {
    /// First byte past the end.
    fn end(self) -> u32 {
        self.start.saturating_add(self.len)
    }

    /// Whether this span holds every byte of `other`.
    fn covers(self, other: Self) -> bool {
        self.start <= other.start && other.end() <= self.end()
    }

    /// Whether the two spans share at least one byte.
    fn intersects(self, other: Self) -> bool {
        self.start < other.end() && other.start < self.end()
    }
}

impl VariableSpec {
    /// Whether the page codec can read and write this variable's bit field.
    ///
    /// A refused field is skipped by the codec, so the write plan must not
    /// offer it as a change that can be sent.
    pub fn bit_field_round_trips(&self) -> bool {
        match self.shape {
            EntryShape::Bits { low, high, .. } => {
                bit_field_can_round_trip(self.data_type, low, high)
            }
            _ => true,
        }
    }

    /// The page this variable is written to, if it is a constant.
    pub const fn ini_page(&self) -> Option<IniPage> {
        self.owner.page()
    }

    /// The value vector length this variable occupies.
    pub const fn element_count(&self) -> usize {
        self.shape.element_count()
    }

    /// Whether the definition marks the variable as controller-owned.
    pub const fn is_controller_owned(&self) -> bool {
        self.controller_owned
    }
}

/// One calibration page and the variables it carries.
///
/// Every field is public and the struct is not `#[non_exhaustive]`. The
/// `variables` indices are meaningful only against the [`TuneLayout`] that
/// built the page, so a caller that constructs one must keep the pair
/// together; [`Self::cell_count`] ignores an index the layout does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageLayout {
    /// Page number as written in the INI (1-based).
    pub page: IniPage,
    /// Page size in bytes, from the definition.
    pub size: u32,
    /// Base address added to every constant offset (`parameterStartOffset`).
    pub start_offset: u32,
    /// Indices into [`TuneLayout::variables`], in definition order.
    pub variables: Vec<usize>,
}

impl PageLayout {
    /// Number of cells on the page.
    ///
    /// An index the layout does not have contributes nothing: the page may
    /// outlive the layout it was built from, and a stale index is not worth a
    /// panic in a view. A debug build asserts the mismatch so the layout bug
    /// behind it does not hide as a short scrollbar.
    pub fn cell_count(&self, layout: &TuneLayout) -> usize {
        self.variables
            .iter()
            .filter_map(|index| {
                let spec = layout.variables.get(*index);
                debug_assert!(spec.is_some(), "stale variable index {index}");
                spec
            })
            .map(VariableSpec::element_count)
            .sum()
    }
}

/// How serious a layout problem is.
#[expect(
    clippy::exhaustive_enums,
    reason = "a layout problem either degrades a variable or drops it"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IssueSeverity {
    /// The variable loaded, but something about it is degraded.
    Warning,
    /// The variable could not be represented in the tune.
    Error,
}

/// Why a definition entry did not become a usable layout entry.
#[expect(
    clippy::exhaustive_enums,
    reason = "layout issues are a closed set of definition findings"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutIssueKind {
    /// A constant was declared before any `page =` line.
    NoPage,
    /// An array or text dimension is an expression this build cannot fold.
    UnresolvedShape,
    /// The shape resolved, but it needs more cells than this build accepts.
    ShapeTooLarge,
    /// A presentation attribute (`scale`, `translate`, …) is an expression
    /// that did not evaluate against the loaded values.
    UnresolvedAttribute,
    /// A constant names a page the definition never declared.
    UnknownPage,
    /// Two numeric constants share bytes and neither covers the other, so no
    /// single value owns them.
    AmbiguousOverlap,
}

/// One problem found while building the layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutIssue {
    /// How serious the problem is.
    pub severity: IssueSeverity,
    /// What kind of problem it is.
    pub kind: LayoutIssueKind,
    /// The variable involved, when there is one.
    pub name: Option<String>,
    /// A message ready to show in the output panel.
    pub message: String,
}

impl LayoutIssue {
    fn new(
        severity: IssueSeverity,
        kind: LayoutIssueKind,
        name: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity,
            kind,
            name: name.map(str::to_owned),
            message: message.into(),
        }
    }
}

impl fmt::Display for LayoutIssue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(name) = &self.name {
            write!(formatter, "`{name}`: ")?;
        }
        formatter.write_str(&self.message)
    }
}

/// Two variables that hold values the shared bytes cannot both carry.
///
/// Sharing bytes is legal: a bit field merges into a wider word, and several
/// fields can split one word between them. What is not legal is two values
/// that disagree about a bit they both cover, because one page image can hold
/// only one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueConflict {
    /// The page holding the shared bytes.
    pub page: IniPage,
    /// The first variable, in definition order.
    pub first: String,
    /// The second variable, in definition order.
    pub second: String,
    /// First byte of the range the two share.
    pub start: u32,
    /// First byte past the range the two share.
    pub end: u32,
}

impl fmt::Display for ValueConflict {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "`{}` and `{}` hold different values for the bytes they share at {}..{} of page {}",
            self.first, self.second, self.start, self.end, self.page
        )
    }
}

/// The frozen shape of one tune.
#[derive(Debug, Clone)]
pub struct TuneLayout {
    signature: String,
    endianness: Endianness,
    variables: Vec<VariableSpec>,
    /// Hash of the folded name -> first variable index with that hash.
    lookup: HashMap<u64, usize>,
    pages: Vec<PageLayout>,
    issues: Vec<LayoutIssue>,
    /// One owner per variable, when another variable's bytes contain all of its
    /// own.
    ///
    /// A derived bit alias is the common shape. Such a variable is a view of
    /// the bytes, so it is not persisted to a tune file and not written to the
    /// ECU on its own; the variable that covers it carries the value.
    aliases: Vec<Option<usize>>,
    /// One flag per variable, set when it shares bytes with a peer in a way no
    /// owner resolves. A page carrying such a variable is never written.
    ambiguous: Vec<bool>,
}

/// Whether the page codec may rebuild a page, and why not when it may not.
#[expect(
    clippy::exhaustive_enums,
    reason = "the rebuild verdict is a closed set of page findings"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageRebuild {
    /// Nothing stands in the way of writing the page and reading it back.
    Allowed,
    /// Constants share bytes with no owner, so a rebuild would settle them in
    /// declaration order and drop one of them.
    Ambiguous,
    /// A text field overlaps a number, and the codec reads a text field as its
    /// whole length, so a rebuild would read that number back as text.
    TextOverlap,
}

mod build;
mod overlap;
mod query;

use build::ci_hash;
pub(crate) use overlap::bit_field_can_round_trip;
use overlap::{MAX_OVERLAP_ISSUES, check_overlaps, page_spans, span_of};

#[cfg(test)]
mod tests;
