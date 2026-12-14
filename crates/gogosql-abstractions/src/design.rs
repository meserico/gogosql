//! The engine-neutral table model the designer edits and the DDL generators read.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColumnIdentity {
    /// The engine always supplies the value and refuses one from the user.
    pub always: bool,
    /// Wide enough for every engine's identity: SQL Server allows a decimal(38,0) one.
    pub seed: Option<i128>,
    pub increment: Option<i128>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDefinition {
    pub name: String,
    /// The name in the table as it is now; `None` for a column the design adds. This is what
    /// tells a rename from a drop plus an add, which would empty the column.
    pub original_name: Option<String>,
    pub type_name: String,
    pub is_nullable: bool,
    pub is_primary_key: bool,
    /// Position within the primary key; key order is part of the key.
    pub key_ordinal: Option<u32>,
    pub default_expression: Option<String>,
    pub comment: Option<String>,
    /// What else the engine keeps on the column, verbatim (MySQL `on update CURRENT_TIMESTAMP`).
    pub engine_attributes: Option<String>,
    pub identity: Option<ColumnIdentity>,
    pub computed_expression: Option<String>,
    pub is_computed_stored: bool,
    /// The column's own collation, as the engine names it; `None` when the column follows the
    /// default of its table or database (catalogues report only a collation that differs).
    pub collation: Option<String>,
}

impl ColumnDefinition {
    pub fn new(name: impl Into<String>, type_name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            original_name: None,
            type_name: type_name.into(),
            is_nullable: true,
            is_primary_key: false,
            key_ordinal: None,
            default_expression: None,
            comment: None,
            engine_attributes: None,
            identity: None,
            computed_expression: None,
            is_computed_stored: false,
            collation: None,
        }
    }
}

/// One part of an index key: a column, or an expression the engine keeps verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexColumn {
    /// The column, or the expression's text for an expression part.
    pub name: String,
    pub is_descending: bool,
    /// The leading characters (or bytes) of the column the key holds (MySQL `name(10)`).
    pub prefix_length: Option<u32>,
    /// The expression of an expression part (`lower(email)`), written back as `(expression)`.
    pub expression: Option<String>,
}

/// What an index is beside a plain (B-tree or the engine's default) index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum IndexKind {
    #[default]
    Plain,
    /// A full-text index (MySQL `FULLTEXT`).
    FullText,
    /// A spatial index (MySQL `SPATIAL`).
    Spatial,
}

impl IndexKind {
    /// The keyword before `INDEX` in `CREATE … INDEX`; empty for a plain index.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::FullText => "FULLTEXT",
            Self::Spatial => "SPATIAL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexDefinition {
    /// The schema that owns the index where it may differ from the table's (Oracle: an index
    /// another user created on the table); `None` for the table's own schema.
    pub owner: Option<String>,
    pub name: String,
    pub original_name: Option<String>,
    pub is_unique: bool,
    pub columns: Vec<IndexColumn>,
    /// Columns stored in the index beside its key (`INCLUDE (…)`), in index order; empty for an
    /// engine or index without them.
    pub included_columns: Vec<String>,
    pub kind: IndexKind,
    /// The parser of a full-text index (MySQL `WITH PARSER ngram`).
    pub parser: Option<String>,
    /// Why the index cannot be written back from this definition (a part the driver does not
    /// describe), as a localization key taking the index name; `Some` keeps it as it is: shown,
    /// never recreated, and reported instead of being dropped silently.
    pub read_only_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ForeignKeyAction {
    #[default]
    NoAction,
    Cascade,
    SetNull,
    SetDefault,
    Restrict,
}

impl ForeignKeyAction {
    pub const ALL: [Self; 5] = [
        Self::NoAction,
        Self::Cascade,
        Self::SetNull,
        Self::SetDefault,
        Self::Restrict,
    ];
    pub fn sql(self) -> &'static str {
        match self {
            Self::NoAction => "NO ACTION",
            Self::Cascade => "CASCADE",
            Self::SetNull => "SET NULL",
            Self::SetDefault => "SET DEFAULT",
            Self::Restrict => "RESTRICT",
        }
    }
    /// Reads an engine's rule text (`CASCADE`, `SET NULL`, ...); unknown text is `NoAction`.
    pub fn parse(rule: &str) -> Self {
        match rule.trim().to_ascii_uppercase().replace('_', " ").as_str() {
            "CASCADE" => Self::Cascade,
            "SET NULL" => Self::SetNull,
            "SET DEFAULT" => Self::SetDefault,
            "RESTRICT" => Self::Restrict,
            _ => Self::NoAction,
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::NoAction => "Enum_ForeignKeyAction_NoAction",
            Self::Cascade => "Enum_ForeignKeyAction_Cascade",
            Self::SetNull => "Enum_ForeignKeyAction_SetNull",
            Self::SetDefault => "Enum_ForeignKeyAction_SetDefault",
            Self::Restrict => "Enum_ForeignKeyAction_Restrict",
        }
    }
}

