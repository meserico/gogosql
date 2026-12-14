//! Object and server administration SQL.
//!
//! Strategy: every engine words maintenance, renames, backups, user management and the
//! administration views differently. [`ObjectAdmin`] is the one interface the UI asks; the
//! engine's own strategy is reached through [`crate::DatabaseProvider::admin`], so a provider can
//! substitute a strategy of its own. Every method answers `None` (or an empty list) where the
//! engine cannot do the thing, so the UI shows the action disabled instead of emitting broken SQL.

use gogosql_abstractions::GgsResult;
use gogosql_abstractions::{
    ConnectionDescriptor, MetadataNode, MetadataNodeKind, ProviderId, TableDefinition,
};
use gogosql_sql::{Dialect, standard_literal};
use std::path::{Path, PathBuf};

/// Privileges narrowed to columns, as `GRANT`/`REVOKE` take them: `SELECT (a, b)`; the
/// privileges as they are when no column is chosen.
pub fn on_columns(dialect: &dyn Dialect, privileges: &[String], columns: &[&str]) -> Vec<String> {
    let columns: Vec<String> = columns
        .iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .map(|c| dialect.quote_identifier(c))
        .collect();
    if columns.is_empty() {
        return privileges.to_vec();
    }
    let list = columns.join(", ");
    privileges.iter().map(|p| format!("{p} ({list})")).collect()
}

/// One privilege a grantee holds on columns of a table, as the grant wizard lists it: the
/// catalogue's rows `(grantee, privilege, column)` grouped by grantee and privilege.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnGrant {
    pub grantee: String,
    pub privilege: String,
    /// The columns, sorted and without repeats.
    pub columns: Vec<String>,
}

impl ColumnGrant {
    /// Groups catalogue rows `(grantee, privilege, column)` in any order: one entry per
    /// grantee and privilege, sorted by both (a single pass through an ordered map).
    pub fn group(rows: impl IntoIterator<Item = (String, String, String)>) -> Vec<Self> {
        let mut by: std::collections::BTreeMap<
            (String, String),
            std::collections::BTreeSet<String>,
        > = Default::default();
        for (grantee, privilege, column) in rows {
            by.entry((grantee, privilege.to_ascii_uppercase()))
                .or_default()
                .insert(column);
        }
        by.into_iter()
            .map(|((grantee, privilege), columns)| Self {
                grantee,
                privilege,
                columns: columns.into_iter().collect(),
            })
            .collect()
    }

    /// Whether the grant is held by the account `name` as the user types it: case ignored,
    /// quotes dropped, and a MySQL `'user'@'host'` grantee matching `user` or `user@host`.
    pub fn is_for(&self, name: &str) -> bool {
        let plain = |s: &str| s.trim().replace(['\'', '"', '`'], "").to_ascii_lowercase();
        let (grantee, name) = (plain(&self.grantee), plain(name));
        !name.is_empty()
            && (grantee == name
                || (!name.contains('@')
                    && grantee
                        .split_once('@')
                        .is_some_and(|(user, _)| user == name)))
    }

    /// Reads the column grants of `table` through the engine's catalogue query; empty where
    /// the engine has no column privileges. Runs on the caller's (background) thread; `cancel`
    /// stops the wait for the connection and the query.
    pub fn read(
        session: &crate::Session,
        schema: Option<&str>,
        table: &str,
        cancel: &gogosql_abstractions::CancellationToken,
    ) -> gogosql_abstractions::GgsResult<Vec<Self>> {
        let Some(sql) = session
            .provider()
            .admin()
            .column_grants_query(schema, table)
        else {
            return Ok(Vec::new());
        };
        // A catalogue read: the user's open cursors stay open where they survive it.
        let (_, data) = session.with_reader_cancellable(cancel, |c| c.query(&sql, &[]))?;
        Ok(Self::group(data.into_iter().filter_map(|row| {
            let mut cells = row.into_iter().map(|v| v.to_invariant_string());
            Some((cells.next()??, cells.next()??, cells.next()??))
        })))
    }
}

/// The engine family a strategy speaks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Engine {
    PostgreSql,
    MySql,
    SqlServer,
    Oracle,
    Sqlite,
    DuckDb,
    /// ODBC and anything unknown: ANSI statements only.
    Generic,
}

impl Engine {
    pub fn of(id: &ProviderId) -> Self {
        match id.as_str().to_ascii_lowercase().as_str() {
            "postgresql" => Self::PostgreSql,
            "mysql" | "mariadb" => Self::MySql,
            "sqlserver" => Self::SqlServer,
            "oracle" => Self::Oracle,
            "sqlite" => Self::Sqlite,
            "duckdb" => Self::DuckDb,
            _ => Self::Generic,
        }
    }

    /// The engine's identifier matching, the same its dialect reports
    /// ([`Dialect::identifier_rules`]; a test of the providers crate keeps the two equal), for
    /// the strategies here that have no dialect at hand.
    pub fn identifier_rules(self) -> gogosql_sql::identifiers::IdentifierRules {
        use gogosql_sql::identifiers::IdentifierRules;
        match self {
            Self::PostgreSql => IdentifierRules::FOLD_LOWER,
            Self::Oracle => IdentifierRules::FOLD_UPPER,
            Self::MySql => IdentifierRules::EXACT,
            Self::SqlServer | Self::Sqlite | Self::DuckDb | Self::Generic => {
                IdentifierRules::CASE_INSENSITIVE
            }
        }
    }
}

/// A table maintenance operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MaintenanceOp {
    Analyze,
    Vacuum,
    VacuumFull,
    Optimize,
    Check,
    Repair,
    Reindex,
    RebuildIndexes,
    ReorganizeIndexes,
    Checksum,
}

impl MaintenanceOp {
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Analyze => "Admin_Maint_Analyze",
            Self::Vacuum => "Admin_Maint_Vacuum",
            Self::VacuumFull => "Admin_Maint_VacuumFull",
            Self::Optimize => "Admin_Maint_Optimize",
            Self::Check => "Admin_Maint_Check",
            Self::Repair => "Admin_Maint_Repair",
            Self::Reindex => "Admin_Maint_Reindex",
            Self::RebuildIndexes => "Admin_Maint_Rebuild",
            Self::ReorganizeIndexes => "Admin_Maint_Reorganize",
            Self::Checksum => "Admin_Maint_Checksum",
        }
    }

    /// Whether the operation only reads (no confirmation needed beyond read-only rules).
    pub fn is_read_only(self) -> bool {
        matches!(self, Self::Check | Self::Checksum)
    }
}

/// A server-wide view the administration menus open as a result grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdminView {
    ServerVariables,
    DatabaseSizes,
    TableSizes,
    Locks,
    UsersAndRoles,
    ServerLog,
    ScheduledJobs,
    ExpensiveQueries,
    Waits,
}

impl AdminView {
    pub const ALL: [AdminView; 9] = [
        Self::ServerVariables,
        Self::DatabaseSizes,
        Self::TableSizes,
        Self::Locks,
        Self::UsersAndRoles,
        Self::ServerLog,
        Self::ScheduledJobs,
        Self::ExpensiveQueries,
        Self::Waits,
    ];

    pub fn label_key(self) -> &'static str {
        match self {
            Self::ServerVariables => "Admin_View_Variables",
            Self::DatabaseSizes => "Admin_View_DatabaseSizes",
            Self::TableSizes => "Admin_View_TableSizes",
            Self::Locks => "Admin_View_Locks",
            Self::UsersAndRoles => "Admin_View_Users",
            Self::ServerLog => "Admin_View_Log",
            Self::ScheduledJobs => "Admin_View_Jobs",
            Self::ExpensiveQueries => "Admin_View_Expensive",
            Self::Waits => "Admin_View_Waits",
        }
    }
}

/// An external program to run (backup tools, native terminals). The password travels in the
/// environment, never on the command line where other users of the machine could read it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Fed to the program's standard input (a `mysql` restore reads its dump from there).
    pub stdin_file: Option<PathBuf>,
}

impl NativeCommand {
    fn new(program: &str) -> Self {
        Self {
            program: program.to_string(),
            ..Default::default()
        }
    }

    fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }

    fn arg_if(self, cond: bool, a: impl Into<String>) -> Self {
        if cond { self.arg(a) } else { self }
    }

    fn env_secret(mut self, name: &str, value: &str) -> Self {
        if !value.is_empty() {
            self.env.push((name.to_string(), value.to_string()));
        }
        self
    }

    /// The command line as shown to the user before it runs, secrets masked.
    pub fn display(&self) -> String {
        let mut out = String::new();
        for (name, _) in &self.env {
            out.push_str(&format!("{name}=•••• "));
        }
        out.push_str(&shell_quote(&self.program));
        for a in &self.args {
            out.push(' ');
            out.push_str(&shell_quote(a));
        }
        if let Some(file) = &self.stdin_file {
            out.push_str(&format!(" < {}", shell_quote(&file.display().to_string())));
        }
        out
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=,@\\".contains(c))
    {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('"', "\\\""))
    }
}

/// How a backup or restore is carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupPlan {
    /// Statements run on the connection itself (SQL Server BACKUP, DuckDB EXPORT, SQLite VACUUM INTO).
    Sql(String),
    /// A native tool run as a child process, its output streamed into the log.
    Command(NativeCommand),
}

/// Options the backup dialog offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupOptions {
    pub database: String,
    pub path: PathBuf,
    pub schema_only: bool,
    pub data_only: bool,
    /// Custom (compressed) archive where the tool has one; plain SQL otherwise.
    pub compressed: bool,
    /// Restore: drop existing objects first.
    pub clean: bool,
}

/// What a DROP adds so dependent objects go too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DropBehaviour {
    #[default]
    Restrict,
    Cascade,
}

/// How the engine adds a CHECK constraint to an existing table (**Strategy** (GoF) choice made by
/// the engine's [`ObjectAdmin`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckRoute {
    /// One `ALTER TABLE … ADD CHECK` statement.
    Statement,
    /// Only by rebuilding the table, which the table designer does.
    TableRebuild,
    /// Not at all: the localization key of why.
    Unavailable(&'static str),
}

/// The engine strategy. Default bodies cover ANSI behaviour; [`EngineAdmin`] overrides per engine.
pub trait ObjectAdmin: Send + Sync {
    fn engine(&self) -> Engine;

    // ---- objects ---------------------------------------------------------------------------

    fn rename(&self, dialect: &dyn Dialect, node: &MetadataNode, new_name: &str) -> Option<String>;
    fn truncate(&self, dialect: &dyn Dialect, node: &MetadataNode) -> Option<String>;
    fn drop_object(
        &self,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        behaviour: DropBehaviour,
    ) -> Option<String>;
    fn supports_cascade(&self) -> bool;
    fn create_schema(&self, dialect: &dyn Dialect, name: &str) -> Option<String>;
    fn drop_schema(
        &self,
        dialect: &dyn Dialect,
        name: &str,
        behaviour: DropBehaviour,
    ) -> Option<String>;
    fn create_database(&self, dialect: &dyn Dialect, name: &str) -> Option<String>;
    fn drop_database(&self, dialect: &dyn Dialect, name: &str) -> Option<String>;
    fn refresh_materialized_view(
        &self,
        dialect: &dyn Dialect,
        node: &MetadataNode,
    ) -> Option<String>;
    fn maintenance_ops(&self) -> Vec<MaintenanceOp>;
    fn maintenance(
        &self,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        op: MaintenanceOp,
    ) -> Option<String>;
    /// Changes the storage engine and/or collation of a table.
    fn alter_table_options(
        &self,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        engine: Option<&str>,
        collation: Option<&str>,
    ) -> Option<String>;
    /// Moves a table to another schema.
    fn move_to_schema(
        &self,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        schema: &str,
    ) -> Option<String>;
    fn set_table_comment(
        &self,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        comment: &str,
    ) -> Option<String>;
    fn add_check_constraint(
        &self,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        name: &str,
        expression: &str,
    ) -> Option<String>;
    /// How a CHECK constraint is added to an existing table where
    /// [`ObjectAdmin::add_check_constraint`] has no statement for it.
    fn check_constraint_route(&self) -> CheckRoute {
        CheckRoute::Statement
    }
    fn add_unique_constraint(
        &self,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        name: &str,
        columns: &[String],
    ) -> Option<String>;
    fn create_sequence(
        &self,
        dialect: &dyn Dialect,
        schema: Option<&str>,
        spec: &SequenceSpec,
    ) -> Option<String>;
    fn trigger_template(
        &self,
        dialect: &dyn Dialect,
        table: &MetadataNode,
        name: &str,
    ) -> Option<String>;
    fn package_template(
        &self,
        dialect: &dyn Dialect,
        schema: Option<&str>,
        name: &str,
    ) -> Option<String>;

    // ---- read-only information -------------------------------------------------------------

    fn view_query(&self, view: AdminView) -> Option<String>;
    /// The server setup the view needs (an extension, a preloaded library, a grant), checked
    /// before it opens; `None` when the login is enough.
    fn view_prerequisites(
        &self,
        view: AdminView,
    ) -> Option<crate::prerequisites::ViewPrerequisites> {
        crate::prerequisites::for_view(self.engine(), view)
    }
    /// Changes a server setting; the value goes in as typed
    /// when it is a number or keyword, quoted otherwise.
    fn set_variable(&self, name: &str, value: &str) -> Option<String> {
        let name = name.trim();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.".contains(c))
        {
            return None;
        }
        let v = value.trim();
        let bare = !v.is_empty()
            && v.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
        let engine = self.engine();
        let literal = if bare {
            v.to_string()
        } else {
            engine_literal(engine, v)
        };
        Some(match engine {
            Engine::PostgreSql => format!(
                "ALTER SYSTEM SET {name} = {};\nSELECT pg_reload_conf()",
                standard_literal(v)
            ),
            Engine::MySql => format!("SET GLOBAL {name} = {literal}"),
            Engine::SqlServer => {
                format!(
                    "EXEC sp_configure {}, {literal};\nRECONFIGURE",
                    standard_literal(name)
                )
            }
            Engine::Oracle => format!("ALTER SYSTEM SET {name} = {literal} SCOPE = BOTH"),
            Engine::Sqlite => format!("PRAGMA {name} = {literal}"),
            Engine::DuckDb => format!("SET {name} = {literal}"),
            Engine::Generic => return None,
        })
    }
    fn table_statistics_query(&self, dialect: &dyn Dialect, node: &MetadataNode) -> Option<String>;
    /// Rows `(direction, object_name, kind)` where direction is `dependency` or `dependent`.
    fn dependencies_query(&self, dialect: &dyn Dialect, node: &MetadataNode) -> Option<String>;
    /// One row per table of a schema: `(table_name, row_count, size)` estimates.
    fn table_counts_query(&self, dialect: &dyn Dialect, schema: Option<&str>) -> Option<String>;

    // ---- security --------------------------------------------------------------------------

