//! The table designer: the
//! columns of a table with their types, nullability, primary key (and its order), numbering,
//! computed expressions, defaults and comments; its indexes, foreign keys, CHECK and UNIQUE
//! constraints, comment and options. The script is the engine's own, from `dialect.ddl()`: a
//! CREATE TABLE for a new table, the ALTERs for an existing one, with what the engine cannot
//! express listed beside it. Apply runs it through the Apply dialog; Script puts it in a SQL
//! editor. The screen itself is in [`view`].
//!
//! Renaming or removing a column follows through to the indexes, the foreign keys and the key
//! order, so none is left naming a column that no longer exists. An item the table has is not
//! removed at once: it is marked ([`ColumnRow::deleted`]) and left out of the script, so the
//! removal can be undone until the changes are applied.

mod view;

pub use view::{DesignerContext, DesignerView, Outcome, ReferencedTable};

use super::{Document, DocumentId};
use crate::admin::apply_sql::{ApplySql, RunSignal, RunState};
use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};

use crate::widgets;
use egui::Ui;
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ColumnDefinition, ForeignKeyAction,
    ForeignKeyDeferral, ForeignKeyDefinition, ForeignKeyMatch, IndexColumn, IndexDefinition,
    IndexKind, InferredColumnType, MetadataNode, TableDefinition, TableStorage,
};
use gogosql_data::Session;
use gogosql_sql::identifiers::IdentifierRules;
use gogosql_sql::{DdlGenerator, Dialect};
use std::sync::Arc;
use std::time::Duration;

/// A column row's identity in the design, fixed for the row's life. The key, the indexes and
/// the foreign keys refer to columns by it, so renaming or moving a column never changes what
/// they hold or in which order.
pub type ColumnId = u32;

/// A column named by a key, an index or a foreign key of the design.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnRef {
    /// A column row of the design.
    Column(ColumnId),
    /// A name that is no column of the design (an index expression read from the catalogue, or
    /// nothing chosen yet), kept as written.
    Other(String),
}

/// One column row of the design.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnRow {
    /// The row's identity (see [`ColumnId`]); given by [`TableDesign`] when the row is added.
    pub id: ColumnId,
    /// The column as it was read (or a fresh one); what the designer does not edit comes from it.
    pub original: ColumnDefinition,
    pub name: String,
    pub type_name: String,
    pub is_nullable: bool,
    pub is_primary_key: bool,
    pub is_auto_increment: bool,
    pub default_expression: String,
    pub computed_expression: String,
    pub is_computed_stored: bool,
    pub comment: String,
    /// The column's own collation, as typed (empty: the table's or database's default).
    pub collation: String,
    /// The first value and the step of the numbering, as typed (empty: the engine's default).
    pub identity_seed: String,
    pub identity_step: String,
    /// Marked for dropping: kept, struck through, until the changes are applied or it is undone.
    pub deleted: bool,
}

impl ColumnRow {
    pub fn from_definition(definition: ColumnDefinition) -> Self {
        // MySQL reports the numbering as an attribute of the column rather than as an identity.
        let auto = definition.identity.is_some()
            || definition
                .engine_attributes
                .as_deref()
                .is_some_and(|a| a.to_lowercase().contains("auto_increment"));
        Self {
            id: 0,
            name: definition.name.clone(),
            type_name: definition.type_name.clone(),
            is_nullable: definition.is_nullable,
            is_primary_key: definition.is_primary_key,
            is_auto_increment: auto,
            default_expression: definition.default_expression.clone().unwrap_or_default(),
            computed_expression: definition.computed_expression.clone().unwrap_or_default(),
            is_computed_stored: definition.is_computed_stored,
            comment: definition.comment.clone().unwrap_or_default(),
            collation: definition.collation.clone().unwrap_or_default(),
            identity_seed: number_text(definition.identity.as_ref().and_then(|i| i.seed)),
            identity_step: number_text(definition.identity.as_ref().and_then(|i| i.increment)),
            deleted: false,
            original: definition,
        }
    }

    pub fn to_definition(&self, key_ordinal: Option<u32>) -> ColumnDefinition {
        let trimmed = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_string());
        ColumnDefinition {
            name: self.name.trim().to_string(),
            original_name: self.original.original_name.clone(),
            type_name: self.type_name.trim().to_string(),
            // A key column cannot hold a null whatever the checkbox says, so the design is
            // corrected here rather than letting the engine reject it later.
            is_nullable: self.is_nullable && !self.is_primary_key,
            is_primary_key: self.is_primary_key,
            key_ordinal: if self.is_primary_key {
                key_ordinal
            } else {
                None
            },
            default_expression: trimmed(&self.default_expression),
            comment: trimmed(&self.comment),
            // MySQL says auto_increment here as well; stated twice it would be written twice.
            engine_attributes: strip_auto_increment(self.original.engine_attributes.as_deref()),
            // A column numbered by the engine keeps how it was numbered: the start and the step
            // are the table's, not this designer's to invent.
            identity: self.is_auto_increment.then(|| {
                let mut identity = self.original.identity.clone().unwrap_or_default();
                identity.seed = self.identity_seed.trim().parse().ok();
                identity.increment = self.identity_step.trim().parse().ok();
                identity
            }),
            computed_expression: trimmed(&self.computed_expression),
            is_computed_stored: self.is_computed_stored
                && !self.computed_expression.trim().is_empty(),
            collation: trimmed(&self.collation),
        }
    }

    /// Why the engine will not number this column, as a sentence.
    pub fn auto_increment_problem(&self, ddl: &dyn DdlGenerator) -> Option<String> {
        if !self.is_auto_increment {
            return None;
        }
        if !ddl.supports_auto_increment() {
            return Some(t("Designer_AutoIncrementUnsupported").to_string());
        }
        if ddl.auto_increment_needs_primary_key() && !self.is_primary_key {
            return Some(t("Designer_AutoIncrementNeedsKey").to_string());
        }
        match ddl.auto_increment_type_name() {
            Some(required) if !self.type_name.trim().eq_ignore_ascii_case(required) => {
                Some(tf("Designer_AutoIncrementNeedsType", &[&required]))
            }
            _ => None,
        }
    }
}

/// A number of the identity as the form shows it ("" for none).
fn number_text(value: Option<i128>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

fn strip_auto_increment(attributes: Option<&str>) -> Option<String> {
    let attributes = attributes?;
    if attributes.trim().is_empty() {
        return Some(attributes.to_string());
    }
    // ASCII-only folding keeps byte positions the same as in the original text.
    let lower = attributes.to_ascii_lowercase();
    let left = match lower.find("auto_increment") {
        Some(at) => format!(
            "{}{}",
            &attributes[..at],
            &attributes[at + "auto_increment".len()..]
        ),
        None => attributes.to_string(),
    };
    let left = left.trim().to_string();
    (!left.is_empty()).then_some(left)
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexRow {
    /// The schema owning the index where it is not the table's (Oracle), kept as read.
    pub owner: Option<String>,
    pub name: String,
    pub original_name: Option<String>,
    pub is_unique: bool,
    /// The index's parts in order.
    pub columns: Vec<IndexPart>,
    /// Columns stored beside the key (`INCLUDE`), kept as read so saving the design never
    /// recreates the index without them.
    pub included_columns: Vec<String>,
    /// FULLTEXT or SPATIAL (MySQL), kept as read and shown beside the name.
    pub kind: IndexKind,
    /// The parser of a full-text index, kept as read.
    pub parser: Option<String>,
    /// Why the index cannot be written back (a part the driver does not describe): it is shown
    /// read-only with this reason and left as it is.
    pub read_only_reason: Option<String>,
    /// Marked for dropping (see [`ColumnRow::deleted`]).
    pub deleted: bool,
}

/// One part of an index row: a column (or an expression kept as read) and how it is keyed.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexPart {
    pub column: ColumnRef,
    pub descending: bool,
    /// The leading characters the key holds (MySQL `name(10)`), kept as read.
    pub prefix_length: Option<u32>,
    /// An expression part's text, kept as read; shown instead of a column choice.
    pub expression: Option<String>,
}

impl IndexPart {
    fn column(column: ColumnRef) -> Self {
        Self {
            column,
            descending: false,
            prefix_length: None,
            expression: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ForeignKeyRow {
    pub name: String,
    pub original_name: Option<String>,
    pub referenced_schema: String,
    pub referenced_table: String,
    pub on_delete: ForeignKeyAction,
    pub on_update: ForeignKeyAction,
    pub deferral: ForeignKeyDeferral,
    pub match_kind: ForeignKeyMatch,
    /// (column of this table, referenced column)
    pub pairs: Vec<(ColumnRef, String)>,
    /// Marked for dropping (see [`ColumnRow::deleted`]).
    pub deleted: bool,
}

/// A CHECK or UNIQUE constraint of the design: read from the table (it remembers its name
/// there) or added. A row removed from the list is a constraint dropped.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConstraintRow {
    pub name: String,
    pub original_name: Option<String>,
    pub is_unique: bool,
    /// The CHECK expression, or the UNIQUE columns separated by commas.
    pub body: String,
    /// Marked for dropping (see [`ColumnRow::deleted`]).
    pub deleted: bool,
}

impl ConstraintRow {
    pub fn from_definition(c: &gogosql_abstractions::TableConstraintDefinition) -> Self {
        let is_unique = c.kind == gogosql_abstractions::TableConstraintKind::Unique;
        Self {
            name: c.name.clone(),
            original_name: c.original_name.clone().or_else(|| Some(c.name.clone())),
            is_unique,
            body: if is_unique {
                c.columns.join(", ")
            } else {
                c.expression.clone()
            },
            deleted: false,
        }
    }

    pub fn to_definition(&self) -> gogosql_abstractions::TableConstraintDefinition {
        use gogosql_abstractions::{TableConstraintDefinition, TableConstraintKind};
        TableConstraintDefinition {
            name: self.name.trim().to_string(),
            original_name: self.original_name.clone(),
            kind: if self.is_unique {
                TableConstraintKind::Unique
            } else {
                TableConstraintKind::Check
            },
            columns: if self.is_unique {
                self.body
                    .split(',')
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty())
                    .collect()
            } else {
                Vec::new()
            },
            expression: if self.is_unique {
                String::new()
            } else {
                self.body.trim().to_string()
            },
        }
    }
}

/// Which part of the design is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DesignerTab {
    #[default]
    Columns,
    /// The primary key and the indexes.
    Keys,
    ForeignKeys,
    /// CHECK and UNIQUE constraints.
    Constraints,
    /// The table's comment, storage and options.
    Options,
}

/// One item of a list of the design, for deleting and undoing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesignItem {
    Column(usize),
    Index(usize),
    ForeignKey(usize),
    Constraint(usize),
}

