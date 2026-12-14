//! Copying a table between two different engines (`gogosql_transfer::db_copy`), live: a table
//! with a wide set of column types is created on the source, planned with the app's type
//! translation, copied, and the target's column types and values are checked.
//!
//! Each test is named `transfer_<source>_to_<target>_…`: scripts/it_areas.py reads the engines a
//! test needs from that name (see `CROSS_ENGINE_TEST_FILES`), and scripts/integration-tests.py
//! starts every server it names before running it. SQLite and DuckDB need no server.

mod common;
use common::*;
use gogosql_abstractions::{CancellationToken, MetadataNode, MetadataNodeKind};
use gogosql_data::admin::Engine;
use gogosql_data::{DatabaseProvider, Session};
use gogosql_transfer::db_copy::{self, CopyOptions, TableMap, TargetMode};
use std::sync::Arc;

fn postgres() -> Arc<Session> {
    let s = open(
        Arc::new(gogosql_provider_postgresql::PostgreSqlProvider::new()),
        &[
            ("Host", env("GOGOSQL_IT_PG_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_PG_PORT", "55432")),
            ("Database", env("GOGOSQL_IT_PG_DATABASE", "postgres")),
            ("Username", env("GOGOSQL_IT_PG_USER", "postgres")),
            ("Password", env("GOGOSQL_IT_PG_PASSWORD", "GoGoSql2026")),
            ("SslMode", "Disable".to_string()),
        ],
    );
    exec_raw(&s, "CREATE SCHEMA IF NOT EXISTS it");
    s
}

fn mssql() -> Arc<Session> {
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
    let provider: Arc<dyn DatabaseProvider> =
        Arc::new(gogosql_provider_sqlserver::SqlServerProvider);
    let master = open(provider.clone(), &parameters("master"));
    exec_raw(&master, "IF DB_ID('it') IS NULL CREATE DATABASE it");
    master.close();
    open(provider, &parameters("it"))
}

fn mysql() -> Arc<Session> {
    open(
        Arc::new(gogosql_provider_mysql::MySqlProvider::new()),
        &[
            ("Host", env("GOGOSQL_IT_MYSQL_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_MYSQL_PORT", "53306")),
            ("Database", "it".to_string()),
            ("Username", env("GOGOSQL_IT_MYSQL_USER", "root")),
            ("Password", env("GOGOSQL_IT_MYSQL_PASSWORD", "GoGoSql2026")),
        ],
    )
}

fn oracle() -> Arc<Session> {
    open(
        Arc::new(gogosql_provider_oracle::OracleProvider),
        &[
            ("Host", env("GOGOSQL_IT_ORACLE_HOST", "127.0.0.1")),
            ("Port", env("GOGOSQL_IT_ORACLE_PORT", "51521")),
            ("ConnectionType", "ServiceName".to_string()),
            ("ServiceName", env("GOGOSQL_IT_ORACLE_SERVICE", "FREEPDB1")),
            ("Username", env("GOGOSQL_IT_ORACLE_USER", "it")),
            ("Password", env("GOGOSQL_IT_ORACLE_PASSWORD", "GoGoSql2026")),
        ],
    )
}

/// A database file of an engine without a server, in `dir`.
fn local(provider: Arc<dyn DatabaseProvider>, dir: &tempfile::TempDir, file: &str) -> Arc<Session> {
    let path = dir.path().join(file).to_string_lossy().into_owned();
    open(provider, &[("DataSource", path)])
}

/// The table `name` in the tree, opening the schemas and databases called `it`, `dbo`, `main`.
fn node(s: &Session, name: &str) -> MetadataNode {
    s.invalidate(None);
    find(s, name, MetadataNodeKind::Table, &|n| {
        ["it", "dbo", "main", "public"]
            .iter()
            .any(|w| n.name.eq_ignore_ascii_case(w))
            || n.kind == MetadataNodeKind::Database
    })
    .unwrap_or_else(|| panic!("{name} not in the tree"))
}

