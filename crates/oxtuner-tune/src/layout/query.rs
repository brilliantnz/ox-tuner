//! Queries over a built `TuneLayout`.

use super::{
    BTreeSet, Claim, Endianness, EntryShape, HashSet, IniPage, LayoutIssue, MAX_OVERLAP_ISSUES,
    PageLayout, PageRebuild, Span, Tune, TuneError, TuneLayout, ValueConflict, VariableSpec,
    ci_hash, claim_of, offset_of, page_spans, span_of,
};

impl TuneLayout {
    /// The firmware signature the layout was built for.
    pub fn signature(&self) -> &str {
        &self.signature
    }

    /// The byte order calibration values use.
    pub fn endianness(&self) -> Endianness {
        self.endianness
    }

    /// Every variable, in definition order (constants first, then PC variables).
    pub fn variables(&self) -> &[VariableSpec] {
        &self.variables
    }

    /// One variable by exact name.
    pub fn variable(&self, name: &str) -> Option<&VariableSpec> {
        self.index(name).map(|index| &self.variables[index])
    }

    /// The index of a variable by name, case-insensitively.
    pub fn index(&self, name: &str) -> Option<usize> {
        self.find(ci_hash(name), name)
    }

    /// The index of a variable whose folded name hashes to `hash`.
    pub(super) fn find(&self, hash: u64, name: &str) -> Option<usize> {
        let index = *self.lookup.get(&hash)?;
        let variable = &self.variables[index];
        if variable.name.eq_ignore_ascii_case(name) {
            return Some(index);
        }

        // A hash collision stored another name first; the linear scan is the
        // oracle for that case.
        self.variables
            .iter()
            .position(|variable| variable.name.eq_ignore_ascii_case(name))
    }

    /// Calibration pages, ordered by page number.
    pub fn pages(&self) -> &[PageLayout] {
        &self.pages
    }

    /// One page by INI number.
    pub fn page(&self, page: IniPage) -> Option<&PageLayout> {
        self.pages.iter().find(|candidate| candidate.page == page)
    }

    /// The page a variable belongs to.
    pub fn page_of(&self, variable: usize) -> Option<&PageLayout> {
        let page = self.variables.get(variable)?.ini_page()?;
        self.page(page)
    }

    /// Whether the variable at `index` is covered by another variable's bytes.
    pub fn is_alias_at(&self, index: usize) -> bool {
        self.aliases.get(index).is_some_and(Option::is_some)
    }

    /// Whether `name` is covered by another variable's bytes.
    pub fn is_alias(&self, name: &str) -> bool {
        self.index(name)
            .is_some_and(|index| self.is_alias_at(index))
    }

    /// The index of the variable that owns `index`'s bytes, when it is a view.
    pub fn alias_owner_at(&self, index: usize) -> Option<usize> {
        self.aliases.get(index).copied().flatten()
    }

    /// The variable that owns `name`'s bytes, when it is a view.
    pub fn alias_owner(&self, name: &str) -> Option<&str> {
        let index = self.index(name)?;
        let owner = self.alias_owner_at(index)?;

        self.variables.get(owner).map(|spec| spec.name.as_str())
    }

    /// Whether the variable at `index` shares bytes no owner resolves.
    pub fn is_ambiguous_at(&self, index: usize) -> bool {
        self.ambiguous.get(index).copied().unwrap_or(false)
    }

    /// The variables storing the same quantity as `name` over the same bytes.
    ///
    /// Two constants are peers here only when they start at the same address
    /// and hold the same kind of value, which is what makes one number of them
    /// comparable. A word and a bit field inside it share bytes but hold
    /// different numbers, each read against its own range, and a text value
    /// holds none of either, so neither takes part. The list includes `name`
    /// itself, so more than one entry means the value is shared.
    #[must_use]
    pub fn same_value_peers(&self, name: &str) -> Vec<&str> {
        let Some(spec) = self.variable(name) else {
            return Vec::new();
        };
        if !spec.shape.is_numeric() {
            return Vec::new();
        }

        self.names_sharing_bytes(name)
            .into_iter()
            .filter(|peer| {
                self.variable(peer).is_some_and(|other| {
                    other.address == spec.address
                        && other.data_type == spec.data_type
                        && other.shape == spec.shape
                })
            })
            .collect()
    }

