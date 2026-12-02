//! Building a `TuneLayout` from a definition.

use super::{
    ConstantClass, Definition, EntryShape, EvalContext, HashMap, IniPage, IssueSeverity,
    LayoutIssue, LayoutIssueKind, Number, Owner, PageLayout, Shape, TuneLayout, VariableSpec,
    check_overlaps,
};

/// An [`EvalContext`] over a plain name lookup.
struct FnContext<'a> {
    lookup: &'a dyn Fn(&str) -> Option<f64>,
}

impl EvalContext for FnContext<'_> {
    fn value(&mut self, name: &str) -> Option<f64> {
        (self.lookup)(name)
    }
}

/// FNV-1a over the ASCII-lowercased bytes.
///
/// The layout lookup is case-insensitive without allocating a lowercased
/// `String` per variable at build time or per value at load time. A collision
/// keeps the first index and makes `index` fall back to the linear scan, so
/// the result is the same as the old lowercased-string map.
pub(super) fn ci_hash(name: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in name.as_bytes() {
        hash ^= u64::from(byte.to_ascii_lowercase());
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

impl TuneLayout {
    /// Builds the layout from a definition.
    ///
    /// `values` supplies **user-unit** values for names referenced by
    /// presentation expressions; pass `&|_| None` when no tune is loaded yet.
    /// Missing references are reported in [`Self::issues`], never guessed.
    pub fn build(definition: &Definition, values: &dyn Fn(&str) -> Option<f64>) -> Self {
        let mut context = FnContext { lookup: values };
        Self::build_with_context(definition, &mut context)
    }

    /// Builds the layout against a full evaluation context.
    ///
    /// Use this when presentation attributes need more than a plain name
    /// lookup: arrays (`{ arrayValue(...) }`) and definition-defined functions
    /// (`{ getChannelScaleByOffset(6) }`) only resolve through an
    /// [`EvalContext`].
    pub fn build_with_context(definition: &Definition, values: &mut dyn EvalContext) -> Self {
        let mut layout = Self {
            signature: definition.signature.clone(),
            endianness: definition.endianness,
            variables: Vec::new(),
            lookup: HashMap::new(),
            pages: Vec::new(),
            issues: Vec::new(),
            aliases: Vec::new(),
            ambiguous: Vec::new(),
        };

        for (name, constant) in definition.constants.iter() {
            layout.add_constant(definition, name, constant, values);
        }

        for (name, variable) in definition.pc_variables.iter() {
            layout.add_pc_variable(definition, name, variable, values);
        }

        layout.build_pages(definition);
        let overlap = check_overlaps(&mut layout.variables, &layout.pages);
        layout.aliases = overlap.aliases;
        layout.ambiguous = overlap.ambiguous;
        layout.issues.extend(overlap.issues);
        layout
    }

    fn cap_shape(&mut self, name: &str, shape: EntryShape) -> Option<EntryShape> {
        let cells = shape.element_count();
        if cells <= MAX_VARIABLE_CELLS {
            return Some(shape);
        }

        self.issues.push(LayoutIssue::new(
            IssueSeverity::Error,
            LayoutIssueKind::ShapeTooLarge,
            Some(name),
            format!(
                "the shape needs {cells} cells, over the {MAX_VARIABLE_CELLS} limit, so the \
                 tune leaves the variable out"
            ),
        ));
        None
    }

    fn add_constant(
        &mut self,
        definition: &Definition,
        name: &str,
        constant: &oxtuner_ini::Constant,
        values: &mut dyn EvalContext,
    ) {
        let Some(page) = IniPage::new(constant.page) else {
            self.issues.push(LayoutIssue::new(
                IssueSeverity::Error,
                LayoutIssueKind::NoPage,
                Some(name),
                "the constant is declared before any `page =` line, so it has no ECU address",
            ));
            return;
        };

        let Some(shape) = shape_of(&constant.shape) else {
            self.issues.push(LayoutIssue::new(
                IssueSeverity::Error,
                LayoutIssueKind::UnresolvedShape,
                Some(name),
                "the declared shape depends on a value this build cannot resolve, so the \
                 constant is left out",
            ));
            return;
        };
        let Some(shape) = self.cap_shape(name, shape) else {
            return;
        };

        let attributes = Attributes::resolve(
            constant.scale.as_ref(),
            constant.translate.as_ref(),
            constant.minimum.as_ref(),
            constant.maximum.as_ref(),
            constant.digits.as_ref(),
            values,
        );
        if let Some(unresolved) = attributes.unresolved {
            self.issues.push(LayoutIssue::new(
                IssueSeverity::Warning,
                LayoutIssueKind::UnresolvedAttribute,
                Some(name),
                format!(
                    "presentation attribute `{unresolved}` is an expression this build could \
                     not evaluate; values cannot be converted until it resolves"
                ),
            ));
        }

        let controller_owned =
            constant.flags.controller_priority || constant.class == ConstantClass::OddArray;
        let spec = VariableSpec {
            name: name.to_owned(),
            owner: Owner::Page(page),
            shape,
            data_type: constant.data_type,
            address: constant.address,
            units: constant.units.literal().unwrap_or_default().to_owned(),
            scale: attributes.scale,
            translate: attributes.translate,
            minimum: attributes.minimum,
            maximum: attributes.maximum,
            digits: attributes.digits,
            controller_owned,
            no_msq_save: constant.flags.no_msq_save,
            default_raw: 0.0,
        };
        let default_raw = default_raw(definition, name, &spec, values);
        self.insert(VariableSpec {
            default_raw,
            ..spec
        });
    }

    fn add_pc_variable(
        &mut self,
        definition: &Definition,
        name: &str,
        variable: &oxtuner_ini::PcVariable,
        values: &mut dyn EvalContext,
    ) {
        let Some(shape) = shape_of(&variable.shape) else {
            self.issues.push(LayoutIssue::new(
                IssueSeverity::Error,
                LayoutIssueKind::UnresolvedShape,
                Some(name),
                "the PC variable declares a shape that cannot be resolved",
            ));
            return;
        };
        let Some(shape) = self.cap_shape(name, shape) else {
            return;
        };

        // A PC variable declares the same presentation attributes as a
        // constant, so a scaled one keeps its user values instead of being
        // rounded to whole numbers on save.
        let attributes = Attributes::resolve(
            variable.scale.as_ref(),
            variable.translate.as_ref(),
            variable.minimum.as_ref(),
            variable.maximum.as_ref(),
            variable.digits.as_ref(),
            values,
        );
        if let Some(unresolved) = attributes.unresolved {
            self.issues.push(LayoutIssue::new(
                IssueSeverity::Warning,
                LayoutIssueKind::UnresolvedAttribute,
                Some(name),
                format!(
                    "presentation attribute `{unresolved}` is an expression this build could \
                     not evaluate; values cannot be converted until it resolves"
                ),
            ));
        }

        let spec = VariableSpec {
            name: name.to_owned(),
            owner: Owner::Pc,
            shape,
            data_type: variable.data_type,
            // PC variables live in the project file, not on a page.
            address: None,
            units: variable.units.literal().unwrap_or_default().to_owned(),
            scale: attributes.scale,
            translate: attributes.translate,
            minimum: attributes.minimum,
            maximum: attributes.maximum,
            digits: attributes.digits,
            controller_owned: variable.flags.controller_priority
                || variable.class == ConstantClass::OddArray,
            no_msq_save: variable.flags.no_msq_save,
            default_raw: 0.0,
        };
        let default_raw = default_raw(definition, name, &spec, values);
        self.insert(VariableSpec {
            default_raw,
            ..spec
        });
    }

    fn insert(&mut self, spec: VariableSpec) {
        // One hash per variable: the duplicate check and the index entry fold
        // the same name.
        let hash = ci_hash(&spec.name);
        if self.find(hash, &spec.name).is_some() {
            self.issues.push(LayoutIssue::new(
                IssueSeverity::Error,
                LayoutIssueKind::UnresolvedAttribute,
                Some(&spec.name),
                "a second entry with the same name (case-insensitively) was ignored",
            ));
            return;
        }

        let index = self.variables.len();
        self.lookup.entry(hash).or_insert(index);
        self.variables.push(spec);
    }

    fn build_pages(&mut self, definition: &Definition) {
        let mut pages: Vec<PageLayout> = definition
            .pages
            .iter()
            .map(|page| PageLayout {
                // The definition layer only produces 1-based page numbers; a
                // zero here would be a definition bug, not a tune concern.
                page: IniPage::new(page.number).unwrap_or(IniPage::FIRST),
                size: page.size,
                start_offset: page.start_offset,
                variables: Vec::new(),
            })
            .collect();
        pages.sort_by_key(|page| page.page);

        for (index, variable) in self.variables.iter().enumerate() {
            let Some(page) = variable.ini_page() else {
                continue;
            };
            if let Some(entry) = pages.iter_mut().find(|candidate| candidate.page == page) {
                entry.variables.push(index);
            } else {
                self.issues.push(LayoutIssue::new(
                    IssueSeverity::Warning,
                    LayoutIssueKind::UnknownPage,
                    Some(&variable.name),
                    format!(
                        "the definition puts this constant on page {page}, which it never \
                         declares; the constant stays readable but has no page size"
                    ),
                ));
                pages.push(PageLayout {
                    page,
                    size: 0,
                    start_offset: 0,
                    variables: vec![index],
                });
            }
        }

        pages.sort_by_key(|page| page.page);
        self.pages = pages;
    }
}

/// One constant's resolved presentation attributes.
struct Attributes {
    scale: Option<f64>,
    translate: Option<f64>,
    minimum: Option<f64>,
    maximum: Option<f64>,
    digits: u8,
    unresolved: Option<&'static str>,
}

impl Attributes {
    fn resolve(
        scale: Option<&Number>,
        translate: Option<&Number>,
        minimum: Option<&Number>,
        maximum: Option<&Number>,
        digits: Option<&Number>,
        values: &mut dyn EvalContext,
    ) -> Self {
        let mut unresolved = None;
        let mut resolve = |number: Option<&Number>, attribute: &'static str| {
            let number = number?;
            match number.literal().or_else(|| number.evaluate_with(values)) {
                Some(value) if value.is_finite() => Some(value),
                _ => {
                    unresolved.get_or_insert(attribute);
                    None
                }
            }
        };

        let scale = if scale.is_some() {
            resolve(scale, "scale")
        } else {
            Some(1.0)
        };
        let translate = if translate.is_some() {
            resolve(translate, "translate")
        } else {
            Some(0.0)
        };
        let minimum = resolve(minimum, "min");
        let maximum = resolve(maximum, "max");
        let digits = resolve(digits, "digits").map_or(0, digit_count);

        Self {
            scale,
            translate,
            minimum,
            maximum,
            digits,
            unresolved,
        }
    }
}

/// A resolved digit count in the range the definition allows.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    reason = "the value is rounded and clamped to 0..=9 before the cast"
)]
fn digit_count(value: f64) -> u8 {
    value.round().clamp(0.0, 9.0) as u8
}

