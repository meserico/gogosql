//! The engine-neutral table model the designer edits and the DDL generators read.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColumnIdentity {
    /// The engine always supplies the value and refuses one from the user.
    pub always: bool,
    pub seed: Option<i64>,
    pub increment: Option<i64>,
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
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexColumn {
    pub name: String,
    pub is_descending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexDefinition {
    pub name: String,
    pub original_name: Option<String>,
    pub is_unique: bool,
    pub columns: Vec<IndexColumn>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyDefinition {
    pub name: String,
    pub original_name: Option<String>,
    pub columns: Vec<String>,
    pub referenced_schema: Option<String>,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
    pub on_delete: ForeignKeyAction,
    pub on_update: ForeignKeyAction,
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
