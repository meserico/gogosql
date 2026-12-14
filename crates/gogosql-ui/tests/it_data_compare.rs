//! Data compare against real engines: the server engines through the containers of
//! scripts/integration-tests.py (the `GOGOSQL_IT_*` variables of crates/gogosql-it, `#[ignore]`d
//! tests), SQLite and DuckDB in a temporary file (plain tests). Each engine compares a table with
//! a composite primary key whose text keys collate differently on the engine and in the merge
//! (case, punctuation, accents, digits), and a table matched by nullable key columns holding
//! NULLs; the sync script is applied and a second comparison finds nothing left to do.

use gogosql_abstractions::{
    CancellationToken, ColumnDefinition, ConnectionDescriptor, TableDefinition,
};
use gogosql_data::{DatabaseProvider, Session};
use gogosql_ui::admin::data_compare::{CompareOptions, compare_rows};
use gogosql_ui::admin::schema_compare::apply_statements;
use std::collections::BTreeMap;
use std::sync::Arc;

fn env(name: &str, fallback: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| fallback.to_string())
}

fn open(provider: Arc<dyn DatabaseProvider>, parameters: &[(&str, String)]) -> Arc<Session> {
    let descriptor = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "it".into(),
        provider_id: provider.id(),
        parameters: parameters
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<BTreeMap<_, _>>(),
        environment: Default::default(),
        is_read_only: false,
    };
    let session = Arc::new(Session::new(provider, descriptor));
    session
        .open(&CancellationToken::none())
        .unwrap_or_else(|e| panic!("connect: {e}"));
    session
}

fn exec(session: &Session, sql: &str) {
    session
        .with_connection(|c| c.execute(sql, &[]))
        .unwrap_or_else(|e| panic!("{sql}\n=> {e}"));
}

fn try_exec(session: &Session, sql: &str) {
    let _ = session.with_connection(|c| c.execute(sql, &[]));
}

/// How an engine spells what the scenario needs.
struct Engine {
    session: Arc<Session>,
    /// A Unicode text type and an integer type.
    text: &'static str,
    int: &'static str,
    /// Names are created unquoted: Oracle folds them to upper case.
    upper: bool,
    /// Drops a table if it exists.
    drop: fn(&str) -> String,
}

impl Engine {
    fn name(&self, n: &str) -> String {
        if self.upper {
            n.to_uppercase()
        } else {
            n.to_string()
        }
    }

    fn reset(&self, table: &str, columns: &str) {
        try_exec(&self.session, &(self.drop)(table));
        exec(&self.session, &format!("CREATE TABLE {table} ({columns})"));
    }

    fn insert(&self, table: &str, rows: &[&str]) {
        for r in rows {
            exec(&self.session, &format!("INSERT INTO {table} VALUES ({r})"));
        }
    }

    fn definition(&self, table: &str, columns: &[(&str, bool)]) -> TableDefinition {
        let mut ordinal = 0;
        TableDefinition {
            name: self.name(table),
            columns: columns
                .iter()
                .map(|(c, pk)| {
                    let mut col = ColumnDefinition::new(self.name(c), "");
                    if *pk {
                        ordinal += 1;
                        col.is_primary_key = true;
                        col.key_ordinal = Some(ordinal);
                    }
                    col
                })
                .collect(),
            ..Default::default()
        }
    }

    /// Compares `source` with `target`, checks the counts (insert, update, delete, same),
    /// applies the script and checks a second comparison finds every row the same.
    fn compare_apply_recompare(
        &self,
        def: &TableDefinition,
        target: &str,
        options: &CompareOptions,
        expected: (usize, usize, usize, usize),
    ) {
        let s = &self.session;
        let target = s.dialect().qualified_name(None, &self.name(target));
        let cancel = CancellationToken::new();
        let first = compare_rows(s, def, s, &target, options, &cancel).expect("compare");
        let script = first.script(true, true, true).expect("script");
        eprintln!("{}: script\n{script}", def.name);
        let counts = (
            first.statement_count(true, false, false),
            first.statement_count(false, true, false),
            first.statement_count(false, false, true),
            first.same,
        );
        assert_eq!(counts, expected, "{}: {script}", def.name);
        let statements: Vec<String> = script
            .split(";\n")
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .collect();
        apply_statements(s, &statements, &cancel).expect("apply");
        let again = compare_rows(s, def, s, &target, options, &cancel).expect("compare again");
        let left = again.script(true, true, true).expect("script");
        assert_eq!(
            again.statement_count(true, true, true),
            0,
            "{}: still different after apply: {left}",
            def.name
        );
        assert_eq!(
            again.same,
            expected.0 + expected.1 + expected.3,
            "{}",
            def.name
        );
    }

