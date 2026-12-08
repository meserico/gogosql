//! Statements, their outcomes, and grid edits.

use crate::{ErrorDetail, Value, ValueKind};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Options controlling one execution.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionOptions {
    pub max_rows: usize,
    /// Zero disables the timeout.
    pub command_timeout_seconds: u32,
    /// Stop at the first failing statement; otherwise record it and continue.
    pub stop_on_error: bool,
    /// In manual-commit mode, commit after every N statements that succeeded; zero
    /// leaves the transaction to the user.
    pub commit_every: usize,
    /// Keep a server-side cursor open over a result cut at `max_rows`, so "Load more" reads the
    /// next rows from it instead of running the statement again (where the engine has one).
    pub keep_cursor: bool,
    /// On the first failure, roll back whatever transaction the script left open (and let the
    /// connection put back a switch the script changed, SQLite's foreign keys): for scripts
    /// that must apply whole or not at all, such as a table rebuild. Implies stopping there.
    pub rollback_on_error: bool,
    /// The script brackets itself in a transaction of its own and ends it with COMMIT or
    /// ROLLBACK (a SQL Server Agent job change): with the user's transaction open it would end
    /// that one too, so it is refused first (see [`ExecutionOptions::needs_own_transaction`]).
    pub own_transaction: bool,
}

impl ExecutionOptions {
    /// Whether the script must not run inside the user's open transaction: it opens and ends a
    /// transaction of its own ([`Self::own_transaction`]), or rolls back whatever is open when it
    /// fails ([`Self::rollback_on_error`]). The one rule the session refuses such work by.
    pub fn needs_own_transaction(&self) -> bool {
        self.own_transaction || self.rollback_on_error
    }
}

impl Default for ExecutionOptions {
    fn default() -> Self {
        Self {
            max_rows: 10_000,
            command_timeout_seconds: 60,
            stop_on_error: true,
            commit_every: 0,
            keep_cursor: false,
            rollback_on_error: false,
            own_transaction: false,
        }
    }
}

/// The statements to run and how.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecutionRequest {
    pub statements: Vec<StatementInfo>,
    pub options: ExecutionOptions,
    /// Runs of consecutive statements executed more than once (SQLCMD `GO n`), in order and
    /// not overlapping. Empty: every statement runs once. The statements are never copied.
    pub repeats: Vec<StatementRepeat>,
}

/// `statements[first..first + count]` run `times` times in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementRepeat {
    pub first: usize,
    pub count: usize,
    pub times: usize,
}

/// One execution in a request's run order: the statement and, for a repeated run, which pass
/// (one-based) of how many.
#[derive(Debug, Clone, Copy)]
pub struct PlannedRun<'a> {
    pub statement: &'a StatementInfo,
    pub pass: usize,
    pub passes: usize,
}

impl ExecutionRequest {
    /// A request whose statements each run once.
    pub fn new(statements: Vec<StatementInfo>, options: ExecutionOptions) -> Self {
        Self {
            statements,
            options,
            repeats: Vec::new(),
        }
    }

    /// How many executions [`ExecutionRequest::runs`] yields, from the same clamped segments.
    pub fn run_count(&self) -> usize {
        self.segments()
            .iter()
            .map(|&(start, end, passes)| (end - start).saturating_mul(passes))
            .fold(0, usize::saturating_add)
    }

    /// The statements as `(start, end, passes)` ranges in run order: each repeat clamped to the
    /// statements and to the end of the one before it, the gaps run once.
    fn segments(&self) -> Vec<(usize, usize, usize)> {
        let mut segments = Vec::with_capacity(self.repeats.len() * 2 + 1);
        let mut at = 0;
        for r in &self.repeats {
            let first = r.first.clamp(at, self.statements.len());
            let end = first.saturating_add(r.count).min(self.statements.len());
            if first > at {
                segments.push((at, first, 1));
            }
            if end > first {
                segments.push((first, end, r.times.max(1)));
            }
            at = end.max(at);
        }
        if at < self.statements.len() {
            segments.push((at, self.statements.len(), 1));
        }
        segments
    }

    /// **Iterator** (GoF): the executions in order, repeated runs expanded lazily.
    pub fn runs(&self) -> impl Iterator<Item = PlannedRun<'_>> + '_ {
        let segments = self.segments();
        segments.into_iter().flat_map(move |(start, end, passes)| {
            (1..=passes).flat_map(move |pass| {
                self.statements[start..end]
                    .iter()
                    .map(move |statement| PlannedRun {
                        statement,
                        pass,
                        passes,
                    })
            })
        })
    }
}