/// Plans and copies the source table `name` into `target_schema` of `target` (dropping and
/// creating it), as the transfer tool does; returns the mapping used.
fn copy(source: &Session, name: &str, target: &Session, target_schema: Option<&str>) -> TableMap {
    let n = node(source, name);
    let definition = source
        .table_definition(&n)
        .unwrap_or_else(|e| panic!("definition of {name}: {e}"))
        .unwrap_or_else(|| panic!("no definition of {name}"));
    let map = db_copy::plan_table(
        &n,
        definition,
        Engine::of(&source.provider().id()),
        Engine::of(&target.provider().id()),
        target_schema.map(str::to_string),
    );
    let options = CopyOptions {
        mode: TargetMode::Recreate,
        batch_size: 2,
        ..CopyOptions::default()
    };
    let copy_target = db_copy::CopyTarget::open(target, &CancellationToken::none())
        .unwrap_or_else(|e| panic!("copy target: {e}"));
    let written = db_copy::copy_table(
        source,
        &copy_target,
        &map,
        &options,
        &CancellationToken::none(),
        &mut |_| {},
    )
    .unwrap_or_else(|e| panic!("copy of {name}: {e}\nmapping: {:#?}", map.columns));
    assert_eq!(written, 3, "rows copied from {name}");
    map
}

/// The column types of the copied table, as the target's own catalogue reads them back, lower
/// case, in column order.
fn target_types(target: &Session, name: &str) -> Vec<(String, String)> {
    let n = node(target, name);
    target
        .table_definition(&n)
        .unwrap_or_else(|e| panic!("target definition of {name}: {e}"))
        .unwrap_or_else(|| panic!("no target definition of {name}"))
        .columns
        .into_iter()
        .map(|c| {
            (
                c.name.to_ascii_lowercase(),
                c.type_name.to_ascii_lowercase(),
            )
        })
        .collect()
}

/// Checks each `(column, expected type fragment)` against the target's types.
fn expect_types(failures: &mut Failures, types: &[(String, String)], expected: &[(&str, &str)]) {
    for (column, fragment) in expected {
        match types.iter().find(|(c, _)| c == column) {
            Some((_, t)) if t.contains(fragment) => {}
            Some((_, t)) => failures.push(format!("{column}: type {t}, expected {fragment}")),
            None => failures.push(format!("{column}: missing on the target ({types:?})")),
        }
    }
}

/// Compares one row read with `sql` on `session` with `expected` (NULL as `None`).
fn expect_row(failures: &mut Failures, session: &Session, sql: &str, expected: &[Option<&str>]) {
    let got = rows(session, sql);
    let Some(row) = got.first() else {
        failures.push(format!("no row from {sql}"));
        return;
    };
    let row: Vec<Option<&str>> = row.iter().map(Option::as_deref).collect();
    if row != expected {
        failures.push(format!(
            "{sql}\n  got      {row:?}\n  expected {expected:?}"
        ));
    }
}