    fn run(&self) {
        let (text, int) = (self.text, self.int);
        // A composite primary key of mixed text keys: upper and lower case, punctuation,
        // an accent, and digits that sort differently as numbers and as text.
        let src = self.name("dc_comp_src");
        let dst = self.name("dc_comp_dst");
        let columns = format!(
            "region {text} NOT NULL, id {int} NOT NULL, val {text}, qty {int}, \
             PRIMARY KEY (region, id)"
        );
        self.reset(&src, &columns);
        self.reset(&dst, &columns);
        self.insert(
            &src,
            &[
                "'apple', 1, 'v1', 1",
                "'Banana', 1, 'v2', 2",
                "'Banana', 2, NULL, 3",
                "'cherry', 1, 'v4', 4",
                "'_x', 1, 'v5', 5",
                "'Zed', 1, 'v6', 6",
                "'\u{e9}mile', 1, 'v7', 7",
                "'10', 1, 'n', 1",
                "'9', 1, 'n', 1",
            ],
        );
        self.insert(
            &dst,
            &[
                "'apple', 1, 'v1', 1",
                "'Banana', 1, 'changed', 2",
                "'Banana', 2, 'not null', 3",
                "'_x', 1, 'v5', 5",
                "'Zed', 1, 'v6', 99",
                "'\u{e9}mile', 1, 'v7', 7",
                "'zzz', 1, 'gone', 0",
                "'9', 1, 'n', 1",
                "'10', 2, 'gone', 0",
            ],
        );
        let def = self.definition(
            "dc_comp_src",
            &[
                ("region", true),
                ("id", true),
                ("val", false),
                ("qty", false),
            ],
        );
        self.compare_apply_recompare(
            &def,
            "dc_comp_dst",
            &CompareOptions::default(),
            (2, 3, 2, 4),
        );

        // Rows matched by nullable columns chosen as the key, NULLs among them.
        let src = self.name("dc_null_src");
        let dst = self.name("dc_null_dst");
        let columns = format!("k1 {int}, k2 {text}, val {text}");
        self.reset(&src, &columns);
        self.reset(&dst, &columns);
        self.insert(
            &src,
            &[
                "NULL, 'a', 's1'",
                "1, NULL, 's2'",
                "NULL, NULL, 's3'",
                "2, 'b', 's4'",
            ],
        );
        self.insert(
            &dst,
            &[
                "NULL, 'a', 't1'",
                "1, NULL, 's2'",
                "3, NULL, 'x'",
                "2, 'b', 's4'",
            ],
        );
        let def = self.definition(
            "dc_null_src",
            &[("k1", false), ("k2", false), ("val", false)],
        );
        let options = CompareOptions {
            keys: vec![self.name("k1"), self.name("k2")],
            ..Default::default()
        };
        self.compare_apply_recompare(&def, "dc_null_dst", &options, (1, 1, 1, 2));

        for t in ["dc_comp_src", "dc_comp_dst", "dc_null_src", "dc_null_dst"] {
            try_exec(&self.session, &(self.drop)(&self.name(t)));
        }
    }
}