/// What a statement does, decided from its words, never from what the driver returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StatementKind {
    #[default]
    Other,
    Query,
    DataModification,
    SchemaChange,
    TransactionControl,
}

/// One statement extracted from an editor buffer, with offsets back into the original text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementInfo {
    pub index: usize,
    /// The statement text, trimmed, without its terminator.
    pub text: String,
    /// Byte offset of the trimmed statement in the original buffer.
    pub start_offset: usize,
    pub length: usize,
    /// One-based line the statement starts on.
    pub start_line: usize,
    pub kind: StatementKind,
}

/// One column of a result set.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultColumn {
    pub ordinal: usize,
    pub name: String,
    pub engine_type_name: String,
    pub kind: ValueKind,
    /// An internal column the driver added to find rows again (Oracle's ROWID on a table without
    /// a primary key). It stays in the rows so the editor can use it as the key, but nothing
    /// shows, copies, exports, charts or compares it.
    pub hidden: bool,
}

/// Fetched rows. Small results stay in memory; the type exists so a spill-to-disk store can
/// replace it without the grid noticing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RowStore {
    pub rows: Vec<Vec<Value>>,
    /// The engine had more rows than were fetched.
    pub is_truncated: bool,
    /// The session's open server-side cursor holding the rest of the rows, when one was kept
    /// (`Session::fetch_cursor`).
    pub cursor: Option<u64>,
}

/// Why a result set cannot be edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ResultEditability {
    Editable,
    #[default]
    UnknownSource,
    MultipleTables,
    NoKey,
    Computed,
    ReadOnlyConnection,
}

impl ResultEditability {
    /// Localization key `Grid_NotEditable_<Reason>`.
    pub fn reason_key(self) -> &'static str {
        match self {
            Self::Editable => "Grid_NotEditable_Editable",
            Self::UnknownSource => "Grid_NotEditable_UnknownSource",
            Self::MultipleTables => "Grid_NotEditable_MultipleTables",
            Self::NoKey => "Grid_NotEditable_NoKey",
            Self::Computed => "Grid_NotEditable_Computed",
            Self::ReadOnlyConnection => "Grid_NotEditable_ReadOnlyConnection",
        }
    }
}

/// What the engine said about where a result's rows came from. Only the engine is trusted:
/// guessing the table from the statement text is how an editor changes rows nobody selected.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResultIdentity {
    pub reason: ResultEditability,
    /// Quoted, qualified table.
    pub qualified_name: Option<String>,
    /// The catalogue (database) the engine named for the table, when it named one: the table is
    /// written back under it, never under a same-named table of the current database.
    pub catalog_name: Option<String>,
    pub schema_name: Option<String>,
    pub table_name: Option<String>,
    pub key_ordinals: Vec<usize>,
    pub writable_ordinals: Vec<usize>,
    /// The table's own column name per result ordinal (not the alias the result shows).
    pub base_column_names: Vec<Option<String>>,
    /// Where each result column came from, as the engine said (also for a joined result, which
    /// is not editable as a whole but can be edited one table at a time when that table's key
    /// is in it).
    pub origins: Vec<Option<ColumnSource>>,
}

/// The table column a result column came from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColumnSource {
    pub catalog: Option<String>,
    pub schema: Option<String>,
    pub table: String,
    pub column: String,
    pub is_key: bool,
    /// The engine would let it be written (not an expression, not read-only).
    pub writable: bool,
}

/// One source table of a result: catalogue, schema and name as the engine reported them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash)]
pub struct SourceTable {
    pub catalog: Option<String>,
    pub schema: Option<String>,
    pub table: String,
}

impl SourceTable {
    /// The key a remembered virtual key is stored under (`catalog.schema.table`, lower case;
    /// `schema.table` when there is no catalogue, as keys were stored before).
    pub fn key(&self) -> String {
        let base = format!(
            "{}.{}",
            self.schema.as_deref().unwrap_or_default(),
            self.table
        );
        match &self.catalog {
            Some(c) => format!("{c}.{base}"),
            None => base,
        }
        .to_lowercase()
    }

