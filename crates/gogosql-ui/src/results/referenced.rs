//! The record a foreign key cell points at: the grid reads which of its columns are foreign keys of the table the
//! rows came from, and "Show the linked record" reads the row they point at in the background
//! and shows it in a small window beside the grid.
//!
//! The statement is a plain SELECT on the referenced key, written by the query writer with this
//! engine's literals; it only reads, so following a key never changes anything.

use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ExecutionOptions, ExecutionRequest,
    FilterOperator, ForeignKeyDefinition, MetadataNode, MetadataNodeKind, QueryFilter, QuerySource,
    QueryValueKind, ResultIdentity, SelectQuery, StatementInfo, StatementKind, StatementResult,
    TableDefinition, Value,
};
use gogosql_data::Session;
use gogosql_sql::Dialect;
use parking_lot::Mutex;
use std::sync::Arc;

/// A foreign key of the source table whose every column is in the result.
#[derive(Debug, Clone, PartialEq)]
pub struct GridReference {
    pub key: ForeignKeyDefinition,
    /// The result ordinal of each of the key's columns, in the key's order.
    pub ordinals: Vec<usize>,
}

/// The keys of `definition` the result can follow: only a key whose every column is in the
/// result, as the rest of it would have to be guessed.
pub fn references_in(
    definition: &TableDefinition,
    identity: &ResultIdentity,
    columns: usize,
) -> Vec<GridReference> {
    let ordinal_of = |column: &str| {
        (0..columns).find(|&o| {
            identity
                .base_column_name(o)
                .is_some_and(|n| n.eq_ignore_ascii_case(column))
        })
    };
    definition
        .foreign_keys
        .iter()
        .filter_map(|key| {
            if key.columns.is_empty() || key.columns.len() != key.referenced_columns.len() {
                return None;
            }
            let ordinals: Option<Vec<usize>> = key.columns.iter().map(|c| ordinal_of(c)).collect();
            ordinals.map(|ordinals| GridReference {
                key: key.clone(),
                ordinals,
            })
        })
        .collect()
}

/// The node `table_definition` reads the result's source table from.
pub fn source_node(identity: &ResultIdentity) -> Option<MetadataNode> {
    let name = identity.table_name.as_deref().filter(|n| !n.is_empty())?;
    let schema = identity.schema_name.clone();
    let mut node = MetadataNode::new(
        format!("result/{}/{name}", schema.as_deref().unwrap_or_default()),
        name,
        MetadataNodeKind::Table,
    );
    node.schema_name = schema;
    node.qualified_name = identity.qualified_name.clone();
    Some(node)
}

/// The SELECT reading the row `values` point at; `None` when a part of the key is NULL, as such
/// a key points at nothing.
pub fn lookup_sql(
    dialect: &dyn Dialect,
    key: &ForeignKeyDefinition,
    values: &[Value],
) -> Option<String> {
    if values.iter().any(Value::is_null) || values.len() != key.referenced_columns.len() {
        return None;
    }
    let query = SelectQuery {
        from: Some(QuerySource {
            name: key.referenced_table.clone(),
            schema_name: key.referenced_schema.clone().filter(|s| !s.is_empty()),
            alias: "r".into(),
        }),
        filters: key
            .referenced_columns
            .iter()
            .zip(values)
            .map(|(column, value)| QueryFilter {
                alias: "r".into(),
                column: column.clone(),
                operator: FilterOperator::Equals,
                // Written by the dialect, never typed by anyone: a literal, not user SQL.
                value: Some(dialect.format_literal(value)),
                value_kind: QueryValueKind::Expression,
                is_or: false,
            })
            .collect(),
        row_limit: Some(10),
        ..Default::default()
    };
    gogosql_sql::query_writer::try_write(dialect, &query).ok()
}

/// Where the background read leaves the statement's outcome.
type Collector = Arc<Mutex<Vec<StatementResult>>>;

/// One linked-record window.
pub struct ReferencedRecord {
    pub table: String,
    pub lookup: String,
    pub sql: String,
    pending: Option<(Pending<()>, Collector)>,
    /// The rows found: the columns' names, then each row's values.
    found: Option<(Vec<String>, Vec<Vec<Value>>)>,
    message: Option<String>,
}

impl ReferencedRecord {
    /// Starts reading the record `values` point at through `reference`.
    pub fn follow(
        state: &AppState,
        session: Arc<Session>,
        reference: &GridReference,
        values: Vec<Value>,
    ) -> Option<Self> {
        let dialect = session.dialect();
        let sql = lookup_sql(dialect.as_ref(), &reference.key, &values)?;
        let lookup = reference
            .key
            .referenced_columns
            .iter()
            .zip(&values)
            .map(|(c, v)| format!("{c} = {}", crate::results::copy::display(v)))
            .collect::<Vec<_>>()
            .join(", ");
        let statement = StatementInfo {
            index: 0,
            length: sql.len(),
            text: sql.clone(),
            start_offset: 0,
            start_line: 1,
            kind: StatementKind::Query,
        };
        let request = ExecutionRequest {
            repeats: Vec::new(),
            statements: vec![statement],
            options: ExecutionOptions {
                max_rows: 10,
                ..Default::default()
            },
        };
        let collector: Arc<Mutex<Vec<StatementResult>>> = Arc::default();
        let sink = collector.clone();
        let descriptor = BackgroundTaskDescriptor::new("Results_Referenced")
            .category(BackgroundTaskCategory::Query)
            .owner(session.id().to_string());
        let pending = state.spawn(descriptor, move |ctx, cancel| {
            session.execute(&request, ctx, cancel, &mut |r| sink.lock().push(r))
        });
        Some(Self {
            table: reference.key.referenced_table.clone(),
            lookup,
            sql,
            pending: Some((pending, collector)),
            found: None,
            message: None,
        })
    }