/// How an item of the design differs from the table as read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mark {
    #[default]
    Unchanged,
    New,
    Modified,
    Deleted,
}

/// The whole design and its rules.
#[derive(Debug, Clone, Default)]
pub struct TableDesign {
    /// The engine whose administration strategy writes the constraints, comment and options.
    pub engine: Option<gogosql_data::admin::Engine>,
    pub constraints: Vec<ConstraintRow>,
    pub comment: String,
    /// The comment as it was read (the table's comment is not part of the catalogue read,
    /// so this is empty: a typed comment is always written).
    pub original_comment: String,
    pub options: Vec<(gogosql_data::admin::TableOptionKind, String)>,
    /// WITHOUT ROWID and STRICT (SQLite), edited on the Options tab.
    pub storage: TableStorage,
    pub original: Option<TableDefinition>,
    pub table_name: String,
    pub schema_name: String,
    pub columns: Vec<ColumnRow>,
    /// The primary key's columns, in key order.
    pub key_order: Vec<ColumnId>,
    /// The id the next column row gets.
    pub next_column_id: ColumnId,
    pub indexes: Vec<IndexRow>,
    pub foreign_keys: Vec<ForeignKeyRow>,
    pub script: String,
    /// The script rebuilds the table in its own transaction: Apply rolls it back on the first
    /// error (see `DdlScript::atomic`).
    pub script_atomic: bool,
    pub limitations: Vec<String>,
    /// The user changed something since the design opened: a new table that was only opened
    /// (with its proposed `id` column) is not unsaved work.
    pub edited: bool,
    /// Raised every time the script is written again, so its highlighting is laid out once
    /// per script rather than hashed every frame.
    pub revision: u64,
    /// The column choices and accessible names of the index and foreign-key cards, built once
    /// per `revision` rather than every frame.
    labels: DesignLabels,
}

/// The catalogue node of the table `name` in `schema`: the one place the designer names a table.
fn table_node(dialect: &dyn Dialect, schema: Option<&str>, name: &str) -> MetadataNode {
    let mut node = MetadataNode::new(
        name.to_string(),
        name.to_string(),
        gogosql_abstractions::MetadataNodeKind::Table,
    );
    node.schema_name = schema.map(str::to_string);
    node.qualified_name = Some(dialect.qualified_name(schema, name));
    node
}

/// One list of the designer as shown: per item, its mark, the text of its row and its
/// accessible name (the text and its mark).
#[derive(Debug, Clone, Default)]
struct ListLabels {
    marks: Vec<Mark>,
    text: Vec<String>,
    names: Vec<String>,
}

impl ListLabels {
    fn push(&mut self, mark: Mark, text: String) {
        let name = match mark {
            Mark::Unchanged => text.clone(),
            Mark::New => tf("Designer_RowNew", &[&text]),
            Mark::Modified => tf("Designer_RowModified", &[&text]),
            Mark::Deleted => tf("Designer_RowDeleted", &[&text]),
        };
        self.marks.push(mark);
        self.text.push(text);
        self.names.push(name);
    }

    fn mark(&self, i: usize) -> Mark {
        self.marks.get(i).copied().unwrap_or_default()
    }

    fn text(&self, i: usize) -> &str {
        self.text.get(i).map_or("", String::as_str)
    }

    fn name(&self, i: usize) -> &str {
        self.names.get(i).map_or("", String::as_str)
    }
}

/// What the designer shows that is derived from the design: the columns to choose from, their
/// names, an accessible name per index part and key pair ("Column, part 2 of ix_t_1"), and the
/// rows of every list with their change marks, the title and the count of changes. Built once
/// per [`TableDesign::revision`] rather than every frame.
#[derive(Debug, Clone, Default)]
struct DesignLabels {
    revision: Option<u64>,
    choices: Vec<ColumnRef>,
    names: Arc<Vec<(ColumnId, String)>>,
    /// Per index, per part: the names of the column choice and of the order choice.
    index_parts: Vec<Vec<[String; 2]>>,
    /// Per foreign key, per pair: the names of the column choice and of the referenced column.
    key_pairs: Vec<Vec<[String; 2]>>,
    columns: ListLabels,
    /// The primary key first, then the indexes.
    keys: ListLabels,
    foreign_keys: ListLabels,
    constraints: ListLabels,
    /// Per index: its INCLUDE columns, joined ("" for none).
    includes: Vec<String>,
    /// "schema.table", and the accessible name of the title ("Rename schema.table").
    title: String,
    rename: String,
    /// How many items the changes touch, and the Apply and Changes captions saying it.
    changes: usize,
    apply: String,
    changes_caption: String,
}