    /// Whether `page` holds constants whose shared bytes have no safe owner.
    ///
    /// Such a page is still read and decoded, and a file's values are adopted
    /// as they stand. The core refuses to write the page: the codec would fill
    /// the shared bytes in declaration order, and only a read-back would show
    /// which value survived.
    pub fn page_has_ambiguous_overlap(&self, page: IniPage) -> bool {
        self.page(page).is_some_and(|page_layout| {
            page_layout
                .variables
                .iter()
                .any(|index| self.is_ambiguous_at(*index))
        })
    }

    /// The names on `page` that share bytes with no owner, and how many exist
    /// before the list is cut to [`MAX_OVERLAP_ISSUES`].
    ///
    /// The list is bounded so a refusal message stays readable on a badly
    /// formed definition; subtract its length from the count to say how many
    /// names the message leaves out.
    pub fn ambiguous_names(&self, page: IniPage) -> (Vec<&str>, usize) {
        let Some(page_layout) = self.page(page) else {
            return (Vec::new(), 0);
        };

        let names: Vec<&str> = page_layout
            .variables
            .iter()
            .filter(|index| self.is_ambiguous_at(**index))
            .filter_map(|index| self.variables.get(*index))
            .map(|spec| spec.name.as_str())
            .collect();
        let total = names.len();

        (names.into_iter().take(MAX_OVERLAP_ISSUES).collect(), total)
    }

    /// Every variable on `name`'s page whose bytes intersect its own.
    ///
    /// A view is included, because it reads the same bytes and has to follow
    /// them, and so is a text field: the codec reads one as its whole length,
    /// so a number under it is part of that text. The list is in page order and
    /// holds the variable itself, and a variable with no resolvable bytes has
    /// no neighbour here.
    #[must_use]
    pub fn names_sharing_bytes(&self, name: &str) -> Vec<&str> {
        let Some(index) = self.index(name) else {
            return Vec::new();
        };
        let Some(spec) = self.variables.get(index) else {
            return Vec::new();
        };
        let (Some(page), Some(span)) = (spec.ini_page(), span_of(index, spec)) else {
            return Vec::new();
        };
        let Some(page_layout) = self.page(page) else {
            return Vec::new();
        };

        page_layout
            .variables
            .iter()
            .filter_map(|other| {
                let spec = self.variables.get(*other)?;
                let other_span = span_of(*other, spec)?;

                span.intersects(other_span).then_some(spec.name.as_str())
            })
            .collect()
    }

    /// Every variable whose bytes intersect those of any of `names`.
    ///
    /// Moving one constant moves the bytes its neighbours also claim, so a
    /// merge re-derives all of them from the decoded page instead of leaving a
    /// neighbour on a value the merge just replaced.
    #[must_use]
    pub fn names_sharing_bytes_with(&self, names: &[&str]) -> Vec<&str> {
        let mut seen = HashSet::new();
        let mut all = Vec::new();

        for name in names {
            for shared in self.names_sharing_bytes(name) {
                if seen.insert(shared) {
                    all.push(shared);
                }
            }
        }

        all
    }

    /// Whether the page codec may rebuild this page, and why not.
    #[must_use]
    pub fn page_rebuild(&self, page: IniPage) -> PageRebuild {
        if self.page_has_ambiguous_overlap(page) {
            PageRebuild::Ambiguous
        } else if self.page_has_text_overlap(page) {
            PageRebuild::TextOverlap
        } else {
            PageRebuild::Allowed
        }
    }

    /// Whether a write can rebuild this page through the page codec at all.
    ///
    /// Two kinds cannot. Constants whose bytes intersect without one covering
    /// the other have no owner, so a rebuild would settle them in declaration
    /// order and drop one of them. A text field is read as its whole length, so
    /// a number under one comes back as part of that text. A load and a settle
    /// do not rebuild such a page at all; each derives its views and leaves its
    /// numbers and text where they are. An import adopts the file's values on it
    /// as written.
    #[must_use]
    pub fn page_can_be_rebuilt(&self, page: IniPage) -> bool {
        self.page_rebuild(page) == PageRebuild::Allowed
    }

