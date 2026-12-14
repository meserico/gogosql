//! DDL from a table design.
//!
//! Template Method: [`DdlGenerator::generate_create`] and [`DdlGenerator::generate_alter`] are the
//! template methods, written once over a set of overridable hooks (`column_clause`,
//! `append_alter_column`, `drop_index_statement`, ...). An engine implements the trait for its own
//! struct and overrides only the hooks where it differs from the standard. Every default body
//! lives in the [`ansi`] module as a free function, so an override can still call the shared step with `ansi::column_clause(self, dialect, column)`.
//!
//! Engines diverge most in how they change an existing column, so that step is the one each
//! engine is most likely to override; creating a table is close enough to identical everywhere to
//! be written once.

use crate::Dialect;
use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, DdlLimitation, DdlScript, ForeignKeyAction,
    ForeignKeyDeferral, ForeignKeyDefinition, ForeignKeyMatch, IndexDefinition, InferredColumnType,
    TableConstraintDefinition, TableConstraintKind, TableDefinition,
};

/// Which half of an ALTER a key or index hook is asked for.
///
/// Emitting every foreign key and index change after the column changes would fail on engines
/// that refuse to drop a column an index or a key still uses, so the template asks for the drops before any column is touched and for the creates after every column exists
/// under its final name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlterPhase {
    /// Drop the keys or indexes that go away or change; runs before the column changes.
    BeforeColumns,
    /// Create the keys or indexes that are new or changed; runs after the column changes.
    AfterColumns,
}

/// DDL generation for one engine. See the module documentation for the pattern.
pub trait DdlGenerator: Send + Sync {
    // ---- designer facts ------------------------------------------------------------------------

    /// Types offered by the designer's type box.
    fn column_types(&self) -> &[&'static str];

    /// Whether this engine can number a column by itself. The standard says GENERATED AS
    /// IDENTITY, which PostgreSQL and Oracle both take.
    fn supports_auto_increment(&self) -> bool {
        true
    }

    /// MySQL and SQLite number only a single-column primary key.
    fn auto_increment_needs_primary_key(&self) -> bool {
        false
    }

    /// The type a numbered column must have (SQLite: INTEGER); `None` when any will do.
    fn auto_increment_type_name(&self) -> Option<&'static str> {
        None
    }

    /// Whether a numbered column takes its first value and step (`START WITH` / `INCREMENT
    /// BY`, `IDENTITY(seed, step)`); the designer offers them only where it does.
    fn supports_identity_options(&self) -> bool {
        true
    }

    /// Whether a computed column is either stored or computed on reading, at the user's
    /// choice; the designer offers the choice only where it is one.
    fn supports_computed_storage_choice(&self) -> bool {
        true
    }

    /// Whether a column can carry a collation of its own that the catalogue reads back; the
    /// designer offers the Collation field only where it does.
    fn supports_column_collation(&self) -> bool {
        true
    }

    /// Why this server refuses a column collation the engine otherwise takes, as a localization
    /// key (Oracle without `MAX_STRING_SIZE = EXTENDED`); `None` where it takes one. The
    /// designer shows the Collation field disabled with it, and the script reports it as a
    /// limitation instead of writing `COLLATE`.
    fn column_collation_unavailable(&self) -> Option<&'static str> {
        None
    }

    /// The `COLLATE` clause of a column (starts with a space). The name is written as read from
    /// the catalogue; an engine whose collation names are identifiers quotes it.
    fn collate_clause(&self, dialect: &dyn Dialect, collation: &str) -> String {
        let _ = dialect;
        format!(" COLLATE {collation}")
    }

    fn suggest_type_name(&self, dialect: &dyn Dialect, kind: InferredColumnType) -> String {
        dialect.column_type_name(kind)
    }

    // ---- template methods ----------------------------------------------------------------------

    fn generate_create(&self, dialect: &dyn Dialect, table: &TableDefinition) -> DdlScript {
        ansi::generate_create(self, dialect, table)
    }

    fn generate_alter(
        &self,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> DdlScript {
        ansi::generate_alter(self, dialect, original, modified)
    }

    // ---- hooks ---------------------------------------------------------------------------------

    /// The quoted, qualified name of a table.
    fn qualified_name(&self, dialect: &dyn Dialect, table: &TableDefinition) -> String {
        ansi::qualified_name(self, dialect, table)
    }

    /// The declaration of one column inside a CREATE TABLE (and ADD COLUMN) statement.
    fn column_clause(&self, dialect: &dyn Dialect, column: &ColumnDefinition) -> String {
        ansi::column_clause(self, dialect, column)
    }

    /// The primary key clause of a CREATE TABLE statement; `key` is in key order.
    fn primary_key_clause(&self, dialect: &dyn Dialect, key: &[&ColumnDefinition]) -> String {
        ansi::primary_key_clause(self, dialect, key)
    }

    /// One foreign key as a table constraint.
    fn foreign_key_clause(
        &self,
        dialect: &dyn Dialect,
        foreign_key: &ForeignKeyDefinition,
    ) -> String {
        ansi::foreign_key_clause(self, dialect, foreign_key)
    }

    /// Whether this engine takes an ON UPDATE clause on a foreign key (Oracle does not).
    fn supports_on_update(&self) -> bool {
        true
    }

    /// The statement adding one foreign key to a table that exists.
    fn add_foreign_key_statement(
        &self,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        foreign_key: &ForeignKeyDefinition,
    ) -> String {
        ansi::add_foreign_key_statement(self, dialect, table, foreign_key)
    }

    /// The statement dropping one foreign key.
    fn drop_foreign_key_statement(
        &self,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        foreign_key: &ForeignKeyDefinition,
    ) -> String {
        ansi::drop_foreign_key_statement(self, dialect, table, foreign_key)
    }

    /// Turns the difference between two sets of foreign keys into statements, one phase at a
    /// time. Limitations are reported in [`AlterPhase::BeforeColumns`] only, so they are never
    /// reported twice.
    fn append_foreign_key_changes(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        original: &TableDefinition,
        modified: &TableDefinition,
        phase: AlterPhase,
    ) {
        ansi::append_foreign_key_changes(
            self,
            dialect,
            statements,
            limitations,
            original,
            modified,
            phase,
        )
    }

    /// The statement creating one index.
    fn create_index_statement(
        &self,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        index: &IndexDefinition,
    ) -> String {
        ansi::create_index_statement(self, dialect, table, index)
    }

    /// The statement dropping one index.
    fn drop_index_statement(
        &self,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        index: &IndexDefinition,
    ) -> String {
        ansi::drop_index_statement(self, dialect, table, index)
    }

    /// Turns the difference between two sets of indexes into statements, one phase at a time.
    /// Limitations are reported in [`AlterPhase::BeforeColumns`] only.
    fn append_index_changes(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        original: &TableDefinition,
        modified: &TableDefinition,
        phase: AlterPhase,
    ) {
        ansi::append_index_changes(
            self,
            dialect,
            statements,
            limitations,
            original,
            modified,
            phase,
        )
    }

    /// Whether CHECK and UNIQUE constraints can be added to and dropped from a table that
    /// exists (SQLite and DuckDB only take them in CREATE TABLE).
    fn supports_constraint_changes(&self) -> bool {
        true
    }

    /// Why the CHECK constraints a table already has are not listed, as a localization key,
    /// for an engine whose catalogue cannot report them; `None` where they are read. The
    /// designer shows it on the Constraints tab, so an empty list is not taken for "none".
    fn unread_constraints_reason(&self) -> Option<&'static str> {
        None
    }

    /// Why this engine has no table storage options (`WITHOUT ROWID`, `STRICT`), as a
    /// localization key the designer shows beside the disabled boxes; `None` where it has them.
    fn table_storage_unsupported(&self) -> Option<&'static str> {
        Some("Designer_StorageUnsupported")
    }

    /// Why this engine's foreign keys cannot be deferred, as a localization key; `None` where
    /// they can (`DEFERRABLE INITIALLY …`).
    fn foreign_key_deferral_unsupported(&self) -> Option<&'static str> {
        Some("Designer_DeferralUnsupported")
    }

    /// The `MATCH` kinds this engine's foreign keys accept, the default (`Simple`) first. An
    /// engine with only `Simple` has no `MATCH` clause at all; a kind outside the list is
    /// reported as a limitation and never written.
    fn foreign_key_matches(&self) -> &'static [ForeignKeyMatch] {
        &[ForeignKeyMatch::Simple]
    }

    /// Whether the change from `original` to `modified` needs the table rebuilt (see
    /// [`DdlGenerator::rebuild_table`]) instead of ALTER statements: by default, a CHECK or
    /// UNIQUE change on an engine without [`DdlGenerator::supports_constraint_changes`].
    fn needs_rebuild(&self, original: &TableDefinition, modified: &TableDefinition) -> bool {
        !self.supports_constraint_changes() && constraints_differ(original, modified)
    }

    /// The script rebuilding a table to change what ALTER TABLE cannot (CHECK and UNIQUE
    /// constraints on SQLite and DuckDB, column and foreign-key changes on SQLite); `None` when
    /// the engine does not rebuild.
    fn rebuild_table(
        &self,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> Option<DdlScript> {
        let _ = (dialect, original, modified);
        None
    }

    /// One CHECK or UNIQUE constraint as a table constraint.
    fn constraint_clause(
        &self,
        dialect: &dyn Dialect,
        constraint: &TableConstraintDefinition,
    ) -> String {
        ansi::constraint_clause(self, dialect, constraint)
    }

    /// The statement adding one CHECK or UNIQUE constraint to a table that exists.
    fn add_constraint_statement(
        &self,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        constraint: &TableConstraintDefinition,
    ) -> String {
        format!(
            "ALTER TABLE {} ADD {};",
            self.qualified_name(dialect, table),
            self.constraint_clause(dialect, constraint)
        )
    }

    /// The statement dropping one CHECK or UNIQUE constraint.
    fn drop_constraint_statement(
        &self,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        constraint: &TableConstraintDefinition,
    ) -> String {
        format!(
            "ALTER TABLE {} DROP CONSTRAINT {};",
            self.qualified_name(dialect, table),
            dialect.quote_identifier(&constraint.name)
        )
    }

    /// Turns the difference between two sets of CHECK and UNIQUE constraints into statements,
    /// one phase at a time, like the foreign keys.
    fn append_constraint_changes(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        original: &TableDefinition,
        modified: &TableDefinition,
        phase: AlterPhase,
    ) {
        ansi::append_constraint_changes(
            self,
            dialect,
            statements,
            limitations,
            original,
            modified,
            phase,
        )
    }

    /// Says what this engine will not do with a column it is asked to number.
    fn append_auto_increment_limitations(
        &self,
        dialect: &dyn Dialect,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
    ) {
        ansi::append_auto_increment_limitations(self, dialect, limitations, table)
    }

    /// What makes the engine number the column, as part of the column's clause (starts with a
    /// space, or is empty).
    fn identity_clause(&self, dialect: &dyn Dialect, identity: &ColumnIdentity) -> String {
        ansi::identity_clause(self, dialect, identity)
    }

    /// Whether the primary key is written inside a column's own clause rather than as a
    /// constraint of its own (SQLite numbers a column only that way).
    fn writes_key_inside_column(&self, dialect: &dyn Dialect, table: &TableDefinition) -> bool {
        let _ = (dialect, table);
        false
    }

    /// The statement renaming a table.
    fn rename_table_statement(
        &self,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> String {
        ansi::rename_table_statement(self, dialect, original, modified)
    }

    fn append_add_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        column: &ColumnDefinition,
    ) {
        ansi::append_add_column(self, dialect, statements, limitations, table, column)
    }

    fn append_drop_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        column: &ColumnDefinition,
    ) {
        ansi::append_drop_column(self, dialect, statements, limitations, table, column)
    }

    /// Renames a column, keeping what it holds.
    fn append_rename_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        ansi::append_rename_column(self, dialect, statements, limitations, table, before, after)
    }

    /// Changes a column that is computed before or after the change. By default this is refused:
    /// changed like an ordinary column, engines refuse it or turn it into one. An engine that
    /// can restate a generated column with its expression overrides this.
    fn append_computed_column_change(
        &self,
        _dialect: &dyn Dialect,
        _statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        _table: &TableDefinition,
        _before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        limitations.push(DdlLimitation::new(
            "Ddl_GeneratedColumnChangeUnsupported",
            &[&after.name],
        ));
    }

    /// Changes an existing column's type, nullability or default.
    fn append_alter_column(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        ansi::append_alter_column(self, dialect, statements, limitations, table, before, after)
    }

    fn append_primary_key_change(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) {
        ansi::append_primary_key_change(self, dialect, statements, limitations, original, modified)
    }

    /// Hook (Template Method): clears the comment of `after`, which `before` had. The base
    /// reports it as a limitation; engines that can remove a comment override it.
    fn append_comment_removal(
        &self,
        _dialect: &dyn Dialect,
        _statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        _table: &TableDefinition,
        _before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        limitations.push(DdlLimitation::new(
            "Ddl_CommentRemovalUnsupported",
            &[&after.name],
        ));
    }

    /// Hook (Template Method): gives, takes away or changes the identity (auto-increment) of an
    /// existing column. `restated` says whether the column was already restated whole for
    /// another change in the same save. The base reports it as a limitation; engines that can do
    /// it override it.
    #[allow(clippy::too_many_arguments)]
    fn append_identity_change(
        &self,
        _dialect: &dyn Dialect,
        _statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        _table: &TableDefinition,
        _before: &ColumnDefinition,
        after: &ColumnDefinition,
        _restated: bool,
    ) {
        limitations.push(DdlLimitation::new(
            "Ddl_IdentityChangeUnsupported",
            &[&after.name],
        ));
    }

    /// The statements setting the column comments, when the engine has them.
    fn append_comments(
        &self,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
    ) {
        ansi::append_comments(self, dialect, statements, limitations, table)
    }
}