impl DesignLabels {
    fn build(design: &TableDesign) -> Self {
        let part = |field: &str, n: usize, of: &str| {
            tf("Designer_PartField", &[&t(field), &n, &of.trim()])
        };
        let mut labels = Self {
            revision: Some(design.revision),
            choices: design.column_choices(),
            names: Arc::new(
                design
                    .columns
                    .iter()
                    .map(|c| (c.id, c.name.trim().to_string()))
                    .collect(),
            ),
            index_parts: design
                .indexes
                .iter()
                .map(|i| {
                    (1..=i.columns.len())
                        .map(|n| {
                            [
                                part("Detail_Column", n, &i.name),
                                part("Designer_SortOrder", n, &i.name),
                            ]
                        })
                        .collect()
                })
                .collect(),
            key_pairs: design
                .foreign_keys
                .iter()
                .map(|f| {
                    (1..=f.pairs.len())
                        .map(|n| {
                            [
                                part("Detail_Column", n, &f.name),
                                part("Designer_ReferencedColumn", n, &f.name),
                            ]
                        })
                        .collect()
                })
                .collect(),
            includes: design
                .indexes
                .iter()
                .map(|i| i.included_columns.join(", "))
                .collect(),
            ..Default::default()
        };
        let existing = design.original.as_ref();
        // A new table is all new: its rows carry no marks.
        let mark = |deleted: bool, new: bool, modified: bool| match existing {
            None => Mark::Unchanged,
            Some(_) if deleted => Mark::Deleted,
            Some(_) if new => Mark::New,
            Some(_) if modified => Mark::Modified,
            Some(_) => Mark::Unchanged,
        };
        for c in &design.columns {
            let read = ColumnRow {
                id: c.id,
                deleted: c.deleted,
                ..ColumnRow::from_definition(c.original.clone())
            };
            let new = c.original.original_name.is_none();
            labels.columns.push(
                mark(c.deleted, new, read != *c),
                format!("{} {}", c.name.trim(), c.type_name.trim()),
            );
        }
        let key: Vec<&str> = design
            .key_order
            .iter()
            .map(|id| design.column_name(*id))
            .collect();
        let read_key: Vec<String> = existing
            .map(|o| {
                o.primary_key_columns()
                    .into_iter()
                    .map(|c| c.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let key_changed = key.len() != read_key.len()
            || design.key_order.iter().zip(&read_key).any(|(id, name)| {
                design
                    .columns
                    .iter()
                    .find(|c| c.id == *id)
                    .is_none_or(|c| c.original.original_name.as_deref() != Some(name))
            });
        labels.keys.push(
            mark(false, read_key.is_empty() && !key.is_empty(), key_changed),
            format!("{} ({})", t("Designer_PrimaryKey"), key.join(", ")),
        );
        for i in &design.indexes {
            let written = design.index_definition(i);
            let modified = existing
                .and_then(|o| {
                    o.indexes
                        .iter()
                        .find(|r| Some(&r.name) == i.original_name.as_ref())
                })
                .is_some_and(|read| {
                    let mut written = written.clone();
                    written.original_name = read.original_name.clone();
                    written != *read
                });
            let kind = match i.kind {
                IndexKind::Plain if i.is_unique => "UNIQUE ",
                IndexKind::Plain => "",
                _ => i.kind.keyword(),
            };
            let parts: Vec<String> = written
                .columns
                .iter()
                .map(|c| {
                    if c.is_descending {
                        format!("{} DESC", c.name)
                    } else {
                        c.name.clone()
                    }
                })
                .collect();
            let space = if matches!(i.kind, IndexKind::Plain) {
                ""
            } else {
                " "
            };
            labels.keys.push(
                mark(i.deleted, i.original_name.is_none(), modified),
                format!("{} · {kind}{space}({})", i.name.trim(), parts.join(", ")),
            );
        }
        for f in &design.foreign_keys {
            let written = design.foreign_key_definition(f);
            let modified = existing
                .and_then(|o| {
                    o.foreign_keys
                        .iter()
                        .find(|r| Some(&r.name) == f.original_name.as_ref())
                })
                .is_some_and(|read| {
                    let mut written = written.clone();
                    written.original_name = read.original_name.clone();
                    written != *read
                });
            let target = match &written.referenced_schema {
                Some(schema) => format!("{schema}.{}", written.referenced_table),
                None => written.referenced_table.clone(),
            };
            labels.foreign_keys.push(
                mark(f.deleted, f.original_name.is_none(), modified),
                tf(
                    "Designer_ForeignKeySentence",
                    &[
                        &written.name,
                        &written.columns.join(", "),
                        &target,
                        &written.referenced_columns.join(", "),
                        &t(f.on_delete.key()),
                    ],
                ),
            );
        }
        for c in &design.constraints {
            let modified = existing
                .and_then(|o| {
                    o.constraints
                        .iter()
                        .find(|r| Some(&r.name) == c.original_name.as_ref())
                })
                .is_some_and(|read| {
                    let read = ConstraintRow::from_definition(read);
                    read.name.trim() != c.name.trim()
                        || read.body.trim() != c.body.trim()
                        || read.is_unique != c.is_unique
                });
            let kind = if c.is_unique { "UNIQUE" } else { "CHECK" };
            labels.constraints.push(
                mark(c.deleted, c.original_name.is_none(), modified),
                format!("{} · {kind} ({})", c.name.trim(), c.body.trim()),
            );
        }
        let schema = design.schema_name.trim();
        labels.title = match (schema.is_empty(), design.table_name.trim()) {
            (_, "") => t("Designer_NewTable").to_string(),
            (true, name) => name.to_string(),
            (false, name) => format!("{schema}.{name}"),
        };
        labels.rename = tf("Designer_RenameTable", &[&labels.title]);
        labels.changes = match existing {
            None => {
                design.columns.len()
                    + design.indexes.len()
                    + design.foreign_keys.len()
                    + design.constraints.len()
            }
            Some(original) => {
                let marked = [
                    &labels.columns,
                    &labels.keys,
                    &labels.foreign_keys,
                    &labels.constraints,
                ]
                .iter()
                .map(|l| l.marks.iter().filter(|m| **m != Mark::Unchanged).count())
                .sum::<usize>();
                marked
                    + usize::from(design.table_name.trim() != original.name)
                    + usize::from(design.comment.trim() != design.original_comment.trim())
                    + usize::from(design.storage != original.storage)
                    + design
                        .options
                        .iter()
                        .filter(|(_, v)| !v.trim().is_empty())
                        .count()
            }
        };
        labels.apply = match labels.changes {
            0 => t("Designer_Apply").to_string(),
            1 => t("Designer_ApplyOne").to_string(),
            n => tf("Designer_ApplyMany", &[&n]),
        };
        labels.changes_caption = tf("Designer_Changes", &[&labels.changes]);
        labels
    }

    /// The name of field `field` of part `part` of item `item`, or `fallback` for a part added
    /// this frame (the names are built again once the design is refreshed).
    fn part<'a>(
        parts: &'a [Vec<[String; 2]>],
        item: usize,
        part: usize,
        field: usize,
        fallback: &'a str,
    ) -> &'a str {
        parts
            .get(item)
            .and_then(|c| c.get(part))
            .map_or(fallback, |p| p[field].as_str())
    }

    /// The text of a column choice in the combo boxes.
    fn label(names: &[(ColumnId, String)], column: &ColumnRef) -> String {
        match column {
            ColumnRef::Column(id) => names
                .iter()
                .find(|(i, _)| i == id)
                .map(|(_, n)| n.clone())
                .unwrap_or_default(),
            ColumnRef::Other(name) => name.clone(),
        }
    }
}

impl TableDesign {
    pub fn new(original: Option<TableDefinition>, schema: Option<String>) -> Self {
        let mut design = Self {
            table_name: original
                .as_ref()
                .map(|o| o.name.clone())
                .unwrap_or_default(),
            schema_name: original
                .as_ref()
                .and_then(|o| o.schema_name.clone())
                .or(schema)
                .unwrap_or_default(),
            ..Default::default()
        };
        if let Some(original) = &original {
            // Each row remembers which column it was loaded from, so editing its name is a
            // rename rather than a drop of the column and everything in it.
            for c in &original.columns {
                design.push_column(ColumnRow::from_definition(ColumnDefinition {
                    original_name: Some(c.name.clone()),
                    ..c.clone()
                }));
            }
            design.key_order = original
                .primary_key_columns()
                .into_iter()
                .filter_map(|c| match design.column_ref(&c.name) {
                    ColumnRef::Column(id) => Some(id),
                    ColumnRef::Other(_) => None,
                })
                .collect();
            design.indexes = original
                .indexes
                .iter()
                .map(|i| IndexRow {
                    included_columns: i.included_columns.clone(),
                    owner: i.owner.clone(),
                    name: i.name.clone(),
                    original_name: i.original_name.clone().or_else(|| Some(i.name.clone())),
                    is_unique: i.is_unique,
                    columns: i
                        .columns
                        .iter()
                        .map(|c| IndexPart {
                            column: design.column_ref(&c.name),
                            descending: c.is_descending,
                            prefix_length: c.prefix_length,
                            expression: c.expression.clone(),
                        })
                        .collect(),
                    kind: i.kind,
                    parser: i.parser.clone(),
                    read_only_reason: i.read_only_reason.clone(),
                    deleted: false,
                })
                .collect();
            design.foreign_keys = original
                .foreign_keys
                .iter()
                .map(|f| ForeignKeyRow {
                    name: f.name.clone(),
                    original_name: f.original_name.clone().or_else(|| Some(f.name.clone())),
                    referenced_schema: f.referenced_schema.clone().unwrap_or_default(),
                    referenced_table: f.referenced_table.clone(),
                    on_delete: f.on_delete,
                    on_update: f.on_update,
                    deferral: f.deferral,
                    match_kind: f.match_kind,
                    pairs: f
                        .columns
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            (
                                design.column_ref(c),
                                f.referenced_columns.get(i).cloned().unwrap_or_default(),
                            )
                        })
                        .collect(),
                    deleted: false,
                })
                .collect();
            design.constraints = original
                .constraints
                .iter()
                .map(ConstraintRow::from_definition)
                .collect();
            design.storage = original.storage;
        }
        design.original = original;
        design
    }

    /// Takes the card labels out of the design (built again first when the design changed
    /// since), so the cards can borrow the design mutably while reading them; give them back
    /// with [`Self::put_labels`].
    fn take_labels(&mut self) -> DesignLabels {
        if self.labels.revision != Some(self.revision) {
            self.labels = DesignLabels::build(self);
        }
        std::mem::take(&mut self.labels)
    }

    fn put_labels(&mut self, labels: DesignLabels) {
        self.labels = labels;
    }

    pub fn is_existing(&self) -> bool {
        self.original.is_some()
    }

    /// Adds `row` with a fresh id and returns its position.
    fn push_column(&mut self, mut row: ColumnRow) -> usize {
        row.id = self.next_column_id;
        self.next_column_id += 1;
        self.columns.push(row);
        self.columns.len() - 1
    }

    /// The row named `name` (as read from the catalogue, exactly), or the name kept as is.
    pub fn column_ref(&self, name: &str) -> ColumnRef {
        self.columns
            .iter()
            .find(|c| c.name.trim() == name.trim())
            .map_or_else(
                || ColumnRef::Other(name.to_string()),
                |c| ColumnRef::Column(c.id),
            )
    }

    /// The name `column` stands for now: a row's current name, or the name kept.
    pub fn ref_name<'a>(&'a self, column: &'a ColumnRef) -> &'a str {
        match column {
            ColumnRef::Column(id) => self.column_name(*id),
            ColumnRef::Other(name) => name.trim(),
        }
    }

    /// The current name of the row `id` ("" once the row is gone).
    pub fn column_name(&self, id: ColumnId) -> &str {
        self.columns
            .iter()
            .find(|c| c.id == id)
            .map_or("", |c| c.name.trim())
    }

    /// The rows an index or a foreign key can choose from: every column with a name that is
    /// not being dropped.
    pub fn column_choices(&self) -> Vec<ColumnRef> {
        self.columns
            .iter()
            .filter(|c| !c.deleted && !c.name.trim().is_empty())
            .map(|c| ColumnRef::Column(c.id))
            .collect()
    }

    fn first_column(&self) -> ColumnRef {
        self.column_choices()
            .into_iter()
            .next()
            .unwrap_or(ColumnRef::Other(String::new()))
    }

    fn table_or_default(&self) -> String {
        if self.table_name.trim().is_empty() {
            "table".into()
        } else {
            self.table_name.trim().to_string()
        }
    }

    /// A new CHECK (or UNIQUE) constraint, named so that no other constraint of the table
    /// holds the name, even after one was removed.
    pub fn add_constraint(&mut self, unique: bool) {
        let names: Vec<&str> = self.constraints.iter().map(|c| c.name.as_str()).collect();
        let prefix = format!(
            "{}_{}_",
            if unique { "uq" } else { "ck" },
            self.table_or_default()
        );
        let name = super::unique_name(&names, &prefix, self.constraints.len() + 1);
        self.constraints.push(ConstraintRow {
            name,
            is_unique: unique,
            ..Default::default()
        });
    }

    pub fn add_column(&mut self, type_name: String) -> usize {
        let names: Vec<String> = self.columns.iter().map(|c| c.name.clone()).collect();
        let name = super::unique_name(&names, "column", self.columns.len() + 1);
        self.push_column(ColumnRow::from_definition(ColumnDefinition::new(
            name, type_name,
        )))
    }

    pub fn add_index(&mut self) {
        let names: Vec<String> = self.indexes.iter().map(|i| i.name.clone()).collect();
        let name = super::unique_name(
            &names,
            &format!("ix_{}_", self.table_or_default()),
            self.indexes.len() + 1,
        );
        // An index over no column is not an index, so it starts on the first one.
        let columns = self
            .column_choices()
            .into_iter()
            .take(1)
            .map(IndexPart::column)
            .collect();
        self.indexes.push(IndexRow {
            owner: None,
            name,
            original_name: None,
            is_unique: false,
            columns,
            included_columns: Vec::new(),
            kind: IndexKind::Plain,
            parser: None,
            read_only_reason: None,
            deleted: false,
        });
    }

    pub fn add_foreign_key(&mut self) {
        let names: Vec<String> = self.foreign_keys.iter().map(|f| f.name.clone()).collect();
        let name = super::unique_name(
            &names,
            &format!("fk_{}_", self.table_or_default()),
            self.foreign_keys.len() + 1,
        );
        let first = self.first_column();
        self.foreign_keys.push(ForeignKeyRow {
            name,
            original_name: None,
            referenced_schema: String::new(),
            referenced_table: String::new(),
            on_delete: ForeignKeyAction::NoAction,
            on_update: ForeignKeyAction::NoAction,
            deferral: ForeignKeyDeferral::NotDeferrable,
            match_kind: ForeignKeyMatch::Simple,
            pairs: vec![(first, String::new())],
            deleted: false,
        });
    }

    /// A column went away: it leaves the key, the indexes and the foreign keys with it.
    pub fn remove_column(&mut self, index: usize) {
        if index >= self.columns.len() {
            return;
        }
        let gone = ColumnRef::Column(self.columns.remove(index).id);
        self.key_order.retain(|k| ColumnRef::Column(*k) != gone);
        // An index or a foreign key this leaves with no column would only fail as a script: it
        // goes too (one still being filled in, empty before, is kept).
        self.indexes.retain_mut(|i| {
            let before = i.columns.len();
            i.columns.retain(|part| part.column != gone);
            before == 0 || !i.columns.is_empty()
        });
        self.foreign_keys.retain_mut(|f| {
            let before = f.pairs.len();
            f.pairs.retain(|(c, _)| *c != gone);
            before == 0 || !f.pairs.is_empty()
        });
    }

    /// Removes `item`: one the table does not have yet goes at once (a column with what names
    /// it); one it has is marked, struck through, and dropped when the changes are applied.
    pub fn delete(&mut self, item: DesignItem) {
        match item {
            DesignItem::Column(i) => match self.columns.get_mut(i) {
                Some(c) if c.original.original_name.is_some() => c.deleted = true,
                Some(_) => self.remove_column(i),
                None => {}
            },
            DesignItem::Index(i) => match self.indexes.get_mut(i) {
                Some(x) if x.original_name.is_some() => x.deleted = true,
                Some(_) => {
                    self.indexes.remove(i);
                }
                None => {}
            },
            DesignItem::ForeignKey(i) => match self.foreign_keys.get_mut(i) {
                Some(f) if f.original_name.is_some() => f.deleted = true,
                Some(_) => {
                    self.foreign_keys.remove(i);
                }
                None => {}
            },
            DesignItem::Constraint(i) => match self.constraints.get_mut(i) {
                Some(c) if c.original_name.is_some() => c.deleted = true,
                Some(_) => {
                    self.constraints.remove(i);
                }
                None => {}
            },
        }
    }

    /// Takes back the removal of `item` (see [`Self::delete`]).
    pub fn undo_delete(&mut self, item: DesignItem) {
        let flag = match item {
            DesignItem::Column(i) => self.columns.get_mut(i).map(|c| &mut c.deleted),
            DesignItem::Index(i) => self.indexes.get_mut(i).map(|x| &mut x.deleted),
            DesignItem::ForeignKey(i) => self.foreign_keys.get_mut(i).map(|f| &mut f.deleted),
            DesignItem::Constraint(i) => self.constraints.get_mut(i).map(|c| &mut c.deleted),
        };
        if let Some(flag) = flag {
            *flag = false;
        }
    }

    /// Moves the column at `from` to position `to` (drag and drop in the list).
    pub fn move_column_to(&mut self, from: usize, to: usize) {
        if from < self.columns.len() && to < self.columns.len() && from != to {
            let row = self.columns.remove(from);
            self.columns.insert(to, row);
        }
    }

    pub fn move_column(&mut self, index: usize, up: bool) {
        let target = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1)
        };
        if let Some(target) = target.filter(|t| *t < self.columns.len()) {
            self.columns.swap(index, target);
        }
    }

    /// Keeps the key order in step with the primary-key boxes: a column unticked leaves the
    /// order, one ticked joins at its end, and the others keep their places (renames included,
    /// as the order holds row ids rather than names).
    pub fn sync_key_order(&mut self) {
        let columns = &self.columns;
        let is_key = |id: ColumnId| columns.iter().any(|c| c.id == id && c.is_primary_key);
        self.key_order.retain(|k| is_key(*k));
        for c in columns.iter().filter(|c| c.is_primary_key) {
            if !self.key_order.contains(&c.id) {
                self.key_order.push(c.id);
            }
        }
    }

    pub fn move_key(&mut self, index: usize, up: bool) {
        let target = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1)
        };
        if let Some(target) = target.filter(|t| *t < self.key_order.len()) {
            self.key_order.swap(index, target);
        }
    }

    /// Whether `column` names a row being dropped: parts and pairs over it are left out.
    fn is_dropped(&self, column: &ColumnRef) -> bool {
        match column {
            ColumnRef::Column(id) => self.columns.iter().any(|c| c.id == *id && c.deleted),
            ColumnRef::Other(_) => false,
        }
    }

    /// The index `row` writes, without the parts over dropped columns.
    fn index_definition(&self, i: &IndexRow) -> IndexDefinition {
        IndexDefinition {
            included_columns: i.included_columns.clone(),
            owner: i.owner.clone(),
            name: i.name.trim().to_string(),
            original_name: i.original_name.clone(),
            is_unique: i.is_unique,
            columns: i
                .columns
                .iter()
                .filter(|part| part.expression.is_some() || !self.is_dropped(&part.column))
                .map(|part| IndexColumn {
                    name: match &part.expression {
                        Some(expression) => expression.clone(),
                        None => self.ref_name(&part.column).to_string(),
                    },
                    is_descending: part.descending,
                    prefix_length: part.prefix_length,
                    expression: part.expression.clone(),
                })
                .collect(),
            kind: i.kind,
            parser: i.parser.clone(),
            read_only_reason: i.read_only_reason.clone(),
        }
    }

    /// The foreign key `f` writes, without the pairs over dropped columns.
    fn foreign_key_definition(&self, f: &ForeignKeyRow) -> ForeignKeyDefinition {
        let pairs = || f.pairs.iter().filter(|(c, _)| !self.is_dropped(c));
        ForeignKeyDefinition {
            deferral: f.deferral,
            match_kind: f.match_kind,
            name: f.name.trim().to_string(),
            original_name: f.original_name.clone(),
            columns: pairs().map(|(c, _)| self.ref_name(c).to_string()).collect(),
            referenced_schema: (!f.referenced_schema.trim().is_empty())
                .then(|| f.referenced_schema.trim().to_string()),
            referenced_table: f.referenced_table.trim().to_string(),
            referenced_columns: pairs().map(|(_, r)| r.trim().to_string()).collect(),
            on_delete: f.on_delete,
            on_update: f.on_update,
        }
    }

    /// The table the design describes. Rows marked for dropping are left out, and so are the
    /// parts and pairs over dropped columns; an index or a foreign key left with none goes too.
    pub fn to_definition(&self) -> TableDefinition {
        let key: Vec<ColumnId> = self
            .key_order
            .iter()
            .copied()
            .filter(|k| self.columns.iter().any(|c| c.id == *k && !c.deleted))
            .collect();
        TableDefinition {
            storage: self.storage,
            triggers: Vec::new(),
            dependents: Default::default(),
            name: self.table_name.trim().to_string(),
            schema_name: (!self.schema_name.trim().is_empty())
                .then(|| self.schema_name.trim().to_string()),
            columns: self
                .columns
                .iter()
                .filter(|c| !c.deleted)
                .map(|c| {
                    let ordinal = key.iter().position(|k| *k == c.id).map(|p| p as u32 + 1);
                    c.to_definition(ordinal)
                })
                .collect(),
            indexes: self
                .indexes
                .iter()
                .filter(|i| !i.deleted)
                .map(|i| self.index_definition(i))
                .filter(|d| !d.columns.is_empty())
                .collect(),
            foreign_keys: self
                .foreign_keys
                .iter()
                .filter(|f| !f.deleted)
                .map(|f| self.foreign_key_definition(f))
                .filter(|d| !d.columns.is_empty())
                .collect(),
            constraints: self
                .constraints
                .iter()
                .filter(|c| !c.deleted && (!c.name.trim().is_empty() || !c.body.trim().is_empty()))
                .map(ConstraintRow::to_definition)
                .collect(),
        }
    }

    /// Names missing or used twice: the engine would refuse the script, so none is written.
    /// Two names are the same under the engine's identifier `rules` (the rule [`Self::rebase`]
    /// matches by), so quoted names differing only in case are two names where the engine keeps
    /// case.
    pub fn name_problems(&self, rules: IdentifierRules) -> Vec<String> {
        let mut problems = Vec::new();
        let mut check = |names: Vec<String>, missing: &str, duplicate: &str| {
            if names.iter().any(|n| n.is_empty()) {
                problems.push(t(missing).to_string());
            }
            let named: Vec<&String> = names.iter().filter(|n| !n.is_empty()).collect();
            for (i, n) in named.iter().enumerate() {
                let earlier = |m: &&String| rules.same(m, n);
                // Reported once, at its second occurrence.
                if named[..i].iter().filter(|m| earlier(m)).count() == 1 {
                    problems.push(tf(duplicate, &[n]));
                }
            }
        };
        check(
            self.columns
                .iter()
                .filter(|c| !c.deleted)
                .map(|c| c.name.trim().to_string())
                .collect(),
            "Designer_ColumnNameMissing",
            "Designer_ColumnNameDuplicate",
        );
        check(
            self.indexes
                .iter()
                .filter(|i| !i.deleted)
                .map(|i| i.name.trim().to_string())
                .collect(),
            "Designer_IndexNameMissing",
            "Designer_IndexNameDuplicate",
        );
        check(
            self.foreign_keys
                .iter()
                .filter(|f| !f.deleted)
                .map(|f| f.name.trim().to_string())
                .collect(),
            "Designer_ForeignKeyNameMissing",
            "Designer_ForeignKeyNameDuplicate",
        );
        check(
            self.constraints
                .iter()
                .filter(|c| !c.deleted && (!c.body.trim().is_empty() || !c.name.trim().is_empty()))
                .map(|c| c.name.trim().to_string())
                .collect(),
            "Designer_ConstraintNameMissing",
            "Designer_ConstraintNameDuplicate",
        );
        problems
    }

    /// Writes the script again from the design as it is now.
    pub fn refresh(&mut self, dialect: &dyn Dialect) {
        self.revision = self.revision.wrapping_add(1);
        self.sync_key_order();
        let problems = self.name_problems(dialect.identifier_rules());
        if !problems.is_empty() {
            self.script.clear();
            self.script_atomic = false;
            self.limitations = problems;
            return;
        }
        let definition = self.to_definition();
        let generator = dialect.ddl();
        let mut result = if definition.name.is_empty() {
            Default::default()
        } else {
            match &self.original {
                None => generator.generate_create(dialect, &definition),
                Some(original) => generator.generate_alter(dialect, original, &definition),
            }
        };
        if !definition.name.is_empty() {
            let (extra, unsupported) = self.extra_statements(dialect);
            result.statements.extend(extra);
            result.limitations.extend(unsupported);
        }
        self.script = result.to_script();
        self.script_atomic = result.atomic;
        self.limitations = result
            .limitations
            .iter()
            .map(|l| crate::i18n::tf_strings(&l.message_key, &l.arguments))
            .collect();
    }

    /// The catalogue node of the table this design produces: its current schema and name, so
    /// it stays right after a rename or after the table is created.
    pub fn target_node(&self, dialect: &dyn Dialect) -> MetadataNode {
        let schema = self.schema_name.trim();
        table_node(
            dialect,
            (!schema.is_empty()).then_some(schema),
            self.table_name.trim(),
        )
    }

    /// The catalogue node of the table as it was last read (none for a table not created yet).
    pub fn read_node(&self, dialect: &dyn Dialect) -> Option<MetadataNode> {
        let original = self.original.as_ref()?;
        Some(table_node(
            dialect,
            original.schema_name.as_deref(),
            &original.name,
        ))
    }

    /// The statements of the comment and the Options tab, through the engine's administration
    /// strategy, and a limitation for each thing the engine cannot do.
    fn extra_statements(
        &self,
        dialect: &dyn Dialect,
    ) -> (Vec<String>, Vec<gogosql_abstractions::DdlLimitation>) {
        use gogosql_data::admin::{EngineAdmin, ObjectAdmin};
        let Some(engine) = self.engine else {
            return (Vec::new(), Vec::new());
        };
        let admin = EngineAdmin(engine);
        let node = self.target_node(dialect);
        let mut statements = Vec::new();
        let mut limitations = Vec::new();
        let mut push = |sql: Option<String>, what: &str| match sql {
            Some(sql) => statements.push(format!("{};", sql.trim_end_matches(';'))),
            None => limitations.push(gogosql_abstractions::DdlLimitation::new(
                "Designer_Unsupported",
                &[what],
            )),
        };
        if self.comment.trim() != self.original_comment.trim() {
            push(
                admin.set_table_comment(dialect, &node, self.comment.trim()),
                "COMMENT",
            );
        }
        for (kind, value) in &self.options {
            if !value.trim().is_empty() {
                push(
                    admin.set_table_option(dialect, &node, *kind, value.trim()),
                    crate::i18n::t(kind.label_key()),
                );
            }
        }
        (statements, limitations)
    }

    /// Diffs the design against `table`, the table as read again after a script that
    /// stopped partway: every row, index, key and constraint is matched to what the server has
    /// now (by the name it was read under, else by the name the design gives it), so what
    /// already ran is not written again and only what is left stays in the script.
    pub fn rebase(&mut self, table: TableDefinition, dialect: &dyn Dialect) {
        let rules = dialect.identifier_rules();
        let mut taken = vec![false; table.columns.len()];
        for row in &mut self.columns {
            let read_as = row.original.original_name.clone();
            let found = read_as
                .iter()
                .chain(std::iter::once(&row.name))
                .find_map(|name| {
                    table
                        .columns
                        .iter()
                        .enumerate()
                        .position(|(i, c)| !taken[i] && rules.same(&c.name, name))
                });
            match found {
                Some(i) => {
                    taken[i] = true;
                    let c = &table.columns[i];
                    row.original = ColumnDefinition {
                        original_name: Some(c.name.clone()),
                        ..c.clone()
                    };
                }
                None => row.original.original_name = None,
            }
        }
        let relink = |original: &mut Option<String>, name: &str, names: &[&str]| {
            let has = |n: &str| names.iter().any(|x| rules.same(x, n));
            *original = match original.take() {
                Some(o) if has(&o) => Some(o),
                _ if has(name.trim()) => Some(name.trim().to_string()),
                _ => None,
            };
        };
        let names: Vec<&str> = table.indexes.iter().map(|i| i.name.as_str()).collect();
        for i in &mut self.indexes {
            relink(&mut i.original_name, &i.name, &names);
        }
        let names: Vec<&str> = table.foreign_keys.iter().map(|f| f.name.as_str()).collect();
        for f in &mut self.foreign_keys {
            relink(&mut f.original_name, &f.name, &names);
        }
        let names: Vec<&str> = table.constraints.iter().map(|c| c.name.as_str()).collect();
        for c in &mut self.constraints {
            relink(&mut c.original_name, &c.name, &names);
        }
        // What was marked for dropping and is gone from the server now is done with.
        self.columns
            .retain(|c| !(c.deleted && c.original.original_name.is_none()));
        self.indexes
            .retain(|i| !(i.deleted && i.original_name.is_none()));
        self.foreign_keys
            .retain(|f| !(f.deleted && f.original_name.is_none()));
        self.constraints
            .retain(|c| !(c.deleted && c.original_name.is_none()));
        self.original = Some(table);
        self.refresh(dialect);
    }

    pub fn has_changes(&self) -> bool {
        match &self.original {
            Some(_) => !self.script.trim().is_empty(),
            None => self.edited,
        }
    }
}