    /// The variable pairs on `page` whose values cannot both fit their shared bytes.
    ///
    /// Two constants may share storage and still be legal: a bit field merges
    /// into a word another constant fills, and several fields can split one
    /// word between them. The pairs reported here are the ones where both ask
    /// to own the same bit and ask for different values there. A write would
    /// settle them by declaration order, so the caller refuses instead of
    /// letting the codec pick a winner.
    ///
    /// A view is left out: its owner carries the value and the view follows the
    /// decoded page. A pair that neither covers the other is not reported here
    /// either: [`Self::page_has_ambiguous_overlap`] refuses such a page for a
    /// write, and a file is left to stand on it instead of being judged.
    /// Text is out of scope as well: the codec reads a text field as one blob
    /// and [`Self::page_has_text_overlap`] leaves such a page as it stands, so
    /// there is no per-bit claim to compare.
    #[must_use]
    pub fn value_conflicts(&self, page: IniPage, tune: &Tune) -> Vec<ValueConflict> {
        let Some(page_layout) = self.page(page) else {
            return Vec::new();
        };

        let spans = page_spans(&self.variables, page_layout);
        // Only a pair whose ranges contain one another is in scope, and seeing
        // that is cheap. A claim is not, so one is built only for a variable
        // that really is in such a pair: a page of ordinary constants then
        // costs the scan alone, which is most pages on most definitions.
        let mut in_scope: Vec<(usize, usize)> = Vec::new();
        let mut involved = BTreeSet::new();

        for (position, span) in spans.iter().enumerate() {
            if self.is_alias_at(span.index) {
                continue;
            }

            for (other_position, other) in spans.iter().enumerate().skip(position + 1) {
                if self.is_alias_at(other.index) {
                    continue;
                }
                // One range inside the other, equal ranges included. Anything
                // else has no owner at all and is refused page-wide already.
                if !(span.covers(*other) || other.covers(*span)) {
                    continue;
                }

                in_scope.push((position, other_position));
                involved.insert(position);
                involved.insert(other_position);
            }
        }

        let mut claims: Vec<Option<Claim>> = vec![None; spans.len()];
        for position in involved {
            let Some(span) = spans.get(position) else {
                continue;
            };
            let Some(spec) = self.variables.get(span.index) else {
                continue;
            };
            // The codec places a constant at `address - start_offset`, and one
            // it cannot place is never written. A claim has to say the same, or
            // it would report bytes no write touches.
            let Some(start) = offset_of(spec, page_layout.start_offset) else {
                continue;
            };

            claims[position] = claim_of(spec, start, self.endianness, tune);
        }

        let mut conflicts = Vec::new();

        for (position, other_position) in in_scope {
            let (Some(first), Some(second)) =
                (claims[position].as_ref(), claims[other_position].as_ref())
            else {
                continue;
            };
            if first.agrees_with(second) {
                continue;
            }

            let span = spans[position];
            let other = spans[other_position];
            let (first_spec, second_spec) =
                (&self.variables[span.index], &self.variables[other.index]);
            conflicts.push(ValueConflict {
                page,
                first: first_spec.name.clone(),
                second: second_spec.name.clone(),
                start: span.start.max(other.start),
                end: span.end().min(other.end()),
            });
        }

        conflicts
    }