/// Largest number of cells a variable may have.
///
/// Real tables are at most a few thousand cells. A hostile definition can
/// declare billions, which would abort on allocation when the tune is built.
/// Text length is not counted here: it is bounded by the page buffer when a
/// value is read or written, and the tune stores only the actual string.
const MAX_VARIABLE_CELLS: usize = 65_536;

fn shape_of(shape: &Shape) -> Option<EntryShape> {
    let entry = match shape {
        Shape::Scalar => EntryShape::Scalar,
        Shape::Bits { low, high, shift } => EntryShape::Bits {
            low: *low,
            high: *high,
            shift: *shift,
        },
        Shape::List(length) => EntryShape::Array {
            cols: usize::try_from(length.value()?).ok()?,
            rows: 1,
        },
        Shape::Table { cols, rows } => EntryShape::Array {
            cols: usize::try_from(cols.value()?).ok()?,
            rows: usize::try_from(rows.value()?).ok()?,
        },
        Shape::Text { length, .. } => EntryShape::Text {
            len: usize::try_from(length.value()?).ok()?,
        },
    };

    Some(entry)
}

/// The definition's default for one variable, in raw units.
fn default_raw(
    definition: &Definition,
    name: &str,
    spec: &VariableSpec,
    values: &mut dyn EvalContext,
) -> f64 {
    if !spec.shape.is_numeric() {
        return 0.0;
    }

    let resolve = |number: &Number, values: &mut dyn EvalContext| {
        number.literal().or_else(|| number.evaluate_with(values))
    };

    if let Some(raw) = definition
        .extensions
        .raw_defaults
        .get_ignore_case(name)
        .and_then(|number| resolve(number, values))
    {
        return spec.clamp_storage(raw);
    }

    if let Some(user) = definition
        .extensions
        .defaults
        .get_ignore_case(name)
        .and_then(|number| resolve(number, values))
        && let Ok(conversion) = spec.to_raw(user)
    {
        return spec.clamp_storage(conversion.raw);
    }

    // No declared default. A byte no file wrote is zero in the image, whatever
    // the definition's display range says; a range clamp here would fabricate a
    // value the controller does not hold.
    0.0
}
