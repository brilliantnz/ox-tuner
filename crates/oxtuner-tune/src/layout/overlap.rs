//! Overlap, alias and shared-byte analysis for a built layout.

use super::{
    DataType, EntryShape, IssueSeverity, LayoutIssue, LayoutIssueKind, PageLayout, Span,
    VariableSpec,
};

/// The byte range every numeric constant on `page` occupies.
///
/// Text is left out on purpose: [`TuneLayout::page_has_text_overlap`] treats a
/// text field as a blob that owns its bytes, not as a numeric constant that can
/// be merged with a neighbor.
pub(super) fn page_spans(variables: &[VariableSpec], page: &PageLayout) -> Vec<Span> {
    page.variables
        .iter()
        .filter_map(|index| {
            let variable = variables.get(*index)?;
            if matches!(variable.shape, EntryShape::Text { .. }) {
                return None;
            }

            span_of(*index, variable)
        })
        .collect()
}

/// The bytes one variable occupies on its page, text included.
pub(super) fn span_of(index: usize, variable: &VariableSpec) -> Option<Span> {
    let start = variable.address?;
    let width = variable.data_type.size();
    let len = match variable.shape {
        EntryShape::Scalar | EntryShape::Bits { .. } => width,
        EntryShape::Array { .. } => {
            width.checked_mul(u32::try_from(variable.element_count()).ok()?)?
        }
        EntryShape::Text { len } => u32::try_from(len).ok()?,
    };

    (len > 0).then_some(Span { index, start, len })
}

/// Marks the variables whose bytes another variable on the same page covers.
///
/// The wider span wins, and containment must be strict. Two constants over
/// exactly the same bytes are peers, not an owner and a view, so the one
/// declared later can still write them. A partial overlap is not an alias and
/// is reported by [`mark_ambiguous`] instead.
///
/// This is deliberately not the dialect's load order: a file applies constants
/// in the order it lists them, while here the wider constant owns the bytes
/// whatever the declaration order. The narrower constant is a view either way,
/// and the definitions this build reads always declare the owner first.
fn mark_aliases(mut spans: Vec<Span>, variables: &[VariableSpec], aliases: &mut [Option<usize>]) {
    // Wider first, declaration order on a tie.
    spans.sort_by(|left, right| right.len.cmp(&left.len).then(left.index.cmp(&right.index)));

    for position in 0..spans.len() {
        let span = spans[position];
        let variable = &variables[span.index];
        // A bit field that covers only part of its word is a real control of
        // those bits, not a duplicate: writing it must still merge into the
        // word. Only a field that spans the whole word duplicates it.
        let duplicate = match variable.shape {
            EntryShape::Bits { low, high, .. } => {
                let bits = variable.data_type.size().saturating_mul(8);
                low == 0 && u32::from(high).saturating_add(1) >= bits && bits > 0
            }
            _ => true,
        };
        if !duplicate {
            continue;
        }

        // Strict containment: two variables over the same bytes are peers, and
        // the one declared later must still be able to write them.
        let owner = spans[..position].iter().find(|outer| {
            outer.len > span.len && outer.start <= span.start && span.end() <= outer.end()
        });
        if let Some(owner) = owner {
            aliases[span.index] = Some(owner.index);
        }
    }
}

/// How many overlapping pairs one page lists before the summary takes over.
pub(super) const MAX_OVERLAP_ISSUES: usize = 8;

/// Marks variables whose bytes overlap a peer with no safe owner.
///
/// A pair is genuine ambiguity when the ranges intersect, neither covers the
/// other, and neither is a view. Bit fields are covered by the containment
/// rule: a field over the same word has the same span, and a field whose word
/// is contained in a wider constant is a merge. A bit word that reaches into a
/// neighbor's bytes is still reported, because the codec would decide those
/// bytes by declaration order.
///
/// A page can hold many such pairs when a definition is badly formed, so the
/// issues stop after [`MAX_OVERLAP_ISSUES`] and one summary line follows.
fn mark_ambiguous(
    variables: &[VariableSpec],
    spans: &[Span],
    page: &PageLayout,
    aliases: &[Option<usize>],
    ambiguous: &mut [bool],
    issues: &mut Vec<LayoutIssue>,
) {
    // `spans` is sorted by start, so the inner loop can stop at the first span
    // that begins past this one's end.
    let mut listed = 0usize;
    let mut unlisted = 0usize;

    for (position, span) in spans.iter().enumerate() {
        for other in &spans[position + 1..] {
            if other.start >= span.end() {
                break;
            }
            if !span.intersects(*other) {
                continue;
            }
            // A view is never written; its owner's span is what a write
            // touches, and that pair is checked on its own.
            if aliases.get(span.index).is_some_and(Option::is_some)
                || aliases.get(other.index).is_some_and(Option::is_some)
            {
                continue;
            }
            // Containment is the owner/view or the bit-field merge case.
            if span.covers(*other) || other.covers(*span) {
                continue;
            }

            ambiguous[span.index] = true;
            ambiguous[other.index] = true;
            if listed == MAX_OVERLAP_ISSUES {
                unlisted += 1;
                continue;
            }
            listed += 1;

            let first = &variables[span.index];
            let second = &variables[other.index];
            issues.push(LayoutIssue::new(
                IssueSeverity::Warning,
                LayoutIssueKind::AmbiguousOverlap,
                Some(&first.name),
                format!(
                    "shares bytes {}..{} with `{}` on page {} and neither covers the other; \
                     writing page {} is refused until the definition changes",
                    span.start.max(other.start),
                    span.end().min(other.end()),
                    second.name,
                    page.page,
                    page.page,
                ),
            ));
        }
    }

    if unlisted > 0 {
        issues.push(LayoutIssue::new(
            IssueSeverity::Warning,
            LayoutIssueKind::AmbiguousOverlap,
            None,
            format!(
                "page {} has {unlisted} more overlapping pair(s), not listed",
                page.page
            ),
        ));
    }
}