    fn privileges(&self) -> Vec<&'static str>;
    /// The privileges that can be granted on chosen columns of a table (`GRANT SELECT (a, b)
    /// ON t`); empty where the engine has no column privileges.
    fn column_privileges(&self) -> Vec<&'static str> {
        match self.engine() {
            Engine::PostgreSql | Engine::MySql => vec!["SELECT", "INSERT", "UPDATE", "REFERENCES"],
            // SQL Server grants INSERT only on the whole object.
            Engine::SqlServer => vec!["SELECT", "UPDATE", "REFERENCES"],
            // Oracle has no column SELECT privilege.
            Engine::Oracle => vec!["INSERT", "UPDATE", "REFERENCES"],
            Engine::Sqlite | Engine::DuckDb | Engine::Generic => Vec::new(),
        }
    }
    /// Whether a column privilege can be revoked column by column (Oracle only revokes it
    /// from the whole table).
    fn revokes_columns(&self) -> bool {
        !self.column_privileges().is_empty() && self.engine() != Engine::Oracle
    }
    /// The privileges granted on single columns of a table, as the catalogue keeps them: rows
    /// `(grantee, privilege_type, column_name)`; `None` where the engine has no column
    /// privileges. `schema` is the table's schema (MySQL: its database); `None` means the
    /// current one.
    fn column_grants_query(&self, schema: Option<&str>, table: &str) -> Option<String> {
        let engine = self.engine();
        let lit = |v: &str| engine_literal(engine, v);
        let t = lit(table);
        Some(match engine {
            Engine::PostgreSql => format!(
                "SELECT c.grantee, c.privilege_type, c.column_name FROM information_schema.column_privileges c WHERE c.table_schema = {} AND c.table_name = {t} AND c.grantee <> c.grantor ORDER BY 1, 3, 2",
                schema.map_or("current_schema()".to_string(), lit)
            ),
            Engine::MySql => format!(
                "SELECT grantee, privilege_type, column_name FROM information_schema.column_privileges WHERE table_schema = {} AND table_name = {t} ORDER BY 1, 3, 2",
                schema.map_or("DATABASE()".to_string(), lit)
            ),
            Engine::SqlServer => format!(
                "SELECT pr.name AS grantee, pe.permission_name AS privilege_type, c.name AS column_name FROM sys.database_permissions pe JOIN sys.database_principals pr ON pr.principal_id = pe.grantee_principal_id JOIN sys.columns c ON c.object_id = pe.major_id AND c.column_id = pe.minor_id WHERE pe.class = 1 AND pe.minor_id > 0 AND pe.state IN ('G', 'W') AND pe.major_id = OBJECT_ID({}) ORDER BY 1, 3, 2",
                lit(&match schema {
                    Some(s) => format!("[{}].[{}]", s.replace(']', "]]"), table.replace(']', "]]")),
                    None => format!("[{}]", table.replace(']', "]]")),
                })
            ),
            Engine::Oracle => format!(
                "SELECT grantee, privilege AS privilege_type, column_name FROM all_col_privs WHERE table_schema = {} AND table_name = {t} ORDER BY 1, 3, 2",
                schema.map_or("SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')".to_string(), lit)
            ),
            Engine::Sqlite | Engine::DuckDb | Engine::Generic => return None,
        })
    }
    /// Why the engine cannot take `password` as typed (a localization key), for the dialog to
    /// show; `create_user` and `change_password` answer `None` for such a password rather than
    /// silently change it.
    fn password_refusal(&self, password: &str) -> Option<&'static str>;
    /// Account and role names below are as the user wrote them: an unquoted name folds as the
    /// engine folds identifiers, a quoted one is exact (one rule with
    /// [`ObjectAdmin::read_role_memberships`]; [`written_account`] spells a catalogue name).
    fn create_user(&self, dialect: &dyn Dialect, name: &str, password: &str) -> Option<String>;
    fn drop_user(&self, dialect: &dyn Dialect, name: &str) -> Option<String>;
    fn create_role(&self, dialect: &dyn Dialect, name: &str) -> Option<String>;
    fn change_password(&self, dialect: &dyn Dialect, name: &str, password: &str) -> Option<String>;
    fn grant(
        &self,
        dialect: &dyn Dialect,
        privileges: &[String],
        object: Option<&str>,
        grantee: &str,
        with_grant_option: bool,
    ) -> Option<String>;
    fn revoke(
        &self,
        dialect: &dyn Dialect,
        privileges: &[String],
        object: Option<&str>,
        grantee: &str,
    ) -> Option<String>;
    fn grant_role(&self, dialect: &dyn Dialect, role: &str, grantee: &str) -> Option<String>;
    /// Whether the engine can list an account's roles, which "Copy user" needs.
    fn can_read_role_memberships(&self) -> bool;
    /// The roles `account` (as typed: folded through the dialect's
    /// [`gogosql_sql::identifiers::IdentifierRules`]) is a direct member of, spelled as
    /// [`ObjectAdmin::grant_role`] takes them: what "Copy user" grants the new account. Reads
    /// from the widest catalogue view the connected user can see and fails with
    /// `GGS-ADM-0201` when none shows the account's roles. Runs on a background thread.
    fn read_role_memberships(
        &self,
        connection: &mut dyn crate::driver::DriverConnection,
        dialect: &dyn Dialect,
        account: &str,
    ) -> GgsResult<Vec<String>>;

    // ---- backup, restore, terminal ---------------------------------------------------------
    //
    // `descriptor` is the one the session connected with ([`crate::session::Session::
    // connected_descriptor`]): host and port of its tunnel, the password its command gave. The
    // stored descriptor would send the tool past the tunnel, without the password.

    fn backup(
        &self,
        descriptor: &ConnectionDescriptor,
        options: &BackupOptions,
    ) -> Option<BackupPlan>;
    fn restore(
        &self,
        descriptor: &ConnectionDescriptor,
        options: &BackupOptions,
    ) -> Option<BackupPlan>;
    /// The file extension a backup is saved with.
    fn backup_extension(&self, compressed: bool) -> &'static str;
    fn terminal(&self, descriptor: &ConnectionDescriptor) -> Option<NativeCommand>;

    // ---- data scripts ----------------------------------------------------------------------

    /// An upsert of one row: see [`Upsert`].
    fn upsert(&self, dialect: &dyn Dialect, upsert: &Upsert<'_>) -> Option<String> {
        upsert.statement(self.engine(), dialect)
    }

    /// What lets explicit values go into an identity column of `table` (already quoted), on
    /// engines that refuse them otherwise. `None` where an identity column takes explicit values
    /// as they are.
    fn identity_insert(&self, _dialect: &dyn Dialect, _table: &str) -> Option<IdentityInsert> {
        None
    }

    // ---- constraints, import hooks, ALTER templates ------------------------------------------

    /// Drops a named constraint (CHECK / UNIQUE / FOREIGN KEY) of a table.
    fn drop_constraint(&self, d: &dyn Dialect, node: &MetadataNode, name: &str) -> Option<String> {
        if name.trim().is_empty() {
            return None;
        }
        let t = q(d, node);
        let n = d.quote_identifier(name.trim());
        match self.engine() {
            Engine::Sqlite | Engine::DuckDb => None,
            _ => Some(format!("ALTER TABLE {t} DROP CONSTRAINT {n}")),
        }
    }

    /// What can be switched off on a table while rows are imported into it: the statements to
    /// run before the import and those that switch it back on afterwards. `None` where the
    /// engine has no way to do it.
    fn import_relax(
        &self,
        d: &dyn Dialect,
        node: &MetadataNode,
        what: RelaxKind,
    ) -> Option<(Vec<String>, Vec<String>)> {
        let t = q(d, node);
        let owner = node
            .schema_name
            .as_deref()
            .map(|s| d.escape_literal(s))
            .unwrap_or_else(|| "USER".into());
        let raw = d.escape_literal(&node.name);
        let v = |a: &[String], b: &[String]| Some((a.to_vec(), b.to_vec()));
        match (self.engine(), what) {
            (Engine::PostgreSql, RelaxKind::Constraints) => v(
                &["SET session_replication_role = replica".into()],
                &["SET session_replication_role = DEFAULT".into()],
            ),
            (Engine::PostgreSql, RelaxKind::Triggers) => v(
                &[format!("ALTER TABLE {t} DISABLE TRIGGER USER")],
                &[format!("ALTER TABLE {t} ENABLE TRIGGER USER")],
            ),
            (Engine::MySql, RelaxKind::Constraints) => v(
                &[
                    "SET FOREIGN_KEY_CHECKS = 0".into(),
                    "SET UNIQUE_CHECKS = 0".into(),
                ],
                &[
                    "SET UNIQUE_CHECKS = 1".into(),
                    "SET FOREIGN_KEY_CHECKS = 1".into(),
                ],
            ),
            (Engine::MySql, RelaxKind::Indexes) => v(
                &[format!("ALTER TABLE {t} DISABLE KEYS")],
                &[format!("ALTER TABLE {t} ENABLE KEYS")],
            ),
            (Engine::SqlServer, RelaxKind::Constraints) => v(
                &[format!("ALTER TABLE {t} NOCHECK CONSTRAINT ALL")],
                &[format!("ALTER TABLE {t} WITH CHECK CHECK CONSTRAINT ALL")],
            ),
            (Engine::SqlServer, RelaxKind::Triggers) => v(
                &[format!("DISABLE TRIGGER ALL ON {t}")],
                &[format!("ENABLE TRIGGER ALL ON {t}")],
            ),
            (Engine::SqlServer, RelaxKind::Indexes) => {
                // Only non-clustered indexes: a disabled clustered index makes the table unreadable.
                let object = gogosql_sql::unicode_literal(d, &object_text(d, node));
                v(
                    &[format!(
                        "DECLARE @s nvarchar(max) = N''; SELECT @s = @s + N'ALTER INDEX ' + QUOTENAME(i.name) + N' ON {} DISABLE; ' FROM sys.indexes i WHERE i.object_id = OBJECT_ID({object}) AND i.type = 2 AND i.is_primary_key = 0 AND i.is_unique_constraint = 0; EXEC sp_executesql @s",
                        t.replace('\'', "''")
                    )],
                    &[format!("ALTER INDEX ALL ON {t} REBUILD")],
                )
            }
            (Engine::Oracle, RelaxKind::Constraints) => v(
                &[format!(
                    "BEGIN FOR c IN (SELECT constraint_name FROM all_constraints WHERE owner = {owner} AND table_name = {raw} AND constraint_type = 'R') LOOP EXECUTE IMMEDIATE 'ALTER TABLE {} DISABLE CONSTRAINT \"' || c.constraint_name || '\"'; END LOOP; END;",
                    t.replace('\'', "''")
                )],
                &[format!(
                    "BEGIN FOR c IN (SELECT constraint_name FROM all_constraints WHERE owner = {owner} AND table_name = {raw} AND constraint_type = 'R') LOOP EXECUTE IMMEDIATE 'ALTER TABLE {} ENABLE CONSTRAINT \"' || c.constraint_name || '\"'; END LOOP; END;",
                    t.replace('\'', "''")
                )],
            ),
            (Engine::Oracle, RelaxKind::Triggers) => v(
                &[format!("ALTER TABLE {t} DISABLE ALL TRIGGERS")],
                &[format!("ALTER TABLE {t} ENABLE ALL TRIGGERS")],
            ),
            (Engine::Oracle, RelaxKind::Indexes) => v(
                &[
                    "ALTER SESSION SET skip_unusable_indexes = TRUE".into(),
                    format!(
                        "BEGIN FOR i IN (SELECT owner, index_name FROM all_indexes WHERE table_owner = {owner} AND table_name = {raw} AND uniqueness = 'NONUNIQUE') LOOP EXECUTE IMMEDIATE 'ALTER INDEX \"' || i.owner || '\".\"' || i.index_name || '\" UNUSABLE'; END LOOP; END;"
                    ),
                ],
                &[format!(
                    "BEGIN FOR i IN (SELECT owner, index_name FROM all_indexes WHERE table_owner = {owner} AND table_name = {raw} AND status = 'UNUSABLE') LOOP EXECUTE IMMEDIATE 'ALTER INDEX \"' || i.owner || '\".\"' || i.index_name || '\" REBUILD'; END LOOP; END;"
                )],
            ),
            (Engine::Sqlite, RelaxKind::Constraints) => v(
                &["PRAGMA foreign_keys = OFF".into()],
                &["PRAGMA foreign_keys = ON".into()],
            ),
            _ => None,
        }
    }

    /// The table options the engine lets a designer set (engine / collation / tablespace).
    fn table_option_kinds(&self) -> Vec<TableOptionKind> {
        match self.engine() {
            Engine::MySql => vec![TableOptionKind::Engine, TableOptionKind::Collation],
            Engine::PostgreSql | Engine::Oracle => vec![TableOptionKind::Tablespace],
            _ => Vec::new(),
        }
    }

    /// Sets one table option on an existing table.
    fn set_table_option(
        &self,
        d: &dyn Dialect,
        node: &MetadataNode,
        kind: TableOptionKind,
        value: &str,
    ) -> Option<String> {
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        let t = q(d, node);
        match (self.engine(), kind) {
            (Engine::MySql, TableOptionKind::Engine) => {
                let value = sql_word(value)?;
                Some(format!("ALTER TABLE {t} ENGINE = {value}"))
            }
            (Engine::MySql, TableOptionKind::Collation) => {
                let value = sql_word(value)?;
                let charset = value.split('_').next().unwrap_or(value);
                Some(format!(
                    "ALTER TABLE {t} CONVERT TO CHARACTER SET {charset} COLLATE {value}"
                ))
            }
            (Engine::PostgreSql, TableOptionKind::Tablespace) => Some(format!(
                "ALTER TABLE {t} SET TABLESPACE {}",
                d.quote_identifier(value)
            )),
            (Engine::Oracle, TableOptionKind::Tablespace) => Some(format!(
                "ALTER TABLE {t} MOVE TABLESPACE {}",
                d.quote_identifier(value)
            )),
            _ => None,
        }
    }

    /// A commented ALTER TABLE template for `table`, with the engine's own syntax for each
    /// change ("Script as → ALTER").
    fn alter_template(&self, d: &dyn Dialect, table: &TableDefinition) -> String {
        alter_script_template(self.engine(), d, table)
    }

    /// Reads an Oracle package's specification and body: `(spec, body)`.
    fn package_source_query(&self, schema: Option<&str>, name: &str) -> Option<String> {
        if self.engine() != Engine::Oracle {
            return None;
        }
        let owner = schema
            .map(standard_literal)
            .unwrap_or_else(|| "USER".into());
        Some(format!(
            "SELECT type, text FROM all_source WHERE owner = {owner} AND name = {} AND type IN ('PACKAGE', 'PACKAGE BODY') ORDER BY type, line",
            standard_literal(name)
        ))
    }

    /// Errors of the last compilation of a package: `(type, line, position, text)`.
    fn package_errors_query(&self, schema: Option<&str>, name: &str) -> Option<String> {
        if self.engine() != Engine::Oracle {
            return None;
        }
        let owner = schema
            .map(standard_literal)
            .unwrap_or_else(|| "USER".into());
        Some(format!(
            "SELECT type, line, position, text FROM all_errors WHERE owner = {owner} AND name = {} AND type IN ('PACKAGE', 'PACKAGE BODY') ORDER BY type, sequence",
            standard_literal(name)
        ))
    }

    /// How an edited trigger replaces the one in the database (the trigger editor's Save):
    /// `definition` is the whole CREATE TRIGGER as edited, `drop` the engine's DROP of the
    /// trigger as it is now (`ScriptKind::Drop`). `None` where the engine has no triggers.
    ///
    /// - Oracle: CREATE OR REPLACE TRIGGER; SQL Server: CREATE OR ALTER TRIGGER (in place,
    ///   keeping permissions). A trigger renamed in the text is created under the new name and
    ///   the old one dropped after.
    /// - PostgreSQL and SQLite: DROP and CREATE in one transaction (both have transactional
    ///   DDL), so a CREATE that fails leaves the old trigger untouched.
    /// - MySQL and MariaDB: DROP and CREATE one after the other; DDL commits on its own there,
    ///   which the editor tells the user before running.
    ///
    /// `options` are the session dialect's lexical rules, so the header is read as the engine
    /// reads it (a MySQL `#` comment holding another header is not a rename).
    fn trigger_replace(
        &self,
        definition: &str,
        current_name: &str,
        drop: Option<&str>,
        options: Option<&gogosql_abstractions::SplitterOptions>,
    ) -> Option<TriggerReplace> {
        let definition = definition.trim();
        if definition.is_empty() {
            return None;
        }
        let rules = self.engine().identifier_rules();
        let renamed =
            gogosql_sql::routine_header::try_read_stored_trigger_name(rules, definition, options)
                .is_some_and(|(_, name)| !rules.same(&name, current_name));
        let in_place = |prefix: &str| {
            let mut statements = vec![with_create_prefix(definition, prefix)];
            if renamed && let Some(drop) = drop {
                statements.push(drop.trim().to_string());
            }
            statements
        };
        match self.engine() {
            Engine::Oracle => {
                // The server's own DDL ends with `/` and ALTER TRIGGER … ENABLE: separate
                // statements, run after the trigger is replaced.
                let (create, after) = split_oracle_trigger(definition);
                let create = with_create_prefix(&create, "CREATE OR REPLACE");
                // Oracle keeps a trigger that does not compile, replacing the working one: the
                // CREATE runs inside a block that puts the old trigger back when it fails.
                let mut statements = vec![oracle_guarded_trigger(
                    &create,
                    current_name,
                    drop,
                    renamed,
                    options,
                )];
                statements.extend(after);
                if renamed && let Some(drop) = drop {
                    statements.push(drop.trim().to_string());
                }
                Some(TriggerReplace {
                    statements,
                    atomic: false,
                })
            }
            Engine::SqlServer => {
                let statements = in_place("CREATE OR ALTER");
                Some(TriggerReplace {
                    atomic: statements.len() > 1,
                    statements,
                })
            }
            Engine::PostgreSql | Engine::Sqlite | Engine::MySql => {
                let drop = drop?.trim();
                if drop.is_empty() {
                    return None;
                }
                Some(TriggerReplace {
                    statements: vec![drop.to_string(), definition.to_string()],
                    atomic: self.engine() != Engine::MySql,
                })
            }
            Engine::DuckDb | Engine::Generic => None,
        }
    }

    /// The query reading a sequence's settings, one row with the columns start, increment,
    /// minimum, maximum, cache, cycle and last value (see [`read_sequence_row`]). `None` where
    /// the engine has no sequence to edit.
    fn sequence_query(&self, d: &dyn Dialect, node: &MetadataNode) -> Option<String> {
        let schema = node.schema_name.as_deref().filter(|s| !s.is_empty());
        let name = d.escape_literal(&node.name);
        Some(match self.engine() {
            Engine::PostgreSql => format!(
                "SELECT start_value, increment_by, min_value, max_value, cache_size, cycle, last_value \
                 FROM pg_catalog.pg_sequences WHERE schemaname = {} AND sequencename = {name}",
                d.escape_literal(schema.unwrap_or("public"))
            ),
            Engine::SqlServer => format!(
                "SELECT CAST(start_value AS bigint), CAST(increment AS bigint), \
                 CAST(minimum_value AS bigint), CAST(maximum_value AS bigint), \
                 CASE WHEN is_cached = 0 THEN 1 ELSE cache_size END, is_cycling, \
                 CAST(current_value AS bigint) FROM sys.sequences WHERE object_id = OBJECT_ID({})",
                d.escape_literal(&q(d, node))
            ),
            Engine::Oracle => format!(
                "SELECT NULL, increment_by, min_value, max_value, cache_size, cycle_flag, last_number \
                 FROM all_sequences WHERE sequence_owner = {} AND sequence_name = {name}",
                schema
                    .map(|v| d.escape_literal(v))
                    .unwrap_or_else(|| "USER".into())
            ),
            // MariaDB: a sequence reads as a one-row table of its settings.
            Engine::MySql => format!(
                "SELECT start_value, increment, minimum_value, maximum_value, cache_size, cycle_option, \
                 next_not_cached_value FROM {}",
                q(d, node)
            ),
            // DuckDB has no ALTER SEQUENCE; SQLite and ODBC no sequences.
            Engine::DuckDb | Engine::Sqlite | Engine::Generic => return None,
        })
    }

    /// The ALTER SEQUENCE bringing `old` to `new` (only the clauses that changed), and a restart
    /// at `restart` when given. `None` when nothing changes or the engine cannot alter one.
    fn alter_sequence(
        &self,
        d: &dyn Dialect,
        node: &MetadataNode,
        old: &SequenceSpec,
        new: &SequenceSpec,
        restart: Option<i64>,
    ) -> Option<String> {
        let engine = self.engine();
        if matches!(engine, Engine::DuckDb | Engine::Sqlite | Engine::Generic) {
            return None;
        }
        let no = |what: &str| match engine {
            Engine::Oracle | Engine::MySql => format!("NO{what}"),
            _ => format!("NO {what}"),
        };
        let mut clauses = Vec::new();
        if let Some(r) = restart {
            clauses.push(match engine {
                Engine::Oracle => format!("RESTART START WITH {r}"),
                _ => format!("RESTART WITH {r}"),
            });
        }
        if new.increment != old.increment {
            clauses.push(format!("INCREMENT BY {}", new.increment));
        }
        if new.min_value != old.min_value {
            clauses.push(match new.min_value {
                Some(v) => format!("MINVALUE {v}"),
                None => no("MINVALUE"),
            });
        }
        if new.max_value != old.max_value {
            clauses.push(match new.max_value {
                Some(v) => format!("MAXVALUE {v}"),
                None => no("MAXVALUE"),
            });
        }
        let cache = |c: Option<i64>| c.filter(|c| *c > 1);
        if cache(new.cache) != cache(old.cache) {
            clauses.push(match (cache(new.cache), engine) {
                (Some(c), _) => format!("CACHE {c}"),
                // PostgreSQL has no NO CACHE: a cache of one is none.
                (None, Engine::PostgreSql) => "CACHE 1".into(),
                (None, Engine::SqlServer) => "NO CACHE".into(),
                (None, _) => "NOCACHE".into(),
            });
        }
        if new.cycle != old.cycle {
            clauses.push(if new.cycle {
                "CYCLE".into()
            } else {
                no("CYCLE")
            });
        }
        if clauses.is_empty() {
            return None;
        }
        Some(format!(
            "ALTER SEQUENCE {} {}",
            q(d, node),
            clauses.join(" ")
        ))
    }
}

/// The statements that replace an edited trigger, and whether they must run as one
/// transaction (see [`ObjectAdmin::trigger_replace`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerReplace {
    /// Complete statements, each run on its own (trigger bodies hold semicolons).
    pub statements: Vec<String>,
    pub atomic: bool,
}

/// `(owner, name)` of the Oracle trigger a CREATE TRIGGER or a DROP TRIGGER names, each in the
/// dictionary's case, read by the one trigger-header reader
/// ([`gogosql_sql::routine_header::try_read_stored_trigger_name`]): comments, strings and quoted
/// names holding blanks or dots are read as Oracle reads them.
fn oracle_trigger_target(
    text: &str,
    options: Option<&gogosql_abstractions::SplitterOptions>,
) -> Option<(Option<String>, String)> {
    let rules = Engine::Oracle.identifier_rules();
    let read =
        |t: &str| gogosql_sql::routine_header::try_read_stored_trigger_name(rules, t, options);
    let body = skip_sql_trivia(text);
    let (word, rest) = next_word(body);
    if word.eq_ignore_ascii_case("DROP") {
        // The same header after DROP as after CREATE: read through the one reader.
        return read(&format!("CREATE{rest}"));
    }
    read(text)
}

/// `text` as a PL/SQL CLOB expression: alternative-quoted literals (`q'[…]'`), each short enough
/// for PL/SQL's literal limit so the text needs no escaping, turned into CLOBs and joined with
/// `||`. A VARCHAR2 concatenation would stop at 32767 bytes; a CLOB one has no such limit, and
/// `EXECUTE IMMEDIATE` takes a CLOB.
fn oracle_text_expression(text: &str) -> String {
    const PAIRS: [(char, char); 8] = [
        ('[', ']'),
        ('{', '}'),
        ('<', '>'),
        ('(', ')'),
        ('~', '~'),
        ('!', '!'),
        ('#', '#'),
        ('|', '|'),
    ];
    let mut pieces = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(8000);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (chunk, tail) = rest.split_at(end);
        rest = tail;
        // A chunk ending in a quote would read as the closing delimiter: plain quoting then.
        let quoted = PAIRS
            .iter()
            .find(|(_, close)| !chunk.contains(&format!("{close}'")) && !chunk.ends_with(*close))
            .map(|(open, close)| format!("q'{open}{chunk}{close}'"))
            .unwrap_or_else(|| standard_literal(chunk));
        pieces.push(format!("TO_CLOB({quoted})"));
    }
    if pieces.is_empty() {
        return "TO_CLOB('')".into();
    }
    pieces.join(" || ")
}

/// The CREATE OR REPLACE of an edited Oracle trigger, guarded: Oracle answers a body that does
/// not compile with ORA-24344 yet keeps the broken trigger in place of the working one. The block
/// keeps the current DDL (`DBMS_METADATA`) and status, and when the CREATE fails puts the old
/// trigger back (or drops the new one of a rename), then raises the first compilation error.
fn oracle_guarded_trigger(
    create: &str,
    current_name: &str,
    drop: Option<&str>,
    renamed: bool,
    options: Option<&gogosql_abstractions::SplitterOptions>,
) -> String {
    let owner = drop
        .and_then(|d| oracle_trigger_target(d, options))
        .and_then(|(owner, _)| owner)
        .map(|o| standard_literal(&o))
        .unwrap_or_else(|| "USER".into());
    let (new_owner, new_name) = oracle_trigger_target(create, options)
        .unwrap_or_else(|| (None, current_name.to_uppercase()));
    let new_owner = new_owner
        .map(|o| standard_literal(&o))
        .unwrap_or_else(|| owner.clone());
    let restore = if renamed {
        "    EXECUTE IMMEDIATE 'DROP TRIGGER \"' || v_new_owner || '\".\"' || v_new_name || '\"';\n"
            .to_string()
    } else {
        "    v_cut := INSTR(v_old, CHR(10) || 'ALTER TRIGGER');\n\
         \x20   IF v_cut > 0 THEN v_old := SUBSTR(v_old, 1, v_cut - 1); END IF;\n\
         \x20   EXECUTE IMMEDIATE v_old;\n\
         \x20   IF v_status = 'DISABLED' THEN\n\
         \x20     EXECUTE IMMEDIATE 'ALTER TRIGGER \"' || v_owner || '\".\"' || v_name || '\" DISABLE';\n\
         \x20   END IF;\n"
            .to_string()
    };
    format!(
        "DECLARE\n\
         \x20 v_owner VARCHAR2(128) := {owner};\n\
         \x20 v_name VARCHAR2(128) := {name};\n\
         \x20 v_new_owner VARCHAR2(128) := {new_owner};\n\
         \x20 v_new_name VARCHAR2(128) := {new_name};\n\
         \x20 v_old CLOB;\n\
         \x20 v_status VARCHAR2(8);\n\
         \x20 v_cut PLS_INTEGER;\n\
         \x20 v_error VARCHAR2(4000);\n\
         \x20 compiled_with_errors EXCEPTION;\n\
         \x20 PRAGMA EXCEPTION_INIT(compiled_with_errors, -24344);\n\
         BEGIN\n\
         \x20 SELECT status INTO v_status FROM all_triggers WHERE owner = v_owner AND trigger_name = v_name;\n\
         \x20 v_old := DBMS_METADATA.GET_DDL('TRIGGER', v_name, v_owner);\n\
         \x20 BEGIN\n\
         \x20   EXECUTE IMMEDIATE {text};\n\
         \x20 EXCEPTION WHEN compiled_with_errors THEN\n\
         \x20   SELECT MAX('line ' || line || ': ' || text) KEEP (DENSE_RANK FIRST ORDER BY sequence)\n\
         \x20     INTO v_error FROM all_errors\n\
         \x20    WHERE owner = v_new_owner AND name = v_new_name AND type = 'TRIGGER';\n\
         {restore}\
         \x20   RAISE_APPLICATION_ERROR(-20001, 'The trigger does not compile, it was left as it was: ' || v_error);\n\
         \x20 END;\n\
         END;",
        name = standard_literal(current_name),
        new_name = standard_literal(&new_name),
        text = oracle_text_expression(create.trim_end()),
    )
}

