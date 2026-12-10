//! The data editor document: a table's rows a page at a time, with a WHERE filter and an ORDER BY
//! typed by the user, and the same editable grid as query results (it is editable whenever the
//! engine identifies the table, which a plain `SELECT *` of one table always lets it do).

use super::{Document, DocumentId, DocumentStatus};
use crate::commands::AppCommand;
use crate::i18n::{t, tf};
use crate::icons;
use crate::results::grid::{GridEvent, ResultGrid};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, AccentButton, IconButton};
use egui::{Id, Key, Margin, RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ExecutionRequest, MetadataNode,
    RowChangeResult, RowLimitPlacement, StatementInfo, StatementKind, StatementResult,
};
use gogosql_data::Session;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const PAGE_SIZE: usize = 200;

/// The placement a page is written with: one with an OFFSET form, `None` otherwise (ROWNUM
/// cannot page). The one owner of the rule, so the SQL ([`page_sql`]) and the rows read and
/// skipped ([`page_fetch`]) always agree.
pub fn paging(placement: Option<RowLimitPlacement>) -> Option<RowLimitPlacement> {
    placement.filter(|p| p.can_page())
}

/// The SELECT for one page. Paging is written per engine: `LIMIT/OFFSET`, `OFFSET … FETCH` (which
/// SQL Server only accepts after an ORDER BY, hence the neutral one when none was given).
pub fn page_sql(
    placement: Option<RowLimitPlacement>,
    terminator: &str,
    table: &str,
    filter: &str,
    order: &str,
    page: usize,
    page_size: usize,
) -> String {
    let mut sql = format!("SELECT *\nFROM {table}");
    let filter = filter.trim().trim_end_matches(';');
    if !filter.is_empty() {
        sql.push_str(&format!("\nWHERE {filter}"));
    }
    let order = order.trim().trim_end_matches(';');
    // One row more than a page tells whether another page exists.
    let fetch = page_size + 1;
    let offset = page * page_size;
    // A placement without an OFFSET form (ROWNUM) cannot page: read as without one.
    let Some(placement) = paging(placement) else {
        // No OFFSET form on this connection: no limit; the read is capped by max_rows and the
        // earlier pages are skipped by the caller (see `page_fetch`).
        if !order.is_empty() {
            sql.push_str(&format!("\nORDER BY {order}"));
        }
        sql.push_str(terminator);
        return sql;
    };
    match placement {
        RowLimitPlacement::TrailingLimit => {
            if !order.is_empty() {
                sql.push_str(&format!("\nORDER BY {order}"));
            }
            sql.push_str(&format!("\nLIMIT {fetch} OFFSET {offset}"));
        }
        RowLimitPlacement::TrailingFetchFirst
        | RowLimitPlacement::LeadingTop
        | RowLimitPlacement::WrappingRownum => {
            if !order.is_empty() {
                sql.push_str(&format!("\nORDER BY {order}"));
            } else if placement == RowLimitPlacement::LeadingTop {
                sql.push_str("\nORDER BY (SELECT NULL)");
            }
            sql.push_str(&format!(
                "\nOFFSET {offset} ROWS FETCH NEXT {fetch} ROWS ONLY"
            ));
        }
    }
    sql.push_str(terminator);
    sql
}

/// How many rows to read for a page, and how many of them to skip: with a SQL limit only the
/// page (plus one row telling whether another follows); without one, every row up to the end of
/// the page, the earlier pages' rows skipped.
pub fn page_fetch(
    placement: Option<RowLimitPlacement>,
    page: usize,
    page_size: usize,
) -> (usize, usize) {
    if paging(placement).is_some() {
        (page_size + 1, 0)
    } else {
        ((page + 1) * page_size + 1, page * page_size)
    }
}