/// The designer document.
pub struct TableDesignerDocument {
    id: DocumentId,
    session: Arc<Session>,
    node: Option<MetadataNode>,
    design: Option<TableDesign>,
    loading: Option<Pending<Option<TableDefinition>>>,
    cannot_read: bool,
    message: Option<String>,
    started: bool,
    /// What the engine offers the designer, read once: it does not change under a document.
    context: DesignerContext,
    /// The tabs, selections and forms of the screen.
    view: DesignerView,
    /// The Apply dialog still open for this design: how it ended, and the design revision whose
    /// script it holds. While it is open Apply is disabled, so one script is never run twice.
    apply_run: Option<(RunSignal, u64)>,
    /// The user's design while the table is read again, and why: once read, the design is
    /// diffed against what the server has now ([`TableDesign::rebase`]).
    rebasing: Option<(TableDesign, Reread)>,
    /// The columns of a table a foreign key points at, being read in the background.
    referenced: Option<(ReferencedTable, Pending<Vec<String>>)>,
    /// The engine's collations for the Collation field, being read in the background (once:
    /// the session keeps them).
    collations: Option<Pending<Arc<Vec<String>>>>,
    collations_asked: bool,
}

/// Why the table is read again under a design that is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reread {
    /// The script stopped partway and what ran stayed.
    Partial,
    /// The script ran, but the design was edited while the dialog was open: the edits are kept.
    EditedDuringApply,
}

