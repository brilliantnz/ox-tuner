//! The table editor's retained state and core sync.

use super::*;

/// The table editor for the node selected in the navigation tree.
pub(crate) struct TableEditor {
    pub(super) table: Entity<Table>,
    /// The plot above the grid when the open table is a curve.
    pub(super) curve: Entity<Curve>,
    /// The menu label, shown until the snapshot arrives and if it never does.
    pub(super) label: SharedString,
    /// The table id the selection asked for.
    requested: Option<String>,
    /// Last save seen, so its echo refreshes the "changed" marks.
    last_save: Option<SaveReport>,
    /// The failure that stopped this table from appearing or saving.
    pub(super) failure: Option<Failure>,
    /// Snapshots by table id, so a table that was open once draws on the next
    /// click instead of waiting for the core to answer again.
    cache: HashMap<String, TableView>,
    /// The project the cache belongs to, so another folder starts clean.
    project_root: Option<PathBuf>,
    /// The definition revision the open grid was read under. A project switch
    /// or a reloaded definition invalidates the numbers on screen, not only
    /// the cache behind them.
    definition_revision: u64,
    /// The tune revision the cache was filled at. An edit or a save elsewhere
    /// can move a value another dialog shows, so the cache drops then too.
    cache_revision: u64,
    pub(super) flip_y: bool,
    /// Whether the dialog panel that embeds this grid is enabled by its gates.
    ///
    /// A disabled panel keeps its grid visible but refuses edits, the same way
    /// a disabled dialog row stays muted. Dialogs without an embed gate leave
    /// this true.
    embed_enabled: bool,
    _core: Subscription,
    _table: Subscription,
    _curve: Subscription,
    _settings: Subscription,
}