/// The edits kept for rows of other pages as the writer takes them. `original_values` is the row
/// as it was read (kept with the edit), exactly as for an edit of the page shown, so the same
/// checks apply; edits saved before rows were kept (older snapshots) fall back to the key values
/// with the other cells NULL. Returns the changes and how many edits name a column the result no
/// longer has.
pub fn changes_from_pending(
    result: &gogosql_abstractions::ResultSet,
    edits: &super::snapshot::PendingEdits,
) -> (Vec<gogosql_abstractions::RowChange>, usize) {
    use gogosql_abstractions::{RowChange, RowChangeKind, Value};
    let column = |name: &str| result.columns.iter().position(|c| c.name == name);
    let mut missing = 0;
    let Some(keys) = edits
        .key_columns
        .iter()
        .map(|k| column(k))
        .collect::<Option<Vec<usize>>>()
    else {
        return (
            Vec::new(),
            edits.updates.len() + edits.deletes.len() + edits.inserts.len(),
        );
    };
    let saved_column = |name: &str| edits.columns.iter().position(|c| c == name);
    // Whether every column of the result has its original value kept: only then can the
    // concurrency check compare more than the key.
    let complete = |key: &[Value]| {
        edits.original(key).is_some()
            && result
                .columns
                .iter()
                .all(|c| saved_column(&c.name).is_some())
    };
    let row_of = |key: &[Value]| {
        let original = edits.original(key);
        let mut row: Vec<Value> = result
            .columns
            .iter()
            .map(|c| {
                original
                    .and_then(|o| saved_column(&c.name).and_then(|i| o.get(i)))
                    .cloned()
                    .unwrap_or(Value::Null)
            })
            .collect();
        for (k, v) in keys.iter().zip(key) {
            row[*k] = v.clone();
        }
        row
    };
    let mut cells = |named: &std::collections::BTreeMap<String, Value>| {
        let mut out = std::collections::BTreeMap::new();
        for (name, value) in named {
            match column(name) {
                Some(c) => {
                    out.insert(c, value.clone());
                }
                None => missing += 1,
            }
        }
        out
    };
    let mut out = Vec::new();
    for key in &edits.deletes {
        out.push(RowChange {
            kind: RowChangeKind::Delete,
            original_values: Some(row_of(key)),
            changed_values: Default::default(),
            original_is_complete: complete(key),
        });
    }
    for u in &edits.updates {
        let changed = cells(&u.cells);
        if !changed.is_empty() {
            out.push(RowChange {
                kind: RowChangeKind::Update,
                original_values: Some(row_of(&u.key)),
                changed_values: changed,
                original_is_complete: complete(&u.key),
            });
        }
    }
    for i in &edits.inserts {
        let changed = cells(i);
        if !changed.is_empty() {
            out.push(RowChange {
                kind: RowChangeKind::Insert,
                original_values: None,
                changed_values: changed,
                original_is_complete: false,
            });
        }
    }
    (out, missing)
}

/// How many edits wait for other pages.
fn other_pages_count(edits: Option<&super::snapshot::PendingEdits>) -> usize {
    edits.map_or(0, |e| {
        e.updates.len() + e.deletes.len() + e.inserts.iter().filter(|i| !i.is_empty()).count()
    })
}

/// A page being read: the task, where its results arrive, and when it started.
type PageLoad = (Pending<()>, Arc<Mutex<Vec<StatementResult>>>, Instant);

pub struct DataEditorDocument {
    id: DocumentId,
    session: Arc<Session>,
    node: MetadataNode,
    /// The table's qualified name, written once: the node does not change under the document.
    table: String,
    filter: String,
    order: String,
    page: usize,
    has_next: bool,
    grid: Option<ResultGrid>,
    loading: Option<PageLoad>,
    /// The page being loaded: `page` moves to it only once rows arrive.
    loading_page: usize,
    /// Rows of earlier pages to drop from the page being read (no SQL OFFSET on the engine).
    loading_skip: usize,
    error: Option<String>,
    apply: Option<(Pending<RowChangeResult>, usize)>,
    last_run: Option<(usize, Duration)>,
    started: bool,
    /// Edits saved by an earlier run not yet reapplied: each page read takes the ones whose rows it
    /// holds, the rest wait for their page.
    restore: Option<super::snapshot::PendingEdits>,
    /// The running apply also writes the edits kept for other pages.
    applying_other_pages: bool,
}

impl DataEditorDocument {
    pub fn new(id: DocumentId, session: Arc<Session>, node: MetadataNode) -> Self {
        Self {
            id,
            table: Self::table_of(&node, &session),
            session,
            node,
            filter: String::new(),
            order: String::new(),
            page: 0,
            has_next: false,
            grid: None,
            loading: None,
            loading_page: 0,
            loading_skip: 0,
            error: None,
            apply: None,
            last_run: None,
            started: false,
            restore: None,
            applying_other_pages: false,
        }
    }

    /// Edits from a snapshot, reapplied by row key when the rows arrive.
    pub fn with_pending(mut self, pending: Option<super::snapshot::PendingEdits>) -> Self {
        self.restore = pending.filter(|p| !p.is_empty());
        self
    }

    /// Starts with a filter and an order (work sessions restore them).
    pub fn with_filter(mut self, filter: String, order: String) -> Self {
        self.filter = filter;
        self.order = order;
        self
    }

    /// The table `node` names, qualified: the one place that names it, for reading, editing
    /// and exporting alike (kept in `table`).
    fn table_of(node: &MetadataNode, session: &Session) -> String {
        node.qualified_name.clone().unwrap_or_else(|| {
            let dialect = session.dialect();
            dialect.qualified_name(node.schema_name.as_deref(), &node.name)
        })
    }

    fn load(&mut self, state: &mut AppState) {
        self.load_page(state, self.page);
    }