/// The document action the Apply dialog sends back when the script stopped on an error after
/// statements that stayed applied (DDL that is not transactional).
const REREAD: &str = "designer-reread";

impl TableDesignerDocument {
    /// Designs an existing table, shown on `tab`; its definition is read in the background.
    pub fn open(
        id: DocumentId,
        session: Arc<Session>,
        node: MetadataNode,
        tab: DesignerTab,
    ) -> Self {
        Self {
            id,
            context: DesignerContext::of(&session),
            session,
            node: Some(node),
            design: None,
            loading: None,
            cannot_read: false,
            message: None,
            started: false,
            view: DesignerView::new(id, tab),
            apply_run: None,
            rebasing: None,
            referenced: None,
            collations: None,
            collations_asked: false,
        }
    }

    /// Designs a new table.
    pub fn new_table(id: DocumentId, session: Arc<Session>, schema: Option<String>) -> Self {
        let dialect = session.dialect();
        let mut design = TableDesign::new(None, schema);
        design.engine = Some(gogosql_data::admin::Engine::of(&session.provider().id()));
        let type_name = dialect
            .ddl()
            .suggest_type_name(dialect.as_ref(), InferredColumnType::WholeNumber);
        let first = design.add_column(type_name);
        design.columns[first].name = "id".into();
        design.columns[first].is_primary_key = true;
        design.columns[first].is_nullable = false;
        design.refresh(dialect.as_ref());
        Self {
            id,
            context: DesignerContext::of(&session),
            session,
            node: None,
            design: Some(design),
            loading: None,
            cannot_read: false,
            message: None,
            started: true,
            view: DesignerView::new(id, DesignerTab::Columns),
            apply_run: None,
            rebasing: None,
            referenced: None,
            collations: None,
            collations_asked: false,
        }
    }