/// An Oracle trigger's DDL as its CREATE (PL/SQL, kept whole) and the statements that follow
/// it (`ALTER TRIGGER … ENABLE` from `DBMS_METADATA`); `/` lines only separate them.
fn split_oracle_trigger(definition: &str) -> (String, Vec<String>) {
    let mut create = String::new();
    let mut after = Vec::new();
    let mut in_create = true;
    for line in definition.lines() {
        let trimmed = line.trim();
        if trimmed == "/" {
            in_create = false;
            continue;
        }
        if trimmed.to_ascii_uppercase().starts_with("ALTER TRIGGER ") {
            in_create = false;
            after.push(trimmed.trim_end_matches(';').to_string());
            continue;
        }
        if in_create {
            create.push_str(line);
            create.push('\n');
        } else if !trimmed.is_empty()
            && let Some(last) = after.last_mut()
        {
            last.push(' ');
            last.push_str(trimmed);
        }
    }
    (create.trim().to_string(), after)
}

/// `text` after any leading whitespace and SQL comments (`-- …` lines, `/* … */` blocks).
fn skip_sql_trivia(mut text: &str) -> &str {
    loop {
        let trimmed = text.trim_start();
        if let Some(rest) = trimmed.strip_prefix("--") {
            text = rest.find('\n').map_or("", |i| &rest[i..]);
        } else if let Some(rest) = trimmed.strip_prefix("/*") {
            text = rest.find("*/").map_or("", |i| &rest[i + 2..]);
        } else {
            return trimmed;
        }
    }
}

/// The leading keyword of `text` (letters only) and what follows it.
fn next_word(text: &str) -> (&str, &str) {
    let end = text
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(text.len());
    text.split_at(end)
}

/// `definition` with its opening CREATE (with or without OR REPLACE / OR ALTER) written as
/// `prefix`; comments before it are kept, and the keywords may be spread over any whitespace
/// and comments. A text that does not open with CREATE is left as it is.
fn with_create_prefix(definition: &str, prefix: &str) -> String {
    let body = skip_sql_trivia(definition);
    let leading = &definition[..definition.len() - body.len()];
    let (create, after_create) = next_word(body);
    if !create.eq_ignore_ascii_case("CREATE") {
        return definition.trim_start().to_string();
    }
    let mut rest = after_create;
    let (or, after_or) = next_word(skip_sql_trivia(after_create));
    if or.eq_ignore_ascii_case("OR") {
        let (which, after_which) = next_word(skip_sql_trivia(after_or));
        if which.eq_ignore_ascii_case("REPLACE") || which.eq_ignore_ascii_case("ALTER") {
            rest = after_which;
        }
    }
    format!("{}{prefix}{rest}", leading.trim_start())
}

/// A sequence as read by [`ObjectAdmin::sequence_query`]: its settings and the last value
/// handed out (`None` when none was yet).
pub fn read_sequence_row(name: &str, row: &[Option<String>]) -> (SequenceSpec, Option<i64>) {
    let int = |i: usize| -> Option<i64> {
        row.get(i)?
            .as_deref()
            .and_then(|v| v.trim().split('.').next()?.parse().ok())
    };
    let flag = |i: usize| {
        row.get(i).and_then(|v| v.as_deref()).is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "t" | "true" | "y" | "yes"
            )
        })
    };
    let last = int(6);
    let spec = SequenceSpec {
        name: name.to_string(),
        start: int(0).or(last).unwrap_or(1),
        increment: int(1).unwrap_or(1),
        // A bound beyond 64 bits (Oracle's default maximum) is no bound the editor can show.
        min_value: int(2),
        max_value: int(3),
        cache: int(4),
        cycle: flag(5),
    };
    (spec, last)
}

/// What an import can switch off on its target table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelaxKind {
    Constraints,
    Triggers,
    Indexes,
}

impl RelaxKind {
    pub const ALL: [Self; 3] = [Self::Constraints, Self::Triggers, Self::Indexes];
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Constraints => "Import_Relax_Constraints",
            Self::Triggers => "Import_Relax_Triggers",
            Self::Indexes => "Import_Relax_Indexes",
        }
    }
}

/// A table option a designer can set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TableOptionKind {
    Engine,
    Collation,
    Tablespace,
}

impl TableOptionKind {
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Engine => "Designer_Option_Engine",
            Self::Collation => "Designer_Option_Collation",
            Self::Tablespace => "Designer_Option_Tablespace",
        }
    }
}

/// The ALTER TABLE template of "Script as → ALTER": every common change, in the engine's own
/// words, commented out so nothing runs by accident; the first column stands in as the example.
pub fn alter_script_template(engine: Engine, d: &dyn Dialect, table: &TableDefinition) -> String {
    let t = d.qualified_name(table.schema_name.as_deref(), &table.name);
    let first = table.columns.first();
    let col = d.quote_identifier(first.map_or("column_name", |c| c.name.as_str()));
    let ty = first.map_or("varchar(100)", |c| c.type_name.as_str());
    let new_col = d.quote_identifier("new_column");
    let mut lines: Vec<String> = vec![
        format!("ALTER TABLE template for {t}"),
        "Uncomment and edit the changes you need, then run the script.".into(),
        String::new(),
        "Add a column".into(),
    ];
    let add = match engine {
        Engine::SqlServer => format!("ALTER TABLE {t} ADD {new_col} nvarchar(100) NULL;"),
        Engine::Oracle => format!("ALTER TABLE {t} ADD ({new_col} VARCHAR2(100));"),
        _ => format!("ALTER TABLE {t} ADD COLUMN {new_col} varchar(100);"),
    };
    lines.push(add);
    lines.push(String::new());
    lines.push("Change a column's type / nullability".into());
    let change: Vec<String> = match engine {
        Engine::PostgreSql => vec![
            format!("ALTER TABLE {t} ALTER COLUMN {col} TYPE {ty};"),
            format!("ALTER TABLE {t} ALTER COLUMN {col} SET NOT NULL;"),
            format!("ALTER TABLE {t} ALTER COLUMN {col} SET DEFAULT NULL;"),
        ],
        Engine::MySql => vec![format!(
            "ALTER TABLE {t} MODIFY COLUMN {col} {ty} NOT NULL;"
        )],
        Engine::SqlServer => vec![format!("ALTER TABLE {t} ALTER COLUMN {col} {ty} NOT NULL;")],
        Engine::Oracle => vec![format!("ALTER TABLE {t} MODIFY ({col} {ty} NOT NULL);")],
        Engine::DuckDb => vec![format!("ALTER TABLE {t} ALTER {col} TYPE {ty};")],
        Engine::Sqlite => vec![
            "SQLite cannot change a column: recreate the table (the table designer does it)."
                .into(),
        ],
        Engine::Generic => vec![format!(
            "ALTER TABLE {t} ALTER COLUMN {col} SET DATA TYPE {ty};"
        )],
    };
    lines.extend(change);
    lines.push(String::new());
    lines.push("Rename a column".into());
    let rename = match engine {
        Engine::SqlServer => format!(
            "EXEC sp_rename {}, N'new_name', 'COLUMN';",
            // Quoted parts in a Unicode literal: a name with a dot or outside the code page
            // still names the right object.
            gogosql_sql::unicode_literal(d, &format!("{t}.{col}"))
        ),
        _ => format!(
            "ALTER TABLE {t} RENAME COLUMN {col} TO {};",
            d.quote_identifier("new_name")
        ),
    };
    lines.push(rename);
    lines.push(String::new());
    lines.push("Drop a column".into());
    lines.push(format!("ALTER TABLE {t} DROP COLUMN {new_col};"));
    lines.push(String::new());
    lines.push("Constraints".into());
    if engine == Engine::Sqlite {
        lines.push(
            "SQLite cannot add constraints to an existing table; a unique index works:".into(),
        );
        lines.push(format!(
            "CREATE UNIQUE INDEX {} ON {t} ({col});",
            d.quote_identifier(&format!("ux_{}", table.name))
        ));
    } else {
        lines.push(format!(
            "ALTER TABLE {t} ADD CONSTRAINT {} CHECK ({col} IS NOT NULL);",
            d.quote_identifier(&format!("ck_{}", table.name))
        ));
        lines.push(format!(
            "ALTER TABLE {t} ADD CONSTRAINT {} UNIQUE ({col});",
            d.quote_identifier(&format!("uq_{}", table.name))
        ));
        lines.push(format!(
            "ALTER TABLE {t} ADD CONSTRAINT {} FOREIGN KEY ({col}) REFERENCES other_table (id);",
            d.quote_identifier(&format!("fk_{}", table.name))
        ));
        let drop = match engine {
            Engine::MySql => format!(
                "ALTER TABLE {t} DROP FOREIGN KEY {};",
                d.quote_identifier(&format!("fk_{}", table.name))
            ),
            _ => format!(
                "ALTER TABLE {t} DROP CONSTRAINT {};",
                d.quote_identifier(&format!("ck_{}", table.name))
            ),
        };
        lines.push(drop);
    }
    lines.push(String::new());
    lines.push("Rename the table".into());
    let rename_table = match engine {
        Engine::SqlServer => format!(
            "EXEC sp_rename {}, N'new_table_name';",
            gogosql_sql::unicode_literal(d, &t)
        ),
        Engine::MySql => format!(
            "RENAME TABLE {t} TO {};",
            d.quote_identifier("new_table_name")
        ),
        _ => format!(
            "ALTER TABLE {t} RENAME TO {};",
            d.quote_identifier("new_table_name")
        ),
    };
    lines.push(rename_table);
    // Every line goes through the one commenting rule: a name holding a line break cannot
    // end the comment and leave live SQL behind it.
    commented_out(&lines.join("\n")) + "\n"
}

/// A sequence as the sequence editor describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceSpec {
    pub name: String,
    pub start: i64,
    pub increment: i64,
    pub min_value: Option<i64>,
    pub max_value: Option<i64>,
    pub cache: Option<i64>,
    pub cycle: bool,
}

impl Default for SequenceSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            start: 1,
            increment: 1,
            min_value: None,
            max_value: None,
            cache: None,
            cycle: false,
        }
    }
}

/// The statements around inserts that carry explicit identity values (see
/// [`ObjectAdmin::identity_insert`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityInsert {
    /// A query answering the table's identity column name, no row when it has none.
    pub probe: String,
    /// Run before the inserts.
    pub on: String,
    /// Run after them, whatever happened.
    pub off: String,
}

/// The strategy for one engine family.
#[derive(Debug, Clone, Copy)]
pub struct EngineAdmin(pub Engine);

/// The built-in strategy for a provider id.
pub fn for_provider(id: &ProviderId) -> EngineAdmin {
    EngineAdmin(Engine::of(id))
}

fn q(dialect: &dyn Dialect, node: &MetadataNode) -> String {
    crate::scripting::qualified_name(dialect, node)
}

/// `schema.name` quoted by the dialect, without the catalogue: the text procedures and
/// functions take as an object name (`sp_rename`, `OBJECT_ID`, `DBCC CHECKTABLE`,
/// `DBMS_MVIEW.REFRESH`). Quoted, a name holding a dot or a closing bracket still resolves to
/// its own object.
fn object_text(d: &dyn Dialect, node: &MetadataNode) -> String {
    d.qualified_name(
        node.schema_name.as_deref().filter(|s| !s.is_empty()),
        &node.name,
    )
}

/// Oracle's `RENAME`, which takes no owner and renames only the connected user's own object
/// (ORA-01765 for a qualified name). The object is named bare; when the node has an owner, the
/// statement runs only when that owner is the session's user, and otherwise fails with its
/// reason instead of renaming an object of the same name in the user's own schema.
fn oracle_rename(d: &dyn Dialect, node: &MetadataNode, new_q: &str) -> String {
    let rename = format!("RENAME {} TO {new_q}", d.quote_identifier(&node.name));
    match node.schema_name.as_deref().filter(|s| !s.is_empty()) {
        None => rename,
        Some(owner) => format!(
            "BEGIN\n  IF SYS_CONTEXT('USERENV', 'SESSION_USER') <> {} THEN\n    RAISE_APPLICATION_ERROR(-20001, 'Oracle renames only objects of the connected user''s own schema');\n  END IF;\n  EXECUTE IMMEDIATE {};\nEND;",
            standard_literal(owner),
            standard_literal(&rename)
        ),
    }
}

fn param(d: &ConnectionDescriptor, name: &str) -> String {
    d.parameter(name, "")
}

impl ObjectAdmin for EngineAdmin {
    fn engine(&self) -> Engine {
        self.0
    }