    /// Copies each view's value on `page` from the variable that owns its bytes.
    ///
    /// Used for a page the codec cannot rebuild: without a decode the view has
    /// no chance to follow its owner and would keep its definition default. A
    /// view the file wrote while its owner stayed home keeps the file's value;
    /// when the file carries the owner, the owner decides and the view follows.
    ///
    /// # Errors
    ///
    /// Returns [`TuneError::LayoutMismatch`] when `tune` was built from another
    /// layout, and [`TuneError`] when a mapped value cannot be stored.
    pub fn derive_views(
        &self,
        page: IniPage,
        tune: &mut Tune,
        carried: &[String],
    ) -> Result<(), TuneError> {
        if !std::ptr::eq(tune.layout().as_ref(), self) {
            return Err(TuneError::LayoutMismatch);
        }
        let Some(page_layout) = self.page(page) else {
            return Ok(());
        };

        for index in &page_layout.variables {
            let Some(owner) = self.alias_owner_at(*index) else {
                continue;
            };
            let (Some(view), Some(owner_spec)) =
                (self.variables.get(*index), self.variables.get(owner))
            else {
                continue;
            };
            // A view mirrors the owner only when both store the same kind of
            // value; a different width or signedness has no cell-to-cell map.
            if view.data_type != owner_spec.data_type {
                continue;
            }
            let view_carried = carried
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&view.name));
            let owner_carried = carried
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&owner_spec.name));
            if view_carried && !owner_carried {
                continue;
            }

            let (Some(view_start), Some(owner_start)) = (view.address, owner_spec.address) else {
                continue;
            };
            let width = view.data_type.size();
            if width == 0 {
                continue;
            }
            // An unaligned start has no owner element to mirror.
            let Some(base) = view_start.checked_sub(owner_start) else {
                continue;
            };
            if base % width != 0 {
                continue;
            }
            let Some(first) = usize::try_from(base / width).ok() else {
                continue;
            };

            for element in 0..view.element_count() {
                let Some(owner_index) = first.checked_add(element) else {
                    continue;
                };
                if owner_index >= owner_spec.element_count() {
                    continue;
                }
                let Ok(raw) = tune.raw_at(&owner_spec.name, owner_index) else {
                    continue;
                };
                // A bit field reads its word's two's-complement pattern, not the
                // owner's signed value.
                let raw = match view.shape {
                    EntryShape::Bits { low, high, .. } => {
                        let Some(bits) = crate::wire::extract_bits(raw, low, high) else {
                            continue;
                        };

                        f64::from(bits)
                    }
                    _ => raw,
                };

                tune.set_image_raw(&view.name, element, raw)?;
            }
        }

        Ok(())
    }

    /// Whether a text field on `page` shares bytes with another variable.
    ///
    /// The page codec reads a text field as its whole length. A number that
    /// overlaps it would be read as part of the text, so such a page is left as
    /// the file wrote it instead of being rebuilt.
    pub fn page_has_text_overlap(&self, page: IniPage) -> bool {
        let Some(page_layout) = self.page(page) else {
            return false;
        };

        let spans: Vec<(Span, bool)> = page_layout
            .variables
            .iter()
            .filter_map(|index| {
                let spec = self.variables.get(*index)?;
                let span = span_of(*index, spec)?;

                Some((span, matches!(spec.shape, EntryShape::Text { .. })))
            })
            .collect();

        spans.iter().any(|(span, text)| {
            *text
                && spans
                    .iter()
                    .any(|(other, _)| span.index != other.index && span.intersects(*other))
        })
    }

    /// The names `page` patches when a file carried `applied`.
    ///
    /// A view is included only when the file did not carry its owner: the owner
    /// writes the bytes and the view follows the decoded page. Keeping this in
    /// one place means a load and an import cannot disagree.
    pub fn page_patch_names<'a>(&self, applied: &'a [String], page: IniPage) -> Vec<&'a str> {
        let applied_names: HashSet<&str> = applied.iter().map(String::as_str).collect();

        applied
            .iter()
            .map(String::as_str)
            .filter(|name| {
                self.variable(name)
                    .is_some_and(|spec| spec.ini_page() == Some(page))
            })
            .filter(|name| {
                self.alias_owner(name)
                    .is_none_or(|owner| !applied_names.contains(owner))
            })
            .collect()
    }

    /// Every problem found while building the layout.
    pub fn issues(&self) -> &[LayoutIssue] {
        &self.issues
    }

    /// Total number of stored cells across every variable.
    pub fn cell_count(&self) -> usize {
        self.variables.iter().map(VariableSpec::element_count).sum()
    }

    /// Number of calibration pages.
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }
}