    /// Why the page cannot be read again now: a read is running, or edits are being written
    /// (they would be kept for the page and written a second time by the next Apply).
    fn reload_blocked(&self) -> Option<&'static str> {
        if self.apply.is_some() {
            Some(t("DataEditor_Writing"))
        } else if self.loading.is_some() {
            Some(t("Metadata_Loading"))
        } else {
            None
        }
    }

    /// Whether the rows shown hold edits that cannot be kept while another read replaces them:
    /// without a row key, edits of existing rows could land on the wrong rows, so they must be
    /// applied first. Told to the user when so. The one owner of that rule, checked before any
    /// state changes for a read.
    fn edits_pin_page(&self, state: &AppState) -> bool {
        let pinned = self
            .grid
            .as_ref()
            .is_some_and(|g| g.pending_count() > 0 && g.export_pending().is_none());
        if pinned {
            state.notify_simple(
                gogosql_abstractions::NotificationSeverity::Warning,
                "Grid_DiscardTitle",
                Some("DataEditor_ApplyFirst"),
                &[],
            );
        }
        pinned
    }

    /// Moves the grid's column filter into the WHERE clause, for a read from the first page.
    /// Nothing changes when that read would be refused (see [`Self::edits_pin_page`]), so the
    /// toolbar never shows a WHERE that was not applied. Returns whether it moved.
    fn take_grid_filter(&mut self, state: &AppState) -> bool {
        if self.edits_pin_page(state) {
            return false;
        }
        let Some(g) = &mut self.grid else {
            return false;
        };
        let grid = g
            .tools
            .filter
            .where_sql(&g.result.columns, Some(self.session.dialect().as_ref()));
        self.filter = combine_filters(&self.filter, &grid);
        g.tools.filter.conditions.clear();
        true
    }

    fn load_page(&mut self, state: &mut AppState, page: usize) {
        if self.reload_blocked().is_some() || self.edits_pin_page(state) {
            return;
        }
        // Edits of this page are kept by row key (with the rows as read) while another page is
        // shown, and written together with that page's by one Apply; new rows move along with
        // the page shown.
        if let Some(grid) = &mut self.grid
            && (grid.pending_count() > 0 || grid.inserted_count() > 0)
            && let Some(current) = grid.export_pending()
        {
            self.restore = Some(match self.restore.take() {
                Some(r) => current.merged(&r),
                None => current,
            });
            grid.revert();
        }
        let dialect = self.session.dialect();
        let placement = dialect.page_row_limit();
        let sql = page_sql(
            placement,
            dialect.statement_terminator(),
            &self.table,
            &self.filter,
            &self.order,
            page,
            PAGE_SIZE,
        );
        let (max_rows, skip) = page_fetch(placement, page, PAGE_SIZE);
        self.loading_skip = skip;
        let statement = StatementInfo {
            index: 0,
            length: sql.len(),
            text: sql,
            start_offset: 0,
            start_line: 1,
            kind: StatementKind::Query,
        };
        let request = ExecutionRequest {
            repeats: Vec::new(),
            statements: vec![statement],
            options: crate::workbench::query::read_options(state, max_rows),
        };
        let collector: Arc<Mutex<Vec<StatementResult>>> = Arc::default();
        let sink = collector.clone();
        let session = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("DataEditor_Loading")
            .category(BackgroundTaskCategory::Query)
            .owner(self.session.id().to_string())
            .args(&[&self.node.name]);
        let pending = state.spawn(descriptor, move |ctx, cancel| {
            session.execute(&request, ctx, cancel, &mut |r| sink.lock().push(r))
        });
        self.loading = Some((pending, collector, Instant::now()));
        self.loading_page = page;
        self.error = None;
    }

    /// Writes the grid's pending edits (and those kept for other pages) in one transaction.
    /// The one place an apply starts: the grid's Apply button and the close question's Apply.
    fn start_apply(
        &mut self,
        state: &mut AppState,
        mut changes: Vec<gogosql_abstractions::RowChange>,
    ) {
        let Some(grid) = &mut self.grid else { return };
        if self.apply.is_some() {
            return;
        }
        grid.begin_apply();
        // One Apply writes every page's edits, in one transaction.
        if let Some(other) = &self.restore {
            let (more, missing) = changes_from_pending(&grid.result, other);
            if missing > 0 {
                state.notify_simple(
                    gogosql_abstractions::NotificationSeverity::Warning,
                    "DataEditor_RestoredEditsTitle",
                    Some("DataEditor_RestoredEditsMissing"),
                    &[missing.to_string()],
                );
            }
            changes.extend(more);
            self.applying_other_pages = true;
        }
        let count = changes.len();
        self.apply = Some((
            super::sql_editor::spawn_apply(
                state,
                self.session.clone(),
                grid.result.clone(),
                changes,
            ),
            count,
        ));
    }

    fn poll(&mut self, state: &mut AppState) {
        if let Some((pending, collector, started)) = &self.loading
            && let Some(outcome) = pending.poll()
        {
            let elapsed = started.elapsed();
            let results: Vec<StatementResult> = std::mem::take(&mut *collector.lock());
            self.loading = None;
            for result in results {
                match result {
                    StatementResult::ResultSet(mut set) => {
                        self.page = self.loading_page;
                        // The rows are moved out of the result, copied only if still shared.
                        let mut rows = Arc::try_unwrap(std::mem::take(&mut set.rows))
                            .map(|store| store.rows)
                            .unwrap_or_else(|shared| shared.rows.clone());
                        rows.drain(..self.loading_skip.min(rows.len()));
                        self.has_next = rows.len() > PAGE_SIZE;
                        rows.truncate(PAGE_SIZE);
                        self.last_run = Some((rows.len(), elapsed));
                        set.rows = Arc::new(gogosql_abstractions::RowStore {
                            rows,
                            is_truncated: false,
                            cursor: None,
                        });
                        match &mut self.grid {
                            Some(grid) => grid.set_result(set),
                            None => {
                                let mut grid =
                                    ResultGrid::new(Id::unique(("data_grid", self.id)), set);
                                grid.show_export = true;
                                grid.session_id = Some(self.session.id());
                                self.grid = Some(grid);
                            }
                        }
                    }
                    StatementResult::Error { error, .. } => {
                        self.error = Some(crate::results::cards::error_text(&error));
                    }
                    _ => {}
                }
            }
            if let Err(error) = outcome
                && !error.is_cancelled()
                && self.error.is_none()
            {
                self.error = Some(error.to_string());
            }
            if let Some(grid) = &mut self.grid
                && let Some(edits) = self.restore.take()
            {
                let (rest, missing) = grid.restore_pending(&edits);
                // Edits of rows on other pages wait until their page is read.
                self.restore = Some(rest).filter(|r| !r.is_empty());
                if missing > 0 {
                    state.notify_simple(
                        gogosql_abstractions::NotificationSeverity::Warning,
                        "DataEditor_RestoredEditsTitle",
                        Some("DataEditor_RestoredEditsMissing"),
                        &[missing.to_string()],
                    );
                }
            }
        }
        if let Some((pending, count)) = &self.apply
            && let Some(outcome) = pending.poll()
        {
            let count = *count;
            self.apply = None;
            if let Some(grid) = &mut self.grid {
                grid.end_apply(outcome.is_ok().then_some(count));
                match outcome {
                    Ok(_) => {
                        if std::mem::take(&mut self.applying_other_pages) {
                            self.restore = None;
                        }
                    }
                    Err(error) if !error.is_cancelled() => {
                        self.applying_other_pages = false;
                        state.report(&error, "Grid_ApplyFailed");
                    }
                    Err(_) => self.applying_other_pages = false,
                }
            }
        }
    }
}