/// Whether the column's comment differs (blank and missing are the same, edges trimmed).
fn comment_changed(before: &ColumnDefinition, after: &ColumnDefinition) -> bool {
    fn norm(c: Option<&str>) -> Option<&str> {
        c.map(str::trim).filter(|c| !c.is_empty())
    }
    norm(before.comment.as_deref()) != norm(after.comment.as_deref())
}

/// Whether the engine writes a column's comment inside the column clause (so restating the
/// column is how its comment changes) rather than in statements of its own: its comment hook
/// writes nothing and reports nothing for a commented column.
fn comments_in_column_clause<G: DdlGenerator + ?Sized>(
    g: &G,
    dialect: &dyn Dialect,
    probe: &mut TableDefinition,
    column: &ColumnDefinition,
) -> bool {
    let mut commented = column.clone();
    commented.comment = Some("probe".into());
    probe.columns = vec![commented];
    let (mut statements, mut limitations) = (Vec::new(), Vec::new());
    g.append_comments(dialect, &mut statements, &mut limitations, probe);
    statements.is_empty() && limitations.is_empty()
}

/// The table as the comment hooks see it: only its name and schema, with no columns yet. Built
/// once per [`DdlGenerator::generate_alter`] and given one column at a time, so a comment change
/// never copies the whole design (indexes, keys, dependents' SQL).
fn comment_probe(table: &TableDefinition) -> TableDefinition {
    TableDefinition {
        name: table.name.clone(),
        schema_name: table.schema_name.clone(),
        ..Default::default()
    }
}

pub const DEFAULT_COLUMN_TYPES: &[&str] = &[
    "VARCHAR(255)",
    "VARCHAR(4000)",
    "CHAR(1)",
    "TEXT",
    "SMALLINT",
    "INTEGER",
    "BIGINT",
    "DECIMAL(18, 2)",
    "DECIMAL(38, 10)",
    "REAL",
    "DOUBLE PRECISION",
    "BOOLEAN",
    "DATE",
    "TIME",
    "TIMESTAMP",
    "BLOB",
];

/// The standard generator, used as is by engines that need nothing else.
pub struct AnsiDdlGenerator {
    pub column_types: Vec<&'static str>,
}

impl AnsiDdlGenerator {
    pub fn new(column_types: &[&'static str]) -> Self {
        Self {
            column_types: column_types.to_vec(),
        }
    }
}

impl Default for AnsiDdlGenerator {
    fn default() -> Self {
        Self {
            column_types: DEFAULT_COLUMN_TYPES.to_vec(),
        }
    }
}

impl DdlGenerator for AnsiDdlGenerator {
    fn column_types(&self) -> &[&'static str] {
        &self.column_types
    }
}

// ---- shared helpers ------------------------------------------------------------------------------------

/// Spells one referential action the way the standard writes it.
pub fn action_text(action: ForeignKeyAction) -> &'static str {
    action.sql()
}

/// Whether two foreign keys would produce the same clause.
pub fn foreign_keys_match(left: &ForeignKeyDefinition, right: &ForeignKeyDefinition) -> bool {
    left.name.eq_ignore_ascii_case(&right.name)
        && left
            .referenced_table
            .eq_ignore_ascii_case(&right.referenced_table)
        && opt_eq_ci(
            left.referenced_schema.as_deref(),
            right.referenced_schema.as_deref(),
        )
        && left.on_delete == right.on_delete
        && left.on_update == right.on_update
        && left.deferral == right.deferral
        && left.match_kind == right.match_kind
        && seq_eq_ci(&left.columns, &right.columns)
        && seq_eq_ci(&left.referenced_columns, &right.referenced_columns)
}

/// Whether the foreign keys of the design differ from the table's (by the name each was loaded
/// under).
pub fn foreign_keys_differ(original: &TableDefinition, modified: &TableDefinition) -> bool {
    modified.foreign_keys.len() != original.foreign_keys.len()
        || modified.foreign_keys.iter().any(|key| {
            let loaded = key.original_name.as_deref().unwrap_or(&key.name);
            !original
                .foreign_keys
                .iter()
                .any(|o| o.name.eq_ignore_ascii_case(loaded) && foreign_keys_match(o, key))
        })
}

/// Whether two CHECK / UNIQUE constraints are the same (names and columns case-insensitively,
/// conditions ignoring surrounding blanks).
pub fn constraints_match(
    left: &TableConstraintDefinition,
    right: &TableConstraintDefinition,
) -> bool {
    left.kind == right.kind
        && left.name.eq_ignore_ascii_case(&right.name)
        && match left.kind {
            TableConstraintKind::Check => left.expression.trim() == right.expression.trim(),
            TableConstraintKind::Unique => seq_eq_ci(&left.columns, &right.columns),
        }
}

/// Whether the CHECK and UNIQUE constraints of the design differ from the table's.
pub fn constraints_differ(original: &TableDefinition, modified: &TableDefinition) -> bool {
    let mut matched = 0;
    for constraint in &modified.constraints {
        let existing = constraint
            .original_name
            .as_deref()
            .filter(|n| !n.is_empty())
            .and_then(|n| {
                original
                    .constraints
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case(n))
            });
        match existing {
            Some(e) if constraints_match(e, constraint) => matched += 1,
            _ => return true,
        }
    }
    matched != original.constraints.len()
}