/// What one layout build decided about shared bytes.
pub(super) struct OverlapCheck {
    pub(super) aliases: Vec<Option<usize>>,
    pub(super) ambiguous: Vec<bool>,
    pub(super) issues: Vec<LayoutIssue>,
}

/// Gives every group of variables that occupy exactly the same bytes one
/// default.
///
/// Two views of one table can declare different ranges, but a range bounds an
/// edit, not a default. A tune that omits both would open with two defaults for
/// one byte region, so the group takes the last declared member's default — the
/// one a rebuilt page would keep — storage-clamped only. A value no file wrote
/// is one value.
///
/// `spans` is sorted by `(start, len)`, so a group is one adjacent run.
fn unify_shared_defaults(variables: &mut [VariableSpec], spans: &[Span]) {
    let mut position = 0;
    while position < spans.len() {
        let head = spans[position];
        let mut end = position + 1;
        while end < spans.len() && spans[end].start == head.start && spans[end].len == head.len {
            end += 1;
        }

        if end - position > 1 {
            unify_region(variables, &spans[position..end]);
        }
        position = end;
    }
}

/// Unifies each kind of value that shares one byte region.
///
/// A region can hold different kinds of value. Each kind unifies on its own, in
/// declaration order, so an unrelated entry between two peers does not split
/// them.
fn unify_region(variables: &mut [VariableSpec], region: &[Span]) {
    for (offset, span) in region.iter().enumerate() {
        let already_grouped = region[..offset]
            .iter()
            .any(|earlier| same_entry(variables, earlier.index, span.index));
        if already_grouped {
            continue;
        }

        let members: Vec<Span> = region
            .iter()
            .filter(|other| same_entry(variables, span.index, other.index))
            .copied()
            .collect();
        if members.len() > 1 {
            unify_group(variables, &members);
        }
    }
}

/// Whether two variables name the same kind of value over the same bytes.
fn same_entry(variables: &[VariableSpec], first: usize, second: usize) -> bool {
    variables.get(first).is_some_and(|left| {
        variables
            .get(second)
            .is_some_and(|right| left.data_type == right.data_type && left.shape == right.shape)
    })
}

/// Gives one peer group a common default every member can store.
fn unify_group(variables: &mut [VariableSpec], members: &[Span]) {
    // The codec writes peers in declaration order, and `spans` keeps that order
    // inside a group, so the last member is the value a rebuilt page keeps. A
    // declared default is taken as declared (storage-clamped only); the range
    // bounds edits, not the default.
    let Some(common) = members
        .last()
        .and_then(|span| variables.get(span.index))
        .map(|spec| spec.clamp_storage(spec.default_raw))
    else {
        return;
    };

    for span in members {
        if let Some(spec) = variables.get_mut(span.index) {
            spec.default_raw = common;
        }
    }
}

pub(super) fn check_overlaps(variables: &mut [VariableSpec], pages: &[PageLayout]) -> OverlapCheck {
    let mut check = OverlapCheck {
        aliases: vec![None; variables.len()],
        ambiguous: vec![false; variables.len()],
        issues: Vec::new(),
    };

    for page in pages {
        let mut spans = page_spans(variables, page);
        // Sorted by position, peers and overlaps are adjacent runs, so one
        // order serves the default unification, the alias scan and the
        // ambiguity scan. The index tiebreak keeps declaration order inside a
        // group, which is the order the page codec writes peers in.
        spans.sort_unstable_by_key(|span| (span.start, span.len, span.index));

        unify_shared_defaults(variables, &spans);
        mark_aliases(spans.clone(), variables, &mut check.aliases);
        mark_ambiguous(
            variables,
            &spans,
            page,
            &check.aliases,
            &mut check.ambiguous,
            &mut check.issues,
        );
    }

    check
}

/// Whether a bit field survives the page codec's read-modify-write round trip.
///
/// The word must be an integer that `f64` holds exactly (at most 4 bytes), and
/// the field must end inside that word. Signed words are supported through
/// their two's-complement bit pattern, which is what the real definitions use.
/// Wider and floating-point words are not, because the read-modify-write path
/// would round them.
pub(crate) fn bit_field_can_round_trip(data_type: DataType, low: u8, high: u8) -> bool {
    let integer = matches!(
        data_type,
        DataType::U08
            | DataType::S08
            | DataType::U16
            | DataType::S16
            | DataType::U32
            | DataType::S32
            | DataType::M08
    );
    let width = usize::try_from(data_type.size()).unwrap_or(usize::MAX);

    integer && width <= 4 && low <= high && usize::from(high) < width.saturating_mul(8)
}