impl Document for DataEditorDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn title(&self) -> String {
        self.node.name.clone()
    }

    fn hash_title(&self, h: &mut dyn std::hash::Hasher) {
        h.write(self.node.name.as_bytes());
    }

    fn icon(&self) -> &'static str {
        icons::DATA_EDITOR
    }

    fn has_unsaved_work(&self) -> bool {
        self.grid.as_ref().is_some_and(|g| g.pending_count() > 0)
            || other_pages_count(self.restore.as_ref()) > 0
    }

    /// Apply in the close question writes the pending edits.
    fn save_work(&mut self, state: &mut AppState) -> bool {
        let Some(grid) = &self.grid else { return false };
        let changes = grid.pending_changes();
        self.start_apply(state, changes);
        self.apply.is_some()
    }

    fn is_saving(&self) -> bool {
        self.apply.is_some()
    }

    fn poll_save(&mut self, state: &mut AppState) {
        self.poll(state);
    }

    fn save_label(&self) -> &'static str {
        "DataEditor_Apply"
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::DataEditor {
            connection_id: super::connection_id(&self.session),
            database: super::database_of(&self.session),
            node: self.node.clone(),
            filter: self.filter.clone(),
            order: self.order.clone(),
            // Still unrestored edits stay saved until the rows they belong to are read.
            pending: {
                let current = self.grid.as_ref().and_then(|g| g.export_pending());
                match (current, &self.restore) {
                    (Some(c), Some(r)) => Some(c.merged(r)),
                    (Some(c), None) => Some(c),
                    (None, r) => r.clone(),
                }
            },
        })
    }

    /// Pending edits travel in the snapshot and are restored with the tab.
    fn restores_unsaved_work(&self) -> bool {
        true
    }

    fn session(&self) -> Option<Arc<Session>> {
        Some(self.session.clone())
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if !std::mem::replace(&mut self.started, true) {
            self.load(state);
        }
        self.poll(state);
        if self.loading.is_some() || self.apply.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if !self.session.is_open() {
            widgets::placeholder(ui, t("StatusBar_NoConnection"));
            return;
        }

        let mut reload: Option<usize> = None;
        let blocked = self.reload_blocked();
        widgets::toolbar(ui, |ui| {
            ui.label(RichText::new(icons::TABLE).family(crate::theme::semibold_family()));
            ui.label(RichText::new(&self.table).family(crate::theme::semibold_family()));
            widgets::toolbar_separator(ui);
            ui.label(RichText::new("WHERE").monospace().color(p.syntax_keyword));
            let r = widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .hint_text(t("DataEditor_FilterHint"))
                        .code_editor()
                        .desired_width(260.0)
                        .margin(Margin::symmetric(6, 3)),
                ),
                t("DataEditor_FilterHint"),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                reload = Some(0);
            }
            ui.label(
                RichText::new("ORDER BY")
                    .monospace()
                    .color(p.syntax_keyword),
            );
            let r = widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.order)
                        .hint_text(t("DataEditor_OrderHint"))
                        .code_editor()
                        .desired_width(160.0)
                        .margin(Margin::symmetric(6, 3)),
                ),
                t("DataEditor_OrderHint"),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                reload = Some(0);
            }
            if ui
                .add(
                    AccentButton::new(t("DataEditor_Apply"))
                        .icon(icons::FILTER)
                        .enabled(blocked.is_none()),
                )
                .on_disabled_hover_text(blocked.unwrap_or_default())
                .clicked()
            {
                reload = Some(0);
            }
            if ui
                .add(
                    IconButton::new(icons::REFRESH, t("Metadata_Refresh"))
                        .enabled(blocked.is_none()),
                )
                .on_disabled_hover_text(blocked.unwrap_or_default())
                .clicked()
            {
                reload = Some(self.page);
            }
            widgets::toolbar_separator(ui);
            if ui
                .add(
                    IconButton::new(icons::FIRST_PAGE, t("DataEditor_FirstPage"))
                        .enabled(self.page > 0 && blocked.is_none()),
                )
                .on_disabled_hover_text(blocked.unwrap_or_default())
                .clicked()
            {
                reload = Some(0);
            }
            if ui
                .add(
                    IconButton::new(icons::CARET_LEFT, t("DataEditor_PreviousPage"))
                        .enabled(self.page > 0 && blocked.is_none()),
                )
                .on_disabled_hover_text(blocked.unwrap_or_default())
                .clicked()
            {
                reload = Some(self.page - 1);
            }
            ui.label(RichText::new(tf("DataEditor_Page", &[&(self.page + 1)])).size(12.0));
            if ui
                .add(
                    IconButton::new(icons::CARET_RIGHT, t("DataEditor_NextPage"))
                        .enabled(self.has_next && blocked.is_none()),
                )
                .on_disabled_hover_text(blocked.unwrap_or_default())
                .clicked()
            {
                reload = Some(self.page + 1);
            }
            widgets::toolbar_separator(ui);
            // The grid's column filter becomes the WHERE clause (read again on the server),
            // written only when the button is clicked.
            let filtered = self
                .grid
                .as_ref()
                .is_some_and(|g| g.tools.filter.is_active());
            if filtered
                && ui
                    .add(
                        IconButton::new(icons::FILTER, t("DataEditor_UseGridFilter"))
                            .enabled(blocked.is_none()),
                    )
                    .on_disabled_hover_text(blocked.unwrap_or_default())
                    .clicked()
                && self.take_grid_filter(state)
            {
                reload = Some(0);
            }
            if ui
                .add(IconButton::new(
                    icons::SQL_FILE,
                    t("DataEditor_OpenInEditor"),
                ))
                .clicked()
            {
                let dialect = self.session.dialect();
                let sql = page_sql(
                    dialect.page_row_limit(),
                    dialect.statement_terminator(),
                    &self.table,
                    &self.filter,
                    &self.order,
                    self.page,
                    PAGE_SIZE,
                );
                state.send(AppCommand::NewQuery(crate::commands::EditorRequest {
                    session: Some(self.session.clone()),
                    sql: Some(sql),
                    title: None,
                    run: false,
                    path: None,
                }));
            }
            if self.loading.is_some() {
                widgets::indeterminate_bar(ui, 60.0, 4.0);
            }
        });
        if let Some(page) = reload {
            self.load_page(state, page);
        }
        if let Some(error) = &self.error {
            egui::Frame::new()
                .fill(p.danger.gamma_multiply(0.12))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{}  {error}", icons::ERROR)).color(p.danger),
                        )
                        .wrap(),
                    );
                });
        }
        let Some(grid) = &mut self.grid else {
            if self.loading.is_some() {
                widgets::placeholder(ui, t("Metadata_Loading"));
            }
            return;
        };
        grid.other_pages_pending = other_pages_count(self.restore.as_ref());
        let events = grid.show(ui, state);
        if std::mem::take(&mut grid.reverted) {
            self.restore = None;
            grid.other_pages_pending = 0;
        }
        let mut reload_next = false;
        let mut apply = None;
        for event in events {
            match event {
                GridEvent::Preview(mut changes) => {
                    if let Some(other) = &self.restore {
                        changes.extend(changes_from_pending(&grid.result, other).0);
                    }
                    super::sql_editor::show_preview(state, &self.session, &grid.result, &changes)
                }
                GridEvent::Apply(changes) => apply = Some(changes),
                GridEvent::Export => {
                    let source = gogosql_abstractions::ExportSource::Table {
                        // The table the grid reads, named by the one place that names it.
                        qualified_name: self.table.clone(),
                        display_name: self.node.name.clone(),
                    };
                    state.send(AppCommand::ExportWizard {
                        session: Some(self.session.clone()),
                        sources: vec![source],
                    });
                }
                // Pages already bring more rows: "load more" is the next page.
                GridEvent::LoadMore(_) if self.has_next => reload_next = true,
                GridEvent::LoadMore(_) | GridEvent::SaveChart(_) => {}
                GridEvent::OpenSql(sql) => {
                    state.send(AppCommand::NewQuery(crate::commands::EditorRequest {
                        session: Some(self.session.clone()),
                        sql: Some(sql),
                        title: None,
                        run: false,
                        path: None,
                    }));
                }
            }
        }
        if let Some(changes) = apply {
            self.start_apply(state, changes);
        }
        if reload_next {
            self.load_page(state, self.page + 1);
        }
    }

    fn on_close(&mut self, _state: &mut AppState) {
        if let Some((pending, _, _)) = &self.loading {
            pending.cancel();
        }
    }

    fn status(&self) -> DocumentStatus {
        DocumentStatus {
            caret: None,
            last_run: self.last_run,
            pending_transaction: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Turning the page while edits are being written would keep them for the page and write
    /// them a second time with the next Apply: the page buttons wait for the write, saying
    /// why, and the page is not read again.
    #[test]
    fn the_page_does_not_change_while_edits_are_written() {
        use egui_kittest::kittest::{NodeT, Queryable};
        use gogosql_abstractions::{ConnectionDescriptor, MetadataNodeKind, ProviderId};
        struct Screen {
            app: AppState,
            doc: DataEditorDocument,
            ready: bool,
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
        let stores = crate::stores::Stores::open(&paths, gogosql_providers::registry());
        let app = AppState::new(egui::Context::default(), paths, stores);
        let descriptor = ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "pages".into(),
            provider_id: ProviderId::new("sqlite"),
            parameters: [(
                "DataSource".to_string(),
                dir.path().join("p.db").to_string_lossy().into(),
            )]
            .into_iter()
            .collect(),
            environment: Default::default(),
            is_read_only: false,
        };
        let session = app
            .connections
            .connect(&descriptor, &Default::default())
            .expect("sqlite opens");
        session
            .with_connection(|c| {
                c.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)", &[])?;
                c.execute(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 450) \
                     INSERT INTO t SELECT i, 'r' || i FROM n",
                    &[],
                )
            })
            .unwrap();
        let mut node = MetadataNode::new("t".to_string(), "t".to_string(), MetadataNodeKind::Table);
        node.qualified_name = Some("\"t\"".into());
        let doc = DataEditorDocument::new(1, session, node);
        let mut h = egui_kittest::Harness::builder()
            .with_size([1100.0, 700.0])
            .build_ui_state(
                |ui, s: &mut Screen| {
                    if !s.ready {
                        // The app's fonts take effect from the next frame.
                        ui.ctx().set_fonts(crate::fonts::definitions());
                        crate::theme::install(ui.ctx());
                        s.ready = true;
                        return;
                    }
                    s.doc.ui(ui, &mut s.app);
                    s.app.take_commands();
                },
                Screen {
                    app,
                    doc,
                    ready: false,
                },
            );
        // Generous bound: a loaded machine runs the read slowly; the loop ends as soon as done.
        for _ in 0..6000 {
            h.step();
            if h.state().doc.grid.is_some()
                && h.state().doc.loading.is_none()
                && h.query_by_label(t("DataEditor_NextPage")).is_some()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(h.state().doc.has_next, "the table has a second page");
        assert!(
            !h.get_by_label(t("DataEditor_NextPage"))
                .accesskit_node()
                .is_disabled(),
            "the page can change before an apply"
        );
        // An apply in flight, held until the test lets it finish.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        {
            let s = h.state_mut();
            let pending = s.app.spawn(
                gogosql_abstractions::BackgroundTaskDescriptor::new("Grid_ApplyTask"),
                move |_, _| {
                    let _ = wait.recv();
                    Ok(gogosql_abstractions::RowChangeResult {
                        affected_rows: 0,
                        statements: Vec::new(),
                    })
                },
            );
            if let Some(grid) = &mut s.doc.grid {
                grid.begin_apply();
            }
            s.doc.apply = Some((pending, 0));
        }
        h.run_steps(2);
        assert!(
            h.get_by_label(t("DataEditor_NextPage"))
                .accesskit_node()
                .is_disabled(),
            "the page waits for the write"
        );
        {
            let s = h.state_mut();
            s.doc.load_page(&mut s.app, 1);
            assert_eq!(s.doc.page, 0);
            assert!(s.doc.loading.is_none(), "nothing is read while writing");
        }
        release.send(()).unwrap();
        // Generous bound: a loaded machine runs the read slowly; the loop ends as soon as done.
        for _ in 0..6000 {
            h.step();
            if h.state().doc.apply.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(h.state().doc.apply.is_none(), "the apply ended");
        h.run_steps(2);
        assert!(
            !h.get_by_label(t("DataEditor_NextPage"))
                .accesskit_node()
                .is_disabled()
        );

        // An edit the engine cannot find by key pins the page: the grid filter is not moved
        // into the WHERE (it would show a WHERE never applied) and stays on the grid.
        {
            let s = h.state_mut();
            let grid = s.doc.grid.as_mut().unwrap();
            grid.result.identity.key_ordinals.clear();
            grid.set_value(0, 1, gogosql_abstractions::Value::Text("x".into()));
            grid.tools
                .filter
                .conditions
                .push(crate::results::column_filter::Condition {
                    column: 1,
                    operator: crate::results::column_filter::Operator::IsNotNull,
                    value: String::new(),
                    value2: String::new(),
                    enabled: true,
                });
            assert!(!s.doc.take_grid_filter(&s.app));
            assert!(s.doc.filter.is_empty(), "the WHERE is unchanged");
            assert_eq!(
                s.doc.grid.as_ref().unwrap().tools.filter.conditions.len(),
                1
            );
        }
    }

    #[test]
    fn edits_kept_for_other_pages_become_changes_found_by_key() {
        use crate::documents::snapshot::{PendingEdits, PendingUpdate};
        use gogosql_abstractions::*;
        let column = |ordinal, name: &str| ResultColumn {
            ordinal,
            name: name.into(),
            engine_type_name: "text".into(),
            kind: ValueKind::Text,
            hidden: false,
        };
        let result = ResultSet {
            statement: StatementInfo {
                index: 0,
                text: "select".into(),
                start_offset: 0,
                length: 6,
                start_line: 1,
                kind: StatementKind::Query,
            },
            elapsed: Duration::from_millis(1),
            result_set_index: 0,
            columns: vec![column(0, "id"), column(1, "name")],
            rows: Arc::new(RowStore::default()),
            identity: ResultIdentity {
                reason: ResultEditability::Editable,
                key_ordinals: vec![0],
                writable_ordinals: vec![0, 1],
                ..Default::default()
            },
        };
        let edits = PendingEdits {
            key_columns: vec!["id".into()],
            updates: vec![PendingUpdate {
                key: vec![Value::Int(7)],
                cells: [
                    ("name".to_string(), Value::Text("x".into())),
                    ("gone".into(), Value::Null),
                ]
                .into(),
            }],
            deletes: vec![vec![Value::Int(9)]],
            inserts: vec![],
            ..Default::default()
        };
        let (changes, missing) = changes_from_pending(&result, &edits);
        assert_eq!(missing, 1);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].kind, RowChangeKind::Delete);
        assert_eq!(
            changes[0].original_values,
            Some(vec![Value::Int(9), Value::Null])
        );
        assert_eq!(changes[1].kind, RowChangeKind::Update);
        assert_eq!(
            changes[1].changed_values.get(&1),
            Some(&Value::Text("x".into()))
        );
        assert_eq!(other_pages_count(Some(&edits)), 2);
        // Keys the result does not have: nothing can be found, everything is missing.
        let lost = PendingEdits {
            key_columns: vec!["nope".into()],
            ..edits
        };
        assert_eq!(changes_from_pending(&result, &lost), (vec![], 2));
    }

    #[test]
    fn off_page_edits_carry_the_rows_as_read() {
        use crate::documents::snapshot::{PendingEdits, PendingOriginal, PendingUpdate};
        use gogosql_abstractions::{
            ResultColumn, ResultEditability, ResultIdentity, ResultSet, RowStore, StatementInfo,
            Value, ValueKind,
        };
        let column = |i: usize, n: &str| ResultColumn {
            ordinal: i,
            name: n.into(),
            engine_type_name: "TEXT".into(),
            kind: ValueKind::Text,
            hidden: false,
        };
        // The result now lists the columns in another order than when the rows were read.
        let result = ResultSet {
            statement: StatementInfo {
                index: 0,
                text: String::new(),
                start_offset: 0,
                length: 0,
                start_line: 1,
                kind: StatementKind::Query,
            },
            elapsed: Duration::ZERO,
            result_set_index: 0,
            columns: vec![column(0, "name"), column(1, "id")],
            rows: Arc::new(RowStore::default()),
            identity: ResultIdentity {
                reason: ResultEditability::Editable,
                key_ordinals: vec![1],
                writable_ordinals: vec![0, 1],
                ..Default::default()
            },
        };
        let edits = PendingEdits {
            key_columns: vec!["id".into()],
            updates: vec![PendingUpdate {
                key: vec![Value::Int(7)],
                cells: [("name".to_string(), Value::Text("new".into()))].into(),
            }],
            deletes: vec![vec![Value::Int(9)]],
            inserts: vec![Default::default()],
            columns: vec!["id".into(), "name".into()],
            originals: vec![
                PendingOriginal {
                    key: vec![Value::Int(7)],
                    row: vec![Value::Int(7), Value::Text("old".into())],
                },
                PendingOriginal {
                    key: vec![Value::Int(9)],
                    row: vec![Value::Int(9), Value::Text("gone".into())],
                },
            ],
        };
        let (changes, missing) = changes_from_pending(&result, &edits);
        assert_eq!(missing, 0);
        // The empty new row is no change.
        assert_eq!(changes.len(), 2);
        assert_eq!(
            changes[0].original_values,
            Some(vec![Value::Text("gone".into()), Value::Int(9)])
        );
        assert_eq!(
            changes[1].original_values,
            Some(vec![Value::Text("old".into()), Value::Int(7)])
        );
        assert_eq!(other_pages_count(Some(&edits)), 2);
    }

    #[test]
    fn pages_are_written_per_engine() {
        assert_eq!(
            page_sql(
                Some(RowLimitPlacement::TrailingLimit),
                ";",
                "t",
                "a = 1",
                "",
                2,
                10
            ),
            "SELECT *\nFROM t\nWHERE a = 1\nLIMIT 11 OFFSET 20;"
        );
        assert_eq!(
            page_sql(Some(RowLimitPlacement::LeadingTop), ";", "t", "", "", 0, 10),
            "SELECT *\nFROM t\nORDER BY (SELECT NULL)\nOFFSET 0 ROWS FETCH NEXT 11 ROWS ONLY;"
        );
        assert_eq!(
            page_sql(
                Some(RowLimitPlacement::TrailingFetchFirst),
                "",
                "t",
                "",
                "id desc;",
                1,
                5
            ),
            "SELECT *\nFROM t\nORDER BY id desc\nOFFSET 5 ROWS FETCH NEXT 6 ROWS ONLY"
        );
    }

    #[test]
    fn pages_without_an_offset_form_read_up_to_the_page_and_skip() {
        assert_eq!(
            page_sql(None, "", "t", "", "id", 3, 10),
            "SELECT *\nFROM t\nORDER BY id"
        );
        assert_eq!(page_fetch(None, 3, 10), (41, 30));
        assert_eq!(
            page_fetch(Some(RowLimitPlacement::TrailingLimit), 3, 10),
            (11, 0)
        );
        // A placement that cannot page reads as without a limit, exactly as its SQL is written.
        assert_eq!(
            page_fetch(Some(RowLimitPlacement::WrappingRownum), 3, 10),
            (41, 30)
        );
        assert!(
            !page_sql(
                Some(RowLimitPlacement::WrappingRownum),
                "",
                "t",
                "",
                "",
                3,
                10
            )
            .contains("OFFSET")
        );
    }
}