/// Whether `sql` names `name` as a whole identifier (any quoting). Both are already lower case.
fn mentions_identifier(sql: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    sql.match_indices(&name).any(|(at, _)| {
        let before = sql[..at].chars().next_back();
        let after = sql[at + name.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// The views, out of `views` (name and CREATE statement, in creation order), that read `table`
/// directly or through one another, in creation order. A name that merely appears in a view's
/// text counts: recreating a view that did not need it costs nothing.
pub fn dependent_views(
    table: &str,
    views: &[(String, String)],
) -> Vec<gogosql_abstractions::DependentView> {
    // Lower-cased once, not for every (view, name) pair on every pass.
    let lowered: Vec<String> = views.iter().map(|(_, sql)| sql.to_lowercase()).collect();
    let mut names = vec![table.to_lowercase()];
    let mut taken = vec![false; views.len()];
    loop {
        let mut grew = false;
        for (i, (name, _)) in views.iter().enumerate() {
            if !taken[i] && names.iter().any(|n| mentions_identifier(&lowered[i], n)) {
                taken[i] = true;
                names.push(name.to_lowercase());
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    views
        .iter()
        .zip(taken)
        .filter(|(_, t)| *t)
        .map(|((name, sql), _)| gogosql_abstractions::DependentView {
            name: name.clone(),
            create_sql: sql.clone(),
        })
        .collect()
}

/// Whether a constraint says enough to be written; what it lacks is reported.
pub fn describes_constraint(
    constraint: &TableConstraintDefinition,
    table: &TableDefinition,
    limitations: &mut Vec<DdlLimitation>,
) -> bool {
    match constraint.kind {
        TableConstraintKind::Check if constraint.expression.trim().is_empty() => {
            limitations.push(DdlLimitation::new(
                "Ddl_CheckNeedsExpression",
                &[&constraint.name],
            ));
            false
        }
        TableConstraintKind::Unique if constraint.columns.is_empty() => {
            limitations.push(DdlLimitation::new(
                "Ddl_UniqueNeedsColumns",
                &[&constraint.name],
            ));
            false
        }
        TableConstraintKind::Unique => {
            match constraint.columns.iter().find(|c| !has_column(table, c)) {
                Some(missing) => {
                    limitations.push(DdlLimitation::new(
                        "Ddl_ConstraintUnknownColumn",
                        &[&constraint.name, missing],
                    ));
                    false
                }
                None => true,
            }
        }
        TableConstraintKind::Check => true,
    }
}

/// Whether two indexes would produce the same statement.
pub fn indexes_match(left: &IndexDefinition, right: &IndexDefinition) -> bool {
    left.name.eq_ignore_ascii_case(&right.name)
        && left.is_unique == right.is_unique
        && left.columns.len() == right.columns.len()
        && left.kind == right.kind
        && opt_eq_ci(left.parser.as_deref(), right.parser.as_deref())
        && left.columns.iter().zip(&right.columns).all(|(a, b)| {
            a.name.eq_ignore_ascii_case(&b.name)
                && a.is_descending == b.is_descending
                && a.prefix_length == b.prefix_length
                && a.expression == b.expression
        })
        && left.included_columns.len() == right.included_columns.len()
        && left
            .included_columns
            .iter()
            .zip(&right.included_columns)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// For each designed column, the existing column it was loaded from (`None`: a new column).
/// A column that carries no original name is matched by its own name, unless another column
/// already claims that one: renaming "a" to "b" and adding a new "a" must not turn the new
/// column into the old. The one place that pairs columns, for ALTER and for a rebuild alike.
pub fn column_sources<'a>(
    original: &'a TableDefinition,
    modified: &TableDefinition,
) -> Vec<Option<&'a ColumnDefinition>> {
    let claimed: std::collections::HashSet<String> = modified
        .columns
        .iter()
        .filter_map(|c| c.original_name.as_ref().map(|n| n.to_lowercase()))
        .collect();
    modified
        .columns
        .iter()
        .map(|c| {
            let source = match &c.original_name {
                Some(n) => n.as_str(),
                None if claimed.contains(&c.name.to_lowercase()) => return None,
                None => c.name.as_str(),
            };
            original
                .columns
                .iter()
                .find(|o| o.name.eq_ignore_ascii_case(source))
        })
        .collect()
}

/// Whether two columns are the same in every way the generator cares about.
pub fn columns_match(left: &ColumnDefinition, right: &ColumnDefinition) -> bool {
    left.type_name.eq_ignore_ascii_case(&right.type_name)
        && left.is_nullable == right.is_nullable
        && left.default_expression == right.default_expression
        && left.computed_expression == right.computed_expression
        && left.is_computed_stored == right.is_computed_stored
        && !collations_differ(left, right)
}

/// The column's own collation, `None` when blank.
pub fn column_collation(column: &ColumnDefinition) -> Option<&str> {
    column
        .collation
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
}

/// Whether two columns name different collations (case ignored: engines fold collation names).
pub fn collations_differ(left: &ColumnDefinition, right: &ColumnDefinition) -> bool {
    match (column_collation(left), column_collation(right)) {
        (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
        (a, b) => a.is_some() != b.is_some(),
    }
}

/// Whether a column gained, lost or changed its identity (auto-increment). Changing one in place
/// is engine-specific: [`DdlGenerator::append_identity_change`] decides.
pub fn identities_differ(left: &ColumnDefinition, right: &ColumnDefinition) -> bool {
    left.identity != right.identity
}

/// An identity's start and step, when they differ from the engine's defaults.
pub fn identity_options(identity: &ColumnIdentity) -> String {
    let seed = identity.seed.unwrap_or(1);
    let increment = identity.increment.unwrap_or(1);
    if seed == 1 && increment == 1 {
        String::new()
    } else {
        format!(" (START WITH {seed} INCREMENT BY {increment})")
    }
}

/// Whether a foreign key says enough to be written, reporting what it is missing when it does not.
pub fn describes_foreign_key(
    foreign_key: &ForeignKeyDefinition,
    table: &TableDefinition,
    limitations: &mut Vec<DdlLimitation>,
) -> bool {
    if foreign_key.name.trim().is_empty()
        || foreign_key.columns.is_empty()
        || foreign_key.referenced_table.trim().is_empty()
        || foreign_key.referenced_columns.is_empty()
        || foreign_key.columns.len() != foreign_key.referenced_columns.len()
    {
        limitations.push(DdlLimitation::new(
            "Ddl_ForeignKeyIncomplete",
            &[&foreign_key.name],
        ));
        return false;
    }
    if let Some(column) = foreign_key.columns.iter().find(|c| !has_column(table, c)) {
        limitations.push(DdlLimitation::new(
            "Ddl_ForeignKeyUnknownColumn",
            &[&foreign_key.name, column],
        ));
        return false;
    }
    true
}

/// Why `kind` cannot be written by an engine accepting `matches`, as a localization key; `None`
/// when it can. Shared by the generator and the designer, so both apply the same rule.
pub fn foreign_key_match_unsupported(
    matches: &[ForeignKeyMatch],
    kind: ForeignKeyMatch,
) -> Option<&'static str> {
    if matches.contains(&kind) {
        None
    } else if matches.len() <= 1 {
        Some("Designer_MatchUnsupported")
    } else {
        Some("Designer_MatchKindUnsupported")
    }
}

/// Whether the engine can write the key's MATCH and deferral; reports each one it cannot.
pub fn foreign_key_options_supported<G: DdlGenerator + ?Sized>(
    g: &G,
    foreign_key: &ForeignKeyDefinition,
    limitations: &mut Vec<DdlLimitation>,
) -> bool {
    let mut supported = true;
    if foreign_key.deferral != ForeignKeyDeferral::NotDeferrable
        && let Some(reason) = g.foreign_key_deferral_unsupported()
    {
        limitations.push(DdlLimitation::new(reason, &[]));
        supported = false;
    }
    if let Some(reason) =
        foreign_key_match_unsupported(g.foreign_key_matches(), foreign_key.match_kind)
    {
        limitations.push(DdlLimitation::new(reason, &[]));
        supported = false;
    }
    supported
}

/// Whether an index says enough to be created: an index over no columns, or over a column the
/// table does not have, is a statement the engine would refuse.
pub fn describes_index(
    index: &IndexDefinition,
    table: &TableDefinition,
    limitations: &mut Vec<DdlLimitation>,
) -> bool {
    // An index read with a part nobody described is kept as it is, never rebuilt narrower.
    if let Some(reason) = &index.read_only_reason {
        limitations.push(DdlLimitation::new(reason, &[&index.name]));
        return false;
    }
    if index.name.trim().is_empty() || index.columns.is_empty() {
        limitations.push(DdlLimitation::new("Ddl_IndexNeedsColumns", &[&index.name]));
        return false;
    }
    if let Some(column) = index
        .columns
        .iter()
        .find(|c| c.expression.is_none() && !has_column(table, &c.name))
    {
        limitations.push(DdlLimitation::new(
            "Ddl_IndexUnknownColumn",
            &[&index.name, &column.name],
        ));
        return false;
    }
    true
}

fn has_column(table: &TableDefinition, name: &str) -> bool {
    table
        .columns
        .iter()
        .any(|c| c.name.eq_ignore_ascii_case(name))
}

fn opt_eq_ci(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        _ => false,
    }
}

fn seq_eq_ci(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

fn is_blank(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim().is_empty())
}

/// The code a SQLite table rebuild fails with when the rebuilt table breaks a foreign key.
pub const SQLITE_FOREIGN_KEY_VIOLATION: &str = "GGS-SQLITE-0001";

/// How many violating rows the guard's message lists (the count covers them all).
const SQLITE_VIOLATIONS_LISTED: usize = 20;

/// The statements that end a SQLite rebuild's transaction when the table now breaks a foreign
/// key, in either direction (its own references, or rows of other tables pointing at it).
///
/// `PRAGMA foreign_key_check` only returns the violating rows; nothing would stop the COMMIT
/// after it. So the rows are inserted into a temporary table whose trigger raises
/// `RAISE(ROLLBACK, …)`: the whole transaction is undone and the script stops with a message
/// `GGS-SQLITE-0001|<count>|<rows>` that [`sqlite_foreign_key_violations`] reads back. With no
/// violation nothing is inserted and the guard is dropped before the commit.
pub fn sqlite_foreign_key_guard(table: &str) -> Vec<String> {
    let name = table.replace('\'', "''");
    vec![
        "CREATE TEMP TABLE ggs_fk_guard (violations TEXT);".to_string(),
        format!(
            "CREATE TEMP TRIGGER ggs_fk_guard_raise BEFORE INSERT ON ggs_fk_guard\nBEGIN\n    \
             SELECT RAISE(ROLLBACK, '{SQLITE_FOREIGN_KEY_VIOLATION}|' || NEW.violations);\nEND;"
        ),
        format!(
            "WITH v AS (\n    SELECT \"table\" AS child, rowid AS row_id, parent\n    \
             FROM pragma_foreign_key_check()\n    WHERE \"table\" = '{name}' OR parent = '{name}'\n)\n\
             INSERT INTO ggs_fk_guard (violations)\n\
             SELECT (SELECT count(*) FROM v) || '|' || (\n    \
             SELECT group_concat(child || ' (rowid ' || ifnull(row_id, '?') || ') -> ' || parent, '; ')\n    \
             FROM (SELECT * FROM v LIMIT {SQLITE_VIOLATIONS_LISTED})\n)\n\
             WHERE EXISTS (SELECT 1 FROM v);"
        ),
        "DROP TABLE temp.ggs_fk_guard;".to_string(),
    ]
}

/// Reads the message raised by [`sqlite_foreign_key_guard`]: the number of violating rows and
/// the first of them, listed. `None` for any other message.
pub fn sqlite_foreign_key_violations(message: &str) -> Option<(usize, &str)> {
    let at = message.find(SQLITE_FOREIGN_KEY_VIOLATION)?;
    let rest = message[at + SQLITE_FOREIGN_KEY_VIOLATION.len()..].strip_prefix('|')?;
    let (count, rows) = rest.split_once('|')?;
    Some((count.trim().parse().ok()?, rows.trim()))
}

/// The default ("base") body of every hook, callable from an override.
pub mod ansi {
    use super::*;
    use std::collections::{HashMap, HashSet};

    pub fn generate_create<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        table: &TableDefinition,
    ) -> DdlScript {
        if table.columns.is_empty() {
            return DdlScript {
                statements: vec![],
                limitations: vec![DdlLimitation::new("Ddl_TableNeedsAColumn", &[])],
                atomic: false,
            };
        }

        let mut statements = Vec::new();
        let mut limitations = Vec::new();

        let mut lines: Vec<String> = table
            .columns
            .iter()
            .map(|c| g.column_clause(dialect, c))
            .collect();
        let key = table.primary_key_columns();
        if !key.is_empty() && !g.writes_key_inside_column(dialect, table) {
            lines.push(g.primary_key_clause(dialect, &key));
        }

        // The keys are declared with the table. Added afterwards they would be a second statement
        // that fails on its own if the table it points at is not there yet.
        for foreign_key in &table.foreign_keys {
            if describes_foreign_key(foreign_key, table, &mut limitations)
                && foreign_key_options_supported(g, foreign_key, &mut limitations)
            {
                lines.push(g.foreign_key_clause(dialect, foreign_key));
            }
        }

        for constraint in &table.constraints {
            if describes_constraint(constraint, table, &mut limitations) {
                lines.push(g.constraint_clause(dialect, constraint));
            }
        }

        let mut options = table.storage.sql();
        if !options.is_empty()
            && let Some(reason) = g.table_storage_unsupported()
        {
            limitations.push(DdlLimitation::new(reason, &[]));
            options.clear();
        }
        statements.push(format!(
            "CREATE TABLE {} (\n    {}\n){}{options};",
            g.qualified_name(dialect, table),
            lines.join(",\n    "),
            if options.is_empty() { "" } else { " " }
        ));
        g.append_auto_increment_limitations(dialect, &mut limitations, table);
        append_collation_limitations(g, &mut limitations, None, table);
        g.append_comments(dialect, &mut statements, &mut limitations, table);

        for index in &table.indexes {
            if describes_index(index, table, &mut limitations) {
                statements.push(g.create_index_statement(dialect, table, index));
            }
        }

        DdlScript {
            statements,
            limitations,
            atomic: false,
        }
    }

    pub fn generate_alter<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> DdlScript {
        if g.needs_rebuild(original, modified)
            && let Some(script) = g.rebuild_table(dialect, original, modified)
        {
            return script;
        }
        let mut statements = Vec::new();
        let mut limitations = Vec::new();
        append_collation_limitations(g, &mut limitations, Some(original), modified);

        if original.name != modified.name {
            statements.push(g.rename_table_statement(dialect, original, modified));
        }

        // Keys and indexes that go away or change are dropped before any column is: most engines
        // refuse to drop a column an index or a foreign key still uses.
        g.append_foreign_key_changes(
            dialect,
            &mut statements,
            &mut limitations,
            original,
            modified,
            AlterPhase::BeforeColumns,
        );
        g.append_index_changes(
            dialect,
            &mut statements,
            &mut limitations,
            original,
            modified,
            AlterPhase::BeforeColumns,
        );
        g.append_constraint_changes(
            dialect,
            &mut statements,
            &mut limitations,
            original,
            modified,
            AlterPhase::BeforeColumns,
        );

        let sources = column_sources(original, modified);
        let kept: HashSet<String> = sources
            .iter()
            .flatten()
            .map(|c| c.name.to_lowercase())
            .collect();

        for column in original
            .columns
            .iter()
            .filter(|c| !kept.contains(&c.name.to_lowercase()))
        {
            g.append_drop_column(dialect, &mut statements, &mut limitations, modified, column);
        }

        // A column renamed away from a name another column of the design takes (a swap, a
        // chain, a new column reusing the name) first moves to a temporary name, or the rename or
        // add that takes its name would collide with it.
        let parked = park_renamed_columns(modified, &sources);
        for (i, parked_as) in &parked {
            if let Some(before) = sources[*i] {
                g.append_rename_column(
                    dialect,
                    &mut statements,
                    &mut limitations,
                    modified,
                    before,
                    parked_as,
                );
            }
        }

        let mut probe = comment_probe(modified);
        for (i, (column, before)) in modified.columns.iter().zip(&sources).enumerate() {
            let Some(before) = *before else {
                g.append_add_column(dialect, &mut statements, &mut limitations, modified, column);
                // A new column's comment goes through the same statements as on creation.
                if !is_blank(column.comment.as_deref()) {
                    probe.columns = vec![column.clone()];
                    g.append_comments(dialect, &mut statements, &mut limitations, &probe);
                }
                continue;
            };

            let before = parked.get(&i).unwrap_or(before);
            // The rename comes first, so that every statement after it names the column as it
            // will then be called.
            if before.name != column.name {
                g.append_rename_column(
                    dialect,
                    &mut statements,
                    &mut limitations,
                    modified,
                    before,
                    column,
                );
            }

            let restated_from = statements.len();
            if !columns_match(before, column) {
                // A computed column is redefined with its expression or not at all; changed like
                // an ordinary column, engines refuse or turn it into one.
                if before.computed_expression.is_some() || column.computed_expression.is_some() {
                    g.append_computed_column_change(
                        dialect,
                        &mut statements,
                        &mut limitations,
                        modified,
                        before,
                        column,
                    );
                } else {
                    g.append_alter_column(
                        dialect,
                        &mut statements,
                        &mut limitations,
                        modified,
                        before,
                        column,
                    );
                }
            }

            // A changed comment is decided on its own, whatever else changed: the engine's own
            // comment statements where it has them; an engine that writes comments inside the
            // column clause gets the column restated (once: a restatement made above for another
            // change already carries the new comment). Never dropped silently.
            if comment_changed(before, column) {
                let restated = statements.len() > restated_from;
                let inline = comments_in_column_clause(g, dialect, &mut probe, column);
                if inline {
                    if !restated {
                        g.append_alter_column(
                            dialect,
                            &mut statements,
                            &mut limitations,
                            modified,
                            before,
                            column,
                        );
                    }
                } else if is_blank(column.comment.as_deref()) {
                    g.append_comment_removal(
                        dialect,
                        &mut statements,
                        &mut limitations,
                        modified,
                        before,
                        column,
                    );
                } else {
                    probe.columns = vec![column.clone()];
                    g.append_comments(dialect, &mut statements, &mut limitations, &probe);
                }
            }

            if identities_differ(before, column) {
                let restated = statements.len() > restated_from;
                g.append_identity_change(
                    dialect,
                    &mut statements,
                    &mut limitations,
                    modified,
                    before,
                    column,
                    restated,
                );
            }
        }

        g.append_primary_key_change(
            dialect,
            &mut statements,
            &mut limitations,
            original,
            modified,
        );
        g.append_foreign_key_changes(
            dialect,
            &mut statements,
            &mut limitations,
            original,
            modified,
            AlterPhase::AfterColumns,
        );
        g.append_index_changes(
            dialect,
            &mut statements,
            &mut limitations,
            original,
            modified,
            AlterPhase::AfterColumns,
        );
        g.append_constraint_changes(
            dialect,
            &mut statements,
            &mut limitations,
            original,
            modified,
            AlterPhase::AfterColumns,
        );

        DdlScript {
            statements,
            limitations,
            atomic: false,
        }
    }

    /// The renamed columns (by position in `modified`) whose current name a column handled
    /// before them takes, each with the temporary name it moves to first.
    fn park_renamed_columns(
        modified: &TableDefinition,
        sources: &[Option<&ColumnDefinition>],
    ) -> HashMap<usize, ColumnDefinition> {
        let mut parked = HashMap::new();
        for (i, (column, before)) in modified.columns.iter().zip(sources).enumerate() {
            let Some(before) = before else { continue };
            if before.name == column.name {
                continue;
            }
            let taken = modified
                .columns
                .iter()
                .enumerate()
                .any(|(j, other)| j < i && other.name.eq_ignore_ascii_case(&before.name));
            if taken {
                let mut name = format!("{}__ggs_rename", before.name);
                while modified.columns.iter().zip(sources).any(|(c, b)| {
                    c.name.eq_ignore_ascii_case(&name)
                        || b.is_some_and(|b| b.name.eq_ignore_ascii_case(&name))
                }) {
                    name.push('_');
                }
                parked.insert(
                    i,
                    ColumnDefinition {
                        name,
                        ..(*before).clone()
                    },
                );
            }
        }
        parked
    }

    pub fn qualified_name<G: DdlGenerator + ?Sized>(
        _g: &G,
        dialect: &dyn Dialect,
        table: &TableDefinition,
    ) -> String {
        dialect.qualified_name(table.schema_name.as_deref(), &table.name)
    }

    /// The column's `COLLATE` clause, or empty where it has none or the engine takes none.
    pub fn collate_of<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        column: &ColumnDefinition,
    ) -> String {
        match column_collation(column) {
            Some(c)
                if g.supports_column_collation() && g.column_collation_unavailable().is_none() =>
            {
                g.collate_clause(dialect, c)
            }
            _ => String::new(),
        }
    }

    /// Reports, once, that a column of `modified` is given a collation (new, or changed from `original`)
    /// that this server refuses ([`DdlGenerator::column_collation_unavailable`]).
    pub fn append_collation_limitations<G: DdlGenerator + ?Sized>(
        g: &G,
        limitations: &mut Vec<DdlLimitation>,
        original: Option<&TableDefinition>,
        modified: &TableDefinition,
    ) {
        let Some(reason) = g.column_collation_unavailable() else {
            return;
        };
        if !g.supports_column_collation() {
            return;
        }
        for column in &modified.columns {
            let before = original.and_then(|o| {
                let name = column.original_name.as_deref().unwrap_or(&column.name);
                o.columns.iter().find(|c| c.name.eq_ignore_ascii_case(name))
            });
            let asked = match before {
                Some(before) => collations_differ(before, column),
                None => column_collation(column).is_some(),
            };
            if asked {
                limitations.push(DdlLimitation::new(reason, &[]));
                return;
            }
        }
    }

    pub fn column_clause<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        column: &ColumnDefinition,
    ) -> String {
        // The standard spelling, which PostgreSQL, Oracle and DuckDB share. A computed column
        // takes neither a default nor a value; STORED is written only when the engine stores it.
        if let Some(expression) = column
            .computed_expression
            .as_deref()
            .filter(|e| !e.is_empty())
        {
            return format!(
                "{} {} GENERATED ALWAYS AS ({expression}){}",
                dialect.quote_identifier(&column.name),
                column.type_name,
                if column.is_computed_stored {
                    " STORED"
                } else {
                    ""
                }
            );
        }

        let mut clause = format!(
            "{} {}",
            dialect.quote_identifier(&column.name),
            column.type_name
        );
        clause.push_str(&collate_of(g, dialect, column));
        if let Some(identity) = &column.identity {
            clause.push_str(&g.identity_clause(dialect, identity));
        } else if !is_blank(column.default_expression.as_deref()) {
            clause.push_str(&format!(
                " DEFAULT {}",
                column.default_expression.as_deref().unwrap_or_default()
            ));
        }

        // A key column cannot hold a null, so the constraint is stated rather than left to the
        // engine to infer, which not all of them do.
        if !column.is_nullable || column.is_primary_key {
            clause.push_str(" NOT NULL");
        }
        clause
    }

    pub fn primary_key_clause<G: DdlGenerator + ?Sized>(
        _g: &G,
        dialect: &dyn Dialect,
        key: &[&ColumnDefinition],
    ) -> String {
        let names: Vec<String> = key
            .iter()
            .map(|c| dialect.quote_identifier(&c.name))
            .collect();
        format!("PRIMARY KEY ({})", names.join(", "))
    }

    pub fn foreign_key_clause<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        foreign_key: &ForeignKeyDefinition,
    ) -> String {
        let quote_all = |names: &[String]| {
            names
                .iter()
                .map(|n| dialect.quote_identifier(n))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let target = dialect.qualified_name(
            foreign_key.referenced_schema.as_deref(),
            &foreign_key.referenced_table,
        );
        let mut clause = format!(
            "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {target} ({})",
            dialect.quote_identifier(&foreign_key.name),
            quote_all(&foreign_key.columns),
            quote_all(&foreign_key.referenced_columns)
        );
        // MATCH comes straight after the referenced columns (PostgreSQL takes it nowhere
        // else); the defaults are left unsaid.
        if g.foreign_key_matches().contains(&foreign_key.match_kind)
            && !foreign_key.match_kind.sql().is_empty()
        {
            clause.push(' ');
            clause.push_str(foreign_key.match_kind.sql());
        }

        // NO ACTION is what an engine does when nothing is said, so it is left unsaid: written
        // out, it differs from RESTRICT on some engines and reads as a decision nobody made.
        if foreign_key.on_delete != ForeignKeyAction::NoAction {
            clause.push_str(&format!(
                " ON DELETE {}",
                action_text(foreign_key.on_delete)
            ));
        }
        if foreign_key.on_update != ForeignKeyAction::NoAction && g.supports_on_update() {
            clause.push_str(&format!(
                " ON UPDATE {}",
                action_text(foreign_key.on_update)
            ));
        }
        if g.foreign_key_deferral_unsupported().is_none() && !foreign_key.deferral.sql().is_empty()
        {
            clause.push(' ');
            clause.push_str(foreign_key.deferral.sql());
        }
        clause
    }

    pub fn add_foreign_key_statement<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        foreign_key: &ForeignKeyDefinition,
    ) -> String {
        format!(
            "ALTER TABLE {} ADD {};",
            g.qualified_name(dialect, table),
            g.foreign_key_clause(dialect, foreign_key)
        )
    }

    pub fn drop_foreign_key_statement<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        foreign_key: &ForeignKeyDefinition,
    ) -> String {
        format!(
            "ALTER TABLE {} DROP CONSTRAINT {};",
            g.qualified_name(dialect, table),
            dialect.quote_identifier(&foreign_key.name)
        )
    }

    /// A key that changed is dropped and added again: no engine alters one in place, and the pair
    /// is what every one of them takes. The drops come first, so a key can be replaced by another
    /// over the same columns without the two colliding.
    pub fn append_foreign_key_changes<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        original: &TableDefinition,
        modified: &TableDefinition,
        phase: AlterPhase,
    ) {
        // A key the engine reports without a name (some ODBC file drivers) cannot be dropped
        // by name: it is told apart by its content instead, kept while the design leaves it
        // as it was, and a change or removal of it is reported, never written as a
        // `DROP CONSTRAINT ""`.
        let is_unnamed = |k: &ForeignKeyDefinition| k.name.trim().is_empty();
        let before: HashMap<String, &ForeignKeyDefinition> = original
            .foreign_keys
            .iter()
            .filter(|k| !is_unnamed(k))
            .map(|k| (k.name.to_lowercase(), k))
            .collect();
        let unnamed: Vec<&ForeignKeyDefinition> = original
            .foreign_keys
            .iter()
            .filter(|k| is_unnamed(k))
            .collect();
        let mut unnamed_kept = vec![false; unnamed.len()];
        let mut kept = HashSet::new();
        let mut replaced = Vec::new();
        let mut added = Vec::new();
        // Limitations are found in both phases but reported in the first only.
        let mut found = Vec::new();

        for foreign_key in &modified.foreign_keys {
            if foreign_key
                .original_name
                .as_deref()
                .is_some_and(str::is_empty)
            {
                let same = unnamed
                    .iter()
                    .enumerate()
                    .position(|(i, k)| !unnamed_kept[i] && foreign_keys_match(k, foreign_key));
                match same {
                    Some(i) => unnamed_kept[i] = true,
                    None => found.push(DdlLimitation::new(
                        "Ddl_ForeignKeyUnnamed",
                        &[&foreign_key.referenced_table],
                    )),
                }
                continue;
            }
            let existing = foreign_key
                .original_name
                .as_deref()
                .filter(|n| !n.is_empty())
                .and_then(|n| before.get(&n.to_lowercase()).copied());
            if let Some(existing) = existing {
                kept.insert(existing.name.to_lowercase());
                if foreign_keys_match(existing, foreign_key) {
                    continue;
                }
            }
            if !describes_foreign_key(foreign_key, modified, &mut found)
                || !foreign_key_options_supported(g, foreign_key, &mut found)
            {
                continue;
            }
            if let Some(existing) = existing {
                replaced.push(existing);
            }
            added.push(foreign_key);
        }
        // An unnamed key the design removed would need a name to be dropped by.
        for (key, _) in unnamed
            .iter()
            .zip(&unnamed_kept)
            .filter(|(_, kept)| !**kept)
        {
            let already = found.iter().any(|l: &DdlLimitation| {
                l.message_key == "Ddl_ForeignKeyUnnamed"
                    && l.arguments.first().map(String::as_str)
                        == Some(key.referenced_table.as_str())
            });
            if !already {
                found.push(DdlLimitation::new(
                    "Ddl_ForeignKeyUnnamed",
                    &[&key.referenced_table],
                ));
            }
        }

        match phase {
            AlterPhase::BeforeColumns => {
                limitations.extend(found);
                for existing in replaced {
                    statements.push(g.drop_foreign_key_statement(dialect, modified, existing));
                }
                for dropped in original
                    .foreign_keys
                    .iter()
                    .filter(|k| !is_unnamed(k) && !kept.contains(&k.name.to_lowercase()))
                {
                    statements.push(g.drop_foreign_key_statement(dialect, modified, dropped));
                }
            }
            AlterPhase::AfterColumns => {
                for foreign_key in added {
                    statements.push(g.add_foreign_key_statement(dialect, modified, foreign_key));
                }
            }
        }
    }

    pub fn constraint_clause<G: DdlGenerator + ?Sized>(
        _g: &G,
        dialect: &dyn Dialect,
        constraint: &TableConstraintDefinition,
    ) -> String {
        let name = if constraint.name.trim().is_empty() {
            String::new()
        } else {
            format!(
                "CONSTRAINT {} ",
                dialect.quote_identifier(constraint.name.trim())
            )
        };
        match constraint.kind {
            TableConstraintKind::Check => {
                format!("{name}CHECK ({})", constraint.expression.trim())
            }
            TableConstraintKind::Unique => format!(
                "{name}UNIQUE ({})",
                constraint
                    .columns
                    .iter()
                    .map(|c| dialect.quote_identifier(c))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// A constraint that changed is dropped and added again, like a foreign key.
    pub fn append_constraint_changes<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        original: &TableDefinition,
        modified: &TableDefinition,
        phase: AlterPhase,
    ) {
        // As with foreign keys: a constraint reported without a name cannot be dropped by one.
        // It is told apart by its content, kept while the design leaves it as it was, and a
        // change or removal of it is reported, never written as `DROP CONSTRAINT ""`.
        let is_unnamed = |c: &TableConstraintDefinition| c.name.trim().is_empty();
        let kind_word = |c: &TableConstraintDefinition| match c.kind {
            TableConstraintKind::Check => "CHECK",
            TableConstraintKind::Unique => "UNIQUE",
        };
        let before: HashMap<String, &TableConstraintDefinition> = original
            .constraints
            .iter()
            .filter(|c| !is_unnamed(c))
            .map(|c| (c.name.to_lowercase(), c))
            .collect();
        let unnamed: Vec<&TableConstraintDefinition> = original
            .constraints
            .iter()
            .filter(|c| is_unnamed(c))
            .collect();
        let mut unnamed_kept = vec![false; unnamed.len()];
        let mut kept = HashSet::new();
        let mut replaced = Vec::new();
        let mut added = Vec::new();
        let mut found = Vec::new();
        for constraint in &modified.constraints {
            if constraint
                .original_name
                .as_deref()
                .is_some_and(|n| n.trim().is_empty())
            {
                let same = unnamed
                    .iter()
                    .enumerate()
                    .position(|(i, c)| !unnamed_kept[i] && constraints_match(c, constraint));
                match same {
                    Some(i) => unnamed_kept[i] = true,
                    None => found.push(DdlLimitation::new(
                        "Ddl_ConstraintUnnamed",
                        &[kind_word(constraint)],
                    )),
                }
                continue;
            }
            let existing = constraint
                .original_name
                .as_deref()
                .filter(|n| !n.is_empty())
                .and_then(|n| before.get(&n.to_lowercase()).copied());
            if let Some(existing) = existing {
                kept.insert(existing.name.to_lowercase());
                if constraints_match(existing, constraint) {
                    continue;
                }
            }
            if !describes_constraint(constraint, modified, &mut found) {
                continue;
            }
            if let Some(existing) = existing {
                replaced.push(existing);
            }
            added.push(constraint);
        }
        for (constraint, _) in unnamed
            .iter()
            .zip(&unnamed_kept)
            .filter(|(_, kept)| !**kept)
        {
            let key = DdlLimitation::new("Ddl_ConstraintUnnamed", &[kind_word(constraint)]);
            if !found.contains(&key) {
                found.push(key);
            }
        }
        let dropped: Vec<&TableConstraintDefinition> = original
            .constraints
            .iter()
            .filter(|c| !is_unnamed(c) && !kept.contains(&c.name.to_lowercase()))
            .collect();
        if !g.supports_constraint_changes() {
            if phase == AlterPhase::BeforeColumns
                && (!added.is_empty() || !replaced.is_empty() || !dropped.is_empty())
            {
                limitations.push(DdlLimitation::new("Ddl_ConstraintChangeUnsupported", &[]));
            }
            return;
        }
        match phase {
            AlterPhase::BeforeColumns => {
                limitations.extend(found);
                for existing in replaced.into_iter().chain(dropped) {
                    statements.push(g.drop_constraint_statement(dialect, modified, existing));
                }
            }
            AlterPhase::AfterColumns => {
                for constraint in added {
                    statements.push(g.add_constraint_statement(dialect, modified, constraint));
                }
            }
        }
    }

    /// One key part: `"col"`, `"col"(10)` for a prefix, or `(expression)`, then `DESC`.
    fn index_part(dialect: &dyn Dialect, part: &gogosql_abstractions::IndexColumn) -> String {
        let key = match (&part.expression, part.prefix_length) {
            (Some(expression), _) => format!("({expression})"),
            (None, Some(length)) => format!("{}({length})", dialect.quote_identifier(&part.name)),
            (None, None) => dialect.quote_identifier(&part.name),
        };
        if part.is_descending {
            format!("{key} DESC")
        } else {
            key
        }
    }

    pub fn create_index_statement<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        index: &IndexDefinition,
    ) -> String {
        let columns: Vec<String> = index
            .columns
            .iter()
            .map(|c| index_part(dialect, c))
            .collect();
        // Columns stored beside the key (SQL Server, PostgreSQL 11+) follow as INCLUDE.
        let included = if index.included_columns.is_empty() {
            String::new()
        } else {
            let names: Vec<String> = index
                .included_columns
                .iter()
                .map(|c| dialect.quote_identifier(c))
                .collect();
            format!(" INCLUDE ({})", names.join(", "))
        };
        // A full-text index may name its parser (MySQL), after the column list.
        let parser = index
            .parser
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(|p| format!(" WITH PARSER {}", dialect.quote_identifier(p.trim())))
            .unwrap_or_default();
        let kind = match (index.kind.keyword(), index.is_unique) {
            ("", true) => "UNIQUE ".to_string(),
            ("", false) => String::new(),
            (keyword, _) => format!("{keyword} "),
        };
        format!(
            "CREATE {kind}INDEX {} ON {} ({}){included}{parser};",
            // An index another schema owns (Oracle) is created back in that schema.
            match index.owner.as_deref() {
                Some(owner) => dialect.qualified_name(Some(owner), &index.name),
                None => dialect.quote_identifier(&index.name),
            },
            g.qualified_name(dialect, table),
            columns.join(", ")
        )
    }

    /// An index is an object of the schema in the standard, so it is dropped by its own qualified
    /// name rather than through its table.
    pub fn drop_index_statement<G: DdlGenerator + ?Sized>(
        _g: &G,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        index: &IndexDefinition,
    ) -> String {
        format!(
            "DROP INDEX {};",
            dialect.qualified_name(
                index.owner.as_deref().or(table.schema_name.as_deref()),
                &index.name
            )
        )
    }

    /// An index that changed is dropped and created again: no engine can add a column to one in
    /// place, and every one of them takes the pair. A renamed index goes the same way, which is
    /// cheaper to reason about than the five different rename spellings.
    pub fn append_index_changes<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        original: &TableDefinition,
        modified: &TableDefinition,
        phase: AlterPhase,
    ) {
        let before: HashMap<String, &IndexDefinition> = original
            .indexes
            .iter()
            .map(|i| (i.name.to_lowercase(), i))
            .collect();
        let mut kept = HashSet::new();
        let mut replaced = Vec::new();
        let mut created = Vec::new();
        let mut found = Vec::new();

        for index in &modified.indexes {
            let existing = index
                .original_name
                .as_deref()
                .filter(|n| !n.is_empty())
                .and_then(|n| before.get(&n.to_lowercase()).copied());
            if let Some(existing) = existing {
                kept.insert(existing.name.to_lowercase());
                if indexes_match(existing, index) {
                    continue;
                }
            }
            if !describes_index(index, modified, &mut found) {
                continue;
            }
            if let Some(existing) = existing {
                replaced.push(existing);
            }
            created.push(index);
        }

        match phase {
            AlterPhase::BeforeColumns => {
                limitations.extend(found);
                for existing in replaced {
                    statements.push(g.drop_index_statement(dialect, modified, existing));
                }
                for dropped in original
                    .indexes
                    .iter()
                    .filter(|i| !kept.contains(&i.name.to_lowercase()))
                {
                    statements.push(g.drop_index_statement(dialect, modified, dropped));
                }
            }
            AlterPhase::AfterColumns => {
                for index in created {
                    statements.push(g.create_index_statement(dialect, modified, index));
                }
            }
        }
    }

    /// MySQL and SQLite number only the primary key, and SQLite only an INTEGER one.
    pub fn append_auto_increment_limitations<G: DdlGenerator + ?Sized>(
        g: &G,
        _dialect: &dyn Dialect,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
    ) {
        for column in table.columns.iter().filter(|c| c.identity.is_some()) {
            if !g.supports_auto_increment() {
                limitations.push(DdlLimitation::new(
                    "Ddl_AutoIncrementUnsupported",
                    &[&column.name],
                ));
                continue;
            }
            if g.auto_increment_needs_primary_key()
                && (!column.is_primary_key || table.primary_key_columns().len() != 1)
            {
                limitations.push(DdlLimitation::new(
                    "Ddl_AutoIncrementNeedsKey",
                    &[&column.name],
                ));
            }
        }
    }

    pub fn identity_clause<G: DdlGenerator + ?Sized>(
        _g: &G,
        _dialect: &dyn Dialect,
        identity: &ColumnIdentity,
    ) -> String {
        format!(
            " GENERATED {} AS IDENTITY{}",
            if identity.always {
                "ALWAYS"
            } else {
                "BY DEFAULT"
            },
            identity_options(identity)
        )
    }

    /// The standard table rebuild: create the new table under a temporary name, copy the rows
    /// of the columns kept, drop the old table, rename the new one, then create the indexes and
    /// triggers again, all in one transaction. The views that read the table are dropped first
    /// and created again last. With `sqlite_foreign_keys`, foreign keys are switched off around
    /// it (they must be, outside the transaction) when they were on, then put back, and checked
    /// before commit; the copy is `INSERT OR ROLLBACK`, so a row the new table refuses rolls the
    /// whole transaction back at once, and the connection puts the foreign-key switch back once
    /// no transaction is open.
    ///
    /// A new NOT NULL column with no default cannot be filled for the rows already there: that
    /// is reported and nothing is written, so the rebuild never stops half-way on it.
    pub fn rebuild_table<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
        sqlite_foreign_keys: bool,
    ) -> DdlScript {
        let unfillable: Vec<DdlLimitation> = modified
            .columns
            .iter()
            .zip(super::column_sources(original, modified))
            .filter(|(column, before)| {
                before.is_none()
                    && needs_default_to_add(column)
                    && !(sqlite_foreign_keys && is_sqlite_rowid_alias(modified, column))
            })
            .map(|(column, _)| DdlLimitation::new("Ddl_NotNullColumnNeedsDefault", &[&column.name]))
            .collect();
        if !unfillable.is_empty() {
            return DdlScript {
                statements: Vec::new(),
                limitations: unfillable,
                atomic: false,
            };
        }
        let temporary = TableDefinition {
            name: format!("{}__ggs_rebuild", modified.name),
            indexes: Vec::new(),
            ..modified.clone()
        };
        let created = g.generate_create(dialect, &temporary);
        if created.statements.is_empty() {
            return created;
        }
        let mut limitations = created.limitations;
        // Each column is copied from the one it was loaded from (renames included); a new
        // column gets its default.
        let mut targets = Vec::new();
        let mut sources = Vec::new();
        for (column, before) in modified
            .columns
            .iter()
            .zip(super::column_sources(original, modified))
        {
            if let Some(before) = before
                && column.computed_expression.is_none()
            {
                targets.push(dialect.quote_identifier(&column.name));
                sources.push(dialect.quote_identifier(&before.name));
            }
        }
        // Foreign keys are switched off only when they were on, and put back as they were.
        let switch_foreign_keys =
            sqlite_foreign_keys && original.dependents.foreign_keys_enforced != Some(false);
        let mut statements = Vec::new();
        if switch_foreign_keys {
            statements.push("PRAGMA foreign_keys = OFF;".to_string());
        }
        statements.push("BEGIN TRANSACTION;".to_string());
        // The views reading the table go first (the last created first) and come back once the
        // new table has its name.
        for view in original.dependents.views.iter().rev() {
            // In the table's schema: unqualified, an attached database's view would resolve
            // to one of the same name in the main schema.
            statements.push(format!(
                "DROP VIEW IF EXISTS {};",
                dialect.qualified_name(original.schema_name.as_deref(), &view.name)
            ));
        }
        statements.extend(created.statements);
        if !targets.is_empty() {
            // SQLite: a refused row (NOT NULL, CHECK, UNIQUE, a STRICT type) rolls the
            // transaction back instead of leaving it open with foreign keys switched off.
            let verb = if sqlite_foreign_keys {
                "INSERT OR ROLLBACK INTO"
            } else {
                "INSERT INTO"
            };
            statements.push(format!(
                "{verb} {} ({})\nSELECT {}\nFROM {};",
                g.qualified_name(dialect, &temporary),
                targets.join(", "),
                sources.join(", "),
                g.qualified_name(dialect, original)
            ));
        }
        statements.push(format!(
            "DROP TABLE {};",
            g.qualified_name(dialect, original)
        ));
        statements.push(g.rename_table_statement(dialect, &temporary, modified));
        statements.extend(recreate_indexes(
            g,
            dialect,
            original,
            modified,
            &mut limitations,
        ));
        for trigger in &original.triggers {
            statements.push(crate::lexer::terminate(
                trigger,
                ";",
                Some(dialect.splitter_options()),
            ));
        }
        for view in &original.dependents.views {
            statements.push(crate::lexer::terminate(
                &view.create_sql,
                ";",
                Some(dialect.splitter_options()),
            ));
        }
        if sqlite_foreign_keys {
            statements.extend(super::sqlite_foreign_key_guard(&modified.name));
        }
        statements.push("COMMIT;".to_string());
        if switch_foreign_keys {
            statements.push("PRAGMA foreign_keys = ON;".to_string());
        }
        DdlScript {
            statements,
            limitations,
            atomic: true,
        }
    }

    /// The statements creating a rebuilt table's indexes again. An index the design leaves as
    /// it was loaded (same name, flag and columns, none of them renamed, the table not renamed)
    /// is created from the statement the engine kept for it, so a partial, expression or
    /// collated index comes back exactly. Any other is written from its description; when that
    /// description cannot say everything the old statement did, a limitation says so.
    pub fn recreate_indexes<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
        limitations: &mut Vec<DdlLimitation>,
    ) -> Vec<String> {
        let table_kept = original.name.eq_ignore_ascii_case(&modified.name)
            && opt_eq_ci(
                original.schema_name.as_deref(),
                modified.schema_name.as_deref(),
            );
        let mut statements = Vec::with_capacity(modified.indexes.len());
        for index in &modified.indexes {
            let loaded_as = index.original_name.as_deref();
            let stored = loaded_as.and_then(|name| {
                original
                    .dependents
                    .indexes
                    .iter()
                    .find(|s| s.name.eq_ignore_ascii_case(name))
            });
            let unchanged = table_kept
                && loaded_as.is_some_and(|name| name == index.name)
                && original
                    .indexes
                    .iter()
                    .any(|before| before.name == index.name && before == index)
                && index
                    .columns
                    .iter()
                    .all(|c| column_kept(original, modified, &c.name));
            match stored {
                Some(stored) if unchanged => {
                    statements.push(crate::lexer::terminate(
                        &stored.create_sql,
                        ";",
                        Some(dialect.splitter_options()),
                    ));
                }
                _ => {
                    if stored.is_some_and(|s| !s.described_exactly) {
                        limitations.push(DdlLimitation::new(
                            "Ddl_IndexRewrittenFromDesign",
                            &[&index.name],
                        ));
                    }
                    if describes_index(index, modified, limitations) {
                        statements.push(g.create_index_statement(dialect, modified, index));
                    }
                }
            }
        }
        statements
    }

    /// The column is in the new design, filled from the original column of the same name.
    fn column_kept(original: &TableDefinition, modified: &TableDefinition, name: &str) -> bool {
        modified
            .columns
            .iter()
            .zip(super::column_sources(original, modified))
            .any(|(c, source)| {
                c.name.eq_ignore_ascii_case(name)
                    && source.is_some_and(|s| s.name.eq_ignore_ascii_case(name))
            })
    }

    pub fn rename_table_statement<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) -> String {
        format!(
            "ALTER TABLE {} RENAME TO {};",
            g.qualified_name(dialect, original),
            dialect.quote_identifier(&modified.name)
        )
    }

    /// Whether a column added to a table that already has rows needs a default: NOT NULL, with
    /// no default, and not filled by the engine (computed, identity). Adding one fails on the
    /// first row, so the designer is told rather than the engine; the one rule of the ALTER path
    /// and the rebuild.
    pub fn needs_default_to_add(column: &ColumnDefinition) -> bool {
        !column.is_nullable
            && is_blank(column.default_expression.as_deref())
            && column.computed_expression.is_none()
            && column.identity.is_none()
    }

    /// SQLite's `INTEGER PRIMARY KEY` (the only key column): the row id, filled by the engine.
    fn is_sqlite_rowid_alias(table: &TableDefinition, column: &ColumnDefinition) -> bool {
        column.is_primary_key
            && column.type_name.trim().eq_ignore_ascii_case("INTEGER")
            && table.columns.iter().filter(|c| c.is_primary_key).count() == 1
    }

    pub fn append_add_column<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        column: &ColumnDefinition,
    ) {
        if needs_default_to_add(column) {
            limitations.push(DdlLimitation::new(
                "Ddl_NotNullColumnNeedsDefault",
                &[&column.name],
            ));
        }
        statements.push(format!(
            "ALTER TABLE {} ADD COLUMN {};",
            g.qualified_name(dialect, table),
            g.column_clause(dialect, column)
        ));
    }

    pub fn append_drop_column<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        column: &ColumnDefinition,
    ) {
        statements.push(format!(
            "ALTER TABLE {} DROP COLUMN {};",
            g.qualified_name(dialect, table),
            dialect.quote_identifier(&column.name)
        ));
    }

    /// The standard form, which PostgreSQL, Oracle, DuckDB, SQLite 3.25+, MySQL 8+ and MariaDB
    /// 10.5+ all accept.
    pub fn append_rename_column<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        statements.push(format!(
            "ALTER TABLE {} RENAME COLUMN {} TO {};",
            g.qualified_name(dialect, table),
            dialect.quote_identifier(&before.name),
            dialect.quote_identifier(&after.name)
        ));
    }

    pub fn append_alter_column<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        _limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
        before: &ColumnDefinition,
        after: &ColumnDefinition,
    ) {
        let table_name = g.qualified_name(dialect, table);
        let name = dialect.quote_identifier(&after.name);

        let collation_changed = g.supports_column_collation()
            && g.column_collation_unavailable().is_none()
            && collations_differ(before, after);
        if !before.type_name.eq_ignore_ascii_case(&after.type_name) || collation_changed {
            // The standard restates the type to change the collation; a collation dropped goes
            // back to the type's own ("default").
            let collate = match column_collation(after) {
                Some(c) => g.collate_clause(dialect, c),
                None if collation_changed => g.collate_clause(dialect, "default"),
                None => String::new(),
            };
            statements.push(format!(
                "ALTER TABLE {table_name} ALTER COLUMN {name} TYPE {}{collate};",
                after.type_name
            ));
        }
        if before.is_nullable != after.is_nullable {
            statements.push(if after.is_nullable {
                format!("ALTER TABLE {table_name} ALTER COLUMN {name} DROP NOT NULL;")
            } else {
                format!("ALTER TABLE {table_name} ALTER COLUMN {name} SET NOT NULL;")
            });
        }
        if before.default_expression != after.default_expression {
            statements.push(match after.default_expression.as_deref() {
                Some(d) if !d.trim().is_empty() => {
                    format!("ALTER TABLE {table_name} ALTER COLUMN {name} SET DEFAULT {d};")
                }
                _ => format!("ALTER TABLE {table_name} ALTER COLUMN {name} DROP DEFAULT;"),
            });
        }
    }

    pub fn append_primary_key_change<G: DdlGenerator + ?Sized>(
        _g: &G,
        _dialect: &dyn Dialect,
        _statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        original: &TableDefinition,
        modified: &TableDefinition,
    ) {
        let before: Vec<&str> = original
            .primary_key_columns()
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        // A renamed key column is still the same key; it is compared under the name it had.
        let after: Vec<&str> = modified
            .primary_key_columns()
            .iter()
            .map(|c| c.original_name.as_deref().unwrap_or(&c.name))
            .collect();
        if before.len() == after.len()
            && before
                .iter()
                .zip(&after)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            return;
        }
        // Dropping a primary key needs its constraint name, which the designer does not know
        // because the catalogue readers do not report it yet. Saying so is better than emitting
        // a statement with a guessed name in it.
        limitations.push(DdlLimitation::new("Ddl_PrimaryKeyChangeUnsupported", &[]));
    }

    /// `COMMENT ON COLUMN <table>.<column> IS <value>;`, the standard statement the engines with
    /// separate comment statements share. `value` is already SQL: a literal, `NULL` or `''`.
    pub fn comment_on_column_statement<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        table: &TableDefinition,
        column: &str,
        value: &str,
    ) -> String {
        format!(
            "COMMENT ON COLUMN {}.{} IS {value};",
            g.qualified_name(dialect, table),
            dialect.quote_identifier(column)
        )
    }

    /// One `COMMENT ON COLUMN` statement for every column of `table` that has a comment.
    pub fn append_comment_on_column_statements<G: DdlGenerator + ?Sized>(
        g: &G,
        dialect: &dyn Dialect,
        statements: &mut Vec<String>,
        table: &TableDefinition,
    ) {
        for column in &table.columns {
            if let Some(comment) = column.comment.as_deref().filter(|c| !c.trim().is_empty()) {
                statements.push(comment_on_column_statement(
                    g,
                    dialect,
                    table,
                    &column.name,
                    &dialect.escape_literal(comment),
                ));
            }
        }
    }

    pub fn append_comments<G: DdlGenerator + ?Sized>(
        _g: &G,
        _dialect: &dyn Dialect,
        _statements: &mut Vec<String>,
        limitations: &mut Vec<DdlLimitation>,
        table: &TableDefinition,
    ) {
        // Comments are written very differently per engine, so the base reports them as
        // unhandled rather than guessing a syntax that would be rejected.
        for column in table
            .columns
            .iter()
            .filter(|c| !is_blank(c.comment.as_deref()))
        {
            limitations.push(DdlLimitation::new(
                "Ddl_CommentUnsupported",
                &[&column.name],
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDialect;
    use gogosql_abstractions::IndexColumn;

    fn dialect() -> TestDialect {
        TestDialect::ansi()
    }

    fn generator() -> AnsiDdlGenerator {
        AnsiDdlGenerator::default()
    }

    fn column(name: &str, type_name: &str) -> ColumnDefinition {
        ColumnDefinition {
            original_name: Some(name.to_string()),
            ..ColumnDefinition::new(name, type_name)
        }
    }

    fn key(name: &str, ordinal: u32) -> ColumnDefinition {
        ColumnDefinition {
            is_primary_key: true,
            key_ordinal: Some(ordinal),
            is_nullable: false,
            ..column(name, "INTEGER")
        }
    }

    fn table(columns: Vec<ColumnDefinition>) -> TableDefinition {
        TableDefinition {
            name: "t".into(),
            schema_name: None,
            columns,
            ..TableDefinition::default()
        }
    }

    /// Audit cycle 32: a dependent view is dropped in the table's own schema.
    #[test]
    fn a_rebuild_drops_dependent_views_in_the_tables_schema() {
        let mut original = table(vec![key("id", 1), column("a", "TEXT")]);
        original.schema_name = Some("aux".into());
        original
            .dependents
            .views
            .push(gogosql_abstractions::DependentView {
                name: "v".into(),
                create_sql: "CREATE VIEW v AS SELECT a FROM t".into(),
            });
        let mut modified = original.clone();
        modified.columns[1].type_name = "INTEGER".into();
        let script = ansi::rebuild_table(&generator(), &dialect(), &original, &modified, false);
        assert!(
            script
                .statements
                .iter()
                .any(|s| s == "DROP VIEW IF EXISTS \"aux\".\"v\";"),
            "{:?}",
            script.statements
        );
    }

    #[test]
    fn a_rebuild_refuses_a_new_not_null_column_without_default_before_any_statement() {
        let original = table(vec![key("id", 1), column("a", "TEXT")]);
        let mut modified = original.clone();
        modified.columns.push(ColumnDefinition {
            is_nullable: false,
            ..ColumnDefinition::new("b", "TEXT")
        });
        let script = ansi::rebuild_table(&generator(), &dialect(), &original, &modified, true);
        assert!(script.statements.is_empty(), "{:?}", script.statements);
        assert_eq!(
            script
                .limitations
                .iter()
                .map(|l| l.message_key.as_str())
                .collect::<Vec<_>>(),
            ["Ddl_NotNullColumnNeedsDefault"]
        );
        // With a default it is written, and the copy rolls back on a refused row.
        modified.columns[2].default_expression = Some("'x'".into());
        let script = ansi::rebuild_table(&generator(), &dialect(), &original, &modified, true);
        assert!(
            script
                .statements
                .iter()
                .any(|s| s.starts_with("INSERT OR ROLLBACK INTO")),
            "{:?}",
            script.statements
        );
        let script = ansi::rebuild_table(&generator(), &dialect(), &original, &modified, false);
        assert!(
            script
                .statements
                .iter()
                .any(|s| s.starts_with("INSERT INTO"))
        );
    }

    fn index(name: &str, unique: bool, columns: &[(&str, bool)]) -> IndexDefinition {
        IndexDefinition {
            included_columns: Vec::new(),
            owner: Default::default(),
            name: name.into(),
            original_name: Some(name.into()),
            is_unique: unique,
            columns: columns
                .iter()
                .map(|(n, d)| IndexColumn {
                    name: (*n).into(),
                    is_descending: *d,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn foreign_key(name: &str, column: &str, on_delete: ForeignKeyAction) -> ForeignKeyDefinition {
        ForeignKeyDefinition {
            deferral: Default::default(),
            match_kind: Default::default(),
            name: name.into(),
            original_name: Some(name.into()),
            columns: vec![column.into()],
            referenced_schema: None,
            referenced_table: "other".into(),
            referenced_columns: vec!["id".into()],
            on_delete,
            on_update: ForeignKeyAction::NoAction,
        }
    }

    fn indexed() -> TableDefinition {
        TableDefinition {
            indexes: vec![index("ix_t_a", true, &[("a", false), ("d", true)])],
            ..table(vec![key("id", 1), column("a", "TEXT"), column("d", "DATE")])
        }
    }

    fn referencing() -> TableDefinition {
        TableDefinition {
            foreign_keys: vec![foreign_key("fk_t_a", "a", ForeignKeyAction::Cascade)],
            ..table(vec![key("id", 1), column("a", "INTEGER")])
        }
    }

    fn keys(script: &DdlScript) -> Vec<&str> {
        script
            .limitations
            .iter()
            .map(|l| l.message_key.as_str())
            .collect()
    }

    #[test]
    fn a_table_needs_a_column() {
        let script = generator().generate_create(&dialect(), &table(vec![]));
        assert!(!script.has_statements());
        assert_eq!(keys(&script), ["Ddl_TableNeedsAColumn"]);
    }

    #[test]
    fn a_table_is_created_with_its_key() {
        let mut name = column("name", "VARCHAR(255)");
        name.is_nullable = false;
        name.default_expression = Some("'x'".into());
        let mut t = table(vec![key("id", 1), name]);
        t.schema_name = Some("s".into());
        let script = generator().generate_create(&dialect(), &t);
        assert_eq!(
            script.to_script(),
            "CREATE TABLE \"s\".\"t\" (\n    \"id\" INTEGER NOT NULL,\n    \"name\" VARCHAR(255) DEFAULT 'x' NOT NULL,\n    PRIMARY KEY (\"id\")\n);"
        );
        assert!(!script.has_limitations());
    }

    #[test]
    fn a_key_is_declared_in_its_own_order_not_the_columns() {
        let t = table(vec![key("a", 2), key("b", 1)]);
        let statement = &generator().generate_create(&dialect(), &t).statements[0];
        assert!(statement.contains("PRIMARY KEY (\"b\", \"a\")"));
    }

    #[test]
    fn an_identity_is_scripted_with_its_start_and_step() {
        let mut id = key("id", 1);
        id.identity = Some(ColumnIdentity {
            always: false,
            seed: Some(100),
            increment: Some(5),
        });
        let mut other = column("n", "INTEGER");
        other.identity = Some(ColumnIdentity {
            always: true,
            seed: None,
            increment: None,
        });
        let script = generator()
            .generate_create(&dialect(), &table(vec![id, other]))
            .to_script();
        assert!(script.contains("\"id\" INTEGER GENERATED BY DEFAULT AS IDENTITY (START WITH 100 INCREMENT BY 5) NOT NULL"));
        assert!(script.contains("\"n\" INTEGER GENERATED ALWAYS AS IDENTITY,"));
    }

    #[test]
    fn a_computed_column_takes_neither_default_nor_null_clause() {
        let mut total = column("total", "INTEGER");
        total.computed_expression = Some("a + b".into());
        total.is_computed_stored = true;
        total.default_expression = Some("1".into());
        let script = generator()
            .generate_create(&dialect(), &table(vec![total]))
            .to_script();
        assert!(script.contains("\"total\" INTEGER GENERATED ALWAYS AS (a + b) STORED\n"));
    }

    #[test]
    fn comment_and_identity_changes_are_never_silent() {
        let before = column("a", "INTEGER");
        let mut after = before.clone();
        after.comment = Some("new".into());
        let script = generator().generate_alter(
            &dialect(),
            &table(vec![before.clone()]),
            &table(vec![after]),
        );
        assert_eq!(keys(&script), ["Ddl_CommentUnsupported"]);

        let mut after = before.clone();
        after.identity = Some(ColumnIdentity::default());
        let script =
            generator().generate_alter(&dialect(), &table(vec![before]), &table(vec![after]));
        assert!(keys(&script).contains(&"Ddl_IdentityChangeUnsupported"));
    }

    #[test]
    fn a_comment_changed_with_the_type_is_still_written() {
        let mut before = column("a", "TEXT");
        before.comment = Some("x".into());
        let mut after = column("a", "VARCHAR(10)");
        after.comment = Some("y".into());

        // An engine without comment statements reports it.
        let script = generator().generate_alter(
            &dialect(),
            &table(vec![before.clone()]),
            &table(vec![after.clone()]),
        );
        assert!(keys(&script).contains(&"Ddl_CommentUnsupported"));

        // An engine with COMMENT ON gets both the type change and the comment.
        struct CommentOn;
        impl DdlGenerator for CommentOn {
            fn column_types(&self) -> &[&'static str] {
                &["TEXT"]
            }
            fn append_comments(
                &self,
                dialect: &dyn Dialect,
                statements: &mut Vec<String>,
                _limitations: &mut Vec<DdlLimitation>,
                table: &TableDefinition,
            ) {
                ansi::append_comment_on_column_statements(self, dialect, statements, table);
            }
        }
        let script =
            CommentOn.generate_alter(&dialect(), &table(vec![before]), &table(vec![after]));
        assert!(
            script.statements.iter().any(|s| s.contains("VARCHAR(10)")),
            "{:?}",
            script.statements
        );
        assert!(
            script
                .statements
                .iter()
                .any(|s| s.starts_with("COMMENT ON COLUMN") && s.contains("'y'")),
            "{:?}",
            script.statements
        );
    }

    #[test]
    fn comments_are_reported_rather_than_guessed() {
        let mut c = column("a", "TEXT");
        c.comment = Some("hello".into());
        let script = generator().generate_create(&dialect(), &table(vec![c]));
        assert_eq!(keys(&script), ["Ddl_CommentUnsupported"]);
    }

    #[test]
    fn an_index_is_created_with_the_table() {
        let script = generator()
            .generate_create(&dialect(), &indexed())
            .to_script();
        assert!(script.contains("CREATE UNIQUE INDEX \"ix_t_a\" ON \"t\" (\"a\", \"d\" DESC);"));
    }

    #[test]
    fn an_index_over_a_column_the_table_does_not_have_is_reported() {
        let mut t = indexed();
        t.indexes[0].columns = vec![IndexColumn {
            name: "nowhere".into(),
            is_descending: false,
            ..Default::default()
        }];
        let script = generator().generate_create(&dialect(), &t);
        assert!(!script.to_script().contains("nowhere"));
        assert_eq!(keys(&script), ["Ddl_IndexUnknownColumn"]);
        t.indexes[0].columns.clear();
        assert_eq!(
            keys(&generator().generate_create(&dialect(), &t)),
            ["Ddl_IndexNeedsColumns"]
        );
    }

    #[test]
    fn a_changed_index_is_dropped_and_created_again() {
        let original = indexed();
        let mut modified = original.clone();
        modified.indexes[0].is_unique = false;
        let statements = generator()
            .generate_alter(&dialect(), &original, &modified)
            .statements;
        assert_eq!(statements.len(), 2);
        assert_eq!(statements[0], "DROP INDEX \"ix_t_a\";");
        assert!(statements[1].starts_with("CREATE INDEX \"ix_t_a\""));
    }

    #[test]
    fn index_kinds_prefixes_expressions_and_parsers_are_written_back() {
        let mut t = indexed();
        t.indexes[0].is_unique = false;
        t.indexes[0].kind = gogosql_abstractions::IndexKind::FullText;
        t.indexes[0].parser = Some("ngram".into());
        t.indexes[0].columns[0].prefix_length = Some(10);
        t.indexes[0].columns[1] = IndexColumn {
            name: "lower(a)".into(),
            expression: Some("lower(a)".into()),
            ..Default::default()
        };
        let script = generator().generate_create(&dialect(), &t).to_script();
        assert!(
            script.contains(
                "CREATE FULLTEXT INDEX \"ix_t_a\" ON \"t\" (\"a\"(10), (lower(a))) WITH PARSER \"ngram\";"
            ),
            "{script}"
        );
        // Kind, parser, prefix and expression are part of what makes an index the same.
        let mut other = t.clone();
        other.indexes[0].columns[0].prefix_length = Some(5);
        assert!(!indexes_match(&t.indexes[0], &other.indexes[0]));
        assert!(indexes_match(&t.indexes[0], &t.indexes[0].clone()));
    }

    #[test]
    fn a_read_only_index_is_kept_and_reported_never_rebuilt() {
        let mut original = indexed();
        original.indexes[0].read_only_reason = Some("Ddl_IndexPartUndescribed".into());
        let mut modified = original.clone();
        // Unchanged: nothing to do.
        assert!(
            generator()
                .generate_alter(&dialect(), &original, &modified)
                .statements
                .is_empty()
        );
        // Changed: reported, and neither dropped nor rebuilt.
        modified.indexes[0].is_unique = false;
        let script = generator().generate_alter(&dialect(), &original, &modified);
        assert!(script.statements.is_empty(), "{:?}", script.statements);
        assert_eq!(keys(&script), ["Ddl_IndexPartUndescribed"]);
    }

    #[test]
    fn an_index_the_design_no_longer_has_is_dropped() {
        let original = indexed();
        let modified = TableDefinition {
            indexes: vec![],
            ..original.clone()
        };
        let statements = generator()
            .generate_alter(&dialect(), &original, &modified)
            .statements;
        assert_eq!(statements, ["DROP INDEX \"ix_t_a\";"]);
    }

    #[test]
    fn an_unchanged_table_needs_no_statement() {
        let original = indexed();
        let script = generator().generate_alter(&dialect(), &original, &original);
        assert!(!script.has_statements() && !script.has_limitations());
    }

    #[test]
    fn a_foreign_key_is_declared_with_the_table() {
        let script = generator()
            .generate_create(&dialect(), &referencing())
            .to_script();
        assert!(script.contains(
            "CONSTRAINT \"fk_t_a\" FOREIGN KEY (\"a\") REFERENCES \"other\" (\"id\") ON DELETE CASCADE"
        ));
    }

    #[test]
    fn a_foreign_key_that_says_too_little_is_reported() {
        let mut t = referencing();
        t.foreign_keys[0].referenced_columns.clear();
        let script = generator().generate_create(&dialect(), &t);
        assert!(!script.to_script().contains("FOREIGN KEY"));
        assert_eq!(keys(&script), ["Ddl_ForeignKeyIncomplete"]);
        let mut t = referencing();
        t.foreign_keys[0].columns = vec!["nowhere".into()];
        assert_eq!(
            keys(&generator().generate_create(&dialect(), &t)),
            ["Ddl_ForeignKeyUnknownColumn"]
        );
    }

    #[test]
    fn foreign_keys_are_dropped_and_changed() {
        let original = referencing();
        let without = TableDefinition {
            foreign_keys: vec![],
            ..original.clone()
        };
        assert_eq!(
            generator()
                .generate_alter(&dialect(), &original, &without)
                .statements,
            ["ALTER TABLE \"t\" DROP CONSTRAINT \"fk_t_a\";"]
        );

        let mut modified = original.clone();
        modified.foreign_keys[0].on_delete = ForeignKeyAction::SetNull;
        let statements = generator()
            .generate_alter(&dialect(), &original, &modified)
            .statements;
        assert_eq!(statements.len(), 2);
        assert!(statements[0].starts_with("ALTER TABLE \"t\" DROP CONSTRAINT"));
        assert!(statements[1].starts_with("ALTER TABLE \"t\" ADD CONSTRAINT"));
        assert!(statements[1].contains("ON DELETE SET NULL"));
    }

    #[test]
    fn dependent_indexes_and_keys_are_dropped_before_the_column_they_use() {
        let mut original = indexed();
        original.foreign_keys = vec![foreign_key("fk_t_d", "d", ForeignKeyAction::NoAction)];
        original.columns[2].type_name = "INTEGER".into();
        let mut modified = original.clone();
        modified.columns.retain(|c| c.name != "d");
        modified.indexes.clear();
        modified.foreign_keys.clear();

        let statements = generator()
            .generate_alter(&dialect(), &original, &modified)
            .statements;
        assert_eq!(
            statements,
            [
                "ALTER TABLE \"t\" DROP CONSTRAINT \"fk_t_d\";",
                "DROP INDEX \"ix_t_a\";",
                "ALTER TABLE \"t\" DROP COLUMN \"d\";",
            ]
        );
    }

    #[test]
    fn new_indexes_and_keys_are_created_after_the_columns_they_use() {
        let original = table(vec![key("id", 1)]);
        let mut modified = original.clone();
        modified.columns.push(ColumnDefinition::new("a", "INTEGER"));
        modified.indexes.push(IndexDefinition {
            original_name: None,
            ..index("ix_a", false, &[("a", false)])
        });
        modified.foreign_keys.push(ForeignKeyDefinition {
            original_name: None,
            ..foreign_key("fk_a", "a", ForeignKeyAction::NoAction)
        });

        let statements = generator()
            .generate_alter(&dialect(), &original, &modified)
            .statements;
        assert_eq!(statements.len(), 3);
        assert!(statements[0].starts_with("ALTER TABLE \"t\" ADD COLUMN \"a\""));
        assert!(statements[1].starts_with("ALTER TABLE \"t\" ADD CONSTRAINT \"fk_a\""));
        assert!(statements[2].starts_with("CREATE INDEX \"ix_a\""));
    }

    #[test]
    fn an_index_over_a_renamed_column_is_recreated_under_the_new_name_after_the_rename() {
        let original = indexed();
        let mut modified = original.clone();
        modified.columns[1].name = "b".into();
        modified.indexes[0].columns[0].name = "b".into();
        let statements = generator()
            .generate_alter(&dialect(), &original, &modified)
            .statements;
        assert_eq!(
            statements,
            [
                "DROP INDEX \"ix_t_a\";",
                "ALTER TABLE \"t\" RENAME COLUMN \"a\" TO \"b\";",
                "CREATE UNIQUE INDEX \"ix_t_a\" ON \"t\" (\"b\", \"d\" DESC);",
            ]
        );
    }

    #[test]
    fn columns_are_renamed_altered_added_and_dropped() {
        let original = table(vec![
            key("id", 1),
            column("a", "TEXT"),
            column("gone", "TEXT"),
        ]);
        let mut renamed = column("a", "VARCHAR(10)");
        renamed.name = "b".into();
        renamed.is_nullable = false;
        renamed.default_expression = Some("'x'".into());
        let mut added = ColumnDefinition::new("c", "INTEGER");
        added.is_nullable = false;
        let modified = table(vec![key("id", 1), renamed, added]);

        let script = generator().generate_alter(&dialect(), &original, &modified);
        assert_eq!(
            script.statements,
            [
                "ALTER TABLE \"t\" DROP COLUMN \"gone\";",
                "ALTER TABLE \"t\" RENAME COLUMN \"a\" TO \"b\";",
                "ALTER TABLE \"t\" ALTER COLUMN \"b\" TYPE VARCHAR(10);",
                "ALTER TABLE \"t\" ALTER COLUMN \"b\" SET NOT NULL;",
                "ALTER TABLE \"t\" ALTER COLUMN \"b\" SET DEFAULT 'x';",
                "ALTER TABLE \"t\" ADD COLUMN \"c\" INTEGER NOT NULL;",
            ]
        );
        assert_eq!(keys(&script), ["Ddl_NotNullColumnNeedsDefault"]);
    }

    #[test]
    fn a_new_column_reusing_a_renamed_columns_name_is_added_not_matched() {
        let original = table(vec![column("a", "TEXT")]);
        let mut renamed = column("a", "TEXT");
        renamed.name = "b".into();
        let fresh = ColumnDefinition::new("a", "TEXT");
        let modified = table(vec![renamed, fresh]);
        let statements = generator()
            .generate_alter(&dialect(), &original, &modified)
            .statements;
        assert_eq!(
            statements,
            [
                "ALTER TABLE \"t\" RENAME COLUMN \"a\" TO \"b\";",
                "ALTER TABLE \"t\" ADD COLUMN \"a\" TEXT;"
            ]
        );
    }

    /// Audit cycle 32: an unnamed constraint is kept by content; changing or removing it is
    /// reported, never written as `DROP CONSTRAINT ""`.
    #[test]
    fn an_unnamed_constraint_is_never_dropped_by_an_empty_name() {
        let mut original = table(vec![column("a", "INT")]);
        original
            .constraints
            .push(TableConstraintDefinition::check(String::new(), "a > 0"));
        let mut kept = original.clone();
        kept.constraints[0].original_name = Some(String::new());
        let script = generator().generate_alter(&dialect(), &original, &kept);
        assert!(script.statements.is_empty(), "{:?}", script.statements);
        assert!(script.limitations.is_empty());
        let mut removed = original.clone();
        removed.constraints.clear();
        let script = generator().generate_alter(&dialect(), &original, &removed);
        assert!(script.statements.is_empty(), "{:?}", script.statements);
        assert_eq!(keys(&script), ["Ddl_ConstraintUnnamed"]);
    }

    /// Audit cycle 32: swapped names go through a temporary name instead of colliding.
    #[test]
    fn swapped_column_names_are_renamed_through_a_temporary_name() {
        let original = table(vec![column("a", "TEXT"), column("b", "TEXT")]);
        let mut first = column("a", "TEXT");
        first.name = "b".into();
        let mut second = column("b", "TEXT");
        second.name = "a".into();
        let modified = table(vec![first, second]);
        let statements = generator()
            .generate_alter(&dialect(), &original, &modified)
            .statements;
        assert_eq!(
            statements,
            [
                "ALTER TABLE \"t\" RENAME COLUMN \"b\" TO \"b__ggs_rename\";",
                "ALTER TABLE \"t\" RENAME COLUMN \"a\" TO \"b\";",
                "ALTER TABLE \"t\" RENAME COLUMN \"b__ggs_rename\" TO \"a\";",
            ]
        );
    }

    #[test]
    fn a_table_rename_comes_first() {
        let original = table(vec![column("a", "TEXT")]);
        let modified = TableDefinition {
            name: "u".into(),
            ..original.clone()
        };
        assert_eq!(
            generator()
                .generate_alter(&dialect(), &original, &modified)
                .statements,
            ["ALTER TABLE \"t\" RENAME TO \"u\";"]
        );
    }

    #[test]
    fn a_changed_computed_column_is_reported_rather_than_altered() {
        let mut computed = column("c", "INTEGER");
        computed.computed_expression = Some("a + 1".into());
        let original = table(vec![computed.clone()]);
        computed.computed_expression = Some("a + 2".into());
        let script = generator().generate_alter(&dialect(), &original, &table(vec![computed]));
        assert!(!script.has_statements());
        assert_eq!(keys(&script), ["Ddl_GeneratedColumnChangeUnsupported"]);
    }

    #[test]
    fn a_primary_key_change_is_reported() {
        let original = table(vec![key("id", 1), column("a", "INTEGER")]);
        let modified = table(vec![column("id", "INTEGER"), key("a", 1)]);
        let script = generator().generate_alter(&dialect(), &original, &modified);
        assert!(keys(&script).contains(&"Ddl_PrimaryKeyChangeUnsupported"));

        // A renamed key column is still the same key.
        let mut renamed = key("id", 1);
        renamed.name = "ident".into();
        let script = generator().generate_alter(
            &dialect(),
            &original,
            &table(vec![renamed, column("a", "INTEGER")]),
        );
        assert!(!keys(&script).contains(&"Ddl_PrimaryKeyChangeUnsupported"));
    }

    /// An engine in the shape the provider crates write one: it overrides a few hooks and calls
    /// the base for the rest of what it does.
    struct NumberedOnlyByKey;

    impl DdlGenerator for NumberedOnlyByKey {
        fn column_types(&self) -> &[&'static str] {
            &["INTEGER"]
        }
        fn auto_increment_needs_primary_key(&self) -> bool {
            true
        }
        fn supports_on_update(&self) -> bool {
            false
        }
        fn identity_clause(&self, _dialect: &dyn Dialect, _identity: &ColumnIdentity) -> String {
            " AUTO_INCREMENT".into()
        }
        fn column_clause(&self, dialect: &dyn Dialect, column: &ColumnDefinition) -> String {
            let mut clause = ansi::column_clause(self, dialect, column);
            if let Some(comment) = &column.comment {
                clause.push_str(&format!(" COMMENT {}", dialect.escape_literal(comment)));
            }
            clause
        }
        fn append_comments(
            &self,
            _dialect: &dyn Dialect,
            _statements: &mut Vec<String>,
            _limitations: &mut Vec<DdlLimitation>,
            _table: &TableDefinition,
        ) {
        }
        fn drop_index_statement(
            &self,
            dialect: &dyn Dialect,
            table: &TableDefinition,
            index: &IndexDefinition,
        ) -> String {
            format!(
                "DROP INDEX {} ON {};",
                dialect.quote_identifier(&index.name),
                self.qualified_name(dialect, table)
            )
        }
    }

    #[test]
    fn the_template_calls_an_engines_hooks() {
        let mut id = key("id", 1);
        id.identity = Some(ColumnIdentity::default());
        id.comment = Some("it's the key".into());
        let mut numbered = column("n", "INTEGER");
        numbered.identity = Some(ColumnIdentity::default());
        let mut t = table(vec![id, numbered]);
        t.foreign_keys = vec![ForeignKeyDefinition {
            on_update: ForeignKeyAction::Cascade,
            ..foreign_key("fk", "n", ForeignKeyAction::Cascade)
        }];

        let engine = NumberedOnlyByKey;
        let script = engine.generate_create(&dialect(), &t);
        let text = script.to_script();
        assert!(
            text.contains("\"id\" INTEGER AUTO_INCREMENT NOT NULL COMMENT 'it''s the key'"),
            "{text}"
        );
        assert!(text.contains("ON DELETE CASCADE") && !text.contains("ON UPDATE"));
        assert_eq!(keys(&script), ["Ddl_AutoIncrementNeedsKey"]);

        let original = indexed();
        let modified = TableDefinition {
            indexes: vec![],
            ..original.clone()
        };
        assert_eq!(
            engine
                .generate_alter(&dialect(), &original, &modified)
                .statements,
            ["DROP INDEX \"ix_t_a\" ON \"t\";"]
        );

        // The same hooks are reachable through the trait object a dialect hands out.
        let as_object: &dyn DdlGenerator = &engine;
        assert_eq!(as_object.column_types(), ["INTEGER"]);
    }

    #[test]
    fn an_engine_that_numbers_nothing_says_so() {
        struct NoNumbering;
        impl DdlGenerator for NoNumbering {
            fn column_types(&self) -> &[&'static str] {
                &[]
            }
            fn supports_auto_increment(&self) -> bool {
                false
            }
        }
        let mut id = key("id", 1);
        id.identity = Some(ColumnIdentity::default());
        let script = NoNumbering.generate_create(&dialect(), &table(vec![id]));
        assert_eq!(keys(&script), ["Ddl_AutoIncrementUnsupported"]);
    }

    #[test]
    fn the_suggested_type_comes_from_the_dialect() {
        assert_eq!(
            generator().suggest_type_name(&dialect(), InferredColumnType::WholeNumber),
            "BIGINT"
        );
        assert_eq!(generator().column_types(), DEFAULT_COLUMN_TYPES);
    }

    #[test]
    fn check_and_unique_constraints_are_created_and_altered() {
        use gogosql_abstractions::TableConstraintDefinition as C;
        let mut original = table(vec![column("a", "INT"), column("b", "INT")]);
        original.constraints = vec![
            C::check("ck_a", "CHECK ((a > 0))"),
            C::unique("uq_b", vec!["b".into()]),
        ];
        let create = generator().generate_create(&dialect(), &original);
        assert!(create.statements[0].contains("CHECK (a > 0)"), "{create:?}");
        assert!(create.statements[0].contains("UNIQUE ("), "{create:?}");

        let mut modified = original.clone();
        modified.constraints[0].expression = "a >= 0".into();
        modified.constraints.remove(1);
        modified.constraints.push(TableConstraintDefinition {
            name: "uq_ab".into(),
            kind: TableConstraintKind::Unique,
            columns: vec!["a".into(), "b".into()],
            ..Default::default()
        });
        let alter = generator().generate_alter(&dialect(), &original, &modified);
        assert!(alter.limitations.is_empty(), "{alter:?}");
        assert_eq!(alter.statements.len(), 4, "{alter:?}");
        assert!(alter.statements[0].contains("DROP CONSTRAINT"));
        assert!(alter.statements[1].contains("DROP CONSTRAINT"));
        assert!(
            alter.statements[2].contains("ADD CONSTRAINT")
                && alter.statements[2].contains("CHECK (a >= 0)")
        );
        assert!(alter.statements[3].contains("UNIQUE ("));
        // Unchanged constraints produce nothing.
        let same = generator().generate_alter(&dialect(), &original, &original);
        assert!(same.statements.is_empty());
    }

    #[test]
    fn an_engine_without_constraint_changes_reports_them() {
        struct Frozen;
        impl DdlGenerator for Frozen {
            fn column_types(&self) -> &[&'static str] {
                &[]
            }
            fn supports_constraint_changes(&self) -> bool {
                false
            }
        }
        let original = table(vec![column("a", "INT")]);
        let mut modified = original.clone();
        modified.constraints.push(TableConstraintDefinition {
            kind: TableConstraintKind::Check,
            expression: "a > 1".into(),
            ..Default::default()
        });
        let alter = Frozen.generate_alter(&dialect(), &original, &modified);
        assert!(alter.statements.is_empty());
        assert_eq!(keys(&alter), ["Ddl_ConstraintChangeUnsupported"]);
    }

    #[test]
    fn constraint_differences_are_found_by_original_name() {
        let mut original = table(vec![column("a", "INT")]);
        original
            .constraints
            .push(TableConstraintDefinition::check("ck_a", "a > 0"));
        let same = original.clone();
        assert!(!constraints_differ(&original, &same));
        let mut changed = original.clone();
        changed.constraints[0].expression = "a > 1".into();
        assert!(constraints_differ(&original, &changed));
        let mut dropped = original.clone();
        dropped.constraints.clear();
        assert!(constraints_differ(&original, &dropped));
        let mut added = original.clone();
        added
            .constraints
            .push(TableConstraintDefinition::check("ck_b", "a < 9"));
        added.constraints[1].original_name = None;
        assert!(constraints_differ(&original, &added));
    }

    #[test]
    fn dependent_views_follow_views_of_views_in_creation_order() {
        let views = vec![
            (
                "v1".to_string(),
                "CREATE VIEW v1 AS SELECT a FROM \"T\"".to_string(),
            ),
            (
                "other".to_string(),
                "CREATE VIEW other AS SELECT * FROM t_log".to_string(),
            ),
            (
                "v2".to_string(),
                "CREATE VIEW v2 AS SELECT * FROM v1".to_string(),
            ),
            (
                "v3".to_string(),
                "CREATE VIEW v3 AS SELECT * FROM [v2] JOIN x".to_string(),
            ),
        ];
        let found: Vec<String> = dependent_views("t", &views)
            .into_iter()
            .map(|v| v.name)
            .collect();
        assert_eq!(found, ["v1", "v2", "v3"]);
        assert!(dependent_views("nothing", &views).is_empty());
    }
}