/// When a foreign key is checked: at once (`NOT DEFERRABLE`, what every engine does when
/// nothing is said), or deferrable, starting immediate or deferred to the commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ForeignKeyDeferral {
    #[default]
    NotDeferrable,
    InitiallyImmediate,
    InitiallyDeferred,
}

impl ForeignKeyDeferral {
    pub const ALL: [Self; 3] = [
        Self::NotDeferrable,
        Self::InitiallyImmediate,
        Self::InitiallyDeferred,
    ];
    /// The clause written after the key's actions; empty for the default.
    pub fn sql(self) -> &'static str {
        match self {
            Self::NotDeferrable => "",
            Self::InitiallyImmediate => "DEFERRABLE INITIALLY IMMEDIATE",
            Self::InitiallyDeferred => "DEFERRABLE INITIALLY DEFERRED",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::NotDeferrable => "Enum_ForeignKeyDeferral_NotDeferrable",
            Self::InitiallyImmediate => "Enum_ForeignKeyDeferral_Immediate",
            Self::InitiallyDeferred => "Enum_ForeignKeyDeferral_Deferred",
        }
    }
    /// From the two flags catalogues report (deferrable, initially deferred).
    pub fn from_flags(deferrable: bool, deferred: bool) -> Self {
        match (deferrable, deferred) {
            (false, _) => Self::NotDeferrable,
            (true, false) => Self::InitiallyImmediate,
            (true, true) => Self::InitiallyDeferred,
        }
    }
}

/// How a multi-column foreign key treats a row with some of its columns null.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ForeignKeyMatch {
    /// `MATCH SIMPLE`, the default: any null column exempts the row.
    #[default]
    Simple,
    /// `MATCH FULL`: all columns null, or none.
    Full,
    /// `MATCH PARTIAL`.
    Partial,
}

impl ForeignKeyMatch {
    pub const ALL: [Self; 3] = [Self::Simple, Self::Full, Self::Partial];
    /// The clause written after the referenced columns; empty for the default.
    pub fn sql(self) -> &'static str {
        match self {
            Self::Simple => "",
            Self::Full => "MATCH FULL",
            Self::Partial => "MATCH PARTIAL",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Simple => "Enum_ForeignKeyMatch_Simple",
            Self::Full => "Enum_ForeignKeyMatch_Full",
            Self::Partial => "Enum_ForeignKeyMatch_Partial",
        }
    }
    /// Reads `FULL`, `PARTIAL`, `SIMPLE` or a catalogue's letter (`f`, `p`, `s`); anything
    /// else is the default.
    pub fn parse(text: &str) -> Self {
        match text.trim().to_ascii_uppercase().as_str() {
            "FULL" | "F" => Self::Full,
            "PARTIAL" | "P" => Self::Partial,
            _ => Self::Simple,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ForeignKeyDefinition {
    pub name: String,
    pub original_name: Option<String>,
    pub columns: Vec<String>,
    pub referenced_schema: Option<String>,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
    pub on_delete: ForeignKeyAction,
    pub on_update: ForeignKeyAction,
    pub deferral: ForeignKeyDeferral,
    pub match_kind: ForeignKeyMatch,
}

/// What a table constraint other than the primary key and the foreign keys checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum TableConstraintKind {
    /// `CHECK (expression)`.
    #[default]
    Check,
    /// `UNIQUE (columns)`.
    Unique,
}

impl TableConstraintKind {
    pub const ALL: [Self; 2] = [Self::Check, Self::Unique];
    pub fn sql(self) -> &'static str {
        match self {
            Self::Check => "CHECK",
            Self::Unique => "UNIQUE",
        }
    }
}