    fn rename(&self, d: &dyn Dialect, node: &MetadataNode, new_name: &str) -> Option<String> {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return None;
        }
        let old = q(d, node);
        let new_q = d.quote_identifier(new_name);
        use MetadataNodeKind as K;
        match (self.0, node.kind) {
            (Engine::SqlServer, K::Table | K::View | K::Procedure | K::Function | K::Sequence) => {
                Some(format!(
                    "EXEC sp_rename {}, {}",
                    d.escape_literal(&object_text(d, node)),
                    d.escape_literal(new_name)
                ))
            }
            (Engine::MySql, K::Table | K::View) => {
                let target = d.qualified_name(node.schema_name.as_deref(), new_name);
                Some(format!("RENAME TABLE {old} TO {target}"))
            }
            (Engine::Oracle, K::Table) => Some(format!("ALTER TABLE {old} RENAME TO {new_q}")),
            (Engine::Oracle, K::View | K::Sequence) => Some(oracle_rename(d, node, &new_q)),
            (Engine::PostgreSql, K::Table) => Some(format!("ALTER TABLE {old} RENAME TO {new_q}")),
            (Engine::PostgreSql, K::View) => Some(format!("ALTER VIEW {old} RENAME TO {new_q}")),
            (Engine::PostgreSql, K::MaterializedView) => {
                Some(format!("ALTER MATERIALIZED VIEW {old} RENAME TO {new_q}"))
            }
            (Engine::PostgreSql, K::Sequence) => {
                Some(format!("ALTER SEQUENCE {old} RENAME TO {new_q}"))
            }
            (Engine::PostgreSql, K::Schema) => Some(format!(
                "ALTER SCHEMA {} RENAME TO {new_q}",
                d.quote_identifier(&node.name)
            )),
            (Engine::PostgreSql, K::Database) => Some(format!(
                "ALTER DATABASE {} RENAME TO {new_q}",
                d.quote_identifier(&node.name)
            )),
            (Engine::DuckDb, K::Table) => Some(format!("ALTER TABLE {old} RENAME TO {new_q}")),
            (Engine::DuckDb, K::View) => Some(format!("ALTER VIEW {old} RENAME TO {new_q}")),
            (Engine::Sqlite | Engine::Generic, K::Table) => {
                Some(format!("ALTER TABLE {old} RENAME TO {new_q}"))
            }
            _ => None,
        }
    }

    fn truncate(&self, d: &dyn Dialect, node: &MetadataNode) -> Option<String> {
        if node.kind != MetadataNodeKind::Table {
            return None;
        }
        Some(match self.0 {
            // SQLite has no TRUNCATE; a DELETE without WHERE takes its truncate optimisation.
            Engine::Sqlite => format!("DELETE FROM {}", q(d, node)),
            _ => format!("TRUNCATE TABLE {}", q(d, node)),
        })
    }

    fn drop_object(
        &self,
        d: &dyn Dialect,
        node: &MetadataNode,
        behaviour: DropBehaviour,
    ) -> Option<String> {
        use MetadataNodeKind as K;
        let keyword = match node.kind {
            K::Table
            | K::View
            | K::MaterializedView
            | K::Sequence
            | K::Procedure
            | K::Function
            | K::Trigger
            | K::Index => crate::scripting::drop_keyword(node.kind),
            K::Schema => return self.drop_schema(d, &node.name, behaviour),
            K::Database => return self.drop_database(d, &node.name),
            K::User => return self.drop_user(d, &node.name),
            _ => return None,
        };
        if node.kind == K::MaterializedView
            && !matches!(self.0, Engine::PostgreSql | Engine::Oracle)
        {
            return None;
        }
        let name = match (self.0, node.kind) {
            // MySQL and SQL Server drop an index through its table.
            (Engine::MySql | Engine::SqlServer, K::Index) => {
                let table = node.attributes.get("table").cloned()?;
                format!(
                    "{} ON {}",
                    d.quote_identifier(&node.name),
                    d.qualified_name(node.schema_name.as_deref(), &table)
                )
            }
            // PostgreSQL drops a trigger on its table.
            (Engine::PostgreSql, K::Trigger) => {
                let table = node.attributes.get("table").cloned()?;
                format!(
                    "{} ON {}",
                    d.quote_identifier(&node.name),
                    d.qualified_name(node.schema_name.as_deref(), &table)
                )
            }
            _ => q(d, node),
        };
        let suffix = match (behaviour, self.0, node.kind) {
            (DropBehaviour::Cascade, Engine::PostgreSql | Engine::DuckDb, _) => " CASCADE",
            (DropBehaviour::Cascade, Engine::Oracle, K::Table) => " CASCADE CONSTRAINTS",
            _ => "",
        };
        Some(format!("DROP {keyword} {name}{suffix}"))
    }

    fn supports_cascade(&self) -> bool {
        matches!(self.0, Engine::PostgreSql | Engine::DuckDb | Engine::Oracle)
    }

    fn create_schema(&self, d: &dyn Dialect, name: &str) -> Option<String> {
        let n = d.quote_identifier(name.trim());
        match self.0 {
            Engine::PostgreSql | Engine::SqlServer | Engine::DuckDb | Engine::Generic => {
                Some(format!("CREATE SCHEMA {n}"))
            }
            // A MySQL schema is a database.
            Engine::MySql => Some(format!("CREATE DATABASE {n}")),
            // An Oracle schema is a user, created through the user editor with a password.
            Engine::Oracle | Engine::Sqlite => None,
        }
    }

    fn drop_schema(&self, d: &dyn Dialect, name: &str, behaviour: DropBehaviour) -> Option<String> {
        let n = d.quote_identifier(name);
        let cascade = behaviour == DropBehaviour::Cascade;
        match self.0 {
            Engine::PostgreSql | Engine::DuckDb => Some(format!(
                "DROP SCHEMA {n}{}",
                if cascade { " CASCADE" } else { "" }
            )),
            Engine::SqlServer | Engine::Generic => Some(format!("DROP SCHEMA {n}")),
            Engine::MySql => Some(format!("DROP DATABASE {n}")),
            Engine::Oracle => Some(format!(
                "DROP USER {n}{}",
                if cascade { " CASCADE" } else { "" }
            )),
            Engine::Sqlite => None,
        }
    }

    fn create_database(&self, d: &dyn Dialect, name: &str) -> Option<String> {
        match self.0 {
            Engine::PostgreSql | Engine::MySql | Engine::SqlServer => Some(format!(
                "CREATE DATABASE {}",
                d.quote_identifier(name.trim())
            )),
            _ => None,
        }
    }

    fn drop_database(&self, d: &dyn Dialect, name: &str) -> Option<String> {
        match self.0 {
            Engine::PostgreSql | Engine::MySql | Engine::SqlServer => {
                Some(format!("DROP DATABASE {}", d.quote_identifier(name)))
            }
            _ => None,
        }
    }

    fn refresh_materialized_view(&self, d: &dyn Dialect, node: &MetadataNode) -> Option<String> {
        match self.0 {
            Engine::PostgreSql => Some(format!("REFRESH MATERIALIZED VIEW {}", q(d, node))),
            Engine::Oracle => Some(format!(
                "BEGIN DBMS_MVIEW.REFRESH({}); END;",
                d.escape_literal(&object_text(d, node))
            )),
            _ => None,
        }
    }

    fn maintenance_ops(&self) -> Vec<MaintenanceOp> {
        use MaintenanceOp::*;
        match self.0 {
            Engine::PostgreSql => vec![Analyze, Vacuum, VacuumFull, Reindex],
            Engine::MySql => vec![Analyze, Optimize, Check, Repair, Checksum],
            Engine::SqlServer => vec![Analyze, RebuildIndexes, ReorganizeIndexes, Check],
            Engine::Oracle => vec![Analyze, Check, RebuildIndexes],
            Engine::Sqlite => vec![Analyze, Vacuum, Reindex, Check],
            Engine::DuckDb => vec![Analyze, Vacuum],
            Engine::Generic => vec![],
        }
    }

    fn maintenance(
        &self,
        d: &dyn Dialect,
        node: &MetadataNode,
        op: MaintenanceOp,
    ) -> Option<String> {
        if !self.maintenance_ops().contains(&op) {
            return None;
        }
        let t = q(d, node);
        use MaintenanceOp::*;
        Some(match (self.0, op) {
            (Engine::PostgreSql, Analyze) => format!("ANALYZE {t}"),
            (Engine::PostgreSql, Vacuum) => format!("VACUUM (ANALYZE) {t}"),
            (Engine::PostgreSql, VacuumFull) => format!("VACUUM (FULL, ANALYZE) {t}"),
            (Engine::PostgreSql, Reindex) => format!("REINDEX TABLE {t}"),
            (Engine::MySql, Analyze) => format!("ANALYZE TABLE {t}"),
            (Engine::MySql, Optimize) => format!("OPTIMIZE TABLE {t}"),
            (Engine::MySql, Check) => format!("CHECK TABLE {t}"),
            (Engine::MySql, Repair) => format!("REPAIR TABLE {t}"),
            (Engine::MySql, Checksum) => format!("CHECKSUM TABLE {t}"),
            (Engine::SqlServer, Analyze) => format!("UPDATE STATISTICS {t} WITH FULLSCAN"),
            (Engine::SqlServer, RebuildIndexes) => format!("ALTER INDEX ALL ON {t} REBUILD"),
            (Engine::SqlServer, ReorganizeIndexes) => format!("ALTER INDEX ALL ON {t} REORGANIZE"),
            (Engine::SqlServer, Check) => {
                format!(
                    "DBCC CHECKTABLE ({})",
                    d.escape_literal(&object_text(d, node))
                )
            }
            (Engine::Oracle, Analyze) => format!(
                "BEGIN DBMS_STATS.GATHER_TABLE_STATS({}, {}); END;",
                node.schema_name
                    .as_deref()
                    .map(|v| d.escape_literal(v))
                    .unwrap_or_else(|| "USER".into()),
                d.escape_literal(&node.name)
            ),
            (Engine::Oracle, Check) => format!("ANALYZE TABLE {t} VALIDATE STRUCTURE"),
            (Engine::Oracle, RebuildIndexes) => format!(
                "BEGIN FOR i IN (SELECT owner, index_name FROM all_indexes WHERE table_owner = {} AND table_name = {} AND index_type <> 'LOB') LOOP EXECUTE IMMEDIATE 'ALTER INDEX \"' || i.owner || '\".\"' || i.index_name || '\" REBUILD'; END LOOP; END;",
                node.schema_name
                    .as_deref()
                    .map(|v| d.escape_literal(v))
                    .unwrap_or_else(|| "USER".into()),
                d.escape_literal(&node.name)
            ),
            (Engine::Sqlite, Analyze) => format!("ANALYZE {t}"),
            // VACUUM works on the whole database file in SQLite.
            (Engine::Sqlite, Vacuum) => "VACUUM".to_string(),
            (Engine::Sqlite, Reindex) => format!("REINDEX {t}"),
            (Engine::Sqlite, Check) => {
                format!("PRAGMA integrity_check({})", d.escape_literal(&node.name))
            }
            (Engine::DuckDb, Analyze) => format!("ANALYZE {t}"),
            (Engine::DuckDb, Vacuum) => format!("VACUUM {t}"),
            _ => return None,
        })
    }

    fn alter_table_options(
        &self,
        d: &dyn Dialect,
        node: &MetadataNode,
        engine: Option<&str>,
        collation: Option<&str>,
    ) -> Option<String> {
        let t = q(d, node);
        // Both go into the SQL as bare words: only names made of letters, digits and `_`.
        let engine = engine.and_then(sql_word);
        let collation = collation.and_then(sql_word);
        match self.0 {
            Engine::MySql => {
                let mut parts = Vec::new();
                if let Some(e) = engine {
                    parts.push(format!("ENGINE = {e}"));
                }
                if let Some(c) = collation {
                    let charset = c.split('_').next().unwrap_or(c);
                    parts.push(format!("CONVERT TO CHARACTER SET {charset} COLLATE {c}"));
                }
                (!parts.is_empty()).then(|| format!("ALTER TABLE {t} {}", parts.join(", ")))
            }
            Engine::PostgreSql if engine.is_some() && collation.is_none() => {
                // PostgreSQL's nearest "storage" choice is the tablespace.
                Some(format!(
                    "ALTER TABLE {t} SET TABLESPACE {}",
                    d.quote_identifier(engine?)
                ))
            }
            _ => None,
        }
    }

    fn move_to_schema(&self, d: &dyn Dialect, node: &MetadataNode, schema: &str) -> Option<String> {
        let t = q(d, node);
        let s = d.quote_identifier(schema.trim());
        match self.0 {
            Engine::PostgreSql | Engine::DuckDb => {
                let kw = if node.kind == MetadataNodeKind::View {
                    "VIEW"
                } else {
                    "TABLE"
                };
                Some(format!("ALTER {kw} {t} SET SCHEMA {s}"))
            }
            Engine::SqlServer => Some(format!("ALTER SCHEMA {s} TRANSFER {t}")),
            Engine::MySql => Some(format!(
                "RENAME TABLE {t} TO {s}.{}",
                d.quote_identifier(&node.name)
            )),
            _ => None,
        }
    }

    fn set_table_comment(
        &self,
        d: &dyn Dialect,
        node: &MetadataNode,
        comment: &str,
    ) -> Option<String> {
        let t = q(d, node);
        match self.0 {
            Engine::PostgreSql | Engine::Oracle | Engine::DuckDb => Some(format!(
                "COMMENT ON TABLE {t} IS {}",
                d.escape_literal(comment)
            )),
            Engine::MySql => Some(format!(
                "ALTER TABLE {t} COMMENT = {}",
                d.escape_literal(comment)
            )),
            Engine::SqlServer => Some(format!(
                "EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = {}, @level0type = N'SCHEMA', @level0name = {}, @level1type = N'TABLE', @level1name = {}",
                gogosql_sql::unicode_literal(d, comment),
                gogosql_sql::unicode_literal(d, node.schema_name.as_deref().unwrap_or("dbo")),
                gogosql_sql::unicode_literal(d, &node.name)
            )),
            _ => None,
        }
    }

    fn add_check_constraint(
        &self,
        d: &dyn Dialect,
        node: &MetadataNode,
        name: &str,
        expression: &str,
    ) -> Option<String> {
        if self.check_constraint_route() != CheckRoute::Statement || expression.trim().is_empty() {
            return None;
        }
        let named = if name.trim().is_empty() {
            String::new()
        } else {
            format!("CONSTRAINT {} ", d.quote_identifier(name.trim()))
        };
        Some(format!(
            "ALTER TABLE {} ADD {named}CHECK ({})",
            q(d, node),
            expression.trim()
        ))
    }

    fn check_constraint_route(&self) -> CheckRoute {
        match self.0 {
            // SQLite has no ALTER TABLE … ADD CONSTRAINT: the table designer rebuilds the table.
            Engine::Sqlite => CheckRoute::TableRebuild,
            // DuckDB's ALTER TABLE cannot add constraints, and a rebuild through CREATE TABLE AS
            // would lose the others.
            Engine::DuckDb => CheckRoute::Unavailable("Admin_DuckDbNoAddCheck"),
            _ => CheckRoute::Statement,
        }
    }

    fn add_unique_constraint(
        &self,
        d: &dyn Dialect,
        node: &MetadataNode,
        name: &str,
        columns: &[String],
    ) -> Option<String> {
        if columns.is_empty() {
            return None;
        }
        let cols = columns
            .iter()
            .map(|c| d.quote_identifier(c))
            .collect::<Vec<_>>()
            .join(", ");
        if matches!(self.0, Engine::Sqlite | Engine::DuckDb) {
            // A unique index is how SQLite and DuckDB add uniqueness afterwards (neither takes
            // ALTER TABLE … ADD CONSTRAINT).
            let index = if name.trim().is_empty() {
                format!("ux_{}", node.name)
            } else {
                name.trim().to_string()
            };
            return Some(format!(
                "CREATE UNIQUE INDEX {} ON {} ({cols})",
                d.quote_identifier(&index),
                q(d, node)
            ));
        }
        let named = if name.trim().is_empty() {
            String::new()
        } else {
            format!("CONSTRAINT {} ", d.quote_identifier(name.trim()))
        };
        Some(format!(
            "ALTER TABLE {} ADD {named}UNIQUE ({cols})",
            q(d, node)
        ))
    }

    fn create_sequence(
        &self,
        d: &dyn Dialect,
        schema: Option<&str>,
        s: &SequenceSpec,
    ) -> Option<String> {
        if matches!(self.0, Engine::MySql | Engine::Sqlite) || s.name.trim().is_empty() {
            return None;
        }
        let name = d.qualified_name(schema, s.name.trim());
        let mut sql = format!("CREATE SEQUENCE {name}");
        if self.0 == Engine::SqlServer {
            sql.push_str(" AS bigint");
        }
        sql.push_str(&format!(
            " START WITH {} INCREMENT BY {}",
            s.start, s.increment
        ));
        let no = |what: &str| match self.0 {
            Engine::Oracle => format!(" NO{what}"),
            _ => format!(" NO {what}"),
        };
        match s.min_value {
            Some(v) => sql.push_str(&format!(" MINVALUE {v}")),
            None => sql.push_str(&no("MINVALUE")),
        }
        match s.max_value {
            Some(v) => sql.push_str(&format!(" MAXVALUE {v}")),
            None => sql.push_str(&no("MAXVALUE")),
        }
        if let Some(c) = s.cache.filter(|c| *c > 1) {
            sql.push_str(&format!(" CACHE {c}"));
        }
        if s.cycle {
            sql.push_str(" CYCLE");
        } else {
            sql.push_str(&no("CYCLE"));
        }
        Some(sql)
    }

    fn trigger_template(
        &self,
        d: &dyn Dialect,
        table: &MetadataNode,
        name: &str,
    ) -> Option<String> {
        let t = q(d, table);
        let n = d.qualified_name(table.schema_name.as_deref(), name);
        let bare = d.quote_identifier(name);
        Some(match self.0 {
            Engine::PostgreSql => {
                let func = d.qualified_name(table.schema_name.as_deref(), &format!("{name}_fn"));
                format!(
                    "CREATE OR REPLACE FUNCTION {func}() RETURNS trigger\nLANGUAGE plpgsql AS $$\nBEGIN\n    -- NEW / OLD hold the row\n    RETURN NEW;\nEND;\n$$;\n\nCREATE TRIGGER {bare}\nBEFORE INSERT OR UPDATE ON {t}\nFOR EACH ROW EXECUTE FUNCTION {func}();"
                )
            }
            Engine::MySql => format!(
                "CREATE TRIGGER {n}\nBEFORE INSERT ON {t}\nFOR EACH ROW\nBEGIN\n    -- SET NEW.column = value;\nEND"
            ),
            Engine::SqlServer => format!(
                "CREATE OR ALTER TRIGGER {n}\nON {t}\nAFTER INSERT, UPDATE\nAS\nBEGIN\n    SET NOCOUNT ON;\n    -- inserted / deleted hold the rows\nEND"
            ),
            Engine::Oracle => format!(
                "CREATE OR REPLACE TRIGGER {n}\nBEFORE INSERT OR UPDATE ON {t}\nFOR EACH ROW\nBEGIN\n    NULL; -- :NEW / :OLD hold the row\nEND;"
            ),
            Engine::Sqlite => format!(
                "CREATE TRIGGER {n}\nAFTER INSERT ON {t}\nFOR EACH ROW\nBEGIN\n    SELECT 1; -- NEW / OLD hold the row\nEND"
            ),
            Engine::DuckDb | Engine::Generic => return None,
        })
    }

    fn package_template(
        &self,
        d: &dyn Dialect,
        schema: Option<&str>,
        name: &str,
    ) -> Option<String> {
        if self.0 != Engine::Oracle {
            return None;
        }
        let n = d.qualified_name(schema, name);
        Some(format!(
            "CREATE OR REPLACE PACKAGE {n} AS\n    PROCEDURE do_work(p_id IN NUMBER);\nEND;\n/\n\nCREATE OR REPLACE PACKAGE BODY {n} AS\n    PROCEDURE do_work(p_id IN NUMBER) IS\n    BEGIN\n        NULL;\n    END do_work;\nEND;\n/"
        ))
    }

    fn view_query(&self, view: AdminView) -> Option<String> {
        use AdminView::*;
        let sql: &str = match (self.0, view) {
            (Engine::PostgreSql, ServerVariables) => {
                "SELECT name, setting, unit, category, short_desc, context FROM pg_catalog.pg_settings ORDER BY category, name"
            }
            (Engine::PostgreSql, DatabaseSizes) => {
                "SELECT datname AS database_name, pg_size_pretty(pg_database_size(datname)) AS size, pg_database_size(datname) AS bytes FROM pg_catalog.pg_database WHERE NOT datistemplate ORDER BY bytes DESC"
            }
            (Engine::PostgreSql, TableSizes) => {
                "SELECT schemaname AS schema_name, relname AS table_name, n_live_tup AS row_estimate, pg_size_pretty(pg_total_relation_size(relid)) AS total_size, pg_total_relation_size(relid) AS bytes, last_vacuum, last_autovacuum, last_analyze FROM pg_catalog.pg_stat_user_tables ORDER BY bytes DESC"
            }
            (Engine::PostgreSql, Locks) => {
                "SELECT blocked.pid AS blocked_pid, blocked.usename AS blocked_user, now() - blocked.query_start AS waiting_for, blocked.query AS blocked_query, blocking.pid AS blocking_pid, blocking.usename AS blocking_user, blocking.state AS blocking_state, blocking.query AS blocking_query FROM pg_catalog.pg_stat_activity blocked JOIN LATERAL unnest(pg_catalog.pg_blocking_pids(blocked.pid)) AS b(pid) ON true JOIN pg_catalog.pg_stat_activity blocking ON blocking.pid = b.pid ORDER BY waiting_for DESC"
            }
            (Engine::PostgreSql, UsersAndRoles) => {
                "SELECT r.rolname AS role_name, r.rolcanlogin AS can_login, r.rolsuper AS superuser, r.rolcreatedb AS create_db, r.rolcreaterole AS create_role, r.rolvaliduntil AS valid_until, ARRAY(SELECT m.rolname FROM pg_catalog.pg_auth_members am JOIN pg_catalog.pg_roles m ON m.oid = am.roleid WHERE am.member = r.oid) AS member_of FROM pg_catalog.pg_roles r WHERE r.rolname NOT LIKE 'pg\\_%' ORDER BY r.rolname"
            }
            (Engine::PostgreSql, ServerLog) => {
                // The last MiB of the current log file, newest line first: a busy server's log
                // runs to gigabytes, and reading it whole would buffer all of it in one cell. The
                // tail starts after the first line break, so it never begins mid-character.
                "WITH f AS (SELECT pg_catalog.pg_current_logfile() AS name), \
                 s AS (SELECT f.name, (pg_catalog.pg_stat_file(f.name)).size AS size FROM f WHERE f.name IS NOT NULL), \
                 b AS (SELECT pg_catalog.pg_read_binary_file(s.name, greatest(s.size - 1048576, 0), least(s.size, 1048576)) AS bytes, s.size > 1048576 AS cut FROM s), \
                 t AS (SELECT pg_catalog.convert_from(CASE WHEN b.cut THEN substring(b.bytes FROM position('\\x0a'::bytea IN b.bytes) + 1) ELSE b.bytes END, current_setting('server_encoding')) AS text FROM b) \
                 SELECT l.n AS line, l.text AS log FROM t, regexp_split_to_table(t.text, E'\\n') WITH ORDINALITY AS l(text, n) WHERE l.text <> '' ORDER BY l.n DESC LIMIT 1000"
            }
            (Engine::PostgreSql, ScheduledJobs) => {
                "SELECT jobid, jobname, jobenabled, jobnextrun, joblastrun, jobdesc FROM pgagent.pga_job ORDER BY jobname"
            }
            (Engine::PostgreSql, ExpensiveQueries) => {
                "SELECT calls, round(total_exec_time::numeric, 1) AS total_ms, round(mean_exec_time::numeric, 2) AS mean_ms, rows, query FROM pg_stat_statements ORDER BY total_exec_time DESC LIMIT 50"
            }
            (Engine::PostgreSql, Waits) => {
                "SELECT wait_event_type, wait_event, count(*) AS sessions FROM pg_catalog.pg_stat_activity WHERE wait_event IS NOT NULL GROUP BY 1, 2 ORDER BY sessions DESC"
            }

            (Engine::MySql, ServerVariables) => "SHOW GLOBAL VARIABLES",
            (Engine::MySql, DatabaseSizes) => {
                "SELECT table_schema AS database_name, ROUND(SUM(data_length + index_length) / 1024 / 1024, 2) AS size_mb, COUNT(*) AS tables FROM information_schema.tables GROUP BY table_schema ORDER BY size_mb DESC"
            }
            (Engine::MySql, TableSizes) => {
                "SELECT table_schema AS schema_name, table_name, engine, table_rows AS row_estimate, ROUND((data_length + index_length) / 1024 / 1024, 2) AS size_mb, ROUND(data_free / 1024 / 1024, 2) AS free_mb, table_collation, update_time FROM information_schema.tables WHERE table_type = 'BASE TABLE' ORDER BY data_length + index_length DESC"
            }
            (Engine::MySql, Locks) => {
                "SELECT r.trx_mysql_thread_id AS waiting_thread, r.trx_query AS waiting_query, r.trx_wait_started AS waiting_since, b.trx_mysql_thread_id AS blocking_thread, b.trx_query AS blocking_query FROM performance_schema.data_lock_waits w JOIN information_schema.innodb_trx b ON b.trx_id = w.blocking_engine_transaction_id JOIN information_schema.innodb_trx r ON r.trx_id = w.requesting_engine_transaction_id"
            }
            (Engine::MySql, UsersAndRoles) => {
                "SELECT user, host, account_locked, password_expired, password_last_changed FROM mysql.user ORDER BY user, host"
            }
            (Engine::MySql, ServerLog) => {
                "SELECT logged, prio, error_code, subsystem, data FROM performance_schema.error_log ORDER BY logged DESC LIMIT 1000"
            }
            (Engine::MySql, ScheduledJobs) => {
                "SELECT event_schema, event_name, status, event_type, execute_at, interval_value, interval_field, last_executed, event_definition FROM information_schema.events ORDER BY event_schema, event_name"
            }
            (Engine::MySql, ExpensiveQueries) => {
                "SELECT schema_name, count_star AS calls, ROUND(sum_timer_wait / 1000000000, 1) AS total_ms, ROUND(avg_timer_wait / 1000000000, 2) AS mean_ms, sum_rows_examined AS rows_examined, digest_text AS query FROM performance_schema.events_statements_summary_by_digest ORDER BY sum_timer_wait DESC LIMIT 50"
            }
            (Engine::MySql, Waits) => {
                "SELECT event_name, count_star AS waits, ROUND(sum_timer_wait / 1000000000, 1) AS total_ms FROM performance_schema.events_waits_summary_global_by_event_name WHERE count_star > 0 ORDER BY sum_timer_wait DESC LIMIT 50"
            }

            (Engine::SqlServer, ServerVariables) => {
                // value, value_in_use, minimum and maximum are sql_variant, which the driver cannot read.
                "SELECT name, CAST(value AS nvarchar(100)) AS value, CAST(value_in_use AS nvarchar(100)) AS value_in_use, \
                 CAST(minimum AS nvarchar(100)) AS minimum, CAST(maximum AS nvarchar(100)) AS maximum, \
                 is_dynamic, is_advanced, CAST(description AS nvarchar(255)) AS description FROM sys.configurations ORDER BY name"
            }
            (Engine::SqlServer, DatabaseSizes) => {
                "SELECT DB_NAME(database_id) AS database_name, CAST(SUM(CASE WHEN type = 0 THEN size END) * 8.0 / 1024 AS decimal(18,2)) AS data_mb, CAST(SUM(CASE WHEN type = 1 THEN size END) * 8.0 / 1024 AS decimal(18,2)) AS log_mb FROM sys.master_files GROUP BY database_id ORDER BY data_mb DESC"
            }
            (Engine::SqlServer, TableSizes) => {
                "SELECT s.name AS schema_name, t.name AS table_name, SUM(CASE WHEN p.index_id IN (0, 1) THEN p.row_count ELSE 0 END) AS row_count, CAST(SUM(p.reserved_page_count) * 8.0 / 1024 AS decimal(18,2)) AS reserved_mb, CAST(SUM(p.used_page_count) * 8.0 / 1024 AS decimal(18,2)) AS used_mb FROM sys.dm_db_partition_stats p JOIN sys.tables t ON t.object_id = p.object_id JOIN sys.schemas s ON s.schema_id = t.schema_id GROUP BY s.name, t.name ORDER BY reserved_mb DESC"
            }
            (Engine::SqlServer, Locks) => {
                "SELECT r.session_id AS blocked_session, r.blocking_session_id AS blocking_session, r.wait_type, r.wait_time AS wait_ms, r.wait_resource, waiting.text AS blocked_query, blocking.text AS blocking_query FROM sys.dm_exec_requests r CROSS APPLY sys.dm_exec_sql_text(r.sql_handle) waiting LEFT JOIN sys.dm_exec_connections c ON c.session_id = r.blocking_session_id OUTER APPLY sys.dm_exec_sql_text(c.most_recent_sql_handle) blocking WHERE r.blocking_session_id <> 0"
            }
            (Engine::SqlServer, UsersAndRoles) => {
                "SELECT name, type_desc, is_disabled, create_date, modify_date, default_database_name FROM sys.server_principals WHERE type IN ('S', 'U', 'G', 'R') AND name NOT LIKE '##%' ORDER BY type_desc, name"
            }
            (Engine::SqlServer, ServerLog) => "EXEC sys.xp_readerrorlog 0, 1",
            (Engine::SqlServer, ScheduledJobs) => {
                "SELECT j.name, j.enabled, j.description, h.run_date, h.run_time, h.run_status, h.message FROM msdb.dbo.sysjobs j OUTER APPLY (SELECT TOP (1) run_date, run_time, run_status, message FROM msdb.dbo.sysjobhistory WHERE job_id = j.job_id AND step_id = 0 ORDER BY run_date DESC, run_time DESC) h ORDER BY j.name"
            }
            (Engine::SqlServer, ExpensiveQueries) => {
                "SELECT TOP (50) qs.execution_count AS calls, qs.total_elapsed_time / 1000 AS total_ms, qs.total_elapsed_time / qs.execution_count / 1000 AS mean_ms, qs.total_logical_reads AS logical_reads, SUBSTRING(st.text, qs.statement_start_offset / 2 + 1, (CASE qs.statement_end_offset WHEN -1 THEN DATALENGTH(st.text) ELSE qs.statement_end_offset END - qs.statement_start_offset) / 2 + 1) AS query FROM sys.dm_exec_query_stats qs CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) st ORDER BY qs.total_elapsed_time DESC"
            }
            (Engine::SqlServer, Waits) => {
                "SELECT TOP (50) wait_type, waiting_tasks_count, wait_time_ms, signal_wait_time_ms FROM sys.dm_os_wait_stats WHERE wait_time_ms > 0 ORDER BY wait_time_ms DESC"
            }

            (Engine::Oracle, ServerVariables) => {
                "SELECT name, value, isdefault, ismodified, issys_modifiable, description FROM v$parameter ORDER BY name"
            }
            (Engine::Oracle, DatabaseSizes) => {
                "SELECT tablespace_name, ROUND(SUM(bytes) / 1024 / 1024, 2) AS size_mb FROM dba_data_files GROUP BY tablespace_name ORDER BY size_mb DESC"
            }
            (Engine::Oracle, TableSizes) => {
                "SELECT segment_name AS table_name, segment_type, ROUND(SUM(bytes) / 1024 / 1024, 2) AS size_mb FROM user_segments WHERE segment_type LIKE 'TABLE%' GROUP BY segment_name, segment_type ORDER BY size_mb DESC"
            }
            (Engine::Oracle, Locks) => {
                "SELECT w.sid || ',' || w.serial# AS waiting_sid, w.username AS waiting_user, w.event, w.seconds_in_wait, w.sql_id AS waiting_sql_id, w.blocking_session || ',' || b.serial# AS blocking_sid, b.username AS blocking_user, b.sql_id AS blocking_sql_id FROM v$session w LEFT JOIN v$session b ON b.sid = w.blocking_session WHERE w.blocking_session IS NOT NULL"
            }
            (Engine::Oracle, UsersAndRoles) => {
                "SELECT username AS name, 'USER' AS kind, account_status, created, default_tablespace FROM dba_users UNION ALL SELECT role, 'ROLE', NULL, NULL, NULL FROM dba_roles ORDER BY 2, 1"
            }
            (Engine::Oracle, ServerLog) => {
                "SELECT originating_timestamp, message_level, message_text FROM v$diag_alert_ext ORDER BY originating_timestamp DESC FETCH FIRST 1000 ROWS ONLY"
            }
            (Engine::Oracle, ScheduledJobs) => {
                "SELECT owner, job_name, enabled, state, repeat_interval, last_start_date, next_run_date FROM all_scheduler_jobs ORDER BY owner, job_name"
            }
            (Engine::Oracle, ExpensiveQueries) => {
                "SELECT executions AS calls, ROUND(elapsed_time / 1000) AS total_ms, ROUND(elapsed_time / NULLIF(executions, 0) / 1000, 2) AS mean_ms, buffer_gets, sql_text AS query FROM v$sql ORDER BY elapsed_time DESC FETCH FIRST 50 ROWS ONLY"
            }
            (Engine::Oracle, Waits) => {
                "SELECT event, total_waits, ROUND(time_waited_micro / 1000) AS total_ms FROM v$system_event WHERE wait_class <> 'Idle' ORDER BY time_waited_micro DESC FETCH FIRST 50 ROWS ONLY"
            }

            (Engine::Sqlite, ServerVariables) => {
                "SELECT 'journal_mode' AS name, journal_mode AS value FROM pragma_journal_mode UNION ALL SELECT 'page_size', page_size FROM pragma_page_size UNION ALL SELECT 'page_count', page_count FROM pragma_page_count UNION ALL SELECT 'freelist_count', freelist_count FROM pragma_freelist_count UNION ALL SELECT 'foreign_keys', foreign_keys FROM pragma_foreign_keys UNION ALL SELECT 'synchronous', synchronous FROM pragma_synchronous UNION ALL SELECT 'auto_vacuum', auto_vacuum FROM pragma_auto_vacuum UNION ALL SELECT 'encoding', encoding FROM pragma_encoding UNION ALL SELECT 'user_version', user_version FROM pragma_user_version UNION ALL SELECT 'sqlite_version', sqlite_version()"
            }
            (Engine::Sqlite, DatabaseSizes) => {
                "SELECT p.page_count * s.page_size AS bytes, p.page_count, s.page_size, f.freelist_count FROM pragma_page_count p, pragma_page_size s, pragma_freelist_count f"
            }
            (Engine::Sqlite, TableSizes) => {
                "SELECT name AS table_name, SUM(pgsize) AS bytes, COUNT(*) AS pages FROM dbstat GROUP BY name ORDER BY bytes DESC"
            }

            (Engine::DuckDb, ServerVariables) => {
                "SELECT name, value, description, input_type FROM duckdb_settings() ORDER BY name"
            }
            (Engine::DuckDb, DatabaseSizes) => "SELECT * FROM pragma_database_size()",
            (Engine::DuckDb, TableSizes) => {
                "SELECT schema_name, table_name, estimated_size AS row_estimate, column_count, index_count FROM duckdb_tables() ORDER BY estimated_size DESC"
            }
            _ => return None,
        };
        Some(sql.to_string())
    }

    fn table_statistics_query(&self, d: &dyn Dialect, node: &MetadataNode) -> Option<String> {
        if !node.is_relation() {
            return None;
        }
        let schema = node.schema_name.as_deref();
        let name = d.escape_literal(&node.name);
        Some(match self.0 {
            Engine::PostgreSql => format!(
                "SELECT n_live_tup AS live_rows, n_dead_tup AS dead_rows, pg_size_pretty(pg_total_relation_size(relid)) AS total_size, pg_size_pretty(pg_relation_size(relid)) AS table_size, pg_size_pretty(pg_indexes_size(relid)) AS index_size, seq_scan, idx_scan, last_vacuum, last_autovacuum, last_analyze, last_autoanalyze FROM pg_catalog.pg_stat_all_tables WHERE schemaname = {} AND relname = {name}",
                d.escape_literal(schema.unwrap_or("public"))
            ),
            Engine::MySql => format!(
                "SELECT table_rows AS row_estimate, ROUND(data_length / 1024 / 1024, 2) AS data_mb, ROUND(index_length / 1024 / 1024, 2) AS index_mb, ROUND(data_free / 1024 / 1024, 2) AS free_mb, auto_increment, engine, table_collation, create_time, update_time, check_time FROM information_schema.tables WHERE table_schema = {} AND table_name = {name}",
                schema
                    .map(|v| d.escape_literal(v))
                    .unwrap_or_else(|| "DATABASE()".into())
            ),
            Engine::SqlServer => format!(
                "SELECT SUM(CASE WHEN p.index_id IN (0, 1) THEN p.row_count END) AS row_count, CAST(SUM(p.reserved_page_count) * 8.0 / 1024 AS decimal(18,2)) AS reserved_mb, CAST(SUM(p.used_page_count) * 8.0 / 1024 AS decimal(18,2)) AS used_mb, (SELECT MAX(STATS_DATE(s.object_id, s.stats_id)) FROM sys.stats s WHERE s.object_id = OBJECT_ID({obj})) AS stats_updated FROM sys.dm_db_partition_stats p WHERE p.object_id = OBJECT_ID({obj})",
                obj = gogosql_sql::unicode_literal(d, &object_text(d, node))
            ),
            Engine::Oracle => format!(
                "SELECT num_rows, blocks, avg_row_len, last_analyzed, tablespace_name FROM all_tables WHERE owner = {} AND table_name = {name}",
                schema
                    .map(|v| d.escape_literal(v))
                    .unwrap_or_else(|| "USER".into())
            ),
            Engine::DuckDb => format!(
                "SELECT estimated_size AS row_estimate, column_count, index_count, has_primary_key FROM duckdb_tables() WHERE schema_name = {} AND table_name = {name}",
                d.escape_literal(schema.unwrap_or("main"))
            ),
            Engine::Sqlite | Engine::Generic => {
                format!("SELECT COUNT(*) AS row_count FROM {}", q(d, node))
            }
        })
    }

    fn dependencies_query(&self, d: &dyn Dialect, node: &MetadataNode) -> Option<String> {
        let name = d.escape_literal(&node.name);
        let schema = node.schema_name.as_deref();
        Some(match self.0 {
            Engine::PostgreSql => {
                let reg = d.escape_literal(&format!(
                    "\"{}\".\"{}\"",
                    schema.unwrap_or("public").replace('"', "\"\""),
                    node.name.replace('"', "\"\"")
                ));
                format!(
                    "SELECT 'dependent' AS direction, v.oid::regclass::text AS object_name, CASE v.relkind WHEN 'm' THEN 'materialized view' ELSE 'view' END AS kind FROM pg_catalog.pg_depend d JOIN pg_catalog.pg_rewrite r ON r.oid = d.objid JOIN pg_catalog.pg_class v ON v.oid = r.ev_class WHERE d.refobjid = {reg}::regclass AND v.oid <> d.refobjid \
                     UNION SELECT 'dependent', conrelid::regclass::text, 'foreign key ' || conname FROM pg_catalog.pg_constraint WHERE contype = 'f' AND confrelid = {reg}::regclass \
                     UNION SELECT 'dependent', tgname, 'trigger' FROM pg_catalog.pg_trigger WHERE tgrelid = {reg}::regclass AND NOT tgisinternal \
                     UNION SELECT 'dependency', confrelid::regclass::text, 'foreign key ' || conname FROM pg_catalog.pg_constraint WHERE contype = 'f' AND conrelid = {reg}::regclass \
                     UNION SELECT 'dependency', d.refobjid::regclass::text, 'relation' FROM pg_catalog.pg_rewrite r JOIN pg_catalog.pg_depend d ON d.objid = r.oid WHERE r.ev_class = {reg}::regclass AND d.refobjid <> r.ev_class AND d.classid = 'pg_rewrite'::regclass AND d.refclassid = 'pg_class'::regclass \
                     ORDER BY 1, 2"
                )
            }
            Engine::MySql => {
                let s = schema
                    .map(|v| d.escape_literal(v))
                    .unwrap_or_else(|| "DATABASE()".into());
                format!(
                    "SELECT 'dependent' AS direction, CONCAT(table_schema, '.', table_name) AS object_name, CONCAT('foreign key ', constraint_name) AS kind FROM information_schema.key_column_usage WHERE referenced_table_schema = {s} AND referenced_table_name = {name} \
                     UNION SELECT 'dependency', CONCAT(referenced_table_schema, '.', referenced_table_name), CONCAT('foreign key ', constraint_name) FROM information_schema.key_column_usage WHERE table_schema = {s} AND table_name = {name} AND referenced_table_name IS NOT NULL \
                     UNION SELECT 'dependent', CONCAT(view_schema, '.', view_name), 'view' FROM information_schema.view_table_usage WHERE table_schema = {s} AND table_name = {name} \
                     UNION SELECT 'dependency', CONCAT(table_schema, '.', table_name), 'relation' FROM information_schema.view_table_usage WHERE view_schema = {s} AND view_name = {name} \
                     UNION SELECT 'dependent', CONCAT(trigger_schema, '.', trigger_name), 'trigger' FROM information_schema.triggers WHERE event_object_schema = {s} AND event_object_table = {name} \
                     ORDER BY 1, 2"
                )
            }
            Engine::SqlServer => {
                let obj = format!(
                    "OBJECT_ID({})",
                    gogosql_sql::unicode_literal(d, &object_text(d, node))
                );
                format!(
                    // Catalogue names (sysname, the server's collation) and literals or
                    // type_desc (the database's) differ in collation on many servers, which a
                    // UNION refuses: every text column is brought to the database's.
                    "SELECT 'dependent' AS direction, (OBJECT_SCHEMA_NAME(d.referencing_id) + '.' + OBJECT_NAME(d.referencing_id)) COLLATE DATABASE_DEFAULT AS object_name, o.type_desc COLLATE DATABASE_DEFAULT AS kind FROM sys.sql_expression_dependencies d JOIN sys.objects o ON o.object_id = d.referencing_id WHERE d.referenced_id = {obj} \
                     UNION SELECT 'dependency', (COALESCE(d.referenced_schema_name + '.', '') + d.referenced_entity_name) COLLATE DATABASE_DEFAULT, COALESCE(o.type_desc, 'reference') COLLATE DATABASE_DEFAULT FROM sys.sql_expression_dependencies d LEFT JOIN sys.objects o ON o.object_id = d.referenced_id WHERE d.referencing_id = {obj} \
                     UNION SELECT 'dependent', (OBJECT_SCHEMA_NAME(parent_object_id) + '.' + OBJECT_NAME(parent_object_id)) COLLATE DATABASE_DEFAULT, ('FOREIGN KEY ' + name) COLLATE DATABASE_DEFAULT FROM sys.foreign_keys WHERE referenced_object_id = {obj} \
                     UNION SELECT 'dependency', (OBJECT_SCHEMA_NAME(referenced_object_id) + '.' + OBJECT_NAME(referenced_object_id)) COLLATE DATABASE_DEFAULT, ('FOREIGN KEY ' + name) COLLATE DATABASE_DEFAULT FROM sys.foreign_keys WHERE parent_object_id = {obj} \
                     ORDER BY 1, 2"
                )
            }
            Engine::Oracle => {
                let s = schema
                    .map(|v| d.escape_literal(v))
                    .unwrap_or_else(|| "USER".into());
                format!(
                    "SELECT 'dependent' AS direction, owner || '.' || name AS object_name, type AS kind FROM all_dependencies WHERE referenced_owner = {s} AND referenced_name = {name} \
                     UNION SELECT 'dependency', referenced_owner || '.' || referenced_name, referenced_type FROM all_dependencies WHERE owner = {s} AND name = {name} \
                     UNION SELECT 'dependent', c.owner || '.' || c.table_name, 'FOREIGN KEY ' || c.constraint_name FROM all_constraints c JOIN all_constraints p ON p.owner = c.r_owner AND p.constraint_name = c.r_constraint_name WHERE c.constraint_type = 'R' AND p.owner = {s} AND p.table_name = {name} \
                     UNION SELECT 'dependency', p.owner || '.' || p.table_name, 'FOREIGN KEY ' || c.constraint_name FROM all_constraints c JOIN all_constraints p ON p.owner = c.r_owner AND p.constraint_name = c.r_constraint_name WHERE c.constraint_type = 'R' AND c.owner = {s} AND c.table_name = {name} \
                     ORDER BY 1, 2"
                )
            }
            Engine::Sqlite => format!(
                "SELECT 'dependency' AS direction, \"table\" AS object_name, 'foreign key' AS kind FROM pragma_foreign_key_list({name}) \
                 UNION SELECT 'dependent', m.name, 'foreign key' FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f WHERE m.type = 'table' AND f.\"table\" = {name} \
                 UNION SELECT 'dependent', name, type FROM sqlite_master WHERE type IN ('trigger', 'view') AND tbl_name <> name AND (tbl_name = {name} OR sql LIKE '%' || {name} || '%') AND name <> {name} \
                 ORDER BY 1, 2"
            ),
            // A DuckDB foreign key references a table of its own schema: both sides are read
            // in the node's schema, so a table of the same name elsewhere is not mixed in.
            Engine::DuckDb => format!(
                "SELECT 'dependency' AS direction, schema_name || '.' || referenced_table AS object_name, 'foreign key' AS kind FROM duckdb_constraints() WHERE constraint_type = 'FOREIGN KEY' AND schema_name = {s} AND table_name = {name} \
                 UNION SELECT 'dependent', schema_name || '.' || table_name, 'foreign key' FROM duckdb_constraints() WHERE constraint_type = 'FOREIGN KEY' AND schema_name = {s} AND referenced_table = {name} \
                 ORDER BY 1, 2",
                s = d.escape_literal(schema.unwrap_or("main"))
            ),
            Engine::Generic => return None,
        })
    }

    fn table_counts_query(&self, d: &dyn Dialect, schema: Option<&str>) -> Option<String> {
        Some(match self.0 {
            Engine::PostgreSql => format!(
                "SELECT relname AS table_name, n_live_tup AS row_count, pg_size_pretty(pg_total_relation_size(relid)) AS size FROM pg_catalog.pg_stat_user_tables WHERE schemaname = {}",
                d.escape_literal(schema.unwrap_or("public"))
            ),
            Engine::MySql => format!(
                "SELECT table_name, table_rows AS row_count, CONCAT(ROUND((data_length + index_length) / 1024, 0), ' KB') AS size FROM information_schema.tables WHERE table_schema = {}",
                schema
                    .map(|v| d.escape_literal(v))
                    .unwrap_or_else(|| "DATABASE()".into())
            ),
            Engine::SqlServer => format!(
                "SELECT t.name AS table_name, SUM(CASE WHEN p.index_id IN (0, 1) THEN p.row_count ELSE 0 END) AS row_count, CAST(CAST(SUM(p.reserved_page_count) * 8 AS bigint) AS varchar(20)) + ' KB' AS size FROM sys.dm_db_partition_stats p JOIN sys.tables t ON t.object_id = p.object_id WHERE SCHEMA_NAME(t.schema_id) = {} GROUP BY t.name",
                d.escape_literal(schema.unwrap_or("dbo"))
            ),
            Engine::Oracle => format!(
                // SIZE is a reserved word in Oracle (ORA-00923); the explorer reads the columns by position.
                "SELECT table_name, num_rows AS row_count, NULL AS table_size FROM all_tables WHERE owner = {}",
                schema
                    .map(|v| d.escape_literal(v))
                    .unwrap_or_else(|| "USER".into())
            ),
            Engine::DuckDb => format!(
                "SELECT table_name, estimated_size AS row_count, NULL AS size FROM duckdb_tables() WHERE schema_name = {}",
                d.escape_literal(schema.unwrap_or("main"))
            ),
            Engine::Sqlite | Engine::Generic => return None,
        })
    }

    fn privileges(&self) -> Vec<&'static str> {
        match self.0 {
            Engine::PostgreSql => vec![
                "SELECT",
                "INSERT",
                "UPDATE",
                "DELETE",
                "TRUNCATE",
                "REFERENCES",
                "TRIGGER",
                "USAGE",
                "EXECUTE",
                "CREATE",
                "CONNECT",
                "TEMPORARY",
                "ALL PRIVILEGES",
            ],
            Engine::MySql => vec![
                "SELECT",
                "INSERT",
                "UPDATE",
                "DELETE",
                "CREATE",
                "DROP",
                "ALTER",
                "INDEX",
                "REFERENCES",
                "CREATE VIEW",
                "SHOW VIEW",
                "TRIGGER",
                "EXECUTE",
                "CREATE ROUTINE",
                "ALTER ROUTINE",
                "EVENT",
                "LOCK TABLES",
                "CREATE TEMPORARY TABLES",
                "PROCESS",
                "RELOAD",
                "SHUTDOWN",
                "SUPER",
                "REPLICATION CLIENT",
                "GRANT OPTION",
                "ALL PRIVILEGES",
            ],
            Engine::SqlServer => vec![
                "SELECT",
                "INSERT",
                "UPDATE",
                "DELETE",
                "REFERENCES",
                "EXECUTE",
                "ALTER",
                "CONTROL",
                "VIEW DEFINITION",
                "TAKE OWNERSHIP",
                "CREATE TABLE",
                "CREATE VIEW",
                "CREATE PROCEDURE",
            ],
            Engine::Oracle => vec![
                "SELECT",
                "INSERT",
                "UPDATE",
                "DELETE",
                "REFERENCES",
                "ALTER",
                "INDEX",
                "EXECUTE",
                "DEBUG",
                "CREATE SESSION",
                "CREATE TABLE",
                "CREATE VIEW",
                "CREATE PROCEDURE",
                "CREATE SEQUENCE",
                "UNLIMITED TABLESPACE",
            ],
            Engine::Generic => vec!["SELECT", "INSERT", "UPDATE", "DELETE", "REFERENCES"],
            Engine::Sqlite | Engine::DuckDb => vec![],
        }
    }

    fn password_refusal(&self, password: &str) -> Option<&'static str> {
        (self.0 == Engine::Oracle && password.contains('"')).then_some("Admin_OraclePasswordQuote")
    }

    fn create_user(&self, d: &dyn Dialect, name: &str, password: &str) -> Option<String> {
        let n = account_identifier(d, name);
        let p = d.escape_literal(password);
        Some(match self.0 {
            Engine::PostgreSql => format!("CREATE ROLE {n} LOGIN PASSWORD {p}"),
            Engine::MySql => format!("CREATE USER {} IDENTIFIED BY {p}", mysql_account(d, name)),
            Engine::SqlServer => {
                format!("CREATE LOGIN {n} WITH PASSWORD = {p};\nCREATE USER {n} FOR LOGIN {n};")
            }
            Engine::Oracle => {
                // A password is never altered to fit: one Oracle cannot take is refused.
                if self.password_refusal(password).is_some() {
                    return None;
                }
                format!("CREATE USER {n} IDENTIFIED BY \"{password}\"")
            }
            _ => return None,
        })
    }

    fn drop_user(&self, d: &dyn Dialect, name: &str) -> Option<String> {
        let n = account_identifier(d, name);
        Some(match self.0 {
            Engine::PostgreSql => format!("DROP ROLE {n}"),
            Engine::MySql => format!("DROP USER {}", mysql_account(d, name)),
            Engine::SqlServer => format!("DROP USER IF EXISTS {n};\nDROP LOGIN {n};"),
            Engine::Oracle => format!("DROP USER {n} CASCADE"),
            _ => return None,
        })
    }

    fn create_role(&self, d: &dyn Dialect, name: &str) -> Option<String> {
        let n = account_identifier(d, name);
        match self.0 {
            Engine::PostgreSql => Some(format!("CREATE ROLE {n} NOLOGIN")),
            Engine::MySql => Some(format!("CREATE ROLE {}", d.escape_literal(name.trim()))),
            Engine::SqlServer | Engine::Oracle => Some(format!("CREATE ROLE {n}")),
            _ => None,
        }
    }

    fn change_password(&self, d: &dyn Dialect, name: &str, password: &str) -> Option<String> {
        let n = account_identifier(d, name);
        let p = d.escape_literal(password);
        Some(match self.0 {
            Engine::PostgreSql => format!("ALTER ROLE {n} PASSWORD {p}"),
            Engine::MySql => format!("ALTER USER {} IDENTIFIED BY {p}", mysql_account(d, name)),
            Engine::SqlServer => format!("ALTER LOGIN {n} WITH PASSWORD = {p}"),
            Engine::Oracle => {
                if self.password_refusal(password).is_some() {
                    return None;
                }
                format!("ALTER USER {n} IDENTIFIED BY \"{password}\"")
            }
            _ => return None,
        })
    }

    fn grant(
        &self,
        d: &dyn Dialect,
        privileges: &[String],
        object: Option<&str>,
        grantee: &str,
        with_grant_option: bool,
    ) -> Option<String> {
        if privileges.is_empty() || self.privileges().is_empty() {
            return None;
        }
        let who = self.grantee(d, grantee);
        let on = match (self.0, object) {
            (_, Some(o)) => format!(" ON {o}"),
            (Engine::MySql, None) => " ON *.*".to_string(),
            _ => String::new(),
        };
        Some(format!(
            "GRANT {}{on} TO {who}{}",
            privileges.join(", "),
            if with_grant_option {
                " WITH GRANT OPTION"
            } else {
                ""
            }
        ))
    }

    fn revoke(
        &self,
        d: &dyn Dialect,
        privileges: &[String],
        object: Option<&str>,
        grantee: &str,
    ) -> Option<String> {
        if privileges.is_empty() || self.privileges().is_empty() {
            return None;
        }
        let who = self.grantee(d, grantee);
        let on = match (self.0, object) {
            (_, Some(o)) => format!(" ON {o}"),
            (Engine::MySql, None) => " ON *.*".to_string(),
            _ => String::new(),
        };
        Some(format!("REVOKE {}{on} FROM {who}", privileges.join(", ")))
    }

    fn grant_role(&self, d: &dyn Dialect, role: &str, grantee: &str) -> Option<String> {
        let who = self.grantee(d, grantee);
        match self.0 {
            Engine::PostgreSql | Engine::Oracle => {
                Some(format!("GRANT {} TO {who}", account_identifier(d, role)))
            }
            // MariaDB roles have no host: the bare name.
            Engine::MySql if is_mariadb(d) => Some(format!(
                "GRANT {} TO {who}",
                d.escape_literal(role.trim().trim_matches('\''))
            )),
            // A MySQL role is an account (`role@host`, any host by default).
            Engine::MySql => Some(format!("GRANT {} TO {who}", mysql_account(d, role))),
            Engine::SqlServer => Some(format!(
                "ALTER ROLE {} ADD MEMBER {who}",
                account_identifier(d, role)
            )),
            _ => None,
        }
    }

    fn can_read_role_memberships(&self) -> bool {
        matches!(
            self.0,
            Engine::PostgreSql | Engine::MySql | Engine::SqlServer | Engine::Oracle
        )
    }

    fn read_role_memberships(
        &self,
        c: &mut dyn crate::driver::DriverConnection,
        d: &dyn Dialect,
        account: &str,
    ) -> GgsResult<Vec<String>> {
        let Some(query) = role_memberships_query(self.0, d, account) else {
            return Err(crate::errors::role_memberships_unreadable(
                account,
                "no account or roles on this engine",
            ));
        };
        let first = match c.query_strings(&query.primary, &[]) {
            Ok(roles) => return Ok(query.written(d, roles)),
            Err(e) if e.is_cancelled() => return Err(e),
            Err(e) => e,
        };
        // The wide view is not visible to this user: the own-roles view answers only for the
        // connected account itself, so it is used just when that is the account asked for.
        let unreadable = |e: gogosql_abstractions::GgsError| {
            if e.is_cancelled() {
                e
            } else {
                crate::errors::role_memberships_unreadable(account, e)
            }
        };
        if let Some(own) = &query.own_fallback {
            let current = c.query_strings(own.current_user, &[]).map_err(unreadable)?;
            if current.first().is_some_and(|u| u == &query.stored) {
                return c
                    .query_strings(&own.query, &[])
                    .map(|roles| query.written(d, roles))
                    .map_err(unreadable);
            }
        }
        Err(unreadable(first))
    }

    fn backup(&self, desc: &ConnectionDescriptor, o: &BackupOptions) -> Option<BackupPlan> {
        let path = o.path.display().to_string();
        match self.0 {
            Engine::PostgreSql => {
                let db = if o.database.is_empty() {
                    param(desc, "Database")
                } else {
                    o.database.clone()
                };
                let cmd = pg_base("pg_dump", desc)
                    .arg("--verbose")
                    .arg(if o.compressed {
                        "--format=custom"
                    } else {
                        "--format=plain"
                    })
                    .arg_if(o.schema_only, "--schema-only")
                    .arg_if(o.data_only, "--data-only")
                    .arg_if(o.clean && !o.compressed, "--clean")
                    .arg(format!("--file={path}"))
                    .arg(pg_dbname(&db));
                Some(BackupPlan::Command(cmd))
            }
            Engine::MySql => {
                let db = if o.database.is_empty() {
                    param(desc, "Database")
                } else {
                    o.database.clone()
                };
                let cmd = mysql_base("mysqldump", desc)
                    .arg("--single-transaction")
                    .arg("--routines")
                    .arg("--events")
                    .arg("--triggers")
                    .arg_if(o.schema_only, "--no-data")
                    .arg_if(o.data_only, "--no-create-info")
                    .arg_if(o.clean, "--add-drop-table")
                    .arg(format!("--result-file={path}"))
                    .arg("--databases")
                    // Every option ends here: a name starting with `-` is still a name.
                    .arg("--")
                    .arg(db);
                Some(BackupPlan::Command(cmd))
            }
            Engine::SqlServer => {
                let db = if o.database.is_empty() {
                    param(desc, "Database")
                } else {
                    o.database.clone()
                };
                Some(BackupPlan::Sql(format!(
                    "BACKUP DATABASE [{}] TO DISK = N{} WITH INIT, STATS = 10{}",
                    db.replace(']', "]]"),
                    standard_literal(&path),
                    if o.compressed { ", COMPRESSION" } else { "" }
                )))
            }
            Engine::Sqlite => Some(BackupPlan::Sql(format!(
                "VACUUM INTO {}",
                standard_literal(&path)
            ))),
            Engine::DuckDb => Some(BackupPlan::Sql(format!(
                "EXPORT DATABASE {} (FORMAT {})",
                standard_literal(&path),
                if o.compressed { "PARQUET" } else { "CSV" }
            ))),
            // Data Pump writes to a server-side directory object, not a client path.
            Engine::Oracle | Engine::Generic => None,
        }
    }

    fn restore(&self, desc: &ConnectionDescriptor, o: &BackupOptions) -> Option<BackupPlan> {
        let path = o.path.display().to_string();
        match self.0 {
            Engine::PostgreSql => {
                let db = if o.database.is_empty() {
                    param(desc, "Database")
                } else {
                    o.database.clone()
                };
                let plain = !o.compressed;
                if plain {
                    let cmd = pg_base("psql", desc)
                        .arg("--echo-errors")
                        .arg(pg_dbname(&db))
                        .arg(format!("--file={path}"));
                    return Some(BackupPlan::Command(cmd));
                }
                let cmd = pg_base("pg_restore", desc)
                    .arg("--verbose")
                    .arg_if(o.clean, "--clean")
                    .arg_if(o.clean, "--if-exists")
                    .arg_if(o.schema_only, "--schema-only")
                    .arg_if(o.data_only, "--data-only")
                    .arg(pg_dbname(&db))
                    .arg("--")
                    .arg(path);
                Some(BackupPlan::Command(cmd))
            }
            Engine::MySql => {
                let db = if o.database.is_empty() {
                    param(desc, "Database")
                } else {
                    o.database.clone()
                };
                let mut cmd = mysql_base("mysql", desc).arg(format!("--database={db}"));
                cmd.stdin_file = Some(o.path.clone());
                Some(BackupPlan::Command(cmd))
            }
            Engine::SqlServer => {
                let db = if o.database.is_empty() {
                    param(desc, "Database")
                } else {
                    o.database.clone()
                };
                Some(BackupPlan::Sql(format!(
                    "RESTORE DATABASE [{}] FROM DISK = N{} WITH {}STATS = 10",
                    db.replace(']', "]]"),
                    standard_literal(&path),
                    if o.clean { "REPLACE, " } else { "" }
                )))
            }
            Engine::DuckDb => Some(BackupPlan::Sql(format!(
                "IMPORT DATABASE {}",
                standard_literal(&path)
            ))),
            Engine::Sqlite => {
                // The restore overwrites the open file: done by the sqlite3 shell, which the
                // dialog runs only after the user has closed the connection.
                let file = param(desc, "DataSource");
                Some(BackupPlan::Command(
                    NativeCommand::new("sqlite3")
                        .arg(file)
                        .arg(format!(".restore {}", sqlite_shell_argument(&path))),
                ))
            }
            Engine::Oracle | Engine::Generic => None,
        }
    }

    fn backup_extension(&self, compressed: bool) -> &'static str {
        match (self.0, compressed) {
            (Engine::PostgreSql, true) => "dump",
            (Engine::SqlServer, _) => "bak",
            (Engine::Sqlite, _) => "db",
            (Engine::DuckDb, _) => "",
            _ => "sql",
        }
    }

    fn terminal(&self, desc: &ConnectionDescriptor) -> Option<NativeCommand> {
        match self.0 {
            Engine::PostgreSql => {
                let db = param(desc, "Database");
                Some(pg_base("psql", desc).arg_if(!db.is_empty(), pg_dbname(&db)))
            }
            Engine::MySql => {
                let db = param(desc, "Database");
                Some(mysql_base("mysql", desc).arg_if(!db.is_empty(), format!("--database={db}")))
            }
            Engine::SqlServer => {
                let host = desc.parameter("Host", "localhost");
                let port = param(desc, "Port");
                let server = if port.is_empty() {
                    host
                } else {
                    format!("{host},{port}")
                };
                let user = param(desc, "Username");
                let db = param(desc, "Database");
                let mut cmd = NativeCommand::new("sqlcmd").arg("-S").arg(server);
                if !db.is_empty() {
                    cmd = cmd.arg("-d").arg(db);
                }
                if user.is_empty() {
                    cmd = cmd.arg("-E");
                } else {
                    cmd = cmd
                        .arg("-U")
                        .arg(user)
                        .env_secret("SQLCMDPASSWORD", &param(desc, "Password"));
                }
                Some(cmd)
            }
            Engine::Oracle => {
                let user = param(desc, "Username");
                let tns = param(desc, "TnsAlias");
                let target = if !tns.is_empty() {
                    tns
                } else {
                    format!(
                        "//{}:{}/{}",
                        desc.parameter("Host", "localhost"),
                        desc.parameter("Port", "1521"),
                        param(desc, "ServiceName")
                    )
                };
                // Oracle's client asks for the password itself: no environment variable carries it.
                Some(NativeCommand::new("sqlplus").arg(format!("{user}@{target}")))
            }
            Engine::Sqlite => Some(NativeCommand::new("sqlite3").arg(param(desc, "DataSource"))),
            Engine::DuckDb => Some(NativeCommand::new("duckdb").arg(param(desc, "DataSource"))),
            Engine::Generic => None,
        }
    }

    fn identity_insert(&self, d: &dyn Dialect, table: &str) -> Option<IdentityInsert> {
        // SQL Server refuses an explicit value for an IDENTITY column unless the session asks
        // for it, one table at a time.
        (self.0 == Engine::SqlServer).then(|| IdentityInsert {
            probe: format!(
                "SELECT name FROM sys.identity_columns WHERE object_id = OBJECT_ID({})",
                gogosql_sql::unicode_literal(d, table)
            ),
            on: format!("SET IDENTITY_INSERT {table} ON"),
            off: format!("SET IDENTITY_INSERT {table} OFF"),
        })
    }
}