fn drop_if_exists(table: &str) -> String {
    format!("DROP TABLE IF EXISTS {table}")
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn postgres_data_compare_apply_recompare() {
    use gogosql_provider_postgresql as pg;
    let session = open(
        Arc::new(pg::PostgreSqlProvider::new()),
        &[
            (pg::HOST_PARAMETER, env("GOGOSQL_IT_PG_HOST", "127.0.0.1")),
            (pg::PORT_PARAMETER, env("GOGOSQL_IT_PG_PORT", "55432")),
            (
                pg::DATABASE_PARAMETER,
                env("GOGOSQL_IT_PG_DATABASE", "postgres"),
            ),
            (
                pg::USERNAME_PARAMETER,
                env("GOGOSQL_IT_PG_USER", "postgres"),
            ),
            (
                pg::PASSWORD_PARAMETER,
                env("GOGOSQL_IT_PG_PASSWORD", "GoGoSql2026"),
            ),
            (pg::SSL_MODE_PARAMETER, "Disable".to_string()),
        ],
    );
    Engine {
        session,
        text: "text",
        int: "integer",
        upper: false,
        drop: drop_if_exists,
    }
    .run();
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn sqlserver_data_compare_apply_recompare() {
    let parameters = |database: &str| {
        vec![
            ("Host", env("GOGOSQL_IT_MSSQL_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_MSSQL_PORT", "51433")),
            ("Database", database.to_string()),
            ("Authentication", "SqlPassword".to_string()),
            ("Username", env("GOGOSQL_IT_MSSQL_USER", "sa")),
            (
                "Password",
                env("GOGOSQL_IT_MSSQL_PASSWORD", "GoGoSql_2026!"),
            ),
            ("Encrypt", "True".to_string()),
            ("TrustServerCertificate", "True".to_string()),
        ]
    };
    let provider =
        || -> Arc<dyn DatabaseProvider> { Arc::new(gogosql_provider_sqlserver::SqlServerProvider) };
    let master = open(provider(), &parameters("master"));
    exec(&master, "IF DB_ID('it') IS NULL CREATE DATABASE it");
    master.close();
    Engine {
        session: open(provider(), &parameters("it")),
        text: "nvarchar(40)",
        int: "int",
        upper: false,
        drop: drop_if_exists,
    }
    .run();
}

#[test]
#[ignore = "needs MySQL (scripts/integration-tests.py)"]
fn mysql_data_compare_apply_recompare() {
    let session = open(
        gogosql_provider_mysql::provider(),
        &[
            ("Host", env("GOGOSQL_IT_MYSQL_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_MYSQL_PORT", "53306")),
            ("Database", "it".to_string()),
            ("Username", env("GOGOSQL_IT_MYSQL_USER", "root")),
            ("Password", env("GOGOSQL_IT_MYSQL_PASSWORD", "GoGoSql2026")),
        ],
    );
    Engine {
        session,
        text: "varchar(40)",
        int: "int",
        upper: false,
        drop: drop_if_exists,
    }
    .run();
}

#[test]
#[ignore = "needs Oracle (scripts/integration-tests.py)"]
fn oracle_data_compare_apply_recompare() {
    let session = open(
        gogosql_provider_oracle::provider(),
        &[
            ("Host", env("GOGOSQL_IT_ORACLE_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_ORACLE_PORT", "51521")),
            ("ConnectionType", "ServiceName".to_string()),
            ("ServiceName", env("GOGOSQL_IT_ORACLE_SERVICE", "FREEPDB1")),
            ("Username", env("GOGOSQL_IT_ORACLE_USER", "it")),
            ("Password", env("GOGOSQL_IT_ORACLE_PASSWORD", "GoGoSql2026")),
        ],
    );
    Engine {
        session,
        text: "nvarchar2(40)",
        int: "number(10)",
        upper: true,
        drop: |t| format!("DROP TABLE {t} PURGE"),
    }
    .run();
}

/// SQLite and DuckDB need no server: a database file in a temporary folder.
fn file_engine(provider: Arc<dyn DatabaseProvider>, file: &str) {
    let folder = tempfile::tempdir().expect("temporary folder");
    let path = folder.path().join(file).to_string_lossy().into_owned();
    let session = open(provider, &[("DataSource", path)]);
    Engine {
        session: session.clone(),
        text: "varchar(40)",
        int: "integer",
        upper: false,
        drop: drop_if_exists,
    }
    .run();
    session.close();
}

#[test]
fn sqlite_data_compare_apply_recompare() {
    file_engine(gogosql_provider_sqlite::provider(), "dc.sqlite");
}

#[test]
fn duckdb_data_compare_apply_recompare() {
    file_engine(gogosql_provider_duckdb::provider(), "dc.duckdb");
}