impl TableEditor {
    /// An editor with no table loaded yet.
    #[expect(
        clippy::used_underscore_binding,
        reason = "the underscore marks subscriptions kept only for their lifetime"
    )]
    pub(crate) fn new(cx: &mut Context<'_, Self>) -> Self {
        let table = cx.new(Table::new);
        let curve = cx.new(Curve::new);
        curve.update(cx, |curve, cx| curve.set_title_visible(false, cx));
        let _table = cx.subscribe(&table, |this, _, event, cx| this.on_table(event, cx));
        let _curve = cx.subscribe(&curve, |this, _, event, cx| this.on_curve(event, cx));
        let _core = cx.observe_global::<CoreService>(TableEditor::sync);
        // The Settings page edits a global, so a table that is already open
        // picks a new header preference up without being reopened.
        let _settings = cx.observe_global::<AppSettings>(TableEditor::sync_header_wash);
        let flip_y = cx
            .try_global::<AppState>()
            .is_some_and(|state| state.session_document().layout.table_low_at_top);
        let header_wash = AppSettings::table_header_wash_for_ranges(cx);
        let (project_root, definition_revision) = {
            let status = CoreService::status(cx);
            (
                status.project.as_ref().map(|project| project.root.clone()),
                status.definition_revision,
            )
        };

        let editor = Self {
            table,
            curve,
            label: SharedString::default(),
            requested: None,
            last_save: None,
            failure: None,
            cache: HashMap::new(),
            project_root,
            definition_revision,
            cache_revision: 0,
            flip_y,
            embed_enabled: true,
            _core,
            _table,
            _curve,
            _settings,
        };
        editor.table.update(cx, |table, cx| {
            table.set_flip_y(flip_y, cx);
            table.set_header_wash_for_ranges(header_wash, cx);
        });
        editor
    }

    /// Points the editor at a selected node.
    ///
    /// `target` is the definition object the node opens; `None` is a menu, a
    /// group or a kind with no editor yet.
    pub(crate) fn show(
        &mut self,
        label: SharedString,
        target: Option<&str>,
        cx: &mut Context<'_, Self>,
    ) {
        self.label = label;
        let Some(name) = target else {
            self.requested = None;
            self.failure = None;
            self.clear_curve(cx);
            cx.notify();
            return;
        };

        let already_shown = self.requested.as_deref() == Some(name)
            && self
                .table
                .read(cx)
                .model()
                .table()
                .is_some_and(|table| table.id == name);
        if already_shown {
            if let Some(table) = self.table.read(cx).model().table().cloned() {
                self.sync_curve(&table, cx);
            }
            cx.notify();
            return;
        }

        self.requested = Some(name.to_owned());
        self.failure = None;
        let existing = CoreService::status(cx)
            .table
            .as_ref()
            .filter(|table| table.id == name)
            .cloned();
        if let Some(table) = existing.or_else(|| self.cache.get(name).cloned()) {
            self.apply_table(table, cx);
        } else {
            // Do not show the previous table's values while the next snapshot
            // travels through the core; an empty grid plus "Loading" is honest.
            self.table.update(cx, Table::clear_table);
            self.clear_curve(cx);
            read_table(name, cx);
        }
        cx.notify();
    }

    /// Drops the grid a different project or definition invalidates.
    ///
    /// The tab keeps its target name: the definition may still declare it, in
    /// which case the next read draws the new tune's values. A target the new
    /// definition does not declare comes back as a failure, which is the honest
    /// answer for a document that no longer exists.
    fn reload(&mut self, cx: &mut Context<'_, Self>) {
        self.cache.clear();
        self.failure = None;
        self.table.update(cx, Table::clear_table);
        self.clear_curve(cx);

        let Some(name) = self.requested.clone() else {
            return;
        };

        read_table(&name, cx);
    }

    /// Follows core events: a new snapshot, a failure, or a save that makes the
    /// changed marks stale.
    fn sync(&mut self, cx: &mut Context<'_, Self>) {
        let mut snapshot = None;
        let mut failure = None;
        let mut edit_failed = false;
        let mut cleared = false;
        let mut saved = false;
        let mut reload = None;
        let mut table_matches = false;

        // A different project invalidates every snapshot: the values and the
        // changed marks belong to the folder that produced them. The grid on
        // screen is part of that snapshot, so it is cleared and read again
        // rather than left showing the previous tune. An edit or a save moves
        // the tune itself, so cached rows elsewhere are stale too.
        let (root, revision, definition_revision) = {
            let status = CoreService::status(cx);
            (
                status.project.as_ref().map(|project| project.root.clone()),
                status.tune_revision,
                status.definition_revision,
            )
        };

        if root != self.project_root || definition_revision != self.definition_revision {
            self.project_root = root;
            self.definition_revision = definition_revision;
            self.cache_revision = revision;
            self.reload(cx);
        } else if revision != self.cache_revision {
            self.cache_revision = revision;
            self.cache.clear();
        }

        {
            let status = CoreService::status(cx);
            if let Some(requested) = &self.requested {
                match status.table.as_ref().filter(|table| &table.id == requested) {
                    Some(table) => {
                        table_matches = true;
                        let seen = self.table.read(cx).model().table() == Some(table);
                        if !seen {
                            snapshot = Some(table.clone());
                        }
                    }
                    None => {
                        if status
                            .failure
                            .as_ref()
                            .is_some_and(|failure| failure.code == FailureCode::TableUnavailable)
                        {
                            cleared = true;
                        }
                    }
                }
            }
            if let Some(failure_now) = &status.failure
                && matches!(
                    failure_now.code,
                    FailureCode::TableUnavailable | FailureCode::TableEditRejected
                )
            {
                edit_failed = failure_now.code == FailureCode::TableEditRejected;
                failure = Some(failure_now.clone());
            }
            if status.last_save != self.last_save {
                self.last_save.clone_from(&status.last_save);
                if self.last_save.is_some() {
                    saved = true;
                    reload.clone_from(&self.requested);
                }
            }
        }

        if let Some(table) = snapshot {
            self.failure = None;
            self.cache.insert(table.id.clone(), table.clone());
            self.apply_table(table, cx);
        }
        if table_matches {
            // The next successful core state proves the previous table failure
            // stale, even when the snapshot is identical.
            self.failure = None;
        }
        if cleared {
            if let Some(name) = &self.requested {
                self.cache.remove(name);
            }
            self.table.update(cx, Table::clear_table);
            self.clear_curve(cx);
        }
        if failure.is_some() {
            self.failure = failure;
        }
        if edit_failed {
            self.table.update(cx, Table::reject_pending);
            self.curve.update(cx, Curve::reject_pending);
            self.sync_curve_from_model(cx);
        }
        if saved && let Some(name) = reload {
            read_table(&name, cx);
        }
        cx.notify();
    }

    fn on_table(&mut self, event: &TableEvent, cx: &mut Context<'_, Self>) {
        match event {
            TableEvent::EditRequested { name, edits } => {
                edit_table(name, edits.clone(), cx);
            }
            TableEvent::AxisEditRequested { table, axis, edits } => {
                // The table paints a bin edit before the core answers. Feed
                // the same pending values to the plot so the point and its
                // labels do not lag a frame behind the header.
                if matches!(axis, oxtuner_core::AxisKind::X) {
                    self.sync_curve_from_model(cx);
                }
                crate::core::edit_axis(table, *axis, edits.clone(), cx);
            }
            TableEvent::SelectionChanged => {
                if let Some(column) = self.curve_column(cx) {
                    self.curve.update(cx, |curve, cx| curve.select(column, cx));
                }
                cx.notify();
            }
        }
    }

    /// Follows the curve above the grid: writes its edits, mirrors its
    /// selection, and shows a dragged value in the paired row before the echo.
    fn on_curve(&mut self, event: &CurveEvent, cx: &mut Context<'_, Self>) {
        match event {
            CurveEvent::EditRequested { name, edits } => {
                // The preview event just before this one cleared the row;
                // put the committed value back until the core answers.
                if let Some(edit) = edits.first() {
                    self.preview_cell(edit.column, Some(edit.value), cx);
                }
                edit_table(name, edits.clone(), cx);
            }
            CurveEvent::PreviewChanged { index, value } => {
                self.preview_cell(*index, *value, cx);
            }
            CurveEvent::SelectionChanged { index } => {
                self.table.update(cx, |table, cx| {
                    table.select_cell(
                        CellPos {
                            row: 0,
                            column: *index,
                        },
                        cx,
                    );
                });
            }
        }
    }

    fn preview_cell(&self, column: usize, value: Option<f64>, cx: &mut Context<'_, Self>) {
        self.table.update(cx, |table, cx| {
            table.preview_cell(CellPos { row: 0, column }, value, cx);
        });
    }

    /// Whether the open snapshot is a curve.
    pub(super) fn is_curve(&self, cx: &Context<'_, Self>) -> bool {
        self.table
            .read(cx)
            .model()
            .table()
            .is_some_and(|table| table.curve.is_some())
    }

    /// The grid column the curve selection should mirror, when the open
    /// snapshot is a curve.
    fn curve_column(&self, cx: &Context<'_, Self>) -> Option<usize> {
        let model = self.table.read(cx).model();
        let table = model.table()?;

        table
            .curve
            .is_some()
            .then_some(model.selection().cursor.column)
    }

    /// Whether the embedding dialog panel's gates allow edits.
    ///
    /// The grid stays visible and readable when the panel is disabled; only the
    /// write path closes, and the toolbar shows its read-only banner.
    pub(crate) fn set_embed_enabled(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        if self.embed_enabled == enabled {
            return;
        }
        self.embed_enabled = enabled;

        let Some(name) = self.requested.clone() else {
            return;
        };

        let current_table = CoreService::status(cx)
            .table
            .clone()
            .filter(|table| table.id == name)
            .or_else(|| self.cache.get(&name).cloned());

        if let Some(table) = current_table {
            self.apply_table(table, cx);
        }
        cx.notify();
    }

    /// Sets the grid and the curve from one snapshot, so the two views cannot
    /// disagree about which curve is open.
    fn apply_table(&self, mut table: TableView, cx: &mut Context<'_, Self>) {
        if !self.embed_enabled {
            table.writable = false;
        }

        self.sync_curve(&table, cx);
        self.table.update(cx, |grid, cx| grid.set_table(table, cx));
    }

    /// Feeds the curve from the table model, including a pending bin edit.
    fn sync_curve_from_model(&self, cx: &mut Context<'_, Self>) {
        let model = self.table.read(cx).model();
        let Some(table) = model.table() else {
            return;
        };
        if table.curve.is_none() {
            return;
        }
        let x_values: Vec<f64> = (0..model.axis_len(oxtuner_core::AxisKind::X))
            .map(|index| model.axis_value(oxtuner_core::AxisKind::X, index))
            .collect();
        let Some(snapshot) =
            CurveSnapshot::from_table(table).map(|snapshot| snapshot.with_x_values(x_values))
        else {
            return;
        };

        self.curve
            .update(cx, |curve, cx| curve.set_snapshot(snapshot, cx));
    }

    /// Feeds one snapshot to the curve, or clears it when the open snapshot is
    /// an ordinary table.
    fn sync_curve(&self, table: &TableView, cx: &mut Context<'_, Self>) {
        let snapshot = table
            .curve
            .is_some()
            .then(|| CurveSnapshot::from_table(table))
            .flatten();

        self.curve.update(cx, |curve, cx| match snapshot {
            Some(snapshot) => curve.set_snapshot(snapshot, cx),
            None => curve.clear(cx),
        });
    }

    fn clear_curve(&self, cx: &mut Context<'_, Self>) {
        self.curve.update(cx, Curve::clear);
    }

    pub(super) fn toggle_flip_y(&mut self, cx: &mut Context<'_, Self>) {
        self.flip_y = !self.flip_y;
        self.table
            .update(cx, |grid, cx| grid.set_flip_y(self.flip_y, cx));
        AppState::update_global(cx, |data| {
            data.layout.table_low_at_top = self.flip_y;
        });
        schedule_save(cx);
        cx.notify();
    }

    /// Follows Settings › Editor: the header wash reaches an open table at once.
    fn sync_header_wash(&mut self, cx: &mut Context<'_, Self>) {
        let wash = AppSettings::table_header_wash_for_ranges(cx);

        self.table
            .update(cx, |table, cx| table.set_header_wash_for_ranges(wash, cx));
    }

    pub(super) fn retry(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(name) = self.requested.clone() {
            read_table(&name, cx);
            cx.notify();
        }
    }
}