/// A CHECK or UNIQUE constraint of a table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TableConstraintDefinition {
    /// Empty for a constraint the engine names by itself.
    pub name: String,
    /// The name in the table as it is now; `None` for a constraint the design adds.
    pub original_name: Option<String>,
    pub kind: TableConstraintKind,
    /// The columns of a UNIQUE constraint, in order.
    pub columns: Vec<String>,
    /// The condition of a CHECK constraint, without the `CHECK` keyword and outer parentheses.
    pub expression: String,
}

impl TableConstraintDefinition {
    pub fn check(name: impl Into<String>, expression: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            original_name: Some(name.clone()),
            name,
            kind: TableConstraintKind::Check,
            columns: Vec::new(),
            expression: strip_check(&expression.into()),
        }
    }

    pub fn unique(name: impl Into<String>, columns: Vec<String>) -> Self {
        let name = name.into();
        Self {
            original_name: Some(name.clone()),
            name,
            kind: TableConstraintKind::Unique,
            columns,
            expression: String::new(),
        }
    }
}

/// A check condition as catalogues report it (`CHECK ((a > 0))`, `(a > 0)`, `a > 0`) reduced to
/// the bare condition: the `CHECK` keyword and every pair of parentheses enclosing the whole
/// condition go.
pub fn strip_check(text: &str) -> String {
    let mut s = text.trim();
    // `get` keeps every slice on a character boundary: catalogue text may be any language.
    if s.get(..5).is_some_and(|w| w.eq_ignore_ascii_case("CHECK"))
        && !s[5..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
    {
        s = s[5..].trim_start();
    }
    // A trailing NOT VALID / NO INHERIT (PostgreSQL) is not part of the condition.
    for suffix in [" NOT VALID", " NO INHERIT"] {
        let cut = s.len().saturating_sub(suffix.len());
        if cut > 0 && s.get(cut..).is_some_and(|t| t.eq_ignore_ascii_case(suffix)) {
            s = s[..cut].trim_end();
        }
    }
    while s.starts_with('(') && s.ends_with(')') && encloses(s) {
        s = s[1..s.len() - 1].trim();
    }
    s.to_string()
}

/// Whether the parenthesis opening `s` is the one closing it (quotes respected).
fn encloses(s: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let last = s.char_indices().last().map_or(0, |(i, _)| i);
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '\'' | '"' | '`' => quote = Some(c),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 && i != last {
                        return false;
                    }
                }
                _ => {}
            },
        }
    }
    depth == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TableDefinition {
    pub name: String,
    pub schema_name: Option<String>,
    pub columns: Vec<ColumnDefinition>,
    /// Indexes other than the primary key's own.
    pub indexes: Vec<IndexDefinition>,
    pub foreign_keys: Vec<ForeignKeyDefinition>,
    /// CHECK and UNIQUE constraints (the primary key and the foreign keys are kept apart).
    pub constraints: Vec<TableConstraintDefinition>,
    /// The `CREATE TRIGGER` statements of the table, as the engine keeps them, for engines that
    /// rebuild a table to change it (SQLite drops a table's triggers with it).
    pub triggers: Vec<String>,
    /// What lies outside the table but depends on it, read for engines that rebuild a table to
    /// change it.
    pub dependents: TableDependents,
    /// How the engine stores the table (SQLite `WITHOUT ROWID` and `STRICT`).
    pub storage: TableStorage,
}

/// Storage choices written after a table's column list (SQLite).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct TableStorage {
    /// `WITHOUT ROWID`: the rows are kept in the primary key's order, with no row id.
    pub without_rowid: bool,
    /// `STRICT`: every value must have its column's declared type.
    pub strict: bool,
}