/// One row written as an upsert: inserted, or updated where a row with the same key exists.
///
/// **Builder** (GoF): the one place that writes `INSERT … ON CONFLICT`, `ON DUPLICATE KEY UPDATE`
/// and `MERGE` for every engine; data scripts, database copies and file imports all go through
/// it.
#[derive(Debug, Clone, Copy)]
pub struct Upsert<'a> {
    /// The table, already quoted and qualified.
    pub table: &'a str,
    /// The columns written, bare names.
    pub columns: &'a [String],
    /// The key columns (bare names, all among `columns`) a row is matched on.
    pub keys: &'a [String],
    /// One formatted value or parameter reference per column.
    pub values: &'a [String],
    /// The clause that lets the INSERT write an identity the engine always generates
    /// (PostgreSQL's `OVERRIDING SYSTEM VALUE`), placed before `VALUES`.
    pub overriding: Option<&'a str>,
}

impl Upsert<'_> {
    /// The statement on `engine`; `None` without keys, or when a key is not among the columns or
    /// the values do not match the columns.
    pub fn statement(&self, engine: Engine, d: &dyn Dialect) -> Option<String> {
        let Upsert {
            table,
            columns,
            keys,
            values,
            overriding,
        } = *self;
        if keys.is_empty()
            || columns.len() != values.len()
            || !keys
                .iter()
                .all(|k| columns.iter().any(|c| c.eq_ignore_ascii_case(k)))
        {
            return None;
        }
        let is_key = |c: &String| keys.iter().any(|k| k.eq_ignore_ascii_case(c));
        let q: Vec<String> = columns.iter().map(|c| d.quote_identifier(c)).collect();
        let non_key: Vec<&String> = columns
            .iter()
            .zip(&q)
            .filter(|(c, _)| !is_key(c))
            .map(|(_, q)| q)
            .collect();
        let key_q: Vec<String> = keys.iter().map(|k| d.quote_identifier(k)).collect();
        let col_list = q.join(", ");
        let val_list = values.join(", ");
        let overriding = overriding.map(|o| format!(" {o}")).unwrap_or_default();
        Some(match engine {
            Engine::PostgreSql | Engine::Sqlite | Engine::DuckDb => {
                let action = if non_key.is_empty() {
                    "DO NOTHING".to_string()
                } else {
                    format!(
                        "DO UPDATE SET {}",
                        non_key
                            .iter()
                            .map(|c| format!("{c} = EXCLUDED.{c}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                format!(
                    "INSERT INTO {table} ({col_list}){overriding} VALUES ({val_list}) ON CONFLICT ({}) {action}",
                    key_q.join(", ")
                )
            }
            Engine::MySql => {
                let set = if non_key.is_empty() {
                    format!("{0} = {0}", key_q[0])
                } else {
                    non_key
                        .iter()
                        .map(|c| format!("{c} = VALUES({c})"))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                format!(
                    "INSERT INTO {table} ({col_list}) VALUES ({val_list}) ON DUPLICATE KEY UPDATE {set}"
                )
            }
            Engine::SqlServer | Engine::Oracle | Engine::Generic => {
                let oracle = engine == Engine::Oracle;
                let source = if oracle {
                    format!(
                        "SELECT {} FROM dual",
                        values
                            .iter()
                            .zip(&q)
                            .map(|(v, c)| format!("{v} AS {c}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                } else {
                    format!("VALUES ({val_list})")
                };
                let alias = if oracle {
                    "s".to_string()
                } else {
                    format!("s ({col_list})")
                };
                let on = key_q
                    .iter()
                    .map(|k| format!("t.{k} = s.{k}"))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                let update = if non_key.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\nWHEN MATCHED THEN UPDATE SET {}",
                        non_key
                            .iter()
                            .map(|c| format!("t.{c} = s.{c}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                let as_kw = if oracle { "" } else { "AS " };
                let end = if engine == Engine::SqlServer { ";" } else { "" };
                format!(
                    "MERGE INTO {table} {as_kw}t\nUSING ({source}) {as_kw}{alias}\nON ({on}){update}\nWHEN NOT MATCHED THEN INSERT ({col_list}) VALUES ({}){end}",
                    q.iter()
                        .map(|c| format!("s.{c}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        })
    }
}

impl EngineAdmin {
    fn grantee(&self, d: &dyn Dialect, grantee: &str) -> String {
        match self.0 {
            Engine::MySql => mysql_account(d, grantee),
            _ => account_identifier(d, grantee),
        }
    }
}

/// An account or role name as the user wrote it in the users dialog, quoted for a statement:
/// the one rule of every account statement and of the role read. An unquoted name is folded
/// as the engine folds identifiers ([`gogosql_sql::identifiers::IdentifierRules::stored`]), a
/// quoted one is kept exactly; a name picked from the catalogue is written through
/// [`written_account`], so it is never folded into another account.
fn account_identifier(d: &dyn Dialect, written: &str) -> String {
    d.quote_identifier(&d.identifier_rules().stored(written))
}

/// How to write the stored account or role name `stored` so the users dialog reaches exactly
/// it: as it is where folding keeps it, quoted where folding would change it (`Bob` on
/// PostgreSQL, `scott` on Oracle). MySQL accounts (`user@host`) are never folded.
pub fn written_account(d: &dyn Dialect, stored: &str) -> String {
    if d.identifier_rules().stored(stored) == stored {
        stored.to_string()
    } else {
        d.quote_identifier(stored)
    }
}

/// A string literal for `engine` where the connection's dialect is not at hand. MySQL's text is
/// written so it reads the same with or without `NO_BACKSLASH_ESCAPES`: text holding a backslash
/// becomes a hex string. Every other engine takes the standard literal.
fn engine_literal(engine: Engine, value: &str) -> String {
    if engine == Engine::MySql {
        mysql_text_literal(value)
    } else {
        standard_literal(value)
    }
}

/// Whether the dialect is a MariaDB session's (MySQL provider, MariaDB server).
fn is_mariadb(d: &dyn Dialect) -> bool {
    d.server_flavour() == Some(gogosql_sql::MARIADB_FLAVOUR)
}

/// The statements reading an account's role memberships: the catalogue-wide one, and where the
/// engine has a narrower view of the connected user's own roles, that one as a fallback.
#[derive(Debug)]
struct RoleMembershipsQuery {
    /// The account as the engine stores it.
    stored: String,
    primary: String,
    own_fallback: Option<OwnRolesQuery>,
}

impl RoleMembershipsQuery {
    /// The roles read, spelled as [`ObjectAdmin::grant_role`] takes them: catalogue names are
    /// exact, so one folding would change is quoted ([`written_account`]). MySQL's
    /// `role@host` and MariaDB's bare role are never folded.
    fn written(&self, d: &dyn Dialect, roles: Vec<String>) -> Vec<String> {
        roles.iter().map(|role| written_account(d, role)).collect()
    }
}

#[derive(Debug)]
struct OwnRolesQuery {
    /// Reads the connected user's stored name.
    current_user: &'static str,
    query: String,
}

/// **Template Method** (GoF): one shape per engine for "the roles of an account", the account
/// folded through the dialect's identifier rules first.
fn role_memberships_query(
    engine: Engine,
    d: &dyn Dialect,
    account: &str,
) -> Option<RoleMembershipsQuery> {
    let account = account.trim();
    if account.is_empty() {
        return None;
    }
    let lit = standard_literal;
    let folded = |a: &str| d.identifier_rules().stored(a);
    let (stored, primary, own_fallback) = match engine {
        Engine::PostgreSql => {
            let stored = folded(account);
            let q = format!(
                "SELECT r.rolname FROM pg_catalog.pg_auth_members m JOIN pg_catalog.pg_roles r ON r.oid = m.roleid JOIN pg_catalog.pg_roles u ON u.oid = m.member WHERE u.rolname = {} ORDER BY 1",
                lit(&stored)
            );
            (stored, q, None)
        }
        Engine::MySql => {
            let account = account.trim_matches('\'');
            let (user, host) = account.rsplit_once('@').unwrap_or((account, "%"));
            let (user, host) = (user.trim_matches('\''), host.trim_matches('\''));
            let q = if is_mariadb(d) {
                // MariaDB keeps memberships in `roles_mapping`; its roles have no host.
                format!(
                    "SELECT Role FROM mysql.roles_mapping WHERE User = {} AND Host = {} ORDER BY 1",
                    mysql_text_literal(user),
                    mysql_text_literal(host)
                )
            } else {
                format!(
                    "SELECT CONCAT(FROM_USER, '@', FROM_HOST) FROM mysql.role_edges WHERE TO_USER = {} AND TO_HOST = {} ORDER BY 1",
                    mysql_text_literal(user),
                    mysql_text_literal(host)
                )
            };
            (user.to_string(), q, None)
        }
        Engine::SqlServer => {
            let stored = folded(account);
            let q = format!(
                "SELECT r.name FROM sys.database_role_members m JOIN sys.database_principals r ON r.principal_id = m.role_principal_id JOIN sys.database_principals u ON u.principal_id = m.member_principal_id WHERE u.name = N{} ORDER BY 1",
                lit(&stored)
            );
            (stored, q, None)
        }
        Engine::Oracle => {
            let stored = folded(account);
            let q = format!(
                "SELECT granted_role FROM dba_role_privs WHERE grantee = {} ORDER BY 1",
                lit(&stored)
            );
            let own = OwnRolesQuery {
                current_user: "SELECT USER FROM dual",
                query: format!(
                    "SELECT granted_role FROM user_role_privs WHERE username = {} ORDER BY 1",
                    lit(&stored)
                ),
            };
            (stored, q, Some(own))
        }
        _ => return None,
    };
    Some(RoleMembershipsQuery {
        stored,
        primary,
        own_fallback,
    })
}

/// A MySQL text literal that reads the same with or without `NO_BACKSLASH_ESCAPES`: text
/// holding a backslash becomes a hex string, any other the standard quoted literal.
pub(crate) fn mysql_text_literal(value: &str) -> String {
    if value.contains('\\') {
        let hex: String = value.bytes().map(|b| format!("{b:02X}")).collect();
        format!("_utf8mb4 X'{hex}'")
    } else {
        standard_literal(value)
    }
}

/// `'user'@'host'`, from `user@host` or `user` (any host).
fn mysql_account(d: &dyn Dialect, name: &str) -> String {
    let name = name.trim().trim_matches('\'');
    match name.rsplit_once('@') {
        Some((u, h)) => format!(
            "{}@{}",
            d.escape_literal(u.trim_matches('\'')),
            d.escape_literal(h.trim_matches('\''))
        ),
        None => format!("{}@'%'", d.escape_literal(name)),
    }
}

fn pg_base(program: &str, d: &ConnectionDescriptor) -> NativeCommand {
    let mut cmd = NativeCommand::new(program)
        .arg(format!("--host={}", d.parameter("Host", "localhost")))
        .arg(format!("--port={}", d.parameter("Port", "5432")));
    let user = param(d, "Username");
    if !user.is_empty() {
        cmd = cmd.arg(format!("--username={user}"));
    }
    cmd.env_secret("PGPASSWORD", &param(d, "Password"))
}

/// `value` trimmed, when it is a bare SQL word (letters, digits, `_`): an engine or collation
/// name written into a statement without quoting.
fn sql_word(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then_some(value)
}

/// `--dbname=` for the PostgreSQL tools, as a connection string holding only the database
/// name: the tools read a `--dbname` value with `=` (or a URI) as a whole connection string,
/// which would override the host and user given before; quoted, the name is only a name.
fn pg_dbname(db: &str) -> String {
    format!(
        "--dbname=dbname='{}'",
        db.replace('\\', "\\\\").replace('\'', "\\'")
    )
}

/// One argument of a sqlite3 shell dot-command. Single quotes take the text as it is but cannot
/// hold a `'`; double quotes read C escapes, so backslashes and `"` are escaped there.
fn sqlite_shell_argument(text: &str) -> String {
    if text.contains('\'') {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("'{text}'")
    }
}

fn mysql_base(program: &str, d: &ConnectionDescriptor) -> NativeCommand {
    let mut cmd = NativeCommand::new(program)
        .arg(format!("--host={}", d.parameter("Host", "localhost")))
        .arg(format!("--port={}", d.parameter("Port", "3306")));
    let user = param(d, "Username");
    if !user.is_empty() {
        cmd = cmd.arg(format!("--user={user}"));
    }
    cmd.env_secret("MYSQL_PWD", &param(d, "Password"))
}

// ---- data scripts (Script as… from the explorer) ---------------------------------------------

/// The statement templates "Script as" offers for a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataScript {
    SelectColumns,
    Insert,
    Update,
    Delete,
    Merge,
}

impl DataScript {
    pub const ALL: [DataScript; 5] = [
        Self::SelectColumns,
        Self::Insert,
        Self::Update,
        Self::Delete,
        Self::Merge,
    ];

    pub fn label_key(self) -> &'static str {
        match self {
            Self::SelectColumns => "Admin_Script_Select",
            Self::Insert => "Admin_Script_Insert",
            Self::Update => "Admin_Script_Update",
            Self::Delete => "Admin_Script_Delete",
            Self::Merge => "Admin_Script_Merge",
        }
    }
}

/// Writes a statement template for a table, with placeholders the user fills in.
pub fn data_script(
    admin: &dyn ObjectAdmin,
    dialect: &dyn Dialect,
    table: &TableDefinition,
    kind: DataScript,
) -> Option<String> {
    let t = dialect.qualified_name(table.schema_name.as_deref(), &table.name);
    let cols: Vec<String> = table
        .columns
        .iter()
        .map(|c| dialect.quote_identifier(&c.name))
        .collect();
    let placeholders: Vec<String> = table
        .columns
        .iter()
        .map(|c| format!("<{}, {}>", c.name, c.type_name))
        .collect();
    let mut key: Vec<String> = table
        .primary_key_columns()
        .iter()
        .map(|c| c.name.clone())
        .collect();
    if key.is_empty() {
        key = table
            .columns
            .first()
            .map(|c| vec![c.name.clone()])
            .unwrap_or_default();
    }
    let where_clause = key
        .iter()
        .map(|k| format!("{} = <{k}>", dialect.quote_identifier(k)))
        .collect::<Vec<_>>()
        .join("\n  AND ");
    Some(match kind {
        DataScript::SelectColumns => format!("SELECT {}\nFROM {t}", cols.join(",\n       ")),
        DataScript::Insert => {
            let writable: Vec<usize> = table
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| c.computed_expression.is_none() && c.identity.is_none())
                .map(|(i, _)| i)
                .collect();
            format!(
                "INSERT INTO {t} ({})\nVALUES ({})",
                writable
                    .iter()
                    .map(|i| cols[*i].clone())
                    .collect::<Vec<_>>()
                    .join(", "),
                writable
                    .iter()
                    .map(|i| placeholders[*i].clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        DataScript::Update => {
            let set = table
                .columns
                .iter()
                .zip(cols.iter().zip(&placeholders))
                .filter(|(c, _)| !key.contains(&c.name) && c.computed_expression.is_none())
                .map(|(_, (q, p))| format!("{q} = {p}"))
                .collect::<Vec<_>>()
                .join(",\n       ");
            format!("UPDATE {t}\n   SET {set}\n WHERE {where_clause}")
        }
        DataScript::Delete => format!("DELETE FROM {t}\nWHERE {where_clause}"),
        DataScript::Merge => {
            // A computed column takes no value; the key is the primary key.
            let written: Vec<usize> = (0..table.columns.len())
                .filter(|i| table.columns[*i].computed_expression.is_none())
                .collect();
            let columns: Vec<String> = written
                .iter()
                .map(|i| table.columns[*i].name.clone())
                .collect();
            let values: Vec<String> = written.iter().map(|i| placeholders[*i].clone()).collect();
            let keys: Vec<String> = table
                .primary_key_columns()
                .iter()
                .map(|c| c.name.clone())
                .collect();
            return admin.upsert(
                dialect,
                &Upsert {
                    table: &t,
                    columns: &columns,
                    keys: &keys,
                    values: &values,
                    overriding: None,
                },
            );
        }
    })
}

/// A DDL script with each object's DROP first, commented out, ready to re-create.
pub fn ddl_with_commented_drop(drop: Option<&str>, create: &str) -> String {
    match drop {
        Some(d) => format!(
            "{};\n\n{create}",
            commented_out(d.trim_end().trim_end_matches(';'))
        ),
        None => create.to_string(),
    }
}

/// `sql` commented out line by line: every line, also after a line break inside a quoted name
/// (a carriage return alone ends a `--` comment on some engines too), starts with `-- `, so
/// nothing of it runs; empty lines stay empty. The one rule every "commented out, uncomment to use" script follows.
pub fn commented_out(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 16);
    // The marker goes before the first character of each line; empty lines stay empty.
    let mut line_start = true;
    for c in sql.chars() {
        let breaks = matches!(c, '\n' | '\r');
        if line_start && !breaks {
            out.push_str("-- ");
        }
        out.push(c);
        line_start = breaks;
    }
    out
}

/// `name` safe as part of a file name on every system: path separators, the characters Windows
/// reserves and control characters become `_`, and leading dots go (no `..`, no hidden file).
fn file_name_part(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim_start_matches('.')
        .trim()
        .to_string()
}

/// Where a backup goes by default: the database name and a timestamp in `folder`.
pub fn default_backup_path(folder: &Path, database: &str, extension: &str) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let base = file_name_part(database);
    let base = if base.is_empty() { "backup" } else { &base };
    if extension.is_empty() {
        folder.join(format!("{base}-{stamp}"))
    } else {
        folder.join(format!("{base}-{stamp}.{extension}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDialect;

    /// The test dialect with an engine's identifier rules and server flavour.
    struct Flavoured(
        gogosql_sql::identifiers::IdentifierRules,
        Option<&'static str>,
    );

    impl Dialect for Flavoured {
        fn provider_id(&self) -> ProviderId {
            TestDialect.provider_id()
        }
        fn splitter_options(&self) -> &gogosql_abstractions::SplitterOptions {
            TestDialect.splitter_options()
        }
        fn keywords(&self) -> &[&'static str] {
            TestDialect.keywords()
        }
        fn ddl(&self) -> &dyn gogosql_sql::DdlGenerator {
            TestDialect.ddl()
        }
        fn server_flavour(&self) -> Option<&'static str> {
            self.1
        }
        fn identifier_rules(&self) -> gogosql_sql::identifiers::IdentifierRules {
            self.0
        }
    }

    fn primary(engine: Engine, d: &dyn Dialect, account: &str) -> String {
        role_memberships_query(engine, d, account)
            .expect("roles query")
            .primary
    }

    #[test]
    fn role_memberships_are_read_per_engine_folded_and_quoted() {
        use gogosql_sql::identifiers::IdentifierRules as R;
        let pg = Flavoured(R::FOLD_LOWER, None);
        let q = primary(Engine::PostgreSql, &pg, "o'neil");
        assert!(q.contains("u.rolname = 'o''neil'"), "{q}");
        // Unquoted names fold as the engine stores them; quoted ones keep their case.
        assert!(primary(Engine::PostgreSql, &pg, "Bob").contains("= 'bob'"));
        assert!(primary(Engine::PostgreSql, &pg, "\"Bob\"").contains("= 'Bob'"));
        let ora = Flavoured(R::FOLD_UPPER, None);
        let q = role_memberships_query(Engine::Oracle, &ora, "scott").unwrap();
        assert!(
            q.primary.contains("dba_role_privs WHERE grantee = 'SCOTT'"),
            "{q:?}"
        );
        let own = q.own_fallback.expect("own-roles fallback");
        assert!(
            own.query
                .contains("user_role_privs WHERE username = 'SCOTT'")
        );
        let my = Flavoured(R::EXACT, None);
        let q = primary(Engine::MySql, &my, "bob@localhost");
        assert!(
            q.contains("role_edges WHERE TO_USER = 'bob' AND TO_HOST = 'localhost'"),
            "{q}"
        );
        assert!(primary(Engine::MySql, &my, "bob").contains("TO_HOST = '%'"));
        let maria = Flavoured(R::EXACT, Some(gogosql_sql::MARIADB_FLAVOUR));
        let q = primary(Engine::MySql, &maria, "bob");
        assert!(
            q.contains("mysql.roles_mapping WHERE User = 'bob' AND Host = '%'"),
            "{q}"
        );
        assert!(role_memberships_query(Engine::SqlServer, &my, "x").is_some());
        assert!(role_memberships_query(Engine::Generic, &my, "x").is_none());
        assert!(role_memberships_query(Engine::PostgreSql, &pg, "  ").is_none());
        assert!(!EngineAdmin(Engine::Sqlite).can_read_role_memberships());
        assert!(EngineAdmin(Engine::Oracle).can_read_role_memberships());
    }

    #[test]
    fn one_account_name_rule_for_typed_and_picked_names() {
        use gogosql_sql::identifiers::IdentifierRules as R;
        let pg = Flavoured(R::FOLD_LOWER, None);
        let admin = EngineAdmin(Engine::PostgreSql);
        // Typed unquoted folds, typed quoted is exact: in every statement alike.
        assert_eq!(
            admin.drop_user(&pg, "Bob").as_deref(),
            Some("DROP ROLE \"bob\"")
        );
        assert_eq!(
            admin.drop_user(&pg, "\"Bob\"").as_deref(),
            Some("DROP ROLE \"Bob\"")
        );
        assert_eq!(
            admin.grant_role(&pg, "Readers", "\"Bob\"").as_deref(),
            Some("GRANT \"readers\" TO \"Bob\"")
        );
        // A catalogue name is written so it reaches exactly that account.
        assert_eq!(written_account(&pg, "Bob"), "\"Bob\"");
        assert_eq!(written_account(&pg, "bob"), "bob");
        let picked = written_account(&pg, "Bob");
        assert!(primary(Engine::PostgreSql, &pg, &picked).contains("u.rolname = 'Bob'"));
        let ora = Flavoured(R::FOLD_UPPER, None);
        assert_eq!(written_account(&ora, "scott"), "\"scott\"");
        assert_eq!(written_account(&ora, "SCOTT"), "SCOTT");
        // MySQL accounts are never folded or quoted.
        let my = Flavoured(R::EXACT, None);
        assert_eq!(written_account(&my, "Bob@%"), "Bob@%");
    }

    #[test]
    fn a_role_is_granted_as_each_server_spells_it() {
        let admin = EngineAdmin(Engine::MySql);
        // A MySQL role read back as `role@host` is granted as that account.
        assert_eq!(
            admin.grant_role(&TestDialect, "reader@%", "bob").as_deref(),
            Some("GRANT 'reader'@'%' TO 'bob'@'%'")
        );
        // MariaDB roles have no host.
        let maria = Flavoured(
            gogosql_sql::identifiers::IdentifierRules::EXACT,
            Some(gogosql_sql::MARIADB_FLAVOUR),
        );
        assert_eq!(
            admin.grant_role(&maria, "reader", "bob").as_deref(),
            Some("GRANT 'reader' TO 'bob'@'%'")
        );
    }

    fn oracle_server(current_user: &'static str) -> std::sync::Arc<crate::testing::FakeServer> {
        use gogosql_abstractions::{GgsError, Value};
        let server = crate::testing::FakeServer::new();
        server.respond(move |sql, _| {
            let row = |v: &str| {
                Ok((
                    vec![crate::testing::people_rows(
                        vec![vec![Value::Text(v.into())]],
                        false,
                    )],
                    vec![],
                ))
            };
            if sql.contains("dba_role_privs") {
                Err(GgsError::database(
                    "ORA-00942: table or view does not exist",
                ))
            } else if sql.contains("FROM dual") {
                row(current_user)
            } else {
                row("CONNECT")
            }
        });
        server
    }

    #[test]
    fn oracle_falls_back_to_the_own_roles_view_only_for_the_connected_user() {
        let ora = Flavoured(gogosql_sql::identifiers::IdentifierRules::FOLD_UPPER, None);
        let admin = EngineAdmin(Engine::Oracle);
        let server = oracle_server("SCOTT");
        let mut c = crate::testing::FakeConnection {
            server: server.clone(),
        };
        let roles = admin.read_role_memberships(&mut c, &ora, "scott").unwrap();
        assert_eq!(roles, ["CONNECT"]);
        assert!(server.log().iter().any(|s| s.contains("user_role_privs")));
        // Another account: no view shows its roles, and the error says so.
        let e = admin
            .read_role_memberships(&mut c, &ora, "hr")
            .expect_err("unreadable");
        let gogosql_abstractions::GgsError::Detailed(detail) = e else {
            panic!("{e}");
        };
        assert_eq!(detail.code.as_deref(), Some("GGS-ADM-0201"));
    }

    #[test]
    fn oracle_fallback_failures_are_reported_as_unreadable_roles() {
        use gogosql_abstractions::GgsError;
        let ora = Flavoured(gogosql_sql::identifiers::IdentifierRules::FOLD_UPPER, None);
        let server = crate::testing::FakeServer::new();
        server.respond(|_, _| Err(GgsError::database("ORA-01031: insufficient privileges")));
        let mut c = crate::testing::FakeConnection { server };
        let e = EngineAdmin(Engine::Oracle)
            .read_role_memberships(&mut c, &ora, "scott")
            .expect_err("unreadable");
        let GgsError::Detailed(detail) = e else {
            panic!("{e}");
        };
        assert_eq!(detail.code.as_deref(), Some("GGS-ADM-0201"));
    }

    #[test]
    fn the_create_prefix_skips_comments_and_spread_keywords() {
        assert_eq!(
            with_create_prefix(
                "-- header\n/* by me */\nCREATE TRIGGER t ON x",
                "CREATE OR ALTER"
            ),
            "-- header\n/* by me */\nCREATE OR ALTER TRIGGER t ON x"
        );
        assert_eq!(
            with_create_prefix("CREATE\n    OR\n        ALTER TRIGGER t", "CREATE OR ALTER"),
            "CREATE OR ALTER TRIGGER t"
        );
        assert_eq!(
            with_create_prefix("create or replace trigger t", "CREATE OR REPLACE"),
            "CREATE OR REPLACE trigger t"
        );
        assert_eq!(with_create_prefix("  ALTER x", "CREATE"), "ALTER x");
    }

    #[test]
    fn native_tool_arguments_keep_names_as_names() {
        assert_eq!(sqlite_shell_argument("/tmp/a.db"), "'/tmp/a.db'");
        assert_eq!(
            sqlite_shell_argument("C:\\Users\\D'Angelo\\b\"k.db"),
            "\"C:\\\\Users\\\\D'Angelo\\\\b\\\"k.db\""
        );
        assert_eq!(pg_dbname("a=b"), "--dbname=dbname='a=b'");
        assert_eq!(pg_dbname("o'x"), "--dbname=dbname='o\\'x'");
        let mut desc = crate::testing::descriptor(false);
        desc.parameters.insert("Database".into(), "-x".into());
        let options = BackupOptions {
            database: String::new(),
            path: PathBuf::from("/tmp/o'brien.sql"),
            schema_only: false,
            data_only: false,
            compressed: false,
            clean: false,
        };
        let Some(BackupPlan::Command(dump)) = EngineAdmin(Engine::MySql).backup(&desc, &options)
        else {
            panic!("a command")
        };
        assert_eq!(&dump.args[dump.args.len() - 2..], ["--", "-x"]);
        let Some(BackupPlan::Command(mysql)) = EngineAdmin(Engine::MySql).restore(&desc, &options)
        else {
            panic!("a command")
        };
        assert!(mysql.args.contains(&"--database=-x".to_string()));
        desc.parameters
            .insert("DataSource".into(), "/db.sqlite".into());
        let Some(BackupPlan::Command(sqlite)) =
            EngineAdmin(Engine::Sqlite).restore(&desc, &options)
        else {
            panic!("a command")
        };
        assert_eq!(sqlite.args[1], ".restore \"/tmp/o'brien.sql\"");
    }

    #[test]
    fn backup_file_names_lose_path_characters() {
        let path = default_backup_path(Path::new("/b"), "../x/y:z", "sql");
        assert_eq!(path.parent(), Some(Path::new("/b")));
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("_x_y_z-"), "{name}");
        let path = default_backup_path(Path::new("/b"), "", "");
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("backup-")
        );
    }

    #[test]
    fn engine_and_collation_must_be_bare_words() {
        assert_eq!(sql_word(" InnoDB "), Some("InnoDB"));
        assert_eq!(sql_word("InnoDB; DROP TABLE t"), None);
        assert_eq!(sql_word("utf8mb4 _bin"), None);
    }

    #[test]
    fn check_constraints_follow_the_engine() {
        let d = TestDialect;
        let node = MetadataNode::new("t", "t", gogosql_abstractions::MetadataNodeKind::Table);
        assert_eq!(
            EngineAdmin(Engine::Sqlite).check_constraint_route(),
            CheckRoute::TableRebuild
        );
        assert!(matches!(
            EngineAdmin(Engine::DuckDb).check_constraint_route(),
            CheckRoute::Unavailable(_)
        ));
        assert!(
            EngineAdmin(Engine::DuckDb)
                .add_check_constraint(&d, &node, "c", "x > 0")
                .is_none()
        );
        let unique = EngineAdmin(Engine::DuckDb)
            .add_unique_constraint(&d, &node, "u", &["a".into()])
            .unwrap();
        assert!(unique.starts_with("CREATE UNIQUE INDEX"), "{unique}");
        assert!(
            EngineAdmin(Engine::PostgreSql)
                .add_check_constraint(&d, &node, "c", "x > 0")
                .unwrap()
                .contains("ADD CONSTRAINT")
        );
    }

    fn sequence(schema: &str, name: &str) -> MetadataNode {
        let mut node = MetadataNode::new(name, name, MetadataNodeKind::Sequence);
        node.schema_name = Some(schema.into());
        node.qualified_name = Some(format!("\"{schema}\".\"{name}\""));
        node
    }

    fn spec() -> SequenceSpec {
        SequenceSpec {
            name: "s".into(),
            start: 1,
            increment: 1,
            min_value: Some(1),
            max_value: None,
            cache: Some(1),
            cycle: false,
        }
    }

    #[test]
    fn column_privileges_name_their_columns() {
        let d = TestDialect;
        let privileges = vec!["SELECT".to_string(), "UPDATE".to_string()];
        let narrowed = on_columns(&d, &privileges, &["id", " name ", ""]);
        let pg = EngineAdmin(Engine::PostgreSql);
        assert_eq!(
            pg.grant(&d, &narrowed, Some("t"), "bob", false).unwrap(),
            "GRANT SELECT (\"id\", \"name\"), UPDATE (\"id\", \"name\") ON t TO \"bob\""
        );
        assert_eq!(on_columns(&d, &privileges, &[]), privileges);
        assert!(
            !EngineAdmin(Engine::Oracle)
                .column_privileges()
                .contains(&"SELECT")
        );
        assert!(!EngineAdmin(Engine::Oracle).revokes_columns());
        assert!(EngineAdmin(Engine::SqlServer).revokes_columns());
        assert!(
            !EngineAdmin(Engine::SqlServer)
                .column_privileges()
                .contains(&"INSERT")
        );
        assert!(EngineAdmin(Engine::Sqlite).column_privileges().is_empty());
        let sql = EngineAdmin(Engine::SqlServer)
            .column_grants_query(Some("dbo"), "o'k")
            .unwrap();
        assert!(sql.contains("OBJECT_ID('[dbo].[o''k]')"), "{sql}");
        assert!(
            EngineAdmin(Engine::Oracle)
                .column_grants_query(None, "T")
                .unwrap()
                .contains("all_col_privs")
        );
        assert!(
            EngineAdmin(Engine::Sqlite)
                .column_grants_query(None, "t")
                .is_none()
        );
    }

    #[test]
    fn column_grants_are_grouped_and_matched_to_accounts() {
        let row = |g: &str, p: &str, c: &str| (g.to_string(), p.to_string(), c.to_string());
        let grants = ColumnGrant::group([
            row("bob", "update", "b"),
            row("bob", "SELECT", "b"),
            row("bob", "SELECT", "a"),
            row("bob", "SELECT", "a"),
            row("'amy'@'%'", "SELECT", "c"),
        ]);
        assert_eq!(grants.len(), 3);
        assert_eq!(grants[0].grantee, "'amy'@'%'");
        assert_eq!(grants[1].privilege, "SELECT");
        assert_eq!(grants[1].columns, ["a", "b"]);
        assert_eq!(grants[2].privilege, "UPDATE");
        assert!(grants[0].is_for("amy"));
        assert!(grants[0].is_for("AMY@%"));
        assert!(!grants[0].is_for("am"));
        assert!(grants[1].is_for("\"Bob\""));
        assert!(!grants[1].is_for(""));
    }

    #[test]
    fn a_sequence_alter_has_only_the_clauses_that_changed() {
        let d = TestDialect;
        let node = sequence("app", "order_no");
        let old = spec();
        let mut new = old.clone();
        assert_eq!(
            EngineAdmin(Engine::PostgreSql).alter_sequence(&d, &node, &old, &new, None),
            None
        );
        new.increment = 5;
        new.max_value = Some(1000);
        new.cycle = true;
        new.cache = Some(20);
        assert_eq!(
            EngineAdmin(Engine::PostgreSql)
                .alter_sequence(&d, &node, &old, &new, Some(100))
                .unwrap(),
            "ALTER SEQUENCE \"app\".\"order_no\" RESTART WITH 100 INCREMENT BY 5 MAXVALUE 1000 CACHE 20 CYCLE"
        );
        let mut back = new.clone();
        back.max_value = None;
        back.cycle = false;
        back.cache = None;
        assert_eq!(
            EngineAdmin(Engine::Oracle)
                .alter_sequence(&d, &node, &new, &back, Some(7))
                .unwrap(),
            "ALTER SEQUENCE \"app\".\"order_no\" RESTART START WITH 7 NOMAXVALUE NOCACHE NOCYCLE"
        );
        assert_eq!(
            EngineAdmin(Engine::SqlServer)
                .alter_sequence(&d, &node, &new, &back, None)
                .unwrap(),
            "ALTER SEQUENCE \"app\".\"order_no\" NO MAXVALUE NO CACHE NO CYCLE"
        );
        assert_eq!(
            EngineAdmin(Engine::PostgreSql)
                .alter_sequence(&d, &node, &new, &back, None)
                .unwrap(),
            "ALTER SEQUENCE \"app\".\"order_no\" NO MAXVALUE CACHE 1 NO CYCLE"
        );
        for engine in [Engine::DuckDb, Engine::Sqlite, Engine::Generic] {
            assert!(EngineAdmin(engine).sequence_query(&d, &node).is_none());
            assert!(
                EngineAdmin(engine)
                    .alter_sequence(&d, &node, &old, &new, None)
                    .is_none()
            );
        }
    }

    #[test]
    fn a_sequence_row_reads_flags_and_large_bounds() {
        let row: Vec<Option<String>> = [
            None,
            Some("2"),
            Some("1"),
            Some("9999999999999999999999999999"),
            Some("20"),
            Some("Y"),
            Some("41"),
        ]
        .into_iter()
        .map(|v| v.map(str::to_string))
        .collect();
        let (spec, last) = read_sequence_row("s", &row);
        assert_eq!(last, Some(41));
        assert_eq!(spec.start, 41);
        assert_eq!(spec.increment, 2);
        assert_eq!(spec.min_value, Some(1));
        assert_eq!(spec.max_value, None);
        assert_eq!(spec.cache, Some(20));
        assert!(spec.cycle);
        let (pg, _) = read_sequence_row(
            "s",
            &[
                Some("1".into()),
                Some("1".into()),
                None,
                None,
                None,
                Some("false".into()),
            ],
        );
        assert!(!pg.cycle);
    }

    #[test]
    fn a_case_only_trigger_rename_follows_the_engine_rule() {
        let drop = "DROP TRIGGER \"HR\".\"TRG\"";
        let ora = EngineAdmin(Engine::Oracle);
        // Oracle: a quoted name differing only in case is another trigger, the old one goes.
        let quoted = "CREATE OR REPLACE TRIGGER \"trg\" BEFORE INSERT ON t BEGIN NULL; END;";
        let r = ora
            .trigger_replace(quoted, "TRG", Some(drop), None)
            .unwrap();
        assert_eq!(r.statements.last().map(String::as_str), Some(drop));
        // An unquoted one folds to the same name: an edit, nothing dropped after.
        let unquoted = "CREATE OR REPLACE TRIGGER trg BEFORE INSERT ON t BEGIN NULL; END;";
        let r = ora
            .trigger_replace(unquoted, "TRG", Some(drop), None)
            .unwrap();
        assert_ne!(r.statements.last().map(String::as_str), Some(drop));
        // SQL Server matches names whatever their case: altered in place.
        let mss = "CREATE OR ALTER TRIGGER [TRG] ON t AFTER INSERT AS SELECT 1";
        let r = EngineAdmin(Engine::SqlServer)
            .trigger_replace(mss, "trg", Some("DROP TRIGGER dbo.trg"), None)
            .unwrap();
        assert_eq!(r.statements.len(), 1);
    }

    #[test]
    fn triggers_are_replaced_the_engines_way() {
        let pg = "CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f();";
        let drop = "DROP TRIGGER trg ON t;";
        let r = EngineAdmin(Engine::PostgreSql)
            .trigger_replace(pg, "trg", Some(drop), None)
            .unwrap();
        assert_eq!(r.statements, vec![drop.to_string(), pg.to_string()]);
        assert!(r.atomic);
        let r = EngineAdmin(Engine::MySql)
            .trigger_replace(pg, "trg", Some(drop), None)
            .unwrap();
        assert!(!r.atomic);

        let ora = "CREATE OR REPLACE EDITIONABLE TRIGGER trg BEFORE INSERT ON t BEGIN NULL; END;";
        let r = EngineAdmin(Engine::Oracle)
            .trigger_replace(ora, "TRG", Some("DROP TRIGGER \"HR\".\"TRG\""), None)
            .unwrap();
        // The CREATE runs guarded: a body that does not compile puts the old trigger back.
        assert_eq!(r.statements.len(), 1);
        let block = &r.statements[0];
        assert!(block.starts_with("DECLARE"), "{block}");
        assert!(
            block.contains(&format!("EXECUTE IMMEDIATE TO_CLOB(q'[{ora}]')")),
            "{block}"
        );
        assert!(block.contains("v_owner VARCHAR2(128) := 'HR'"), "{block}");
        assert!(block.contains("EXECUTE IMMEDIATE v_old"), "{block}");
        assert!(block.contains("PRAGMA EXCEPTION_INIT(compiled_with_errors, -24344)"));
        // As DBMS_METADATA writes it: the ENABLE runs on its own, after.
        let server = format!("  {ora}\n/\nALTER TRIGGER \"HR\".\"TRG\" ENABLE;");
        let r = EngineAdmin(Engine::Oracle)
            .trigger_replace(&server, "TRG", Some("DROP TRIGGER trg"), None)
            .unwrap();
        assert_eq!(r.statements.len(), 2);
        assert_eq!(r.statements[1], "ALTER TRIGGER \"HR\".\"TRG\" ENABLE");
        // Renamed: a failure drops the new trigger (the old one was not touched); success drops
        // the old one after.
        let renamed = ora.replace("trg", "\"Trg2\"");
        let r = EngineAdmin(Engine::Oracle)
            .trigger_replace(&renamed, "TRG", Some("DROP TRIGGER \"HR\".\"TRG\""), None)
            .unwrap();
        assert!(r.statements[0].contains("v_new_name VARCHAR2(128) := 'Trg2'"));
        assert!(r.statements[0].contains("'DROP TRIGGER \"' || v_new_owner"));
        assert!(!r.statements[0].contains("EXECUTE IMMEDIATE v_old"));
        assert_eq!(r.statements[1], "DROP TRIGGER \"HR\".\"TRG\"");
        // Text with every quote delimiter in it still makes a valid literal.
        let awkward = "a]' b}' c>' d)' e~' f!' g#' h|' i";
        assert_eq!(
            oracle_text_expression(awkward),
            "TO_CLOB('a]'' b}'' c>'' d)'' e~'' f!'' g#'' h|'' i')"
        );
        // A body past PL/SQL's 32767-byte VARCHAR2 limit is a CLOB concatenation.
        let long = oracle_text_expression(&"x".repeat(40_000));
        assert_eq!(long.matches("TO_CLOB(").count(), 5);
        assert!(long.split(" || ").all(|p| p.starts_with("TO_CLOB(")));

        let mss = "create trigger dbo.trg on t after insert as begin set nocount on; end";
        let r = EngineAdmin(Engine::SqlServer)
            .trigger_replace(mss, "trg", Some("DROP TRIGGER dbo.trg"), None)
            .unwrap();
        assert_eq!(
            r.statements,
            vec!["CREATE OR ALTER trigger dbo.trg on t after insert as begin set nocount on; end"]
        );
        // Renamed in the text: created under the new name, the old one dropped after.
        let renamed = mss.replace("dbo.trg", "dbo.trg2");
        let r = EngineAdmin(Engine::SqlServer)
            .trigger_replace(&renamed, "trg", Some("DROP TRIGGER dbo.trg"), None)
            .unwrap();
        assert_eq!(r.statements.len(), 2);
        assert_eq!(r.statements[1], "DROP TRIGGER dbo.trg");
        assert!(r.atomic);

        assert!(
            EngineAdmin(Engine::DuckDb)
                .trigger_replace(pg, "trg", Some(drop), None)
                .is_none()
        );
        assert!(
            EngineAdmin(Engine::Sqlite)
                .trigger_replace("  ", "trg", Some(drop), None)
                .is_none()
        );
    }

    /// A dialect whose literals escape backslashes, as MySQL's default sql_mode does.
    struct BackslashDialect;

    impl Dialect for BackslashDialect {
        fn provider_id(&self) -> gogosql_abstractions::ProviderId {
            TestDialect.provider_id()
        }
        fn splitter_options(&self) -> &gogosql_abstractions::SplitterOptions {
            TestDialect.splitter_options()
        }
        fn keywords(&self) -> &[&'static str] {
            TestDialect.keywords()
        }
        fn ddl(&self) -> &dyn gogosql_sql::DdlGenerator {
            TestDialect.ddl()
        }
        fn escape_literal(&self, value: &str) -> String {
            format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
        }
    }

    #[test]
    fn mysql_literals_follow_the_dialect_so_a_backslash_cannot_end_them() {
        let my = EngineAdmin(Engine::MySql);
        let sql = my.create_user(&BackslashDialect, "bob", "abc\\").unwrap();
        assert!(sql.ends_with("IDENTIFIED BY 'abc\\\\'"), "{sql}");
        let sql = my
            .change_password(&BackslashDialect, "bob@localhost", "x\\' OR 1")
            .unwrap();
        assert!(sql.ends_with("IDENTIFIED BY 'x\\\\'' OR 1'"), "{sql}");
        // Where no dialect is at hand, MySQL text with a backslash becomes a hex string, which
        // reads the same under any sql_mode.
        assert_eq!(engine_literal(Engine::MySql, "a\\b"), "_utf8mb4 X'615C62'");
        assert_eq!(engine_literal(Engine::MySql, "it's"), "'it''s'");
        assert_eq!(engine_literal(Engine::Oracle, "a\\b"), "'a\\b'");
    }

    #[test]
    fn an_oracle_password_with_a_double_quote_is_refused_not_altered() {
        let ora = EngineAdmin(Engine::Oracle);
        let d = TestDialect;
        assert_eq!(
            ora.password_refusal("pa\"ss"),
            Some("Admin_OraclePasswordQuote")
        );
        assert!(ora.create_user(&d, "bob", "pa\"ss").is_none());
        assert!(ora.change_password(&d, "bob", "pa\"ss").is_none());
        let sql = ora.create_user(&d, "bob", "secret").unwrap();
        assert!(sql.ends_with("IDENTIFIED BY \"secret\""), "{sql}");
        assert_eq!(
            EngineAdmin(Engine::PostgreSql).password_refusal("pa\"ss"),
            None
        );
    }

    #[test]
    fn oracle_import_relaxing_uses_names_as_stored() {
        let mut node = MetadataNode::new("t", "Orders", MetadataNodeKind::Table);
        node.schema_name = Some("Sales".into());
        let (before, _) = EngineAdmin(Engine::Oracle)
            .import_relax(&TestDialect, &node, RelaxKind::Constraints)
            .unwrap();
        let all = before.join("\n");
        assert!(all.contains("'Orders'") && all.contains("'Sales'"), "{all}");
        assert!(!all.contains("'ORDERS'"), "{all}");
    }

    /// Audit cycle 16: a name holding a line break cannot end a comment and leave live SQL.
    #[test]
    fn commented_out_sql_comments_every_line() {
        assert_eq!(
            commented_out("a\nb\r\nc\rd\n\ne"),
            "-- a\n-- b\r\n-- c\r-- d\n\n-- e"
        );
        let evil = "x\nDROP TABLE important; --";
        let drop = format!("DROP TABLE \"{evil}\"");
        let script = ddl_with_commented_drop(Some(&drop), "CREATE TABLE t (a int)");
        for line in script.lines().take_while(|l| !l.starts_with("CREATE")) {
            assert!(line.is_empty() || line.starts_with("-- "), "{script}");
        }
        let mut table = TableDefinition {
            name: evil.into(),
            schema_name: Some("O'Brien".into()),
            ..Default::default()
        };
        table
            .columns
            .push(gogosql_abstractions::ColumnDefinition::new("id", "int"));
        for engine in [Engine::SqlServer, Engine::PostgreSql, Engine::Sqlite] {
            let template = alter_script_template(engine, &TestDialect, &table);
            for line in template.lines() {
                assert!(line.is_empty() || line.starts_with("-- "), "{template}");
            }
        }
        let sql_server = alter_script_template(Engine::SqlServer, &TestDialect, &table);
        assert!(
            sql_server.contains("EXEC sp_rename N'") && sql_server.contains("O''Brien"),
            "{sql_server}"
        );
    }

    #[test]
    fn the_oracle_trigger_target_ignores_comments_and_keeps_quoted_names_whole() {
        let create = "-- audit trigger for orders\nCREATE OR REPLACE TRIGGER \"HR\".\"My Trg.2\" BEFORE INSERT ON t BEGIN NULL; END;";
        assert_eq!(
            oracle_trigger_target(create, None),
            Some((Some("HR".into()), "My Trg.2".into()))
        );
        assert_eq!(
            oracle_trigger_target("DROP TRIGGER hr.trg", None),
            Some((Some("HR".into()), "TRG".into()))
        );
        let r = EngineAdmin(Engine::Oracle)
            .trigger_replace(create, "TRG", Some("DROP TRIGGER \"HR\".\"TRG\""), None)
            .unwrap();
        assert!(
            r.statements[0].contains("v_new_name VARCHAR2(128) := 'My Trg.2'"),
            "{}",
            r.statements[0]
        );
        assert!(!r.statements[0].contains("'FOR'"));
    }

    #[test]
    fn oracle_renames_name_the_object_bare_and_only_in_the_users_own_schema() {
        let d = TestDialect;
        let mut node = MetadataNode::new("v", "V", MetadataNodeKind::View);
        node.schema_name = Some("HR".into());
        node.qualified_name = Some("\"HR\".\"V\"".into());
        let sql = EngineAdmin(Engine::Oracle).rename(&d, &node, "V2").unwrap();
        assert!(
            sql.contains("SYS_CONTEXT('USERENV', 'SESSION_USER') <> 'HR'"),
            "{sql}"
        );
        assert!(
            sql.contains(&format!(
                "EXECUTE IMMEDIATE {}",
                standard_literal(&format!(
                    "RENAME {} TO {}",
                    d.quote_identifier("V"),
                    d.quote_identifier("V2")
                ))
            )),
            "{sql}"
        );
        assert!(!sql.contains("\"HR\".\"V\""), "{sql}");
        node.schema_name = None;
        assert_eq!(
            EngineAdmin(Engine::Oracle).rename(&d, &node, "V2").unwrap(),
            format!(
                "RENAME {} TO {}",
                d.quote_identifier("V"),
                d.quote_identifier("V2")
            )
        );
    }

    #[test]
    fn duckdb_dependencies_stay_in_the_tables_schema() {
        let d = TestDialect;
        let mut node = MetadataNode::new("t", "orders", MetadataNodeKind::Table);
        node.schema_name = Some("staging".into());
        let sql = EngineAdmin(Engine::DuckDb)
            .dependencies_query(&d, &node)
            .unwrap();
        assert_eq!(sql.matches("schema_name = 'staging'").count(), 2, "{sql}");
    }
}