    /// `catalog.schema.table`, unquoted, for display.
    pub fn display_name(&self) -> String {
        [
            self.catalog.as_deref(),
            self.schema.as_deref(),
            Some(self.table.as_str()),
        ]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(".")
    }
}

impl ColumnSource {
    pub fn source_table(&self) -> SourceTable {
        SourceTable {
            catalog: self.catalog.clone(),
            schema: self.schema.clone(),
            table: self.table.clone(),
        }
    }
    pub fn belongs_to(&self, table: &SourceTable) -> bool {
        self.catalog == table.catalog && self.schema == table.schema && self.table == table.table
    }
}

impl ResultIdentity {
    /// The single table an editable (or keyless) result comes from.
    pub fn source_table(&self) -> Option<SourceTable> {
        self.table_name.as_ref().map(|t| SourceTable {
            catalog: self.catalog_name.clone(),
            schema: self.schema_name.clone(),
            table: t.clone(),
        })
    }
    pub fn not_editable(reason: ResultEditability) -> Self {
        Self {
            reason,
            ..Default::default()
        }
    }
    pub fn is_editable(&self) -> bool {
        self.reason == ResultEditability::Editable
    }
    pub fn base_column_name(&self, ordinal: usize) -> Option<&str> {
        self.base_column_names
            .get(ordinal)
            .and_then(|n| n.as_deref())
    }
}

/// A row-returning statement's outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultSet {
    pub statement: StatementInfo,
    pub elapsed: std::time::Duration,
    pub result_set_index: usize,
    pub columns: Vec<ResultColumn>,
    pub rows: Arc<RowStore>,
    pub identity: ResultIdentity,
}

impl ResultSet {
    /// Whether any column is internal ([`ResultColumn::hidden`]).
    pub fn has_hidden_columns(&self) -> bool {
        self.columns.iter().any(|c| c.hidden)
    }

    /// The ordinals of the columns a user sees, in result order.
    pub fn shown_ordinals(&self) -> Vec<usize> {
        shown_ordinals(&self.columns)
    }

    /// The result as a user sees it: internal columns dropped from the columns and every row,
    /// the rest renumbered. A result without internal columns is borrowed as it is. The copy is
    /// for reading (compare, charts, plugins); its identity no longer matches, so it is not
    /// editable.
    pub fn without_hidden(&self) -> std::borrow::Cow<'_, ResultSet> {
        if !self.has_hidden_columns() {
            return std::borrow::Cow::Borrowed(self);
        }
        let (columns, rows) = project_shown(&self.columns, &self.rows.rows);
        std::borrow::Cow::Owned(ResultSet {
            statement: self.statement.clone(),
            elapsed: self.elapsed,
            result_set_index: self.result_set_index,
            columns,
            rows: Arc::new(RowStore {
                rows,
                is_truncated: self.rows.is_truncated,
                cursor: None,
            }),
            identity: ResultIdentity::not_editable(ResultEditability::UnknownSource),
        })
    }
}

/// The ordinals of the columns that are not internal ([`ResultColumn::hidden`]).
pub fn shown_ordinals(columns: &[ResultColumn]) -> Vec<usize> {
    columns
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.hidden)
        .map(|(i, _)| i)
        .collect()
}

/// Columns and rows with the internal columns dropped and the rest renumbered.
pub fn project_shown(
    columns: &[ResultColumn],
    rows: &[Vec<Value>],
) -> (Vec<ResultColumn>, Vec<Vec<Value>>) {
    let shown = shown_ordinals(columns);
    let columns = shown
        .iter()
        .enumerate()
        .map(|(i, &c)| ResultColumn {
            ordinal: i,
            ..columns[c].clone()
        })
        .collect();
    let rows = rows
        .iter()
        .map(|r| {
            shown
                .iter()
                .map(|&c| r.get(c).cloned().unwrap_or(Value::Null))
                .collect()
        })
        .collect();
    (columns, rows)
}

/// One statement's outcome; the closed set lets the UI pick a presentation per outcome.
#[derive(Debug, Clone, PartialEq)]
pub enum StatementResult {
    /// Rendered as a grid.
    ResultSet(ResultSet),
    /// Rendered as an "N rows affected" card.
    AffectedRows {
        statement: StatementInfo,
        elapsed: std::time::Duration,
        affected_rows: i64,
    },
    /// Rendered as a success card.
    SchemaChange {
        statement: StatementInfo,
        elapsed: std::time::Duration,
    },
    /// Informational messages the engine emitted.
    Messages {
        statement: StatementInfo,
        elapsed: std::time::Duration,
        messages: Vec<String>,
    },
    /// Rendered as an error card linked back to the editor.
    Error {
        statement: StatementInfo,
        elapsed: std::time::Duration,
        error: ErrorDetail,
    },
}