fn finish(failures: Failures) {
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

type Failures = Vec<String>;

#[test]
#[ignore = "needs Oracle and PostgreSQL (scripts/integration-tests.py)"]
fn transfer_oracle_to_postgres_types() {
    let o = oracle();
    let p = postgres();
    try_raw(&o, "DROP TABLE xfer_ora PURGE");
    exec_raw(
        &o,
        "CREATE TABLE xfer_ora (id NUMBER(10) PRIMARY KEY, d DATE, ts TIMESTAMP(6), \
         n NUMBER(12,2), nn NUMBER, small NUMBER(4), vc VARCHAR2(30), nvc NVARCHAR2(20), \
         cl CLOB, bl BLOB, r RAW(16), bd BINARY_DOUBLE, i INTEGER, p NUMBER(*, 2))",
    );
    exec_raw(
        &o,
        "INSERT INTO xfer_ora VALUES (1, TO_DATE('2024-03-05 13:14:15', 'YYYY-MM-DD HH24:MI:SS'), \
         TO_TIMESTAMP('2024-03-05 13:14:15.123456', 'YYYY-MM-DD HH24:MI:SS.FF6'), \
         12345.67, 3.14159, 42, 'hello', N'città', 'a long text', HEXTORAW('DEADBEEF'), \
         HEXTORAW('0102'), 2.5, 40000, 12.34)",
    );
    exec_raw(
        &o,
        "INSERT INTO xfer_ora VALUES (2, TO_DATE('1999-12-31 23:59:59', 'YYYY-MM-DD HH24:MI:SS'), \
         NULL, -0.01, 0, -7, '', NULL, NULL, NULL, NULL, -1e10, NULL, NULL)",
    );
    exec_raw(&o, "INSERT INTO xfer_ora (id) VALUES (3)");
    let _ = o.with_connection(|c| c.commit());
    try_raw(&p, "DROP TABLE IF EXISTS it.\"XFER_ORA\"");
    copy(&o, "XFER_ORA", &p, Some("it"));
    let mut failures = Failures::new();
    let types = target_types(&p, "XFER_ORA");
    expect_types(
        &mut failures,
        &types,
        &[
            // NUMBER(10) can exceed a 32-bit integer.
            ("id", "bigint"),
            ("d", "timestamp"),
            ("ts", "timestamp"),
            ("n", "numeric(12,2)"),
            ("nn", "numeric"),
            ("small", "smallint"),
            ("vc", "character varying(30)"),
            ("nvc", "character varying(20)"),
            ("cl", "text"),
            ("bl", "bytea"),
            ("r", "bytea"),
            ("bd", "double precision"),
            // INTEGER is NUMBER(*, 0): every digit Oracle allows, never a SMALLINT.
            ("i", "numeric(38,0)"),
            ("p", "numeric(38,2)"),
        ],
    );
    let select = "SELECT to_char(\"D\", 'YYYY-MM-DD HH24:MI:SS'), \
                  to_char(\"TS\", 'YYYY-MM-DD HH24:MI:SS.US'), \"N\"::text, \"NN\"::float8::text, \
                  \"SMALL\"::text, \"VC\", \"NVC\", \"CL\", encode(\"BL\", 'hex'), \
                  encode(\"R\", 'hex'), \"BD\"::text, \"I\"::text, \"P\"::text FROM it.\"XFER_ORA\" WHERE \"ID\" = ";
    expect_row(
        &mut failures,
        &p,
        &format!("{select}1"),
        &[
            Some("2024-03-05 13:14:15"),
            Some("2024-03-05 13:14:15.123456"),
            Some("12345.67"),
            Some("3.14159"),
            Some("42"),
            Some("hello"),
            Some("città"),
            Some("a long text"),
            Some("deadbeef"),
            Some("0102"),
            Some("2.5"),
            Some("40000"),
            Some("12.34"),
        ],
    );
    // Oracle stores '' as NULL.
    expect_row(
        &mut failures,
        &p,
        &format!("{select}2"),
        &[
            Some("1999-12-31 23:59:59"),
            None,
            Some("-0.01"),
            Some("0"),
            Some("-7"),
            None,
            None,
            None,
            None,
            None,
            Some("-10000000000"),
            None,
            None,
        ],
    );
    expect_row(
        &mut failures,
        &p,
        &format!("{select}3"),
        &[
            None, None, None, None, None, None, None, None, None, None, None, None, None,
        ],
    );
    exec_raw(&p, "DROP TABLE it.\"XFER_ORA\"");
    try_raw(&o, "DROP TABLE xfer_ora PURGE");
    finish(failures);
}

const MSSQL_TABLE: &str = "CREATE TABLE dbo.xfer_ms (id int PRIMARY KEY, rv rowversion, \
    m money, sm smallmoney, d2 datetime2(7), dt datetime, nv nvarchar(40), b bit, \
    u uniqueidentifier, dec decimal(12,4), f float, d date, t time(0), bin varbinary(16), \
    big bigint, tiny tinyint, dto datetimeoffset(3), nmax nvarchar(max))";

const MSSQL_ROWS: &str = "INSERT INTO dbo.xfer_ms (id, m, sm, d2, dt, nv, b, u, dec, f, d, t, \
    bin, big, tiny, dto, nmax) VALUES \
    (1, 922337203685477.5807, 214748.3647, '2024-03-05 13:14:15.1234560', \
     '2024-03-05 13:14:15.000', N'città ✓', 1, '6F9619FF-8B86-D011-B42D-00C04FC964FF', \
     12345678.1234, 2.5, '2024-03-05', '13:14:15', 0xDEADBEEF, 9223372036854775807, 255, \
     '2024-03-05 13:14:15.123 +02:00', N'long'), \
    (2, -0.0001, -1.5, '0001-01-01 00:00:00', '1753-01-01', N'', 0, \
     '00000000-0000-0000-0000-000000000000', -0.0001, -1e10, '0001-01-01', '00:00:00', 0x, \
     -9223372036854775808, 0, '2000-01-01 00:00:00 +00:00', N''), \
    (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, \
     NULL, NULL)";

fn mssql_source() -> Arc<Session> {
    let m = mssql();
    exec_raw(&m, "DROP TABLE IF EXISTS dbo.xfer_ms");
    exec_raw(&m, MSSQL_TABLE);
    exec_raw(&m, MSSQL_ROWS);
    m
}

#[test]
#[ignore = "needs SQL Server and PostgreSQL (scripts/integration-tests.py)"]
fn transfer_mssql_to_postgres_types() {
    let m = mssql_source();
    let p = postgres();
    let versions = rows(
        &m,
        "SELECT CONVERT(varchar(20), CAST(rv AS binary(8)), 2) FROM dbo.xfer_ms ORDER BY id",
    );
    try_raw(&p, "DROP TABLE IF EXISTS it.xfer_ms");
    copy(&m, "xfer_ms", &p, Some("it"));
    let mut failures = Failures::new();
    let types = target_types(&p, "xfer_ms");
    expect_types(
        &mut failures,
        &types,
        &[
            ("id", "integer"),
            ("rv", "bytea"),
            ("m", "numeric(19,4)"),
            ("sm", "numeric(10,4)"),
            ("d2", "timestamp"),
            ("dt", "timestamp"),
            ("nv", "character varying(40)"),
            ("b", "boolean"),
            ("u", "uuid"),
            ("dec", "numeric(12,4)"),
            ("f", "double precision"),
            ("d", "date"),
            ("t", "time"),
            ("bin", "bytea"),
            ("big", "bigint"),
            ("tiny", "smallint"),
            ("dto", "timestamp with time zone"),
            ("nmax", "text"),
        ],
    );
    let select = "SELECT upper(encode(rv, 'hex')), m::text, sm::text, \
                  to_char(d2, 'YYYY-MM-DD HH24:MI:SS.US'), to_char(dt, 'YYYY-MM-DD HH24:MI:SS'), \
                  nv, b::text, u::text, dec::text, f::text, d::text, t::text, \
                  encode(bin, 'hex'), big::text, tiny::text, \
                  to_char(dto AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.MS'), nmax \
                  FROM it.xfer_ms WHERE id = ";
    let rv = |i: usize| versions[i][0].as_deref().map(str::to_string);
    let rv1 = rv(0);
    expect_row(
        &mut failures,
        &p,
        &format!("{select}1"),
        &[
            rv1.as_deref(),
            Some("922337203685477.5807"),
            Some("214748.3647"),
            Some("2024-03-05 13:14:15.123456"),
            Some("2024-03-05 13:14:15"),
            Some("città ✓"),
            Some("true"),
            Some("6f9619ff-8b86-d011-b42d-00c04fc964ff"),
            Some("12345678.1234"),
            Some("2.5"),
            Some("2024-03-05"),
            Some("13:14:15"),
            Some("deadbeef"),
            Some("9223372036854775807"),
            Some("255"),
            Some("2024-03-05 11:14:15.123"),
            Some("long"),
        ],
    );
    let rv2 = rv(1);
    expect_row(
        &mut failures,
        &p,
        &format!("{select}2"),
        &[
            rv2.as_deref(),
            Some("-0.0001"),
            Some("-1.5000"),
            Some("0001-01-01 00:00:00.000000"),
            Some("1753-01-01 00:00:00"),
            Some(""),
            Some("false"),
            Some("00000000-0000-0000-0000-000000000000"),
            Some("-0.0001"),
            Some("-10000000000"),
            Some("0001-01-01"),
            Some("00:00:00"),
            Some(""),
            Some("-9223372036854775808"),
            Some("0"),
            Some("2000-01-01 00:00:00.000"),
            Some(""),
        ],
    );
    let rv3 = rv(2);
    let mut third = vec![rv3.as_deref()];
    third.extend([None; 16]);
    expect_row(&mut failures, &p, &format!("{select}3"), &third);
    exec_raw(&p, "DROP TABLE it.xfer_ms");
    exec_raw(&m, "DROP TABLE dbo.xfer_ms");
    finish(failures);
}

const PG_TABLE: &str = "CREATE TABLE it.xfer_pg (id integer PRIMARY KEY, sm smallint, \
    bi bigint, n numeric(10,3), dp double precision, bo boolean, vc varchar(30), tx text, \
    d date, tm time, ts timestamp, tz timestamptz, by bytea, u uuid, j jsonb)";

const PG_ROWS: &str = "INSERT INTO it.xfer_pg VALUES \
    (1, 32767, 9223372036854775807, 1234567.891, 2.5, true, 'città', 'a ''quoted'' text', \
     '2024-03-05', '13:14:15', '2024-03-05 13:14:15.123456', '2024-03-05 13:14:15+00', \
     '\\xdeadbeef', '6f9619ff-8b86-d011-b42d-00c04fc964ff', '{\"a\": 1}'), \
    (2, -32768, -1, -0.001, -1e10, false, '', '', '1970-01-01', '00:00:00', \
     '1970-01-01 00:00:00', '1970-01-01 00:00:00+00', '\\x', \
     '00000000-0000-0000-0000-000000000000', '[]'), \
    (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)";

fn postgres_source() -> Arc<Session> {
    let p = postgres();
    exec_raw(&p, "DROP TABLE IF EXISTS it.xfer_pg");
    exec_raw(&p, PG_TABLE);
    exec_raw(&p, PG_ROWS);
    p
}

#[test]
#[ignore = "needs PostgreSQL and MySQL (scripts/integration-tests.py)"]
fn transfer_postgres_to_mysql_types() {
    let p = postgres_source();
    let my = mysql();
    try_raw(&my, "DROP TABLE IF EXISTS it.xfer_pg");
    copy(&p, "xfer_pg", &my, Some("it"));
    let mut failures = Failures::new();
    let types = target_types(&my, "xfer_pg");
    expect_types(
        &mut failures,
        &types,
        &[
            ("id", "int"),
            ("sm", "smallint"),
            ("bi", "bigint"),
            ("n", "decimal(10,3)"),
            ("dp", "double"),
            ("bo", "tinyint(1)"),
            ("vc", "varchar(30)"),
            ("tx", "longtext"),
            ("d", "date"),
            ("tm", "time"),
            ("ts", "datetime(6)"),
            ("tz", "datetime(6)"),
            ("by", "longblob"),
            ("u", "char(36)"),
            ("j", "json"),
        ],
    );
    let select = "SELECT CAST(sm AS CHAR), CAST(bi AS CHAR), CAST(n AS CHAR), CAST(dp AS CHAR), \
                  CAST(bo AS CHAR), vc, tx, CAST(d AS CHAR), CAST(tm AS CHAR), CAST(ts AS CHAR), \
                  CAST(tz AS CHAR), LOWER(HEX(`by`)), u, CAST(j AS CHAR) FROM it.xfer_pg WHERE id = ";
    expect_row(
        &mut failures,
        &my,
        &format!("{select}1"),
        &[
            Some("32767"),
            Some("9223372036854775807"),
            Some("1234567.891"),
            Some("2.5"),
            Some("1"),
            Some("città"),
            Some("a 'quoted' text"),
            Some("2024-03-05"),
            Some("13:14:15"),
            Some("2024-03-05 13:14:15.123456"),
            Some("2024-03-05 13:14:15.000000"),
            Some("deadbeef"),
            Some("6f9619ff-8b86-d011-b42d-00c04fc964ff"),
            Some("{\"a\": 1}"),
        ],
    );
    expect_row(
        &mut failures,
        &my,
        &format!("{select}2"),
        &[
            Some("-32768"),
            Some("-1"),
            Some("-0.001"),
            Some("-10000000000"),
            Some("0"),
            Some(""),
            Some(""),
            Some("1970-01-01"),
            Some("00:00:00"),
            Some("1970-01-01 00:00:00.000000"),
            Some("1970-01-01 00:00:00.000000"),
            Some(""),
            Some("00000000-0000-0000-0000-000000000000"),
            Some("[]"),
        ],
    );
    expect_row(&mut failures, &my, &format!("{select}3"), &[None; 14]);
    exec_raw(&my, "DROP TABLE it.xfer_pg");
    exec_raw(&p, "DROP TABLE it.xfer_pg");
    finish(failures);
}

#[test]
#[ignore = "needs MySQL and SQL Server (scripts/integration-tests.py)"]
fn transfer_mysql_to_mssql_types() {
    let my = mysql();
    let m = mssql();
    exec_raw(&my, "DROP TABLE IF EXISTS it.xfer_my");
    exec_raw(
        &my,
        "CREATE TABLE it.xfer_my (id int PRIMARY KEY, flag tinyint(1), ui int unsigned, \
         ub bigint unsigned, dec_ decimal(8,2), dbl double, dt datetime(6), d date, tm time, \
         vc varchar(20), tx text, bl blob, j json, bits bit(8), en enum('a','b'))",
    );
    exec_raw(
        &my,
        "INSERT INTO it.xfer_my VALUES \
         (1, 1, 4294967295, 18446744073709551615, 123456.78, 2.5, '2024-03-05 13:14:15.123456', \
          '2024-03-05', '13:14:15', 'città', 'text ✓', x'DEADBEEF', '{\"a\": 1}', b'10100101', 'b'), \
         (2, 0, 0, 0, -0.01, -1e10, '1970-01-01 00:00:00', '1970-01-01', '00:00:00', '', '', \
          x'', '[]', b'0', 'a'), \
         (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
    );
    try_raw(&m, "DROP TABLE IF EXISTS dbo.xfer_my");
    copy(&my, "xfer_my", &m, Some("dbo"));
    let mut failures = Failures::new();
    let types = target_types(&m, "xfer_my");
    expect_types(
        &mut failures,
        &types,
        &[
            ("id", "int"),
            ("flag", "bit"),
            ("ui", "bigint"),
            ("ub", "numeric(20"),
            ("dec_", "numeric(8"),
            ("dbl", "float"),
            ("dt", "datetime2"),
            ("d", "date"),
            ("tm", "time"),
            ("vc", "nvarchar(20)"),
            ("tx", "nvarchar"),
            ("bl", "varbinary"),
            ("j", "nvarchar"),
            // A bit field is read as its number.
            ("bits", "bigint"),
            ("en", "nvarchar"),
        ],
    );
    let select = "SELECT CONVERT(varchar(5), flag), CONVERT(varchar(30), ui), \
                  CONVERT(varchar(30), ub), CONVERT(varchar(30), dec_), CONVERT(varchar(30), CAST(dbl AS decimal(30, 4))), \
                  CONVERT(varchar(30), dt, 121), CONVERT(varchar(10), d, 23), \
                  CONVERT(varchar(8), tm, 108), vc, tx, CONVERT(varchar(20), bl, 2), j, \
                  CONVERT(varchar(20), bits), en FROM dbo.xfer_my WHERE id = ";
    expect_row(
        &mut failures,
        &m,
        &format!("{select}1"),
        &[
            Some("1"),
            Some("4294967295"),
            Some("18446744073709551615"),
            Some("123456.78"),
            Some("2.5000"),
            Some("2024-03-05 13:14:15.1234560"),
            Some("2024-03-05"),
            Some("13:14:15"),
            Some("città"),
            Some("text ✓"),
            Some("DEADBEEF"),
            Some("{\"a\": 1}"),
            Some("165"),
            Some("b"),
        ],
    );
    expect_row(
        &mut failures,
        &m,
        &format!("{select}2"),
        &[
            Some("0"),
            Some("0"),
            Some("0"),
            Some("-0.01"),
            Some("-10000000000.0000"),
            Some("1970-01-01 00:00:00.0000000"),
            Some("1970-01-01"),
            Some("00:00:00"),
            Some(""),
            Some(""),
            Some(""),
            Some("[]"),
            Some("0"),
            Some("a"),
        ],
    );
    expect_row(&mut failures, &m, &format!("{select}3"), &[None; 14]);
    exec_raw(&m, "DROP TABLE dbo.xfer_my");
    exec_raw(&my, "DROP TABLE it.xfer_my");
    finish(failures);
}

#[test]
#[ignore = "needs PostgreSQL (scripts/integration-tests.py)"]
fn transfer_postgres_to_sqlite_types() {
    let p = postgres_source();
    let dir = tempfile::tempdir().unwrap();
    let lite = local(
        Arc::new(gogosql_provider_sqlite::SqliteProvider),
        &dir,
        "copy.sqlite",
    );
    copy(&p, "xfer_pg", &lite, None);
    let mut failures = Failures::new();
    let types = target_types(&lite, "xfer_pg");
    expect_types(
        &mut failures,
        &types,
        &[
            ("id", "integer"),
            ("n", "numeric"),
            ("dp", "real"),
            ("bo", "integer"),
            ("ts", "text"),
            ("by", "blob"),
            ("u", "text"),
        ],
    );
    let select = "SELECT CAST(sm AS TEXT), CAST(bi AS TEXT), CAST(n AS TEXT), CAST(bo AS TEXT), \
                  vc, d, tm, ts, CASE WHEN \"by\" IS NOT NULL THEN lower(hex(\"by\")) END, u, j FROM xfer_pg WHERE id = ";
    expect_row(
        &mut failures,
        &lite,
        &format!("{select}1"),
        &[
            Some("32767"),
            Some("9223372036854775807"),
            Some("1234567.891"),
            Some("1"),
            Some("città"),
            Some("2024-03-05"),
            Some("13:14:15"),
            Some("2024-03-05 13:14:15.123456"),
            Some("deadbeef"),
            Some("6f9619ff-8b86-d011-b42d-00c04fc964ff"),
            Some("{\"a\": 1}"),
        ],
    );
    expect_row(&mut failures, &lite, &format!("{select}3"), &[None; 11]);
    exec_raw(&p, "DROP TABLE it.xfer_pg");
    finish(failures);
}

#[test]
#[ignore = "needs SQL Server (scripts/integration-tests.py)"]
fn transfer_mssql_to_duckdb_types() {
    let m = mssql_source();
    let dir = tempfile::tempdir().unwrap();
    let duck = local(
        Arc::new(gogosql_provider_duckdb::DuckDbProvider),
        &dir,
        "copy.duckdb",
    );
    copy(&m, "xfer_ms", &duck, None);
    let mut failures = Failures::new();
    let types = target_types(&duck, "xfer_ms");
    expect_types(
        &mut failures,
        &types,
        &[
            ("rv", "blob"),
            ("m", "decimal(19,4)"),
            ("d2", "timestamp"),
            ("nv", "varchar"),
            ("b", "boolean"),
            ("u", "uuid"),
            ("big", "bigint"),
            ("dto", "timestamp with time zone"),
        ],
    );
    let select = "SELECT octet_length(rv)::VARCHAR, m::VARCHAR, \
                  strftime(d2, '%Y-%m-%d %H:%M:%S.%f'), nv, b::VARCHAR, u::VARCHAR, \
                  big::VARCHAR, t::VARCHAR FROM xfer_ms WHERE id = ";
    expect_row(
        &mut failures,
        &duck,
        &format!("{select}1"),
        &[
            Some("8"),
            Some("922337203685477.5807"),
            Some("2024-03-05 13:14:15.123456"),
            Some("città ✓"),
            Some("true"),
            Some("6f9619ff-8b86-d011-b42d-00c04fc964ff"),
            Some("9223372036854775807"),
            Some("13:14:15"),
        ],
    );
    exec_raw(&m, "DROP TABLE dbo.xfer_ms");
    finish(failures);
}

/// Appends the rows of `source_table` into the existing `target_table`, whose `total` the target
/// computes itself: the copy must leave that column out (as the target's catalogue says), not
/// fail every INSERT.
fn append_into_generated(
    source: &Session,
    source_table: &str,
    target: &Session,
    target_schema: &str,
    target_table: &str,
) {
    let n = node(source, source_table);
    let definition = source.table_definition(&n).unwrap().unwrap();
    let mut map = db_copy::plan_table(
        &n,
        definition,
        Engine::of(&source.provider().id()),
        Engine::of(&target.provider().id()),
        Some(target_schema.to_string()),
    );
    map.target_name = target_table.to_string();
    let options = CopyOptions {
        mode: TargetMode::Append,
        batch_size: 2,
        ..CopyOptions::default()
    };
    let copy_target = db_copy::CopyTarget::open(target, &CancellationToken::none()).unwrap();
    let written = db_copy::copy_table(
        source,
        &copy_target,
        &map,
        &options,
        &CancellationToken::none(),
        &mut |_| {},
    )
    .unwrap_or_else(|e| panic!("append into {target_table}: {e}"));
    assert_eq!(written, 2);
}

#[test]
#[ignore = "needs PostgreSQL and SQL Server (scripts/integration-tests.py)"]
fn transfer_postgres_to_mssql_append_into_computed_column() {
    let p = postgres();
    let m = mssql();
    try_raw(&p, "DROP TABLE IF EXISTS it.gen_src_pg");
    exec_raw(
        &p,
        "CREATE TABLE it.gen_src_pg (id INT PRIMARY KEY, a INT, total INT)",
    );
    exec_raw(
        &p,
        "INSERT INTO it.gen_src_pg VALUES (1, 2, 99), (2, 5, 99)",
    );
    try_raw(&m, "DROP TABLE dbo.gen_dst_ms");
    exec_raw(
        &m,
        "CREATE TABLE dbo.gen_dst_ms (id INT PRIMARY KEY, a INT, total AS (a * 2))",
    );
    append_into_generated(&p, "gen_src_pg", &m, "dbo", "gen_dst_ms");
    let mut failures = Failures::new();
    expect_row(
        &mut failures,
        &m,
        "SELECT CAST(a AS VARCHAR(9)), CAST(total AS VARCHAR(9)) FROM dbo.gen_dst_ms WHERE id = 2",
        &[Some("5"), Some("10")],
    );
    exec_raw(&m, "DROP TABLE dbo.gen_dst_ms");
    exec_raw(&p, "DROP TABLE it.gen_src_pg");
    finish(failures);
}

#[test]
#[ignore = "needs SQL Server and PostgreSQL (scripts/integration-tests.py)"]
fn transfer_mssql_to_postgres_append_into_generated_column() {
    let m = mssql();
    let p = postgres();
    try_raw(&m, "DROP TABLE dbo.gen_src_ms");
    exec_raw(
        &m,
        "CREATE TABLE dbo.gen_src_ms (id INT PRIMARY KEY, a INT, total INT)",
    );
    exec_raw(
        &m,
        "INSERT INTO dbo.gen_src_ms VALUES (1, 2, 99), (2, 5, 99)",
    );
    try_raw(&p, "DROP TABLE IF EXISTS it.gen_dst_pg");
    exec_raw(
        &p,
        "CREATE TABLE it.gen_dst_pg (id INT PRIMARY KEY, a INT, \
         total INT GENERATED ALWAYS AS (a * 2) STORED)",
    );
    append_into_generated(&m, "gen_src_ms", &p, "it", "gen_dst_pg");
    let mut failures = Failures::new();
    expect_row(
        &mut failures,
        &p,
        "SELECT a::text, total::text FROM it.gen_dst_pg WHERE id = 2",
        &[Some("5"), Some("10")],
    );
    exec_raw(&p, "DROP TABLE it.gen_dst_pg");
    exec_raw(&m, "DROP TABLE dbo.gen_src_ms");
    finish(failures);
}