/// The typed WHERE narrowed by the grid's filter: the grid filtered rows that already matched
/// the typed one, so both must hold. Each part closes its bracket on a line of its own, so a
/// trailing line comment in either (`a = 1 -- note`) ends with its line rather than swallowing
/// the rest of the condition.
fn combine_filters(typed: &str, grid: &str) -> String {
    match (typed.trim(), grid.trim()) {
        ("", g) => g.to_string(),
        (t, "") => t.to_string(),
        (t, g) => format!("({t}\n) AND ({g}\n)"),
    }
}

#[cfg(test)]
mod combine_filter_tests {
    use super::combine_filters;

    #[test]
    fn the_grid_filter_narrows_the_typed_where() {
        assert_eq!(
            combine_filters("country = 'IT'", "amount > 100"),
            "(country = 'IT'\n) AND (amount > 100\n)"
        );
        // A trailing line comment ends with its line: the bracket and the grid's condition
        // stay code.
        let combined = combine_filters("a = 1 -- note", "amount > 100");
        let code: Vec<&str> = combined
            .lines()
            .map(|l| l.split("--").next().unwrap_or(l))
            .collect();
        assert_eq!(code.concat(), "(a = 1 ) AND (amount > 100)");
        assert_eq!(combine_filters("  ", "amount > 100"), "amount > 100");
        assert_eq!(combine_filters("a = 1", ""), "a = 1");
    }
}
