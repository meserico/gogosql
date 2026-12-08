//! The table designer: the
//! columns of a table with their types, nullability, primary key (and its order), numbering,
//! computed expressions, defaults and comments; its indexes and its foreign keys. The script is
//! the engine's own, from `dialect.ddl()`: a CREATE TABLE for a new table, the ALTERs for an
//! existing one, with what the engine cannot express listed beside it. Nothing is ever run from
//! here: "Open in editor" puts the script in a SQL editor, where the user reads it and runs it.
//!
//! Renaming or removing a column follows through to the indexes, the foreign keys and the key
//! order, so none is left naming a column that no longer exists.

use super::{Document, DocumentId};
use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton, IconButton};
use egui::{Margin, RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ColumnDefinition, ForeignKeyAction,
    ForeignKeyDeferral, ForeignKeyDefinition, ForeignKeyMatch, IndexColumn, IndexDefinition,
    IndexKind, InferredColumnType, MetadataNode, TableDefinition, TableStorage,
};
use gogosql_data::Session;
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
            identity: self
                .is_auto_increment
                .then(|| self.original.identity.clone().unwrap_or_default()),
            computed_expression: trimmed(&self.computed_expression),
            is_computed_stored: self.is_computed_stored
                && !self.computed_expression.trim().is_empty(),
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DesignerTab {
    #[default]
    Structure,
    Constraints,
    Options,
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

    /// The rows an index or a foreign key can choose from: every column with a name.
    pub fn column_choices(&self) -> Vec<ColumnRef> {
        self.columns
            .iter()
            .filter(|c| !c.name.trim().is_empty())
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

    pub fn to_definition(&self) -> TableDefinition {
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
                .map(|c| {
                    let ordinal = self
                        .key_order
                        .iter()
                        .position(|k| *k == c.id)
                        .map(|p| p as u32 + 1);
                    c.to_definition(ordinal)
                })
                .collect(),
            indexes: self
                .indexes
                .iter()
                .map(|i| IndexDefinition {
                    included_columns: i.included_columns.clone(),
                    owner: i.owner.clone(),
                    name: i.name.trim().to_string(),
                    original_name: i.original_name.clone(),
                    is_unique: i.is_unique,
                    columns: i
                        .columns
                        .iter()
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
                })
                .collect(),
            foreign_keys: self
                .foreign_keys
                .iter()
                .map(|f| ForeignKeyDefinition {
                    deferral: f.deferral,
                    match_kind: f.match_kind,
                    name: f.name.trim().to_string(),
                    original_name: f.original_name.clone(),
                    columns: f
                        .pairs
                        .iter()
                        .map(|(c, _)| self.ref_name(c).to_string())
                        .collect(),
                    referenced_schema: (!f.referenced_schema.trim().is_empty())
                        .then(|| f.referenced_schema.trim().to_string()),
                    referenced_table: f.referenced_table.trim().to_string(),
                    referenced_columns: f.pairs.iter().map(|(_, r)| r.trim().to_string()).collect(),
                    on_delete: f.on_delete,
                    on_update: f.on_update,
                })
                .collect(),
            constraints: self
                .constraints
                .iter()
                .filter(|c| !c.name.trim().is_empty() || !c.body.trim().is_empty())
                .map(ConstraintRow::to_definition)
                .collect(),
        }
    }

    /// Names missing or used twice: the engine would refuse the script, so none is written.
    pub fn name_problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let mut check = |names: Vec<String>, missing: &str, duplicate: &str| {
            if names.iter().any(|n| n.is_empty()) {
                problems.push(t(missing).to_string());
            }
            let mut seen: Vec<String> = Vec::new();
            let mut reported: Vec<String> = Vec::new();
            for n in names.iter().filter(|n| !n.is_empty()) {
                let lower = n.to_lowercase();
                if seen.contains(&lower) {
                    if !reported.contains(&lower) {
                        problems.push(tf(duplicate, &[n]));
                        reported.push(lower);
                    }
                } else {
                    seen.push(lower);
                }
            }
        };
        check(
            self.columns
                .iter()
                .map(|c| c.name.trim().to_string())
                .collect(),
            "Designer_ColumnNameMissing",
            "Designer_ColumnNameDuplicate",
        );
        check(
            self.indexes
                .iter()
                .map(|i| i.name.trim().to_string())
                .collect(),
            "Designer_IndexNameMissing",
            "Designer_IndexNameDuplicate",
        );
        check(
            self.foreign_keys
                .iter()
                .map(|f| f.name.trim().to_string())
                .collect(),
            "Designer_ForeignKeyNameMissing",
            "Designer_ForeignKeyNameDuplicate",
        );
        check(
            self.constraints
                .iter()
                .filter(|c| !c.body.trim().is_empty() || !c.name.trim().is_empty())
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
        let problems = self.name_problems();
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
        let schema = (!schema.is_empty()).then_some(schema);
        let name = self.table_name.trim();
        let mut node = MetadataNode::new(
            name.to_string(),
            name.to_string(),
            gogosql_abstractions::MetadataNodeKind::Table,
        );
        node.schema_name = schema.map(str::to_string);
        node.qualified_name = Some(dialect.qualified_name(schema, name));
        node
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
                    admin.set_table_option(dialect, &node, *kind, value),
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

/// The grid header captions each field of a column row is named after.
const FIELD_KEYS: [&str; 9] = [
    "Query_Grid_Column",
    "Designer_Type",
    "Designer_Nullable",
    "Designer_PrimaryKey",
    "Designer_AutoIncrement",
    "Designer_Default",
    "Designer_Computed",
    "Designer_Stored",
    "Designer_Comment",
];

/// The accessible names of every field of the column grid ("Type of id"…), built when a
/// column's name (or the language) changes rather than for every field of every frame.
#[derive(Debug, Default)]
pub struct FieldNames {
    /// Per row: the column name the names were built for, and one name per [`FIELD_KEYS`].
    rows: Vec<(String, [String; FIELD_KEYS.len()])>,
}

impl FieldNames {
    /// Brings row `index` up to date with `name`.
    fn sync(&mut self, index: usize, name: &str) {
        if self.rows.len() <= index {
            self.rows.resize_with(index + 1, Default::default);
        }
        let row = &mut self.rows[index];
        if row.0 != name || row.1[0].is_empty() {
            row.0 = name.to_string();
            row.1 = FIELD_KEYS.map(|key| tf("Designer_ColumnField", &[&t(key), &name]));
        }
    }

    /// The name of field `key` of row `index` (synced first).
    fn get(&self, index: usize, key: &str) -> &str {
        let at = FIELD_KEYS.iter().position(|k| *k == key).unwrap_or(0);
        self.rows.get(index).map_or("", |r| r.1[at].as_str())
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
    selected_column: Option<usize>,
    started: bool,
    /// The engine's column types, read once: the dialect does not change under a document.
    types: Vec<String>,
    /// The highlighted script, laid out once per script revision, theme and wrap width.
    script_galley: Option<((u64, bool, u32), Arc<egui::Galley>)>,
    /// The column grid's accessible names.
    field_names: FieldNames,
    /// The type a new column starts with, and the table options the engine has: both fixed
    /// for the session, read once.
    text_type: String,
    option_kinds: Vec<gogosql_data::admin::TableOptionKind>,
    /// Raised by the Apply dialog once the script ran; the designer then reads the table again.
    applied: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The user's design while the table is read again after an apply that stopped partway:
    /// once read, the design is diffed against what the server has now ([`TableDesign::rebase`]).
    rebasing: Option<TableDesign>,
    tab: DesignerTab,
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
        let types = Self::column_types(&session);
        let text_type = Self::text_type(&session);
        let option_kinds = session.provider().admin().table_option_kinds();
        Self {
            id,
            session,
            node: Some(node),
            design: None,
            loading: None,
            cannot_read: false,
            message: None,
            selected_column: None,
            started: false,
            types,
            script_galley: None,
            field_names: FieldNames::default(),
            text_type,
            option_kinds,
            applied: Default::default(),
            rebasing: None,
            tab,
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
        let types = Self::column_types(&session);
        let text_type = Self::text_type(&session);
        let option_kinds = session.provider().admin().table_option_kinds();
        Self {
            id,
            session,
            node: None,
            design: Some(design),
            loading: None,
            cannot_read: false,
            message: None,
            selected_column: Some(0),
            started: true,
            types,
            script_galley: None,
            field_names: FieldNames::default(),
            text_type,
            option_kinds,
            applied: Default::default(),
            rebasing: None,
            tab: DesignerTab::Structure,
        }
    }

    /// The script the design writes now (empty while the table is read).
    pub fn script(&self) -> &str {
        self.design.as_ref().map_or("", |d| d.script.as_str())
    }

    fn text_type(session: &Session) -> String {
        let dialect = session.dialect();
        dialect
            .ddl()
            .suggest_type_name(dialect.as_ref(), InferredColumnType::Text)
    }

    fn column_types(session: &Session) -> Vec<String> {
        session
            .dialect()
            .ddl()
            .column_types()
            .iter()
            .map(|s| s.to_string())
            .collect()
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

    /// The script stopped partway and what ran stayed: the table is read again (under the
    /// name the design gives it, or the one it had if the rename did not run) and the design
    /// kept, diffed against it, so the next Apply runs only what is left.
    fn reread_after_partial_apply(&mut self, state: &mut AppState) {
        let Some(design) = self.design.take() else {
            return;
        };
        self.session.invalidate(None);
        let dialect = self.session.dialect();
        let mut nodes = vec![design.target_node(dialect.as_ref())];
        if let Some(original) = &design.original {
            let schema = original.schema_name.as_deref();
            let mut node = MetadataNode::new(
                original.name.clone(),
                original.name.clone(),
                gogosql_abstractions::MetadataNodeKind::Table,
            );
            node.schema_name = schema.map(str::to_string);
            node.qualified_name = Some(dialect.qualified_name(schema, &original.name));
            nodes.push(node);
        }
        nodes.extend(self.node.clone());
        self.node = nodes.first().cloned();
        self.rebasing = Some(design);
        self.read(state, nodes);
    }

    fn open_script(&mut self, state: &mut AppState) {
        let Some(design) = &self.design else { return };
        if !design.script.trim().is_empty() {
            let name = if design.table_name.trim().is_empty() {
                t("Designer_NewTable").to_string()
            } else {
                design.table_name.trim().to_string()
            };
            state.send(AppCommand::NewQuery(EditorRequest {
                session: Some(self.session.clone()),
                sql: Some(design.script.clone()),
                title: Some(tf("Editor_ScriptTitle", &[&name])),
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

    /// The column grid. A rename needs no follow-up: the key, the indexes and the foreign keys
    /// hold row ids, so they show and write the new name at once.
    pub fn columns_ui(
        design: &mut TableDesign,
        ui: &mut Ui,
        types: &[String],
        ddl: &dyn DdlGenerator,
        selected: &mut Option<usize>,
        names: &mut FieldNames,
    ) -> bool {
        let p = Palette::of(ui.ctx());
        let mut changed = false;
        let mut remove = None;
        let mut moved = None;
        egui::Grid::new("designer_columns")
            // Eight captions and the buttons' cell (Stored sits inside the Computed cell).
            .num_columns(9)
            .striped(true)
            .spacing([8.0, 4.0])
            .show(ui, |ui| {
                let header = |ui: &mut Ui, text: String| {
                    ui.label(RichText::new(text).size(12.0).color(p.muted));
                };
                header(ui, t("Query_Grid_Column").to_string());
                header(ui, t("Designer_Type").to_string());
                header(ui, t("Designer_Nullable").to_string());
                header(ui, t("Designer_PrimaryKey").to_string());
                header(ui, t("Designer_AutoIncrement").to_string());
                header(ui, t("Designer_Default").to_string());
                header(ui, t("Designer_Computed").to_string());
                header(ui, t("Designer_Comment").to_string());
                header(ui, String::new());
                ui.end_row();
                let count = design.columns.len();
                for (index, column) in design.columns.iter_mut().enumerate() {
                    // The captions are the grid header, so each field is named after its
                    // header and the column's name for a screen reader.
                    names.sync(index, &column.name);
                    let r = widgets::name_field(
                        ui.add_sized([140.0, 24.0], egui::TextEdit::singleline(&mut column.name)),
                        names.get(index, "Query_Grid_Column"),
                    );
                    if r.gained_focus() {
                        *selected = Some(index);
                    }
                    changed |= r.changed();
                    changed |= widgets::editable_combo(
                        ui,
                        ("designer_type", index),
                        names.get(index, "Designer_Type"),
                        &mut column.type_name,
                        types,
                        150.0,
                    );
                    ui.add_enabled_ui(!column.is_primary_key, |ui| {
                        changed |= widgets::name_checkbox(
                            ui,
                            &mut column.is_nullable,
                            names.get(index, "Designer_Nullable"),
                        )
                        .changed();
                    });
                    changed |= widgets::name_checkbox(
                        ui,
                        &mut column.is_primary_key,
                        names.get(index, "Designer_PrimaryKey"),
                    )
                    .changed();
                    ui.horizontal(|ui| {
                        changed |= widgets::name_checkbox(
                            ui,
                            &mut column.is_auto_increment,
                            names.get(index, "Designer_AutoIncrement"),
                        )
                        .changed();
                        if let Some(problem) = column.auto_increment_problem(ddl) {
                            ui.label(RichText::new(icons::WARNING).color(p.warning))
                                .on_hover_text(problem);
                        }
                    });
                    changed |= widgets::name_field(
                        ui.add_sized(
                            [100.0, 24.0],
                            egui::TextEdit::singleline(&mut column.default_expression)
                                .code_editor(),
                        ),
                        names.get(index, "Designer_Default"),
                    )
                    .changed();
                    ui.horizontal(|ui| {
                        changed |= widgets::name_field(
                            ui.add_sized(
                                [110.0, 24.0],
                                egui::TextEdit::singleline(&mut column.computed_expression)
                                    .code_editor()
                                    .hint_text(t("Designer_ComputedHint")),
                            ),
                            names.get(index, "Designer_Computed"),
                        )
                        .changed();
                        ui.add_enabled_ui(!column.computed_expression.trim().is_empty(), |ui| {
                            changed |= widgets::name_checkbox(
                                ui,
                                &mut column.is_computed_stored,
                                names.get(index, "Designer_Stored"),
                            )
                            .on_hover_text(t("Designer_Stored"))
                            .changed();
                        });
                    });
                    changed |= widgets::name_field(
                        ui.add_sized(
                            [140.0, 24.0],
                            egui::TextEdit::singleline(&mut column.comment),
                        ),
                        names.get(index, "Designer_Comment"),
                    )
                    .changed();
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                IconButton::new(icons::ARROW_UP, t("Designer_MoveUp"))
                                    .enabled(index > 0),
                            )
                            .clicked()
                        {
                            moved = Some((index, true));
                        }
                        if ui
                            .add(
                                IconButton::new(icons::ARROW_DOWN, t("Designer_MoveDown"))
                                    .enabled(index + 1 < count),
                            )
                            .clicked()
                        {
                            moved = Some((index, false));
                        }
                        if ui
                            .add(
                                IconButton::new(icons::DELETE, t("Designer_RemoveThisColumn"))
                                    .danger(),
                            )
                            .clicked()
                        {
                            remove = Some(index);
                        }
                    });
                    ui.end_row();
                }
            });
        if let Some((index, up)) = moved {
            design.move_column(index, up);
            changed = true;
        }
        if let Some(index) = remove {
            design.remove_column(index);
            changed = true;
        }
        changed
    }

    /// The Constraints tab. `unread_reason`: why the table's existing CHECK constraints are not
    /// listed (the engine's catalogue cannot report them), shown under the hint for a table
    /// that exists.
    pub fn constraints_ui(
        design: &mut TableDesign,
        ui: &mut Ui,
        unread_reason: Option<&str>,
    ) -> bool {
        let p = Palette::of(ui.ctx());
        let mut changed = false;
        widgets::hint(ui, t("Designer_Constraints_Hint"));
        if let Some(reason) = unread_reason.filter(|_| design.is_existing()) {
            ui.label(RichText::new(t(reason)).size(12.0).color(p.warning));
        }
        ui.horizontal(|ui| {
            if widgets::button(ui, Some(icons::PLUS), t("Designer_AddCheck")).clicked() {
                design.add_constraint(false);
                changed = true;
            }
            if widgets::button(ui, Some(icons::PLUS), t("Designer_AddUnique")).clicked() {
                design.add_constraint(true);
                changed = true;
            }
        });
        ui.add_space(6.0);
        let mut removed = None;
        egui::Grid::new("designer_constraints")
            .num_columns(4)
            .spacing([8.0, 6.0])
            .striped(true)
            .show(ui, |ui| {
                ui.label(RichText::new(t("Designer_Constraint_Kind")).color(p.muted));
                ui.label(RichText::new(t("Designer_Constraint_Name")).color(p.muted));
                ui.label(RichText::new(t("Designer_Constraint_Body")).color(p.muted));
                ui.label("");
                ui.end_row();
                for (index, row) in design.constraints.iter_mut().enumerate() {
                    let kind = if row.is_unique { "UNIQUE" } else { "CHECK" };
                    ui.label(RichText::new(kind).monospace());
                    changed |= widgets::name_field(
                        ui.add(egui::TextEdit::singleline(&mut row.name).desired_width(180.0)),
                        t("Designer_Constraint_Name"),
                    )
                    .changed();
                    let hint = if row.is_unique {
                        t("Designer_UniqueColumnsHint")
                    } else {
                        t("Designer_CheckHint")
                    };
                    changed |= widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut row.body)
                                .hint_text(hint)
                                .desired_width(360.0),
                        ),
                        t("Designer_Constraint_Body"),
                    )
                    .changed();
                    if ui
                        .add(IconButton::new(icons::CLOSE, t("Query_RemoveRow")).color(p.muted))
                        .clicked()
                    {
                        removed = Some(index);
                    }
                    ui.end_row();
                }
            });
        if let Some(index) = removed {
            design.constraints.remove(index);
            changed = true;
        }
        changed
    }

    pub fn options_ui(
        design: &mut TableDesign,
        ui: &mut Ui,
        kinds: &[gogosql_data::admin::TableOptionKind],
        ddl: &dyn DdlGenerator,
    ) -> bool {
        let mut changed = false;
        // Storage: offered where the engine has it, shown disabled with the reason elsewhere.
        let unsupported = ddl.table_storage_unsupported();
        ui.add_enabled_ui(unsupported.is_none(), |ui| {
            ui.horizontal(|ui| {
                changed |= ui
                    .checkbox(
                        &mut design.storage.without_rowid,
                        t("Designer_WithoutRowid"),
                    )
                    .changed();
                changed |= ui
                    .checkbox(&mut design.storage.strict, t("Designer_Strict"))
                    .changed();
            });
        });
        if let Some(reason) = unsupported {
            widgets::hint(ui, t(reason));
        }
        widgets::field(ui, t("Designer_TableComment"), None, |ui| {
            changed |= widgets::name_field(
                ui.add(
                    egui::TextEdit::multiline(&mut design.comment)
                        .desired_rows(2)
                        .desired_width(480.0),
                ),
                t("Designer_TableComment"),
            )
            .changed();
        });
        if kinds.is_empty() {
            widgets::hint(ui, t("Designer_NoTableOptions"));
        }
        for kind in kinds {
            if !design.options.iter().any(|(k, _)| k == kind) {
                design.options.push((*kind, String::new()));
            }
            if let Some((_, value)) = design.options.iter_mut().find(|(k, _)| k == kind) {
                widgets::field(ui, t(kind.label_key()), None, |ui| {
                    changed |= widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(value)
                                .hint_text(t("Designer_OptionUnchanged"))
                                .desired_width(240.0),
                        ),
                        t(kind.label_key()),
                    )
                    .changed();
                });
            }
        }
        changed
    }

    fn key_order_ui(design: &mut TableDesign, ui: &mut Ui) -> bool {
        let p = Palette::of(ui.ctx());
        if design.key_order.len() < 2 {
            return false;
        }
        let mut moved = None;
        ui.label(RichText::new(t("Designer_KeyOrder")).family(theme::semibold_family()));
        widgets::hint(ui, t("Designer_KeyOrderHint"));
        let count = design.key_order.len();
        for (index, id) in design.key_order.iter().enumerate() {
            let name = design.column_name(*id);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{}.", index + 1)).color(p.muted));
                ui.label(format!("{}  {name}", icons::KEY));
                if ui
                    .add(IconButton::new(icons::ARROW_UP, t("Designer_MoveUp")).enabled(index > 0))
                    .clicked()
                {
                    moved = Some((index, true));
                }
                if ui
                    .add(
                        IconButton::new(icons::ARROW_DOWN, t("Designer_MoveDown"))
                            .enabled(index + 1 < count),
                    )
                    .clicked()
                {
                    moved = Some((index, false));
                }
            });
        }
        if let Some((index, up)) = moved {
            design.move_key(index, up);
            return true;
        }
        false
    }

    pub fn indexes_ui(design: &mut TableDesign, ui: &mut Ui) -> bool {
        let p = Palette::of(ui.ctx());
        let choices = design.column_choices();
        let first = design.first_column();
        // The rows' current names, for the combo boxes (an index cannot borrow the design).
        let label = column_labels(design);
        let mut changed = false;
        let mut remove = None;
        if design.indexes.is_empty() {
            ui.label(RichText::new(t("Designer_NoIndexes")).color(p.muted));
        }
        for (index, row) in design.indexes.iter_mut().enumerate() {
            widgets::card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                // An index that cannot be written back is shown as read, with the reason; only
                // removing it stays possible.
                if let Some(reason) = &row.read_only_reason {
                    ui.label(RichText::new(tf(reason, &[&row.name])).color(p.muted));
                }
                let locked = row.read_only_reason.is_some();
                ui.horizontal(|ui| {
                    ui.label(t("Designer_IndexName"));
                    changed |= widgets::name_field(
                        ui.add_enabled(
                            !locked,
                            egui::TextEdit::singleline(&mut row.name).desired_width(200.0),
                        ),
                        t("Designer_IndexName"),
                    )
                    .changed();
                    if row.kind == IndexKind::Plain {
                        changed |= ui
                            .add_enabled(
                                !locked,
                                egui::Checkbox::new(&mut row.is_unique, t("Designer_Unique")),
                            )
                            .changed();
                    } else {
                        // FULLTEXT / SPATIAL: SQL keywords, kept as read.
                        ui.label(RichText::new(row.kind.keyword()).strong());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(IconButton::new(icons::DELETE, t("Designer_RemoveIndex")).danger())
                            .clicked()
                        {
                            remove = Some(index);
                        }
                    });
                });
                let mut remove_column = None;
                let mut moved = None;
                let count = row.columns.len();
                for (ci, part) in row.columns.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!locked, |ui| {
                            ui.add_space(16.0);
                            match &part.expression {
                                Some(expression) => {
                                    ui.label(RichText::new(format!("({expression})")).monospace());
                                }
                                None => {
                                    changed |= widgets::combo(
                                        ui,
                                        ("ix_col", index, ci),
                                        t("Detail_Column"),
                                        &mut part.column,
                                        &choices,
                                        180.0,
                                        &label,
                                    );
                                }
                            }
                            if let Some(length) = part.prefix_length {
                                ui.label(format!("({length})"));
                            }
                            changed |= ui
                                .checkbox(&mut part.descending, t("Designer_Descending"))
                                .changed();
                            if ui
                                .add(
                                    IconButton::new(icons::ARROW_UP, t("Designer_MoveUp"))
                                        .enabled(ci > 0),
                                )
                                .clicked()
                            {
                                moved = Some((ci, ci - 1));
                            }
                            if ui
                                .add(
                                    IconButton::new(icons::ARROW_DOWN, t("Designer_MoveDown"))
                                        .enabled(ci + 1 < count),
                                )
                                .clicked()
                            {
                                moved = Some((ci, ci + 1));
                            }
                            if ui
                                .add(IconButton::new(icons::CLOSE, t("Designer_RemoveColumn")))
                                .clicked()
                            {
                                remove_column = Some(ci);
                            }
                        });
                    });
                }
                // The order of an index is part of it: (a, b) and (b, a) serve different queries.
                if let Some((a, b)) = moved {
                    row.columns.swap(a, b);
                    changed = true;
                }
                if let Some(ci) = remove_column {
                    row.columns.remove(ci);
                    changed = true;
                }
                if !locked
                    && ui
                        .small_button(format!("{}  {}", icons::PLUS, t("Designer_AddIndexColumn")))
                        .clicked()
                {
                    row.columns.push(IndexPart::column(first.clone()));
                    changed = true;
                }
            });
            ui.add_space(4.0);
        }
        if let Some(index) = remove {
            design.indexes.remove(index);
            changed = true;
        }
        changed
    }

    pub fn foreign_keys_ui(design: &mut TableDesign, ui: &mut Ui, ddl: &dyn DdlGenerator) -> bool {
        let deferral_unsupported = ddl.foreign_key_deferral_unsupported();
        let matches = ddl.foreign_key_matches();
        // An engine with a single kind has no MATCH clause: the combo is disabled with the reason.
        let match_unsupported = (matches.len() <= 1).then_some("Designer_MatchUnsupported");
        let p = Palette::of(ui.ctx());
        let choices = design.column_choices();
        let first = design.first_column();
        let label = column_labels(design);
        let mut changed = false;
        let mut remove = None;
        if design.foreign_keys.is_empty() {
            ui.label(RichText::new(t("Designer_NoForeignKeys")).color(p.muted));
        }
        for (index, key) in design.foreign_keys.iter_mut().enumerate() {
            widgets::card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(t("Designer_ForeignKeyName"));
                    changed |= widgets::name_field(
                        ui.add(egui::TextEdit::singleline(&mut key.name).desired_width(180.0)),
                        t("Designer_ForeignKeyName"),
                    )
                    .changed();
                    ui.label(t("Designer_ReferencedTable"));
                    changed |= widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut key.referenced_schema)
                                .hint_text(t("Designer_Schema"))
                                .desired_width(90.0),
                        ),
                        t("Designer_Schema"),
                    )
                    .changed();
                    ui.label(".");
                    changed |= widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut key.referenced_table)
                                .desired_width(140.0),
                        ),
                        t("Designer_ReferencedTable"),
                    )
                    .changed();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                IconButton::new(icons::DELETE, t("Designer_RemoveForeignKey"))
                                    .danger(),
                            )
                            .clicked()
                        {
                            remove = Some(index);
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(t("Designer_OnDelete"));
                    changed |= widgets::combo(
                        ui,
                        ("fk_del", index),
                        t("Designer_OnDelete"),
                        &mut key.on_delete,
                        &ForeignKeyAction::ALL,
                        150.0,
                        |a| t(a.key()).to_string(),
                    );
                    ui.label(t("Designer_OnUpdate"));
                    changed |= widgets::combo(
                        ui,
                        ("fk_upd", index),
                        t("Designer_OnUpdate"),
                        &mut key.on_update,
                        &ForeignKeyAction::ALL,
                        150.0,
                        |a| t(a.key()).to_string(),
                    );
                });
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(deferral_unsupported.is_none(), |ui| {
                        ui.label(t("Designer_Deferral"));
                        changed |= widgets::combo(
                            ui,
                            ("fk_defer", index),
                            t("Designer_Deferral"),
                            &mut key.deferral,
                            &ForeignKeyDeferral::ALL,
                            200.0,
                            |d| t(d.key()).to_string(),
                        );
                    })
                    .response
                    .on_disabled_hover_text(deferral_unsupported.map(t).unwrap_or_default());
                    ui.add_enabled_ui(match_unsupported.is_none(), |ui| {
                        ui.label(t("Designer_Match"));
                        changed |= widgets::combo(
                            ui,
                            ("fk_match", index),
                            t("Designer_Match"),
                            &mut key.match_kind,
                            matches,
                            120.0,
                            |m| t(m.key()).to_string(),
                        );
                    })
                    .response
                    .on_disabled_hover_text(match_unsupported.map(t).unwrap_or_default());
                });
                let mut remove_pair = None;
                for (pi, (column, referenced)) in key.pairs.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.add_space(16.0);
                        changed |= widgets::combo(
                            ui,
                            ("fk_col", index, pi),
                            t("Detail_Column"),
                            column,
                            &choices,
                            160.0,
                            &label,
                        );
                        ui.label("→");
                        changed |= widgets::name_field(
                            ui.add(
                                egui::TextEdit::singleline(referenced)
                                    .hint_text(t("Designer_ReferencedColumn"))
                                    .desired_width(160.0),
                            ),
                            t("Designer_ReferencedColumn"),
                        )
                        .changed();
                        if ui
                            .add(IconButton::new(icons::CLOSE, t("Designer_RemoveColumn")))
                            .clicked()
                        {
                            remove_pair = Some(pi);
                        }
                    });
                }
                if let Some(pi) = remove_pair {
                    key.pairs.remove(pi);
                    changed = true;
                }
                if ui
                    .small_button(format!(
                        "{}  {}",
                        icons::PLUS,
                        t("Designer_AddForeignKeyPair")
                    ))
                    .clicked()
                {
                    key.pairs.push((first.clone(), String::new()));
                    changed = true;
                }
            });
            ui.add_space(4.0);
        }
        if let Some(index) = remove {
            design.foreign_keys.remove(index);
            changed = true;
        }
        changed
    }
}