    /// The script the design writes now (empty while the table is read).
    pub fn script(&self) -> &str {
        self.design.as_ref().map_or("", |d| d.script.as_str())
    }

    fn start(&mut self, state: &AppState) {
        let Some(node) = self.node.clone() else {
            return;
        };
        self.read(state, vec![node]);
    }

    /// Reads the first of `nodes` the catalogue has; a read in flight is cancelled first, so
    /// only one runs on the connection.
    fn read(&mut self, state: &AppState, nodes: Vec<MetadataNode>) {
        if let Some(previous) = self.loading.take() {
            previous.cancel();
        }
        let session = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        self.loading = Some(state.spawn(descriptor, move |_, cancel| {
            for node in &nodes {
                cancel.check()?;
                if let Some(definition) = session.table_definition(node)? {
                    return Ok(Some(definition));
                }
            }
            Ok(None)
        }));
    }

    /// Reads, in the background, the columns of the table a foreign key points at, so its
    /// referenced-column choices list them; a read of another table still running is cancelled.
    fn read_referenced(&mut self, state: &AppState, table: ReferencedTable) {
        if let Some((previous, pending)) = self.referenced.take() {
            pending.cancel();
            self.view.forget_referenced(&previous);
        }
        let session = self.session.clone();
        let dialect = session.dialect();
        let node = table_node(
            dialect.as_ref(),
            (!table.0.is_empty()).then_some(table.0.as_str()),
            &table.1,
        );
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        let pending = state.spawn(descriptor, move |_, cancel| {
            cancel.check()?;
            Ok(session
                .table_definition(&node)?
                .map(|d| d.columns.into_iter().map(|c| c.name).collect())
                .unwrap_or_default())
        });
        self.referenced = Some((table, pending));
    }

    /// Reads the engine's collations for the Collation field, where the engine has one.
    fn read_collations(&mut self, state: &AppState) {
        if !self.session.dialect().ddl().supports_column_collation() {
            return;
        }
        let session = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        self.collations =
            Some(state.spawn(descriptor, move |_, cancel| session.collations(cancel)));
    }

    fn poll_collations(&mut self) {
        // An unreadable list offers no choices: a collation is still typed by hand.
        if let Some(Ok(collations)) = take_finished(&mut self.collations) {
            self.view.set_collations(collations);
        }
    }

    fn poll_referenced(&mut self, state: &AppState) {
        if let Some(table) = self.view.take_wanted_referenced() {
            self.read_referenced(state, table);
        }
        let Some(result) = self.referenced.as_ref().and_then(|(_, p)| p.poll()) else {
            return;
        };
        let Some((table, _)) = self.referenced.take() else {
            return;
        };
        match result {
            Ok(columns) => self.view.set_referenced_columns(table, columns),
            // An unreadable table offers no choices: the column is still typed by hand.
            Err(_) => self.view.set_referenced_columns(table, Vec::new()),
        }
    }

    /// The table is read again and the design kept, diffed against it ([`Reread`]): under the
    /// name the design gives it, or the one it had if a rename did not run, or the node shown.
    /// The node moves only once the table is read, to the one that was found.
    fn reread_keeping(&mut self, state: &mut AppState, why: Reread) {
        let Some(design) = self.design.take() else {
            return;
        };
        self.session.invalidate(None);
        let dialect = self.session.dialect();
        let mut nodes = vec![design.target_node(dialect.as_ref())];
        nodes.extend(design.read_node(dialect.as_ref()));
        nodes.extend(self.node.clone());
        self.rebasing = Some((design, why));
        self.read(state, nodes);
    }

    /// Follows the Apply dialog: once its script ran, the table is read again under the name
    /// the design now gives it (a rename or a new table), so the designer shows what the server
    /// has and further edits diff against it. Edits made while the dialog was open are kept and
    /// diffed against the table read. A partial run arrives as [`REREAD`] instead.
    fn poll_apply(&mut self, state: &mut AppState) {
        let Some((signal, revision)) = &self.apply_run else {
            return;
        };
        let revision = *revision;
        match signal.get() {
            RunState::Pending => return,
            RunState::Succeeded => {}
            RunState::NotRun | RunState::Failed => {
                self.apply_run = None;
                return;
            }
        }
        self.apply_run = None;
        match &self.design {
            Some(design) if design.revision != revision => {
                self.reread_keeping(state, Reread::EditedDuringApply);
            }
            Some(design) => {
                self.node = Some(design.target_node(self.session.dialect().as_ref()));
                self.design = None;
                self.cannot_read = false;
                self.start(state);
            }
            None => {}
        }
    }

    /// Whether an Apply dialog of this design is still open.
    fn applying(&self) -> bool {
        self.apply_run
            .as_ref()
            .is_some_and(|(s, _)| s.get() == RunState::Pending)
    }

    fn script_title(design: &TableDesign) -> String {
        let name = if design.table_name.trim().is_empty() {
            t("Designer_NewTable").to_string()
        } else {
            design.table_name.trim().to_string()
        };
        tf("Editor_ScriptTitle", &[&name])
    }

    fn open_script(&mut self, state: &mut AppState) {
        let Some(design) = &self.design else { return };
        if !design.script.trim().is_empty() {
            state.send(AppCommand::NewQuery(EditorRequest {
                session: Some(self.session.clone()),
                sql: Some(design.script.clone()),
                title: Some(Self::script_title(design)),
                run: false,
                path: None,
            }));
            self.message = None;
            return;
        }
        // Pressed with nothing to open, the button says why instead of doing nothing.
        self.message = Some(if design.table_name.trim().is_empty() {
            t("Validation_TableNameRequired").to_string()
        } else if design.limitations.is_empty() {
            t("Designer_NothingToScript").to_string()
        } else {
            t("Designer_Limitations").to_string()
        });
    }