impl StatementResult {
    pub fn statement(&self) -> &StatementInfo {
        match self {
            Self::ResultSet(r) => &r.statement,
            Self::AffectedRows { statement, .. }
            | Self::SchemaChange { statement, .. }
            | Self::Messages { statement, .. }
            | Self::Error { statement, .. } => statement,
        }
    }
    pub fn elapsed(&self) -> std::time::Duration {
        match self {
            Self::ResultSet(r) => r.elapsed,
            Self::AffectedRows { elapsed, .. }
            | Self::SchemaChange { elapsed, .. }
            | Self::Messages { elapsed, .. }
            | Self::Error { elapsed, .. } => *elapsed,
        }
    }
    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error { .. })
    }
}

/// What a pending grid change does to a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowChangeKind {
    Update,
    Insert,
    Delete,
}

/// One pending change.
#[derive(Debug, Clone, PartialEq)]
pub struct RowChange {
    pub kind: RowChangeKind,
    /// The row as read, used to find it again; `None` for an insert.
    pub original_values: Option<Vec<Value>>,
    /// New value per changed column ordinal.
    pub changed_values: BTreeMap<usize, Value>,
    /// `original_values` is the whole row as it was read, not only its key: with concurrent
    /// change detection on, every comparable column is checked against it. `false` (a row
    /// restored from a saved session without its original values) checks the key alone.
    pub original_is_complete: bool,
}

/// What applying a set of changes produced.
#[derive(Debug, Clone, PartialEq)]
pub struct RowChangeResult {
    pub affected_rows: u64,
    pub statements: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(ordinal: usize, name: &str, hidden: bool) -> ResultColumn {
        ResultColumn {
            ordinal,
            name: name.into(),
            engine_type_name: "x".into(),
            kind: ValueKind::Text,
            hidden,
        }
    }

    /// Overlapping and out-of-range repeats are clamped the same way for the count as for the
    /// runs, so the progress total matches what runs.
    #[test]
    fn run_count_matches_runs_for_malformed_repeats() {
        let statements = (0..4)
            .map(|index| StatementInfo {
                index,
                text: format!("s{index}"),
                start_offset: 0,
                length: 2,
                start_line: 1,
                kind: StatementKind::Other,
            })
            .collect();
        let mut request = ExecutionRequest::new(statements, ExecutionOptions::default());
        request.repeats = vec![
            StatementRepeat {
                first: 1,
                count: 2,
                times: 3,
            },
            StatementRepeat {
                first: 2,
                count: 5,
                times: 2,
            },
            StatementRepeat {
                first: 9,
                count: 1,
                times: 4,
            },
        ];
        assert_eq!(request.run_count(), request.runs().count());
        assert_eq!(request.run_count(), 1 + 2 * 3 + 2);
    }

    #[test]
    fn hidden_columns_are_projected_out() {
        let columns = vec![
            column(0, "A", false),
            column(1, "ROWID", true),
            column(2, "B", false),
        ];
        let rows = vec![vec![Value::Int(1), Value::Text("r".into()), Value::Int(2)]];
        assert_eq!(shown_ordinals(&columns), [0, 2]);
        let (c, r) = project_shown(&columns, &rows);
        assert_eq!(
            c.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["A", "B"]
        );
        assert_eq!(c[1].ordinal, 1);
        assert_eq!(r, vec![vec![Value::Int(1), Value::Int(2)]]);
    }

    #[test]
    fn a_result_without_hidden_columns_is_borrowed() {
        let set = ResultSet {
            statement: StatementInfo {
                index: 0,
                text: String::new(),
                start_offset: 0,
                length: 0,
                start_line: 1,
                kind: StatementKind::Query,
            },
            elapsed: std::time::Duration::ZERO,
            result_set_index: 0,
            columns: vec![column(0, "A", false)],
            rows: Arc::new(RowStore::default()),
            identity: ResultIdentity::default(),
        };
        assert!(matches!(
            set.without_hidden(),
            std::borrow::Cow::Borrowed(_)
        ));
    }
}