/// The text of a column choice in the index and foreign-key combo boxes, from the rows' names
/// taken once per frame (the boxes edit rows of the design they would otherwise borrow).
fn column_labels(design: &TableDesign) -> impl Fn(&ColumnRef) -> String + use<> {
    let names: Vec<(ColumnId, String)> = design
        .columns
        .iter()
        .map(|c| (c.id, c.name.trim().to_string()))
        .collect();
    move |column| match column {
        ColumnRef::Column(id) => names
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, n)| n.clone())
            .unwrap_or_default(),
        ColumnRef::Other(name) => name.clone(),
    }
}

impl Document for TableDesignerDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::TableDesigner {
            connection_id: super::connection_id(&self.session),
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

    fn session(&self) -> Option<Arc<Session>> {
        Some(self.session.clone())
    }

    fn relocalize(&mut self) {
        // The limitations are sentences in the user's language, written with the script.
        let dialect = self.session.dialect();
        if let Some(d) = &mut self.design {
            d.refresh(dialect.as_ref());
        }
        self.field_names = FieldNames::default();
    }

    /// Ctrl+S: the designer saves nothing itself, so it opens the script that would.
    fn on_action(&mut self, action: &str, state: &mut AppState) {
        match action {
            "save" => self.open_script(state),
            REREAD => self.reread_after_partial_apply(state),
            _ => {}
        }
    }