    /// Queues the Apply dialog over the design's script (it asks before running on a
    /// production connection, and rolls back where the script is atomic).
    fn apply(&mut self, state: &mut AppState) {
        if self.applying() {
            return;
        }
        let Some(design) = &self.design else { return };
        let signal = RunSignal::default();
        self.apply_run = Some((signal.clone(), design.revision));
        state.send(
            ApplySql::new(
                self.session.clone(),
                Self::script_title(design),
                design.script.clone(),
            )
            .rollback_on_error(design.script_atomic)
            .report_to(signal)
            .on_partial(vec![AppCommand::DocumentAction {
                id: self.id,
                action: REREAD,
            }])
            .boxed(),
        );
    }

    /// Takes the table read in the background, when it arrived.
    fn take_read(&mut self, state: &mut AppState) {
        let Some(result) = take_finished(&mut self.loading) else {
            return;
        };
        match result {
            Ok(Some(definition)) if self.rebasing.is_some() => {
                if let Some((mut design, why)) = self.rebasing.take() {
                    let dialect = self.session.dialect();
                    design.rebase(definition, dialect.as_ref());
                    // The tab names the table that was found, renamed or not.
                    self.node = design.read_node(dialect.as_ref()).or(self.node.take());
                    self.message =
                        (why == Reread::Partial).then(|| t("Designer_PartlyApplied").to_string());
                    self.design = Some(design);
                }
            }
            Ok(Some(definition)) => {
                let dialect = self.session.dialect();
                let mut design = TableDesign::new(Some(definition), None);
                design.engine = Some(gogosql_data::admin::Engine::of(
                    &self.session.provider().id(),
                ));
                design.refresh(dialect.as_ref());
                self.design = Some(design);
            }
            // The table could not be read again: the design stays as it was, and says that
            // its script may repeat what already ran.
            Err(error) if self.rebasing.is_some() => {
                if !error.is_cancelled() {
                    state.report(&error, "Error_MetadataLoadFailed");
                }
                self.design = self.rebasing.take().map(|(d, _)| d);
                self.message = Some(t("Designer_RereadFailed").to_string());
            }
            Ok(None) if self.rebasing.is_some() => {
                self.design = self.rebasing.take().map(|(d, _)| d);
                self.message = Some(t("Designer_RereadFailed").to_string());
            }
            Ok(None) => self.cannot_read = true,
            Err(error) => {
                self.cannot_read = true;
                if !error.is_cancelled() {
                    state.report(&error, "Error_MetadataLoadFailed");
                }
            }
        }
    }
}