    fn poll(&mut self) {
        let Some((pending, collector)) = &self.pending else {
            return;
        };
        let Some(outcome) = pending.poll() else {
            return;
        };
        let results = std::mem::take(&mut *collector.lock());
        self.pending = None;
        if let Err(error) = outcome {
            if !error.is_cancelled() {
                self.message = Some(super::file_io::error_text(&error));
            }
            return;
        }
        match results.into_iter().next() {
            Some(StatementResult::ResultSet(set)) if !set.rows.rows.is_empty() => {
                self.found = Some((
                    set.columns.iter().map(|c| c.name.clone()).collect(),
                    set.rows.rows.clone(),
                ));
            }
            Some(StatementResult::Error { error, .. }) => {
                self.message = Some(crate::results::cards::error_text(&error))
            }
            _ => self.message = Some(tf("Results_ReferencedMissing", &[&self.table])),
        }
    }

    /// Draws the window; false once the user closed it.
    pub fn show(&mut self, ctx: &egui::Context, id: egui::Id) -> bool {
        self.poll();
        let mut open = true;
        egui::Window::new(format!("{}: {}", t("Results_Referenced"), self.table))
            .id(id)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(360.0)
            .show(ctx, |ui| self.contents(ui));
        if self.pending.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if !open && let Some((pending, _)) = self.pending.take() {
            pending.cancel();
        }
        open
    }

    fn contents(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        ui.label(RichText::new(&self.lookup).size(12.0).color(p.muted));
        ui.label(
            RichText::new(&self.sql)
                .monospace()
                .size(11.0)
                .color(p.muted),
        )
        .on_hover_text(&self.sql);
        ui.separator();
        if self.pending.is_some() {
            crate::widgets::indeterminate_bar(ui, 120.0, 4.0);
            return;
        }
        if let Some(message) = &self.message {
            ui.add(egui::Label::new(RichText::new(message).color(p.warning)).wrap());
            return;
        }
        let Some((names, rows)) = &self.found else {
            return;
        };
        egui::ScrollArea::vertical()
            .max_height(360.0)
            .show(ui, |ui| {
                for (index, row) in rows.iter().enumerate() {
                    if index > 0 {
                        ui.separator();
                    }
                    egui::Grid::new(("referenced_fields", index))
                        .num_columns(2)
                        .striped(true)
                        .spacing([12.0, 3.0])
                        .show(ui, |ui| {
                            for (name, value) in names.iter().zip(row) {
                                ui.label(
                                    RichText::new(name).family(crate::theme::semibold_family()),
                                );
                                if value.is_null() {
                                    ui.label(RichText::new("NULL").italics().color(p.null_text));
                                } else {
                                    ui.add(
                                        egui::Label::new(crate::results::copy::display(value))
                                            .wrap(),
                                    );
                                }
                                ui.end_row();
                            }
                        });
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{ColumnDefinition, ForeignKeyAction};

    fn key(columns: &[&str], referenced: &[&str]) -> ForeignKeyDefinition {
        ForeignKeyDefinition {
            name: "fk".into(),
            original_name: None,
            columns: columns.iter().map(|c| c.to_string()).collect(),
            referenced_schema: None,
            referenced_table: "customers".into(),
            referenced_columns: referenced.iter().map(|c| c.to_string()).collect(),
            on_delete: ForeignKeyAction::NoAction,
            on_update: ForeignKeyAction::NoAction,
        }
    }

    #[test]
    fn only_keys_wholly_in_the_result_are_followed() {
        let definition = TableDefinition {
            triggers: Vec::new(),
            dependents: Default::default(),
            name: "orders".into(),
            schema_name: None,
            columns: vec![
                ColumnDefinition::new("id", "int"),
                ColumnDefinition::new("customer_id", "int"),
            ],
            indexes: Vec::new(),
            constraints: Vec::new(),
            foreign_keys: vec![
                key(&["customer_id"], &["id"]),
                key(&["customer_id", "region"], &["id", "region"]),
            ],
        };
        let identity = ResultIdentity {
            base_column_names: vec![Some("id".into()), Some("CUSTOMER_ID".into())],
            ..Default::default()
        };
        let found = references_in(&definition, &identity, 2);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].ordinals, vec![1]);
    }

    #[test]
    fn the_lookup_is_a_select_on_the_referenced_key_and_null_points_nowhere() {
        let dialect = gogosql_providers::all()[0].dialect();
        let k = key(&["a", "b"], &["x", "y"]);
        let sql = lookup_sql(
            dialect.as_ref(),
            &k,
            &[Value::Int(5), Value::Text("o'k".into())],
        )
        .expect("sql");
        assert!(
            sql.contains("customers") && sql.contains("5") && sql.contains("'o''k'"),
            "{sql}"
        );
        assert!(lookup_sql(dialect.as_ref(), &k, &[Value::Int(5), Value::Null]).is_none());
    }
}