impl TableStorage {
    /// The options as written after the column list (`WITHOUT ROWID, STRICT`); empty for none.
    pub fn sql(self) -> String {
        let mut parts = Vec::new();
        if self.without_rowid {
            parts.push("WITHOUT ROWID");
        }
        if self.strict {
            parts.push("STRICT");
        }
        parts.join(", ")
    }
}

/// What a rebuild (create, copy, drop, rename) of a table has to care for besides the table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TableDependents {
    /// Other tables whose foreign keys reference this one, qualified where they have a schema.
    pub referencing_tables: Vec<String>,
    /// The full designs of those tables, each with its own dependents, for engines that must
    /// rebuild them along with this one (DuckDB can drop a referenced table only after the
    /// tables referencing it); empty where the engine does not read them.
    pub referencing_definitions: Vec<TableDefinition>,
    /// The views that read the table, directly or through one another, in creation order.
    pub views: Vec<DependentView>,
    /// Whether the connection enforced foreign keys when the table was read (SQLite), so a
    /// rebuild that switches them off can put back what was there; `None` when unknown.
    pub foreign_keys_enforced: Option<bool>,
    /// The statements the engine keeps for the table's indexes, so a rebuild can create an
    /// index again exactly as it was (partial, expression and collated indexes included)
    /// rather than from the designer's description of it.
    pub indexes: Vec<StoredIndex>,
}

/// An index and the statement that creates it again, as the engine keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredIndex {
    pub name: String,
    pub create_sql: String,
    /// The designer's description of the index (unique flag, plain columns, direction) says
    /// everything the statement does; `false` for a partial, expression or collated index.
    pub described_exactly: bool,
}

/// A view and the statement that creates it again.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DependentView {
    pub name: String,
    pub create_sql: String,
}

impl TableDefinition {
    /// Primary key columns in key order.
    pub fn primary_key_columns(&self) -> Vec<&ColumnDefinition> {
        let mut v: Vec<_> = self.columns.iter().filter(|c| c.is_primary_key).collect();
        v.sort_by_key(|c| c.key_ordinal.unwrap_or(u32::MAX));
        v
    }
}

/// Something the engine cannot do, reported instead of emitted as broken SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdlLimitation {
    pub message_key: String,
    pub arguments: Vec<String>,
}

impl DdlLimitation {
    pub fn new(key: &str, args: &[&str]) -> Self {
        Self {
            message_key: key.to_string(),
            arguments: args.iter().map(|s| s.to_string()).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DdlScript {
    pub statements: Vec<String>,
    pub limitations: Vec<DdlLimitation>,
    /// The script opens its own transaction and must apply whole or not at all (a table
    /// rebuild): the runner stops at the first error and rolls back.
    pub atomic: bool,
}

impl DdlScript {
    pub fn has_statements(&self) -> bool {
        !self.statements.is_empty()
    }
    pub fn has_limitations(&self) -> bool {
        !self.limitations.is_empty()
    }
    /// Statements joined by a blank line.
    pub fn to_script(&self) -> String {
        self.statements.join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::strip_check;

    #[test]
    fn check_conditions_lose_the_keyword_and_enclosing_parentheses() {
        assert_eq!(strip_check("CHECK ((a > 0))"), "a > 0");
        assert_eq!(strip_check("(a > 0) AND (b < 1)"), "(a > 0) AND (b < 1)");
        assert_eq!(strip_check("check (x in ('(', ')'))"), "x in ('(', ')')");
        assert_eq!(strip_check("CHECK (a > 0) NOT VALID"), "a > 0");
        assert_eq!(strip_check("a <> 1"), "a <> 1");
        assert_eq!(strip_check("checksum > 0"), "checksum > 0");
    }

    #[test]
    fn non_ascii_conditions_do_not_panic() {
        assert_eq!(strip_check("città IS NOT NULL"), "città IS NOT NULL");
        assert_eq!(strip_check("città"), "città");
        assert_eq!(strip_check("nome <> 'perché'"), "nome <> 'perché'");
        assert_eq!(strip_check("(x <> 'àèìòù')"), "x <> 'àèìòù'");
        assert_eq!(strip_check("CHECK (n <> 'è') NOT VALID"), "n <> 'è'");
    }
}