    fn on_close(&mut self, _state: &mut AppState) {
        if let Some(p) = self.loading.take() {
            p.cancel();
        }
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if !std::mem::replace(&mut self.started, true) {
            self.start(state);
        }
        // The Apply dialog ran the script: the table is read again, under the name the design
        // now gives it (a rename or a new table), so the designer shows what the server has
        // and further edits diff against it instead of creating the table again.
        if self
            .applied
            .swap(false, std::sync::atomic::Ordering::SeqCst)
            && let Some(design) = self.design.take()
        {
            self.node = Some(design.target_node(self.session.dialect().as_ref()));
            self.cannot_read = false;
            self.selected_column = None;
            self.start(state);
        }
        if let Some(result) = take_finished(&mut self.loading) {
            match result {
                Ok(Some(definition)) if self.rebasing.is_some() => {
                    let dialect = self.session.dialect();
                    let mut design = self.rebasing.take().unwrap_or_default();
                    design.rebase(definition, dialect.as_ref());
                    self.node = Some(design.target_node(dialect.as_ref()));
                    self.message = Some(t("Designer_PartlyApplied").to_string());
                    self.design = Some(design);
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
                // The table could not be read again: the design stays as it was.
                Ok(None) | Err(_) if self.rebasing.is_some() => {
                    self.design = self.rebasing.take();
                    self.message = Some(t("Designer_PartlyApplied").to_string());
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
        if self.loading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            widgets::placeholder(ui, t("Metadata_Loading"));
            return;
        }
        if self.cannot_read {
            widgets::placeholder(ui, t("Designer_CannotRead"));
            return;
        }
        let dialect = self.session.dialect();
        let Some(design) = &mut self.design else {
            return;
        };
        let mut changed = false;
        let mut open_script = false;
        let mut apply = false;

        widgets::toolbar(ui, |ui| {
            ui.label(
                RichText::new(t("Designer_Schema"))
                    .size(12.0)
                    .color(p.muted),
            );
            changed |= widgets::name_field(
                ui.add_enabled(
                    !design.is_existing(),
                    egui::TextEdit::singleline(&mut design.schema_name).desired_width(110.0),
                ),
                t("Designer_Schema"),
            )
            .changed();
            ui.label(
                RichText::new(t("Designer_TableName"))
                    .size(12.0)
                    .color(p.muted),
            );
            changed |= widgets::name_field(
                ui.add(egui::TextEdit::singleline(&mut design.table_name).desired_width(200.0)),
                t("Designer_TableName"),
            )
            .changed();
            widgets::toolbar_separator(ui);
            if widgets::button(ui, Some(icons::PLUS), t("Designer_AddColumn")).clicked() {
                let index = design.add_column(self.text_type.clone());
                self.selected_column = Some(index);
                changed = true;
            }
            if widgets::button(ui, Some(icons::INDEX), t("Designer_AddIndex")).clicked() {
                design.add_index();
                changed = true;
            }
            if widgets::button(ui, Some(icons::LINK), t("Designer_AddForeignKey")).clicked() {
                design.add_foreign_key();
                changed = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Apply directly: the script is previewed, then run.
                let can_apply = !design.script.trim().is_empty();
                if ui
                    .add(
                        AccentButton::new(t("Designer_Apply"))
                            .icon(icons::PLAY)
                            .enabled(can_apply),
                    )
                    .clicked()
                {
                    apply = true;
                }
                if ui
                    .add(egui::Button::new(format!(
                        "{}  {}",
                        icons::SQL_FILE,
                        t("Designer_OpenScript")
                    )))
                    .clicked()
                {
                    open_script = true;
                }
            });
        });

        let available = ui.available_height();
        egui::Panel::bottom(egui::Id::unique(("designer_script", self.id)))
            .resizable(true)
            .default_size(available * 0.32)
            .frame(
                egui::Frame::new()
                    .fill(p.surface_alt)
                    .inner_margin(Margin::same(10)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("Designer_Script")).family(theme::semibold_family()));
                    if let Some(message) = &self.message {
                        ui.label(RichText::new(message).color(p.warning));
                    }
                });
                if !design.limitations.is_empty() {
                    egui::Frame::new()
                        .fill(p.warning.gamma_multiply(0.12))
                        .corner_radius(6)
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!(
                                    "{}  {}",
                                    icons::WARNING,
                                    t("Designer_Limitations")
                                ))
                                .color(p.warning),
                            );
                            for limitation in &design.limitations {
                                ui.add(egui::Label::new(format!("• {limitation}")).wrap());
                            }
                        });
                }
                egui::ScrollArea::both()
                    .id_salt(("designer_script_scroll", self.id))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Read-only: the script is generated from the design, edits would be lost.
                        let mut script: &str = &design.script;
                        let script_galley = &mut self.script_galley;
                        let revision = design.revision;
                        let response = ui.add(
                            egui::TextEdit::multiline(&mut script)
                                .code_editor()
                                .interactive(true)
                                .desired_width(f32::INFINITY)
                                .layouter(
                                    &mut |ui: &Ui, text: &dyn egui::TextBuffer, wrap: f32| {
                                        let key =
                                            (revision, ui.visuals().dark_mode, wrap.to_bits());
                                        match script_galley {
                                            Some((k, galley)) if *k == key => galley.clone(),
                                            _ => {
                                                let keywords =
                                                    crate::editor::highlight::Keywords::new(
                                                        dialect.keywords().iter().copied(),
                                                    );
                                                let mut job = crate::editor::highlight::layout_job(
                                                    text.as_str(),
                                                    &keywords,
                                                    None,
                                                    Palette::of(ui.ctx()),
                                                    egui::FontId::monospace(13.0),
                                                    &[],
                                                    None,
                                                );
                                                job.wrap.max_width = wrap;
                                                let galley = ui.fonts_mut(|f| f.layout_job(job));
                                                *script_galley = Some((key, galley.clone()));
                                                galley
                                            }
                                        }
                                    },
                                ),
                        );
                        widgets::name_field(response, t("Designer_Script"));
                    });
            });

        ui.horizontal(|ui| {
            ui.add_space(10.0);
            for (tab, key) in [
                (DesignerTab::Structure, "Designer_Tab_Structure"),
                (DesignerTab::Constraints, "Designer_Tab_Constraints"),
                (DesignerTab::Options, "Designer_Tab_Options"),
            ] {
                if ui.selectable_label(self.tab == tab, t(key)).clicked() {
                    self.tab = tab;
                }
            }
        });
        let tab = self.tab;
        let unread_reason = self.session.dialect().ddl().unread_constraints_reason();
        // Every grid, combo box and list below takes its id from this scope, so two designers
        // docked side by side never share popups or scroll state.
        let doc = self.id;
        egui::ScrollArea::vertical()
            .id_salt(("designer_body", doc))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.push_id(doc, |ui| {
                    egui::Frame::new()
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            if tab == DesignerTab::Constraints {
                                changed |= Self::constraints_ui(design, ui, unread_reason);
                                return;
                            }
                            if tab == DesignerTab::Options {
                                changed |=
                                    Self::options_ui(design, ui, &self.option_kinds, dialect.ddl());
                                return;
                            }
                            if Self::columns_ui(
                                design,
                                ui,
                                &self.types,
                                dialect.ddl(),
                                &mut self.selected_column,
                                &mut self.field_names,
                            ) {
                                // The key list follows the key boxes; it only needs rebuilding when they move.
                                design.sync_key_order();
                                changed = true;
                            }
                            ui.add_space(8.0);
                            changed |= Self::key_order_ui(design, ui);
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!(
                                    "{}  {}",
                                    icons::INDEX,
                                    t("Designer_Indexes")
                                ))
                                .family(theme::semibold_family())
                                .size(14.0),
                            );
                            changed |= Self::indexes_ui(design, ui);
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!(
                                    "{}  {}",
                                    icons::LINK,
                                    t("Designer_ForeignKeys")
                                ))
                                .family(theme::semibold_family())
                                .size(14.0),
                            );
                            changed |= Self::foreign_keys_ui(design, ui, dialect.ddl());
                        })
                });
            });

        if changed {
            design.edited = true;
            design.refresh(dialect.as_ref());
            if !design.script.is_empty() {
                self.message = None;
            }
        }
        if open_script {
            self.open_script(state);
        }
        if apply && let Some(design) = &self.design {
            let name = if design.table_name.trim().is_empty() {
                t("Designer_NewTable").to_string()
            } else {
                design.table_name.trim().to_string()
            };
            state.send(
                crate::admin::apply_sql::ApplySql::new(
                    self.session.clone(),
                    tf("Editor_ScriptTitle", &[&name]),
                    design.script.clone(),
                )
                .rollback_on_error(design.script_atomic)
                .signal(self.applied.clone())
                .on_partial(vec![AppCommand::DocumentAction {
                    id: self.id,
                    action: REREAD,
                }])
                .boxed(),
            );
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
        design.columns[2].name = "ID".into();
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