impl Document for TableDesignerDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::TableDesigner {
            connection_id: super::connection_id(&self.session),
            database: super::database_of(&self.session),
            node: self.node.clone(),
            schema: self
                .design
                .as_ref()
                .map(|d| d.schema_name.clone())
                .filter(|s| !s.is_empty()),
        })
    }

    fn title(&self) -> String {
        match (&self.node, &self.design) {
            (Some(node), _) => tf("Designer_Title", &[&node.name]),
            (None, Some(d)) if !d.table_name.trim().is_empty() => {
                tf("Designer_Title", &[&d.table_name.trim()])
            }
            _ => t("Designer_NewTable").to_string(),
        }
    }

    fn icon(&self) -> &'static str {
        icons::DESIGN
    }

    fn has_unsaved_work(&self) -> bool {
        self.design.as_ref().is_some_and(|d| d.has_changes())
    }

    /// Save in the close question applies the design's script (through the Apply dialog);
    /// a design that cannot produce one says why and stays open.
    fn save_work(&mut self, state: &mut AppState) -> bool {
        if self
            .design
            .as_ref()
            .is_none_or(|d| d.script.trim().is_empty())
        {
            self.open_script(state);
            return false;
        }
        self.apply(state);
        true
    }

    fn is_saving(&self) -> bool {
        self.applying()
    }

    fn poll_save(&mut self, state: &mut AppState) {
        self.poll_apply(state);
    }

    fn session(&self) -> Option<Arc<Session>> {
        Some(self.session.clone())
    }

    fn relocalize(&mut self) {
        // The limitations and the list rows are sentences in the user's language, written with
        // the script.
        let dialect = self.session.dialect();
        if let Some(d) = &mut self.design {
            d.refresh(dialect.as_ref());
        }
        self.view.relocalize();
    }

    /// Ctrl+S: the designer saves nothing itself, so it opens the script that would.
    fn on_action(&mut self, action: &str, state: &mut AppState) {
        match action {
            "save" => self.open_script(state),
            REREAD => self.reread_keeping(state, Reread::Partial),
            _ => {}
        }
    }

    fn on_close(&mut self, _state: &mut AppState) {
        if let Some(p) = self.loading.take() {
            p.cancel();
        }
        if let Some((_, p)) = self.referenced.take() {
            p.cancel();
        }
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        if !std::mem::replace(&mut self.started, true) {
            self.start(state);
        }
        if !std::mem::replace(&mut self.collations_asked, true) {
            self.read_collations(state);
        }
        self.poll_collations();
        // The Apply dialog ran the script: the table is read again, under the name the design
        // now gives it (a rename or a new table), so the designer shows what the server has
        // and further edits diff against it instead of creating the table again.
        self.poll_apply(state);
        self.take_read(state);
        if self.loading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            widgets::placeholder(ui, t("Metadata_Loading"));
            return;
        }
        if self.cannot_read {
            widgets::placeholder(ui, t("Designer_CannotRead"));
            return;
        }
        let applying = self.applying();
        let Some(design) = &mut self.design else {
            return;
        };
        let outcome = self
            .view
            .show(design, &self.context, ui, applying, self.message.as_deref());
        if outcome.changed && !design.script.is_empty() {
            self.message = None;
        }
        self.poll_referenced(state);
        if self.referenced.is_some() || self.collations.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if outcome.open_script {
            self.open_script(state);
        }
        if outcome.apply {
            self.apply(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ColumnIdentity;

    fn dialect() -> Arc<dyn Dialect> {
        gogosql_providers::all()[1].dialect()
    }

    #[test]
    fn duplicate_names_follow_the_engines_identifier_rules() {
        let mut design = TableDesign::new(None, None);
        design.add_column("int".into());
        design.add_column("int".into());
        design.columns[0].name = "ID".into();
        design.columns[1].name = "id".into();
        assert!(design.name_problems(IdentifierRules::EXACT).is_empty());
        assert_eq!(
            design
                .name_problems(IdentifierRules::CASE_INSENSITIVE)
                .len(),
            1
        );
        design.add_column("int".into());
        design.columns[2].name = "Id".into();
        assert_eq!(
            design
                .name_problems(IdentifierRules::CASE_INSENSITIVE)
                .len(),
            1,
            "a name used three times is reported once"
        );
    }

    #[test]
    fn generated_constraint_names_never_collide_after_a_removal() {
        let mut design = TableDesign::new(Some(original()), None);
        design.constraints.clear();
        design.add_constraint(false);
        design.add_constraint(false);
        design.constraints.remove(0);
        design.add_constraint(false);
        design.add_constraint(true);
        let names: Vec<&str> = design.constraints.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["ck_orders_2", "ck_orders_3", "uq_orders_3"]);
    }

    #[test]
    fn index_kinds_prefixes_expressions_and_read_only_indexes_survive_the_design() {
        let mut table = original();
        table.indexes[0].original_name = Some(table.indexes[0].name.clone());
        table.indexes[0].kind = IndexKind::FullText;
        table.indexes[0].parser = Some("ngram".into());
        table.indexes[0].columns[0].prefix_length = Some(8);
        table.indexes.push(IndexDefinition {
            name: "ix_expr".into(),
            original_name: Some("ix_expr".into()),
            columns: vec![IndexColumn {
                name: "lower(note)".into(),
                expression: Some("lower(note)".into()),
                ..Default::default()
            }],
            read_only_reason: Some("Ddl_IndexPartUndescribed".into()),
            ..Default::default()
        });
        let design = TableDesign::new(Some(table.clone()), None);
        let read = design.to_definition();
        assert_eq!(read.indexes, table.indexes);
    }

    #[test]
    fn a_new_table_only_opened_is_not_unsaved_work() {
        let mut design = TableDesign::new(None, None);
        design.add_column("INTEGER".into());
        design.refresh(dialect().as_ref());
        assert!(!design.has_changes());
        design.edited = true;
        assert!(design.has_changes());
    }

    fn original() -> TableDefinition {
        let mut id = ColumnDefinition::new("id", "INTEGER");
        id.is_primary_key = true;
        id.key_ordinal = Some(1);
        id.is_nullable = false;
        TableDefinition {
            storage: Default::default(),
            triggers: Vec::new(),
            dependents: Default::default(),
            name: "orders".into(),
            schema_name: None,
            columns: vec![
                id,
                ColumnDefinition::new("customer", "INTEGER"),
                ColumnDefinition::new("note", "TEXT"),
            ],
            indexes: vec![IndexDefinition {
                included_columns: Vec::new(),
                owner: Default::default(),
                name: "ix_customer".into(),
                original_name: None,
                is_unique: false,
                columns: vec![IndexColumn {
                    name: "customer".into(),
                    is_descending: false,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            foreign_keys: vec![ForeignKeyDefinition {
                deferral: Default::default(),
                match_kind: Default::default(),
                name: "fk_customer".into(),
                original_name: None,
                columns: vec!["customer".into()],
                referenced_schema: None,
                referenced_table: "customers".into(),
                referenced_columns: vec!["id".into()],
                on_delete: ForeignKeyAction::Cascade,
                on_update: ForeignKeyAction::NoAction,
            }],
            constraints: vec![
                gogosql_abstractions::TableConstraintDefinition::check("ck_note", "note <> ''"),
                gogosql_abstractions::TableConstraintDefinition::unique(
                    "uq_customer_note",
                    vec!["customer".into(), "note".into()],
                ),
            ],
        }
    }

    #[test]
    fn existing_constraints_are_listed_and_altered() {
        let dialect = dialect();
        let mut design = TableDesign::new(Some(original()), None);
        assert_eq!(design.constraints.len(), 2);
        assert_eq!(design.constraints[1].body, "customer, note");
        design.refresh(dialect.as_ref());
        assert!(design.script.is_empty(), "{}", design.script);
        design.constraints[0].body = "length(note) > 1".into();
        design.constraints.remove(1);
        design.refresh(dialect.as_ref());
        assert!(design.limitations.is_empty(), "{:?}", design.limitations);
        assert!(
            design.script.contains("DROP CONSTRAINT \"ck_note\""),
            "{}",
            design.script
        );
        assert!(
            design
                .script
                .contains("DROP CONSTRAINT \"uq_customer_note\""),
            "{}",
            design.script
        );
        assert!(
            design
                .script
                .contains("ADD CONSTRAINT \"ck_note\" CHECK (length(note) > 1)"),
            "{}",
            design.script
        );
    }

    #[test]
    fn an_unchanged_table_has_no_script() {
        let dialect = dialect();
        let mut design = TableDesign::new(Some(original()), None);
        design.refresh(dialect.as_ref());
        assert!(design.script.is_empty(), "{}", design.script);
        assert!(!design.has_changes());
        assert_eq!(
            design.to_definition().columns[0].original_name.as_deref(),
            Some("id")
        );
    }

    #[test]
    fn a_new_table_is_created() {
        let dialect = dialect();
        let mut design = TableDesign::new(None, Some("s".into()));
        design.table_name = "t".into();
        let i = design.add_column("INTEGER".into());
        design.columns[i].is_primary_key = true;
        design.refresh(dialect.as_ref());
        assert!(
            design.script.to_uppercase().contains("CREATE TABLE"),
            "{}",
            design.script
        );
        assert!(!design.to_definition().columns[0].is_nullable);
    }

    #[test]
    fn renames_follow_into_indexes_keys_and_foreign_keys() {
        let mut design = TableDesign::new(Some(original()), None);
        design.columns[1].name = "client".into();
        design.columns[0].name = "key".into();
        design.sync_key_order();
        let definition = design.to_definition();
        assert_eq!(definition.indexes[0].columns[0].name, "client");
        assert_eq!(
            definition.foreign_keys[0].columns,
            vec!["client".to_string()]
        );
        assert_eq!(definition.columns[0].key_ordinal, Some(1));
        assert_eq!(design.key_order, vec![design.columns[0].id]);
    }

    /// PRIMARY KEY (a, b), `a` renamed to `x` one keystroke at a time as the grid does it
    /// (the key order synced after every change): the key stays (x, b).
    /// A script that stopped after its first statements on MySQL (DDL is not transactional):
    /// once the table is read again the design is diffed against it, so the next Apply does not
    /// rename the column a second time and still adds what did not run.
    #[test]
    fn a_partly_applied_script_is_not_run_again() {
        let dialect = gogosql_providers::all()[3].dialect();
        let mut design = TableDesign::new(Some(original()), None);
        design.columns[2].name = "remark".into();
        let added = design.add_column("INT".into());
        design.columns[added].name = "total".into();
        design.indexes[0].name = "ix_customer2".into();
        design.refresh(dialect.as_ref());
        assert!(design.script.contains("remark"), "{}", design.script);
        assert!(design.script.contains("total"), "{}", design.script);
        // The rename ran on the server, the rest did not.
        let mut read = original();
        read.columns[2].name = "remark".into();
        design.rebase(read, dialect.as_ref());
        assert!(
            !design.script.to_lowercase().contains("rename column"),
            "{}",
            design.script
        );
        assert!(!design.script.contains("`note`"), "{}", design.script);
        assert!(design.script.contains("total"), "{}", design.script);
        assert!(design.script.contains("ix_customer2"), "{}", design.script);
        // Once everything ran, nothing is left.
        let mut read = original();
        read.columns[2].name = "remark".into();
        read.columns.push(ColumnDefinition::new("total", "INT"));
        read.indexes[0].name = "ix_customer2".into();
        design.rebase(read, dialect.as_ref());
        assert!(design.script.trim().is_empty(), "{}", design.script);
    }

    #[test]
    fn renaming_a_key_column_keeps_the_key_order() {
        let mut a = ColumnDefinition::new("a", "INTEGER");
        a.is_primary_key = true;
        a.key_ordinal = Some(1);
        a.is_nullable = false;
        let mut b = ColumnDefinition::new("b", "INTEGER");
        b.is_primary_key = true;
        b.key_ordinal = Some(2);
        b.is_nullable = false;
        let table = TableDefinition {
            name: "t".into(),
            columns: vec![a, b],
            ..Default::default()
        };
        let dialect = dialect();
        let mut design = TableDesign::new(Some(table), None);
        for typed in ["", "x"] {
            design.columns[0].name = typed.into();
            design.sync_key_order();
            design.refresh(dialect.as_ref());
        }
        let names: Vec<&str> = design
            .key_order
            .iter()
            .map(|id| design.column_name(*id))
            .collect();
        assert_eq!(names, ["x", "b"]);
        let definition = design.to_definition();
        assert_eq!(definition.columns[0].key_ordinal, Some(1));
        assert_eq!(definition.columns[1].key_ordinal, Some(2));
        // A pure rename keeps the key: no drop and re-creation of it in the script.
        let key: Vec<String> = definition
            .primary_key_columns()
            .into_iter()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(key, ["x", "b"]);
        // A pure rename keeps the key: the script renames and never rebuilds it as (b, x).
        assert!(
            design.script.contains("RENAME COLUMN \"a\" TO \"x\""),
            "{}",
            design.script
        );
        assert!(!design.script.contains("PRIMARY KEY"), "{}", design.script);
    }

    #[test]
    fn removing_a_column_removes_it_everywhere() {
        let mut design = TableDesign::new(Some(original()), None);
        design.remove_column(1);
        // The index and the foreign key had only that column: they go with it.
        assert!(design.indexes.is_empty());
        assert!(design.foreign_keys.is_empty());
    }

    #[test]
    fn the_key_order_follows_the_boxes_and_can_be_changed() {
        let mut design = TableDesign::new(Some(original()), None);
        design.columns[2].is_primary_key = true;
        design.sync_key_order();
        assert_eq!(
            design.key_order,
            vec![design.columns[0].id, design.columns[2].id]
        );
        design.move_key(1, true);
        let definition = design.to_definition();
        assert_eq!(definition.columns[2].key_ordinal, Some(1));
        assert_eq!(definition.columns[0].key_ordinal, Some(2));
        design.columns[0].is_primary_key = false;
        design.sync_key_order();
        assert_eq!(design.key_order, vec![design.columns[2].id]);
    }

    #[test]
    fn missing_and_duplicate_names_stop_the_script() {
        let dialect = dialect();
        let mut design = TableDesign::new(Some(original()), None);
        // The same name as column 0 under the engine's rule (a case variant is another
        // name where quoted names keep their case).
        design.columns[2].name = "id".into();
        design.add_index();
        design.indexes[1].name = String::new();
        design.refresh(dialect.as_ref());
        assert!(design.script.is_empty());
        assert_eq!(design.limitations.len(), 2);
    }

    #[test]
    fn new_names_do_not_collide() {
        let mut design = TableDesign::new(Some(original()), None);
        design.add_index();
        design.add_index();
        assert_eq!(design.indexes[1].name, "ix_orders_2");
        assert_eq!(design.indexes[2].name, "ix_orders_3");
        design.add_foreign_key();
        assert_eq!(design.foreign_keys[1].name, "fk_orders_2");
        let i = design.add_column("TEXT".into());
        assert_eq!(design.columns[i].name, "column4");
    }

    #[test]
    fn numbering_keeps_the_identity_read_and_drops_mysql_attribute() {
        let mut column = ColumnDefinition::new("id", "INT");
        column.engine_attributes = Some("auto_increment".into());
        let row = ColumnRow::from_definition(column);
        assert!(row.is_auto_increment);
        let definition = row.to_definition(None);
        assert_eq!(definition.engine_attributes, None);
        assert_eq!(definition.identity, Some(ColumnIdentity::default()));
        assert_eq!(
            strip_auto_increment(Some("unsigned AUTO_INCREMENT")),
            Some("unsigned".into())
        );
    }
}
