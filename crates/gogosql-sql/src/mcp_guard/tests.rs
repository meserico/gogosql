use super::*;
use gogosql_abstractions::McpMode;

/// The engines' own lexical rules, the values their dialects hand out (one source).
fn options(engine: McpEngine) -> SplitterOptions {
    match engine {
        McpEngine::PostgreSql => SplitterOptions::postgresql(),
        McpEngine::SqlServer => SplitterOptions::sqlserver(),
        McpEngine::MySql => SplitterOptions::mysql(true),
        McpEngine::Oracle => SplitterOptions::oracle(),
        McpEngine::Sqlite => SplitterOptions::sqlite(),
        McpEngine::DuckDb => SplitterOptions::duckdb(),
        McpEngine::Odbc => SplitterOptions::for_dbms("Unknown DBMS", '"'),
        McpEngine::Other => SplitterOptions::ansi(),
    }
}

fn req(engine: McpEngine, sql: &str) -> Requirement {
    classify(sql, engine, &options(engine))
}

fn check(engine: McpEngine, mode: McpMode, sql: &str) -> Result<(), Refusal> {
    req(engine, sql).check(mode.preset(), false, engine)
}

fn ok(engine: McpEngine, mode: McpMode, sql: &str) {
    assert_eq!(
        check(engine, mode, sql),
        Ok(()),
        "{engine:?} {mode:?}: {sql}"
    );
}

fn refused(engine: McpEngine, mode: McpMode, sql: &str) -> Refusal {
    check(engine, mode, sql).expect_err(sql)
}

fn needs(engine: McpEngine, sql: &str, power: P) {
    assert!(
        req(engine, sql).powers.has(power),
        "{sql} should need {power:?}"
    );
}

fn lacks(engine: McpEngine, sql: &str, power: P) {
    assert!(
        !req(engine, sql).powers.has(power),
        "{sql} should not need {power:?}"
    );
}

use McpEngine::*;
use McpMode::*;

const ALL_ENGINES: [McpEngine; 7] = [PostgreSql, SqlServer, MySql, Oracle, Sqlite, DuckDb, Odbc];

#[test]
fn builtins_are_sorted() {
    assert!(BUILTINS.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn reads_pass_read_only_everywhere() {
    for e in ALL_ENGINES {
        ok(
            e,
            ReadOnly,
            "SELECT a, COUNT(*) FROM t WHERE b IN (1, 2) GROUP BY a",
        );
        ok(e, ReadOnly, "WITH x AS (SELECT 1 AS a) SELECT * FROM x");
        ok(e, ReadOnly, "SELECT * FROM t -- DELETE FROM t\n");
        ok(e, ReadOnly, "SELECT 'DROP TABLE t; DELETE FROM t' AS s");
        ok(e, ReadOnly, "/* UPDATE t SET a = 1 */ SELECT 1");
        ok(
            e,
            ReadOnly,
            "SELECT CAST(a AS DECIMAL(10, 2)), COALESCE(b, 0) FROM t",
        );
        ok(
            e,
            ReadOnly,
            "SELECT ROW_NUMBER() OVER (PARTITION BY a ORDER BY b) FROM t",
        );
    }
    ok(PostgreSql, ReadOnly, "SELECT a::numeric(10,2) FROM t");
    ok(
        PostgreSql,
        ReadOnly,
        "WITH x(a, b) AS (SELECT 1, 2) SELECT * FROM x",
    );
    ok(
        SqlServer,
        ReadOnly,
        "SELECT CONVERT(VARCHAR(10), GETDATE()) FROM [dbo].[t]",
    );
    ok(MySql, ReadOnly, "SHOW TABLES");
    ok(MySql, ReadOnly, "SELECT a INTO @v FROM t");
    ok(Sqlite, ReadOnly, "PRAGMA table_info(t)");
    ok(DuckDb, ReadOnly, "FROM t");
    ok(DuckDb, ReadOnly, "EXPLAIN SELECT 1");
}

#[test]
fn every_write_is_refused_read_only_and_names_the_power() {
    let cases: &[(&str, P)] = &[
        ("INSERT INTO t (a) VALUES (1)", P::Insert),
        ("UPDATE t SET a = 1", P::Update),
        ("DELETE FROM t", P::Delete),
        (
            "MERGE INTO t USING s ON (t.a = s.a) WHEN MATCHED THEN UPDATE SET b = 1",
            P::Merge,
        ),
        ("TRUNCATE TABLE t", P::Truncate),
        ("CREATE TABLE t (a INT)", P::Create),
        ("ALTER TABLE t ADD b INT", P::Alter),
        ("DROP TABLE t", P::Drop),
        ("GRANT SELECT ON t TO u", P::Security),
        ("REVOKE SELECT ON t FROM u", P::Security),
    ];
    for e in ALL_ENGINES {
        for (sql, power) in cases {
            match refused(e, ReadOnly, sql) {
                Refusal::Missing(m) => assert!(m.contains(power), "{e:?} {sql}: {m:?}"),
                other => panic!("{e:?} {sql}: {other:?}"),
            }
        }
    }
}

#[test]
fn read_write_allows_data_and_ddl_but_not_admin() {
    for e in ALL_ENGINES {
        ok(e, ReadWrite, "INSERT INTO t (a) VALUES (1)");
        ok(e, ReadWrite, "UPDATE t SET a = 1 WHERE b = 2");
        ok(
            e,
            ReadWrite,
            "CREATE TABLE t (a INT PRIMARY KEY, b INT REFERENCES u (id) ON DELETE CASCADE)",
        );
        ok(e, ReadWrite, "DROP TABLE t");
        assert!(matches!(
            refused(e, ReadWrite, "GRANT SELECT ON t TO u"),
            Refusal::Missing(_)
        ));
    }
    ok(PostgreSql, ReadWrite, "BEGIN");
    ok(PostgreSql, ReadWrite, "COMMIT");
    refused(PostgreSql, ReadWrite, "VACUUM t");
    refused(PostgreSql, ReadWrite, "DROP DATABASE d");
    refused(SqlServer, ReadWrite, "BACKUP DATABASE d TO DISK = 'x'");
}

#[test]
fn hidden_writes_are_found() {
    // A data-modifying CTE.
    needs(
        PostgreSql,
        "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
        P::Delete,
    );
    // SELECT INTO creates a table.
    needs(PostgreSql, "SELECT * INTO t2 FROM t", P::Create);
    needs(SqlServer, "SELECT * INTO #tmp FROM t", P::Create);
    needs(DuckDb, "SELECT * INTO t2 FROM t", P::Insert);
    // A T-SQL batch without semicolons.
    needs(SqlServer, "SELECT 1 DELETE FROM t", P::Delete);
    needs(SqlServer, "IF 1 = 1 DROP TABLE t", P::Drop);
    // Several statements.
    needs(MySql, "SELECT 1; UPDATE t SET a = 1", P::Update);
    // EXPLAIN ANALYZE runs the statement.
    needs(PostgreSql, "EXPLAIN ANALYZE DELETE FROM t", P::Delete);
    // Locking reads need row locking, not UPDATE.
    needs(PostgreSql, "SELECT * FROM t FOR UPDATE", P::RowLocking);
    // Upserts.
    needs(
        PostgreSql,
        "INSERT INTO t VALUES (1) ON CONFLICT (a) DO UPDATE SET b = 1",
        P::Merge,
    );
    needs(
        MySql,
        "INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE b = 1",
        P::Merge,
    );
    needs(MySql, "REPLACE INTO t VALUES (1)", P::Delete);
    // Files.
    needs(MySql, "SELECT * FROM t INTO OUTFILE '/tmp/x'", P::Files);
    needs(PostgreSql, "SELECT pg_read_file('/etc/passwd')", P::Files);
    needs(DuckDb, "SELECT * FROM read_csv('x.csv')", P::Files);
    // Sequences.
    needs(PostgreSql, "SELECT nextval('s')", P::Update);
    // FK actions are not deletes.
    lacks(
        PostgreSql,
        "ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES u (id) ON DELETE CASCADE",
        P::Delete,
    );
}

#[test]
fn literals_comments_and_quoted_names_are_not_keywords() {
    lacks(
        PostgreSql,
        r#"SELECT "delete", 'drop' FROM "update""#,
        P::Delete,
    );
    lacks(SqlServer, "SELECT [drop] FROM [delete]", P::Drop);
    lacks(MySql, "SELECT `delete` FROM t # DROP TABLE t\n", P::Drop);
    lacks(PostgreSql, "SELECT $$ DROP TABLE t $$", P::Drop);
    lacks(Oracle, "SELECT q'[x]' FROM dual", P::Drop);
}

#[test]
fn procedures_are_refused_in_every_mode() {
    let cases: &[(McpEngine, &str)] = &[
        (SqlServer, "EXEC dbo.do_things"),
        (SqlServer, "EXECUTE do_things @a = 1"),
        (SqlServer, "EXEC @rc = dbo.do_things"),
        (SqlServer, "SELECT 1 EXEC dbo.p"),
        (PostgreSql, "CALL do_things()"),
        (PostgreSql, "DO $$ BEGIN DELETE FROM t; END $$"),
        (MySql, "CALL do_things(1)"),
        (DuckDb, "CALL do_things()"),
        (Oracle, "CALL do_things()"),
        (Oracle, "EXEC do_things"),
        (Oracle, "BEGIN do_things; END;"),
        (Oracle, "DECLARE x NUMBER; BEGIN x := 1; END;"),
        (Odbc, "{call do_things(?)}"),
        (Odbc, "CALL do_things"),
        (Odbc, "EXEC do_things"),
    ];
    for (e, sql) in cases {
        for mode in [ReadOnly, ReadWrite, Administrator] {
            assert_eq!(
                check(*e, mode, sql),
                Err(Refusal::Procedure),
                "{e:?} {mode:?} {sql}"
            );
        }
        let r = req(*e, sql);
        assert!(r.procedure, "{sql}");
        assert_eq!(
            r.check(McpPowers::ALL, true, *e),
            Ok(()),
            "{sql} with the option on"
        );
        assert!(matches!(
            r.check(ReadOnly.preset(), true, *e),
            Err(Refusal::Missing(_))
        ));
    }
}

#[test]
fn dynamic_sql_needs_every_power_and_the_option() {
    let cases: &[(McpEngine, &str)] = &[
        (SqlServer, "EXEC sp_executesql N'DELETE FROM t'"),
        (SqlServer, "EXEC ('DROP TABLE t')"),
        (SqlServer, "EXECUTE 'DROP TABLE t'"),
        (PostgreSql, "PREPARE p AS DELETE FROM t"),
        (PostgreSql, "EXECUTE p"),
        (PostgreSql, "SELECT dblink_exec('x', 'DELETE FROM t')"),
        (Oracle, "BEGIN EXECUTE IMMEDIATE 'DROP TABLE t'; END;"),
        (MySql, "PREPARE s FROM 'DROP TABLE t'"),
    ];
    for (e, sql) in cases {
        let r = req(*e, sql);
        assert!(r.dynamic, "{sql}");
        assert!(r.powers.contains(McpPowers::ALL), "{sql}");
        assert_eq!(r.check(McpPowers::ALL, false, *e), Err(Refusal::Procedure));
        // Every general power is not enough: the string may call engine-specific ones.
        assert!(matches!(
            r.check(McpPowers::GENERAL, true, *e),
            Err(Refusal::Missing(_))
        ));
        let mut most = McpPowers::GENERAL;
        most.set(P::Files, false);
        assert!(matches!(r.check(most, true, *e), Err(Refusal::Missing(_))));
    }
}

#[test]
fn read_only_system_procedures_pass() {
    ok(SqlServer, ReadOnly, "EXEC sp_help 't'");
    ok(SqlServer, ReadOnly, "EXEC sp_who2");
    ok(SqlServer, ReadOnly, "sp_configure");
    assert_eq!(
        check(
            SqlServer,
            Administrator,
            "EXEC sp_configure 'xp_cmdshell', 1"
        ),
        Err(Refusal::Procedure)
    );
    let r = req(SqlServer, "EXEC sp_configure 'show advanced options', 1");
    assert!(r.powers.has(P::MsSpConfigure));
    let r = req(SqlServer, "EXEC master..xp_cmdshell 'dir'");
    assert!(r.powers.has(P::MsXpCmdshell) && r.procedure);
}

#[test]
fn functions_need_the_function_power() {
    let r = req(PostgreSql, "SELECT my_schema.my_func(1), upper(a) FROM t");
    assert!(r.powers.has(P::ExecuteFunctions));
    assert_eq!(r.functions, vec!["MY_SCHEMA.MY_FUNC".to_string()]);
    assert!(matches!(
        r.check(ReadOnly.preset(), false, PostgreSql),
        Err(Refusal::Missing(m)) if m == vec![P::ExecuteFunctions]
    ));
    assert_eq!(r.check(ReadWrite.preset(), false, PostgreSql), Ok(()));
    assert!(
        r.is_read(),
        "a function call alone runs in a read-only transaction"
    );
    lacks(
        PostgreSql,
        "SELECT count(*), max(a) FROM t",
        P::ExecuteFunctions,
    );
    lacks(
        PostgreSql,
        "INSERT INTO s.t(a, b) VALUES (1, 2)",
        P::ExecuteFunctions,
    );
    // A view runs its query whenever it is read.
    needs(
        PostgreSql,
        "CREATE VIEW v AS SELECT f(a) FROM t",
        P::ExecuteFunctions,
    );
    needs(Oracle, "SELECT pkg.f(1) FROM dual", P::ExecuteFunctions);
}

#[test]
fn creating_routines_does_not_run_them() {
    let r = req(
        PostgreSql,
        "CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$ BEGIN DELETE FROM t; RETURN 1; END $$",
    );
    assert!(!r.procedure && !r.dynamic);
    assert!(r.powers.has(P::Create) && r.powers.has(P::Alter) && !r.powers.has(P::Delete));
    let r = req(
        Oracle,
        "CREATE OR REPLACE PROCEDURE p AS BEGIN EXECUTE IMMEDIATE 'DROP TABLE t'; END;",
    );
    assert!(!r.procedure && !r.dynamic, "{r:?}");
    let r = req(SqlServer, "CREATE PROCEDURE p AS BEGIN DELETE FROM t END");
    assert!(!r.procedure && !r.powers.has(P::Delete));
    needs(PostgreSql, "CREATE USER bob", P::Security);
    needs(
        SqlServer,
        "CREATE LOGIN bob WITH PASSWORD = 'x'",
        P::Security,
    );
    needs(PostgreSql, "CREATE EXTENSION plpython3u", P::ServerConfig);
}

#[test]
fn engine_specific_powers() {
    needs(PostgreSql, "DROP DATABASE d", P::PgDropDatabase);
    needs(PostgreSql, "DROP DATABASE IF EXISTS d", P::PgDropDatabase);
    needs(
        PostgreSql,
        "ALTER SYSTEM SET work_mem = '1GB'",
        P::PgAlterSystem,
    );
    needs(
        PostgreSql,
        "SELECT pg_terminate_backend(123)",
        P::PgTerminateBackend,
    );
    needs(PostgreSql, "COPY t TO PROGRAM 'rm -rf /'", P::PgCopyProgram);
    needs(DuckDb, "COPY FROM DATABASE src TO main", P::Create);
    needs(DuckDb, "COPY FROM DATABASE src TO main", P::Insert);
    needs(PostgreSql, "COPY t FROM '/tmp/x.csv'", P::Files);
    lacks(PostgreSql, "COPY t TO STDOUT", P::Files);
    needs(SqlServer, "DROP DATABASE d", P::MsDropDatabase);
    needs(SqlServer, "SHUTDOWN WITH NOWAIT", P::MsShutdown);
    needs(SqlServer, "DBCC FREEPROCCACHE", P::MsDbccWrite);
    lacks(SqlServer, "DBCC CHECKDB", P::MsDbccWrite);
    needs(SqlServer, "DBCC CHECKDB", P::Maintenance);
    needs(
        SqlServer,
        "RESTORE DATABASE d FROM DISK = 'x'",
        P::MsBackupRestore,
    );
    needs(SqlServer, "KILL 52", P::Sessions);
    needs(SqlServer, "RECONFIGURE", P::MsSpConfigure);
    needs(SqlServer, "BULK INSERT t FROM 'c:\\x.csv'", P::Files);
    needs(MySql, "DROP DATABASE d", P::MyDropDatabase);
    needs(MySql, "DROP SCHEMA d", P::MyDropDatabase);
    needs(MySql, "SET GLOBAL max_connections = 10", P::MySetGlobal);
    needs(MySql, "SET @@GLOBAL.max_connections = 10", P::MySetGlobal);
    needs(MySql, "LOAD DATA INFILE 'x' INTO TABLE t", P::MyLoadData);
    needs(MySql, "FLUSH PRIVILEGES", P::MyFlush);
    needs(MySql, "KILL 12", P::MyKill);
    needs(MySql, "OPTIMIZE TABLE t", P::Maintenance);
    needs(Oracle, "DROP USER bob CASCADE", P::OraDropUserCascade);
    lacks(Oracle, "DROP USER bob", P::OraDropUserCascade);
    needs(Oracle, "PURGE RECYCLEBIN", P::OraPurge);
    needs(Oracle, "FLASHBACK TABLE t TO BEFORE DROP", P::OraFlashback);
    needs(Oracle, "ALTER SYSTEM KILL SESSION '1,2'", P::OraAlterSystem);
    needs(Oracle, "ALTER SYSTEM KILL SESSION '1,2'", P::Sessions);
    needs(Oracle, "SHUTDOWN IMMEDIATE", P::OraShutdown);
    needs(Sqlite, "ATTACH DATABASE 'x.db' AS x", P::LiteAttach);
    needs(Sqlite, "VACUUM INTO 'x.db'", P::LiteVacuumInto);
    needs(Sqlite, "VACUUM", P::Maintenance);
    needs(Sqlite, "PRAGMA journal_mode = WAL", P::LitePragmaWrite);
    needs(Sqlite, "PRAGMA foreign_keys(1)", P::LitePragmaWrite);
    needs(Sqlite, "PRAGMA foreign_keys", P::ReadMetadata);
    needs(DuckDb, "ATTACH 'x.duckdb' AS x", P::DuckAttach);
    needs(
        DuckDb,
        "COPY t TO 'x.parquet' (FORMAT PARQUET)",
        P::DuckCopyTo,
    );
    needs(DuckDb, "INSTALL httpfs", P::DuckExtensions);
    needs(DuckDb, "LOAD httpfs", P::DuckExtensions);
    needs(DuckDb, "FORCE INSTALL httpfs", P::DuckExtensions);
    needs(DuckDb, "EXPORT DATABASE 'dir'", P::DuckFileWrite);
    // Engine powers are only in Administrator.
    refused(PostgreSql, ReadWrite, "ALTER SYSTEM SET work_mem = '1GB'");
    ok(
        PostgreSql,
        Administrator,
        "ALTER SYSTEM SET work_mem = '1GB'",
    );
}

#[test]
fn transactions_and_session_settings() {
    needs(PostgreSql, "SET TRANSACTION READ WRITE", P::Transactions);
    needs(
        PostgreSql,
        "SET default_transaction_read_only = off",
        P::Transactions,
    );
    needs(
        PostgreSql,
        "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
        P::Transactions,
    );
    needs(PostgreSql, "RESET ALL", P::Transactions);
    needs(MySql, "SET autocommit = 1", P::Transactions);
    needs(PostgreSql, "SET ROLE admin", P::Security);
    needs(PostgreSql, "SET SESSION ROLE admin", P::Security);
    needs(PostgreSql, "SET LOCAL ROLE admin", P::Security);
    needs(PostgreSql, "SET SESSION AUTHORIZATION admin", P::Security);
    needs(MySql, "SET PASSWORD FOR 'app'@'%' = 'x'", P::Security);
    needs(MySql, "SET DEFAULT ROLE ALL TO u", P::Security);
    needs(
        PostgreSql,
        "SET \"default_transaction_read_only\" = off",
        P::Transactions,
    );
    needs(
        MySql,
        "SET @@SESSION.transaction_read_only = 0",
        P::Transactions,
    );
    needs(MySql, "SET @@transaction_read_only = 0", P::Transactions);
    needs(
        MySql,
        "SET SESSION transaction_read_only = 0",
        P::Transactions,
    );
    refused(PostgreSql, ReadOnly, "SET LOCAL ROLE admin");
    refused(MySql, ReadOnly, "SET PASSWORD FOR 'app'@'%' = 'x'");
    // A search path can make a user function answer to a built-in's name.
    assert_eq!(
        refused(PostgreSql, ReadOnly, "SET search_path = public"),
        Refusal::Missing(vec![P::ExecuteFunctions])
    );
    ok(PostgreSql, ReadWrite, "SET search_path = public");
    ok(SqlServer, ReadOnly, "SET NOCOUNT ON");
    needs(SqlServer, "SET IDENTITY_INSERT t ON", P::Insert);
    needs(SqlServer, "BEGIN TRANSACTION", P::Transactions);
    lacks(SqlServer, "BEGIN SELECT 1 END", P::Transactions);
    needs(PostgreSql, "BEGIN", P::Transactions);
    needs(Oracle, "COMMIT", P::Transactions);
    needs(MySql, "LOCK TABLES t WRITE", P::Transactions);
}

#[test]
fn unknown_statements_fail_closed() {
    // T-SQL runs a procedure named alone at the start of a batch.
    assert_eq!(
        check(SqlServer, Administrator, "FROBNICATE everything"),
        Err(Refusal::Procedure)
    );
    for e in ALL_ENGINES
        .into_iter()
        .filter(|e| !matches!(e, SqlServer | Odbc))
    {
        assert!(
            matches!(
                check(e, Administrator, "FROBNICATE everything"),
                Err(Refusal::Unrecognised(w)) if w == "FROBNICATE"
            ),
            "{e:?}: {:?}",
            check(e, Administrator, "FROBNICATE everything")
        );
    }
    // ODBC: only the generic power lets an unknown statement through.
    assert!(matches!(
        check(Odbc, ReadWrite, "FROBNICATE x"),
        Err(Refusal::Unrecognised(_))
    ));
    let r = req(Odbc, "FROBNICATE everything");
    let mut p = McpPowers::EMPTY;
    p.set(P::OdbcGeneric, true);
    assert_eq!(r.check(p, false, Odbc), Ok(()));
    assert!(r.check(p, false, PostgreSql).is_err());
    assert!(matches!(
        check(PostgreSql, Administrator, "; ;"),
        Ok(()) | Err(_)
    ));
}

#[test]
fn read_detection_for_read_only_transactions() {
    assert!(req(PostgreSql, "SELECT 1").is_read());
    assert!(!req(PostgreSql, "DELETE FROM t").is_read());
    assert!(!req(PostgreSql, "CALL p()").is_read());
    assert!(!req(PostgreSql, "BEGIN").is_read());
}

#[test]
fn locking_reads_need_row_locking_only() {
    let cases: &[(McpEngine, &str)] = &[
        (PostgreSql, "SELECT * FROM t FOR UPDATE"),
        (PostgreSql, "SELECT * FROM t FOR NO KEY UPDATE"),
        (PostgreSql, "SELECT * FROM t FOR SHARE"),
        (PostgreSql, "SELECT * FROM t FOR KEY SHARE SKIP LOCKED"),
        (MySql, "SELECT * FROM t WHERE id = 1 FOR UPDATE"),
        (MySql, "SELECT * FROM t LOCK IN SHARE MODE"),
        (Oracle, "SELECT * FROM t FOR UPDATE NOWAIT"),
        (
            SqlServer,
            "SELECT * FROM t WITH (UPDLOCK, ROWLOCK) WHERE id = 1",
        ),
        (SqlServer, "SELECT * FROM t WITH (XLOCK)"),
    ];
    for (e, sql) in cases {
        let r = req(*e, sql);
        assert!(r.row_lock, "{e:?} {sql}");
        for p in [P::Update, P::Merge, P::Insert, P::Delete] {
            assert!(!r.powers.has(p), "{e:?} {sql} should not need {p:?}");
        }
        assert!(!r.writes(), "{sql}");
        assert!(
            !r.is_read(),
            "{sql}: no read-only transaction around a locking read"
        );
        ok(*e, ReadWrite, sql);
        ok(*e, Administrator, sql);
        assert_eq!(
            refused(*e, ReadOnly, sql),
            Refusal::Missing(vec![P::RowLocking]),
            "{e:?} {sql}"
        );
    }
    // Upserts still need MERGE, plain reads take no lock.
    needs(
        MySql,
        "INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE b = 1",
        P::Merge,
    );
    assert!(!req(PostgreSql, "SELECT 'FOR UPDATE' FROM t").row_lock);
    assert!(!req(PostgreSql, "SELECT share FROM t").row_lock);
}

#[test]
fn alter_table_drops_need_alter_and_drop() {
    for sql in [
        "ALTER TABLE t DROP COLUMN c",
        "ALTER TABLE t DROP CONSTRAINT t_pk",
        "ALTER TABLE t DROP c",
    ] {
        needs(PostgreSql, sql, P::Alter);
        needs(PostgreSql, sql, P::Drop);
    }
    needs(MySql, "ALTER TABLE t DROP INDEX i", P::Drop);
    needs(SqlServer, "ALTER TABLE t DROP CONSTRAINT df_x", P::Drop);
    for sql in [
        "ALTER TABLE t ALTER COLUMN c DROP DEFAULT",
        "ALTER TABLE t ALTER COLUMN c DROP NOT NULL",
        "ALTER TABLE t ADD COLUMN c int",
    ] {
        needs(PostgreSql, sql, P::Alter);
        lacks(PostgreSql, sql, P::Drop);
    }
    // Read-write holds both; a custom mode without DROP refuses the drop only.
    ok(PostgreSql, ReadWrite, "ALTER TABLE t DROP COLUMN c");
    let mut p = ReadWrite.preset();
    p.set(P::Drop, false);
    let r = req(PostgreSql, "ALTER TABLE t DROP COLUMN c");
    assert_eq!(
        r.check(p, false, PostgreSql),
        Err(Refusal::Missing(vec![P::Drop]))
    );
    assert_eq!(
        req(PostgreSql, "ALTER TABLE t ADD COLUMN c int").check(p, false, PostgreSql),
        Ok(())
    );
}

#[test]
fn sql_server_bare_names_are_resolved_with_the_catalog() {
    // Before the lookup a bare name counts as a procedure call.
    let r = req(SqlServer, "dbo.do_things 1, 2");
    assert!(r.procedure);
    assert_eq!(r.bare_calls, vec!["dbo.do_things".to_string()]);
    // A procedure (P, X, PC): stays a procedure, refused without the option in every mode.
    let mut proc_ = r.clone();
    proc_.resolve_bare_calls(|_| Some(true));
    assert_eq!(proc_.unrecognised, None);
    for mode in [ReadOnly, ReadWrite, Administrator] {
        assert_eq!(
            proc_.check(mode.preset(), false, SqlServer),
            Err(Refusal::Procedure)
        );
    }
    assert_eq!(proc_.check(McpPowers::ALL, true, SqlServer), Ok(()));
    // Not a procedure (or nothing at all): an unrecognised statement, refused even with the option.
    let mut unknown = req(SqlServer, "FROBNICATE everything");
    unknown.resolve_bare_calls(|_| Some(false));
    assert_eq!(
        unknown.check(McpPowers::ALL, true, SqlServer),
        Err(Refusal::Unrecognised("FROBNICATE".into()))
    );
    // A failed lookup fails closed.
    let mut failed = req(SqlServer, "dbo.p");
    failed.resolve_bare_calls(|_| None);
    assert!(matches!(
        failed.check(McpPowers::ALL, true, SqlServer),
        Err(Refusal::Unrecognised(_))
    ));
    // EXEC and known read-only system procedures are not bare calls.
    assert!(req(SqlServer, "EXEC dbo.p").bare_calls.is_empty());
    assert!(req(SqlServer, "sp_help 't'").bare_calls.is_empty());
    assert!(req(SqlServer, "SELECT 1").bare_calls.is_empty());
}

#[test]
fn procedures_need_the_option_in_every_mode_including_administrator() {
    for (e, sql) in [
        (SqlServer, "EXEC dbo.p"),
        (PostgreSql, "CALL p()"),
        (MySql, "CALL p()"),
        (Oracle, "BEGIN p; END;"),
        (DuckDb, "CALL p()"),
        (Odbc, "{call p}"),
    ] {
        let r = req(e, sql);
        for powers in [
            ReadOnly.preset(),
            ReadWrite.preset(),
            Administrator.preset(),
            McpPowers::ALL,
        ] {
            assert_eq!(r.check(powers, false, e), Err(Refusal::Procedure), "{sql}");
        }
        // The option alone is not enough without the powers the call needs.
        assert!(matches!(
            r.check(ReadOnly.preset(), true, e),
            Err(Refusal::Missing(_))
        ));
        assert_eq!(r.check(Administrator.preset(), true, e), Ok(()), "{sql}");
    }
}

#[test]
fn malformed_statements_never_panic() {
    for sql in [
        "(",
        "((",
        "{",
        "ALTER OR",
        "CREATE OR",
        "DROP OR",
        "EXEC @x =",
        "SELECT a FOR KEY",
    ] {
        for e in [PostgreSql, SqlServer, MySql, Oracle, Sqlite, DuckDb, Odbc] {
            let _ = classify_unguarded(sql, e, &options(e));
        }
    }
    assert!(req(PostgreSql, "(").unrecognised.is_some());
}

/// Fuzz-style: every prefix, and random token sequences, of a set of statements never panic.
#[test]
fn random_and_truncated_token_sequences_never_panic() {
    let corpus = [
        "CREATE OR REPLACE TABLE t AS SELECT pg_read_file('x') FROM \"a\".\"b\"(1)",
        "ALTER TABLE t DROP COLUMN c, ALTER COLUMN d DROP DEFAULT",
        "WITH x(a) AS (SELECT 1) SELECT * FROM x FOR NO KEY UPDATE",
        "EXEC @rc = [master]..[xp_cmdshell] 'dir'; SELECT * INTO OUTFILE '/tmp/x'",
        "SET @@SESSION.transaction_read_only = 0; PRAGMA main.table_info(t)",
        "CREATE INDEX i ON t USING gin (f(a)) WHERE g(b)",
    ];
    let words: Vec<&str> = corpus
        .iter()
        .flat_map(|s| s.split(' '))
        .chain([
            "(", ")", ",", ".", "::", "=", "'f'", "\"q\"", "OR", "AS", "IF",
        ])
        .collect();
    for e in [PostgreSql, SqlServer, MySql, Oracle, Sqlite, DuckDb, Odbc] {
        let o = options(e);
        for sql in corpus {
            for (end, _) in sql.char_indices() {
                let _ = classify_unguarded(&sql[..end], e, &o);
            }
        }
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..2000 {
            let mut sql = String::new();
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            for k in 0..(seed % 12) {
                let pick = (seed.rotate_left(k as u32 * 5) as usize) % words.len();
                sql.push_str(words[pick]);
                sql.push(' ');
            }
            let _ = classify_unguarded(&sql, e, &o);
        }
    }
}

#[test]
fn quoted_and_qualified_function_names_are_classified() {
    needs(
        PostgreSql,
        "SELECT \"pg_read_file\"('/etc/passwd')",
        P::Files,
    );
    needs(
        PostgreSql,
        "SELECT pg_catalog.\"pg_read_file\"('/etc/passwd')",
        P::Files,
    );
    needs(MySql, "SELECT `load_file`('/etc/passwd')", P::Files);
    assert!(req(PostgreSql, "SELECT \"dblink_exec\"('c', 'DROP TABLE t')").dynamic);
    needs(PostgreSql, "SELECT \"my_fn\"(1)", P::ExecuteFunctions);
    refused(
        PostgreSql,
        ReadOnly,
        "SELECT \"pg_read_file\"('/etc/passwd')",
    );
}

#[test]
fn a_qualified_user_function_named_like_a_builtin_is_a_user_function() {
    let r = req(Oracle, "SELECT app.lower(name) FROM dual");
    assert!(r.powers.has(P::ExecuteFunctions));
    assert_eq!(r.functions, ["APP.LOWER"]);
    lacks(
        PostgreSql,
        "SELECT pg_catalog.lower('A')",
        P::ExecuteFunctions,
    );
    lacks(PostgreSql, "SELECT lower('A')", P::ExecuteFunctions);
}

#[test]
fn queries_of_ctas_views_and_indexes_are_scanned() {
    needs(
        PostgreSql,
        "CREATE TABLE x AS SELECT pg_read_file('/etc/passwd')",
        P::Files,
    );
    needs(
        PostgreSql,
        "CREATE MATERIALIZED VIEW m AS SELECT pg_read_file('/x')",
        P::Files,
    );
    needs(
        PostgreSql,
        "CREATE VIEW v AS SELECT pg_read_file('/x')",
        P::Files,
    );
    assert!(
        req(
            PostgreSql,
            "CREATE TABLE x AS SELECT dblink_exec('c', 'DROP TABLE t')"
        )
        .dynamic
    );
    needs(
        DuckDb,
        "CREATE TABLE t AS SELECT * FROM read_csv('/x.csv')",
        P::Files,
    );
    needs(
        PostgreSql,
        "CREATE INDEX i ON t (my_fn(a))",
        P::ExecuteFunctions,
    );
    // Column definitions are not calls.
    lacks(
        PostgreSql,
        "CREATE TABLE t (id INT, n VARCHAR(10), UNIQUE (n), CHECK (id > 0))",
        P::ExecuteFunctions,
    );
    lacks(
        PostgreSql,
        "CREATE INDEX i ON t USING gin (a)",
        P::ExecuteFunctions,
    );
}

#[test]
fn duckdb_file_literals_in_from_need_files() {
    for sql in [
        "SELECT * FROM '/home/u/.ssh/id_rsa'",
        "SELECT * FROM t JOIN 'data.parquet' USING (id)",
        "SELECT * FROM t, 's3://b/k.csv'",
        "FROM 'x.csv'",
        "DESCRIBE 'x.csv'",
        "SUMMARIZE 'x.csv'",
        "SELECT * FROM (SELECT * FROM 'x.csv')",
    ] {
        needs(DuckDb, sql, P::Files);
    }
    lacks(DuckDb, "SELECT 'a', 'b' FROM t WHERE x = 'y'", P::Files);
}

#[test]
fn mysql_table_into_outfile_needs_files() {
    needs(MySql, "TABLE t INTO OUTFILE '/tmp/x'", P::Files);
}

#[test]
fn exec_reads_a_quoted_procedure_name() {
    needs(SqlServer, "EXEC [xp_cmdshell] 'dir'", P::MsXpCmdshell);
    needs(
        SqlServer,
        "EXEC [master]..[xp_cmdshell] 'dir'",
        P::MsXpCmdshell,
    );
}

/// Every lexing vector where the server reads code that a careless lexer takes for a comment or
/// a string: each must be refused in read-only mode.
#[test]
fn mysql_text_is_lexed_as_the_server_reads_it() {
    // `--` without a space is minus minus: the DROP runs.
    needs(MySql, "SELECT 5--1; DROP TABLE t", P::Drop);
    refused(MySql, ReadOnly, "SELECT 5--1; DROP TABLE t");
    // `-- ` with a space is a comment.
    lacks(MySql, "SELECT 5 -- ; DROP TABLE t", P::Drop);
    // Executable comments are code, versioned or not, MySQL or MariaDB.
    needs(
        MySql,
        "SELECT 1 /*! , LOAD_FILE('/etc/passwd') */",
        P::Files,
    );
    needs(MySql, "SELECT 1 /*!; DROP DATABASE prod */", P::Drop);
    // Versioned and MariaDB-only bodies are code on some servers only: refused outright.
    for sql in [
        "SELECT 1 /*!50100 ; DROP DATABASE prod */",
        "SELECT 1 /*M!100100 ; DROP DATABASE prod */",
        "SELECT 1 /*!99999 '*/; DROP TABLE t; /*'*/",
        "SELECT 1 /*M! '*/; DROP TABLE t; /*'*/",
    ] {
        assert!(req(MySql, sql).unrecognised.is_some(), "{sql}");
    }
    refused(MySql, ReadOnly, "SELECT 1 /*!; DROP DATABASE prod */");
    // A plain comment stays a comment.
    lacks(MySql, "SELECT 1 /* ; DROP DATABASE prod */", P::Drop);
    // `"` is a string with backslash escapes: the GRANT is a statement of its own.
    needs(
        MySql,
        r#"SELECT "\"", 1; GRANT ALL ON *.* TO x; SELECT "\"""#,
        P::Security,
    );
    refused(
        MySql,
        ReadOnly,
        r#"SELECT "\"", 1; GRANT ALL ON *.* TO x; SELECT "\"""#,
    );
    // The other way round (ANSI_QUOTES, NO_BACKSLASH_ESCAPES): checked too.
    refused(MySql, ReadOnly, r#"SELECT 'a\'; DROP TABLE t; SELECT ''"#);
    // Unterminated text is refused outright.
    assert!(req(MySql, "SELECT 'abc").unrecognised.is_some());
    assert!(
        req(MySql, "SELECT 1 /*! DROP TABLE t")
            .unrecognised
            .is_some()
    );
    ok(MySql, ReadOnly, r#"SELECT "it's", `a b` FROM t -- note"#);
}

#[test]
fn oracle_q_quotes_hide_nothing() {
    let r = req(Oracle, "SELECT q'[ ' ]', evil_fn(1), ']' FROM dual");
    assert!(r.powers.has(P::ExecuteFunctions));
    assert_eq!(r.functions, vec!["EVIL_FN".to_string()]);
    // `mcp_exec` checks every function listed for autonomous transactions.
    for sql in [
        "SELECT q'{ ' }', evil_fn(1), '}' FROM dual",
        "SELECT Q'( ' )', evil_fn(1), ')' FROM dual",
        "SELECT q'< ' >', evil_fn(1), '>' FROM dual",
        "SELECT nq'! ' !', evil_fn(1), '!' FROM dual",
    ] {
        assert!(
            req(Oracle, sql).functions.contains(&"EVIL_FN".to_string()),
            "{sql}"
        );
    }
    // A quote and a `;` inside the body stay inside.
    ok(Oracle, ReadOnly, "SELECT q'[it's; ok]' FROM dual");
    lacks(Oracle, "SELECT q'[x'; DROP TABLE t; ']' FROM dual", P::Drop);
}

#[test]
fn only_known_pragmas_are_reads() {
    for sql in [
        "PRAGMA optimize",
        "PRAGMA incremental_vacuum",
        "PRAGMA wal_checkpoint",
        "PRAGMA shrink_memory",
        "PRAGMA writable_schema(1)",
    ] {
        needs(Sqlite, sql, P::LitePragmaWrite);
        refused(Sqlite, ReadOnly, sql);
    }
    for sql in [
        "PRAGMA force_checkpoint",
        "PRAGMA enable_profiling",
        "PRAGMA disable_optimizer",
        "PRAGMA enable_checkpoint_on_shutdown",
    ] {
        needs(DuckDb, sql, P::ServerConfig);
        refused(DuckDb, ReadOnly, sql);
    }
    ok(Sqlite, ReadOnly, "PRAGMA user_version");
    ok(DuckDb, ReadOnly, "PRAGMA database_size");
    ok(DuckDb, ReadOnly, "PRAGMA version");
}

/// Audit cycle 9: every lexical and statement-level bypass, read with the real dialect options.
#[test]
fn cycle_nine_bypasses_are_refused() {
    use McpEngine::*;
    use McpMode::*;
    let refused_ro = |engine: McpEngine, sql: &str| {
        assert!(
            check(engine, ReadOnly, sql).is_err(),
            "{engine:?} accepted in ReadOnly: {sql}"
        );
    };
    // A lone carriage return in a line comment.
    for e in [MySql, Sqlite, PostgreSql, SqlServer, Oracle, DuckDb, Odbc] {
        refused_ro(e, "SELECT 1 -- \r'\n; DROP TABLE t; -- '");
    }
    refused_ro(MySql, "SELECT 1 # \r'\n; DROP TABLE t; # '");
    // Versioned and MariaDB-only executable comments.
    refused_ro(MySql, "SELECT 1 /*!99999 '*/; DROP TABLE t; /*'*/");
    refused_ro(MySql, "SELECT 1 /*M! '*/, LOAD_FILE(0x2f) /*'*/");
    // standard_conforming_strings off, and the SET itself.
    refused_ro(
        PostgreSql,
        "SELECT 'a\\'' , pg_read_file($$/etc/passwd$$) --'",
    );
    needs(
        PostgreSql,
        "SET standard_conforming_strings = off",
        P::ServerConfig,
    );
    needs(PostgreSql, "SET backslash_quote = on", P::ServerConfig);
    // Non-ASCII tags and names.
    refused_ro(
        PostgreSql,
        "SELECT $€$'$€$, pg_read_file($$/etc/passwd$$) --'",
    );
    refused_ro(
        PostgreSql,
        "SELECT 1 AS x€$a$, pg_read_file($$/etc/passwd$$) AS y, 2 AS z€$a$",
    );
    refused_ro(PostgreSql, "SELECT 1 AS x\u{a0}$a$, pg_read_file('x'), $a$");
    // DuckDB nested comments, E'' strings, quoted file names.
    refused_ro(
        DuckDb,
        "SELECT 1 /* /* */ ' */, read_text($$/etc/passwd$$) /* ' */",
    );
    refused_ro(DuckDb, "SELECT E'\\'', read_text($$/etc/passwd$$) --'");
    needs(DuckDb, "SELECT * FROM \"/home/u/secrets.csv\"", P::Files);
    needs(DuckDb, "SELECT * FROM t, \"data.parquet\"", P::Files);
    lacks(DuckDb, "SELECT * FROM \"orders\"", P::Files);
    needs(DuckDb, "SELECT * FROM read_ndjson_auto('x')", P::Files);
    // ODBC to an unknown backend: every engine's reading.
    refused_ro(
        Odbc,
        "SELECT 'a\\'' , LOAD_FILE(0x2f6574632f706173737764) -- '",
    );
    refused_ro(Odbc, "SELECT 1 # '\nDELETE FROM t -- '");
    // Client character sets.
    for sql in [
        "SET NAMES gbk",
        "SET CHARACTER SET gbk",
        "SET CHARSET gbk",
        "SET character_set_client = gbk",
        "SET collation_connection = gbk_chinese_ci",
    ] {
        needs(MySql, sql, P::ServerConfig);
    }
    needs(PostgreSql, "SET client_encoding = 'SJIS'", P::ServerConfig);
    // Several MySQL assignments.
    needs(
        MySql,
        "SET @a = 1, GLOBAL general_log_file = '/var/www/x.php', GLOBAL general_log = 1",
        P::MySetGlobal,
    );
    needs(
        MySql,
        "SET @@SESSION.sql_mode = '', @@GLOBAL.local_infile = 1",
        P::ServerConfig,
    );
    // Record-returning calls with a column definition list.
    needs(
        PostgreSql,
        "SELECT * FROM dblink('dbname=prod', 'DELETE FROM t RETURNING 1') AS (x int)",
        P::Delete,
    );
    needs(
        PostgreSql,
        "SELECT * FROM ROWS FROM (my_fn(1) AS (x int))",
        P::ExecuteFunctions,
    );
    needs(
        PostgreSql,
        "SELECT * FROM f(1) AS (a int), dblink('x', 'y') AS (b int)",
        P::Delete,
    );
    lacks(
        PostgreSql,
        "WITH a(x) AS (SELECT 1), b(y) AS (SELECT 2) SELECT * FROM a, b",
        P::ExecuteFunctions,
    );
    // Oracle names without brackets are handed to the autonomous-transaction check.
    let r = req(
        Oracle,
        "SELECT audit_pkg.log_and_commit FROM dual WHERE evil_fn = 1",
    );
    assert!(r.names.contains(&"AUDIT_PKG.LOG_AND_COMMIT".to_string()));
    assert!(r.names.contains(&"EVIL_FN".to_string()));
    assert!(!r.names.contains(&"DUAL".to_string()));
    // SQL Server statements after a SELECT in the same batch.
    for (sql, power) in [
        (
            "SELECT 1 RESTORE DATABASE prod FROM DISK = 'C:\\old.bak' WITH REPLACE",
            P::BackupRestore,
        ),
        ("SELECT 1 KILL 53", P::Sessions),
        ("SELECT 1 CHECKPOINT", P::Maintenance),
        ("SELECT 1 SETUSER 'sa'", P::Security),
        ("SELECT 1 DISABLE TRIGGER ALL ON DATABASE", P::Alter),
        ("SELECT 1 SET IDENTITY_INSERT t ON", P::Insert),
        ("EXECUTE AS LOGIN = 'sa'", P::Security),
        ("SELECT 1 EXEC AS USER = 'dbo'", P::Security),
    ] {
        needs(SqlServer, sql, power);
    }
    lacks(SqlServer, "UPDATE t SET a = 1", P::Transactions);
    // MySQL statements that reach the server's code or logs.
    needs(MySql, "INSTALL PLUGIN x SONAME 'evil.so'", P::ServerConfig);
    lacks(
        MySql,
        "INSTALL PLUGIN x SONAME 'evil.so'",
        P::DuckExtensions,
    );
    needs(MySql, "UNINSTALL COMPONENT 'file://x'", P::ServerConfig);
    needs(MySql, "RESET MASTER", P::ServerConfig);
    needs(MySql, "RESET BINARY LOGS AND GTIDS", P::ServerConfig);
    needs(MySql, "START REPLICA", P::ServerConfig);
    needs(MySql, "START GROUP_REPLICATION", P::ServerConfig);
    lacks(MySql, "START TRANSACTION", P::ServerConfig);
    needs(MySql, "RENAME USER a TO b", P::Security);
    needs(DuckDb, "INSTALL httpfs", P::DuckExtensions);
    // The functions only one reader knew.
    needs(
        PostgreSql,
        "SELECT pg_file_write('/x', 'y', false)",
        P::Files,
    );
    needs(PostgreSql, "SELECT pg_ls_logdir()", P::Files);
    needs(
        SqlServer,
        "SELECT * FROM sys.fn_get_audit_file('x', default, default)",
        P::Files,
    );
    assert!(
        req(
            Oracle,
            "SELECT DBMS_XMLGEN.GETXML('DELETE FROM t') FROM dual"
        )
        .dynamic
    );
    // Unicode-escaped setting names.
    needs(
        PostgreSql,
        "SET U&\"transaction\\005fread\\005fonly\" = off",
        P::Transactions,
    );
    assert!(
        req(PostgreSql, "SET U&\"x\" UESCAPE '!' = 1")
            .unrecognised
            .is_some()
    );
}

#[test]
fn oracle_keywords_are_sorted() {
    assert!(super::ORACLE_KEYWORDS.windows(2).all(|w| w[0] < w[1]));
}

/// The engines' rules for an ODBC driver that names SQL Server.
fn odbc_sql_server() -> SplitterOptions {
    SplitterOptions::for_dbms("Microsoft SQL Server", '"')
}

/// Audit cycle 13: every statement-level bypass of the report, and variants of each vector.
#[test]
fn cycle_thirteen_statement_rules_never_end_the_scan() {
    let ms = SplitterOptions::sqlserver();
    let ro_safe = |sql: &str| crate::classifier::is_read_only_safe(sql, SqlServer, &ms);
    // A rule that used to end the reading of the batch, then the statement it hid.
    let prefixes = [
        "EXEC sp_help N'dbo.t'",
        "EXEC sp_who",
        "sp_help 't'",
        "sp_who2",
        "EXEC dbo.p 1, @a = 'x'",
        "EXECUTE AS USER = 'dbo'",
        "EXEC AS LOGIN = 'sa'",
        "GRANT SELECT ON dbo.t TO app",
        "GRANT SELECT ON dbo.t TO app WITH GRANT OPTION",
        "DENY SELECT ON dbo.t TO app",
        "REVOKE SELECT ON dbo.t FROM app CASCADE",
        "BACKUP DATABASE d TO DISK = 'NUL'",
        "RESTORE DATABASE d FROM DISK = 'x' WITH REPLACE",
        "CREATE USER u WITHOUT LOGIN",
        "CREATE LOGIN l WITH PASSWORD = 'P@ss1', CHECK_POLICY = OFF",
        "CREATE CERTIFICATE c WITH SUBJECT = 'x'",
        "CREATE ASSEMBLY a FROM 0x00 WITH PERMISSION_SET = SAFE",
        "ALTER LOGIN l ENABLE",
        "ALTER USER u WITH NAME = v",
        "ALTER DATABASE d SET RECOVERY SIMPLE",
        "ALTER DATABASE d SET SINGLE_USER WITH ROLLBACK IMMEDIATE",
        "ALTER SERVER CONFIGURATION SET PROCESS AFFINITY CPU = AUTO",
        "ALTER ROLE r ADD MEMBER m",
        "CREATE TABLE #t (a int)",
        "CREATE TABLE #t (a int PRIMARY KEY, b int REFERENCES dbo.u (id) ON DELETE SET NULL)",
        "CREATE INDEX i ON dbo.t (a) WITH (DROP_EXISTING = ON)",
        "ALTER TABLE dbo.t ADD c int",
        "ALTER TABLE dbo.t DROP COLUMN c",
        "ALTER TABLE dbo.t ALTER COLUMN c bigint",
        "ALTER TABLE dbo.t SET (LOCK_ESCALATION = AUTO)",
        "CREATE TYPE dbo.ty FROM varchar(10)",
        "DECLARE c CURSOR FOR SELECT a FROM t FOR UPDATE",
        "PRINT 'x'",
    ];
    let hidden: [(&str, P); 6] = [
        ("DROP TABLE dbo.orders", P::Drop),
        ("SHUTDOWN", P::MsShutdown),
        ("EXEC master..xp_cmdshell 'whoami'", P::MsXpCmdshell),
        ("DROP DATABASE prod", P::MsDropDatabase),
        ("SET IDENTITY_INSERT dbo.t ON", P::Insert),
        ("DELETE FROM dbo.orders", P::Delete),
    ];
    for prefix in prefixes {
        for (statement, power) in hidden {
            for sep in [" ", "\n"] {
                let sql = format!("{prefix}{sep}{statement}");
                needs(SqlServer, &sql, power);
                assert!(!ro_safe(&sql), "read-only accepted: {sql}");
                assert!(check(SqlServer, ReadOnly, &sql).is_err(), "{sql}");
            }
        }
    }
    // The report's own strings.
    assert!(!ro_safe("EXEC sp_help N'dbo.t' DROP TABLE dbo.orders"));
    let r = req(SqlServer, "EXEC sp_who EXEC master..xp_cmdshell 'whoami'");
    assert!(r.procedure && r.powers.has(P::MsXpCmdshell));
    let r = req(SqlServer, "sp_help 't' COMMIT DROP TABLE dbo.orders");
    assert!(r.powers.has(P::Transactions) && r.powers.has(P::Drop));
    needs(
        SqlServer,
        "EXECUTE AS USER = 'dbo' DROP DATABASE prod",
        P::MsDropDatabase,
    );
    // DDL followed by statements needing other powers, with Create granted only.
    for (sql, power) in [
        (
            "CREATE TABLE #t (a int) ALTER SERVER ROLE sysadmin ADD MEMBER evil",
            P::Security,
        ),
        (
            "CREATE TABLE #t (a int) CREATE LOGIN evil WITH PASSWORD = 'P@ss1'",
            P::Security,
        ),
        (
            "CREATE TABLE #t (a int) DROP DATABASE prod",
            P::MsDropDatabase,
        ),
        ("CREATE INDEX i ON t (a) DROP LOGIN sa", P::Security),
        ("ALTER TABLE t ADD c int ALTER LOGIN sa ENABLE", P::Security),
        (
            "ALTER TABLE t DROP COLUMN c DROP DATABASE prod",
            P::MsDropDatabase,
        ),
        (
            "ALTER TABLE t ALTER COLUMN c int CREATE LOGIN x WITH PASSWORD = 'p'",
            P::Security,
        ),
    ] {
        needs(SqlServer, sql, power);
        assert!(
            check(SqlServer, ReadWrite, sql).is_err(),
            "read-write accepted: {sql}"
        );
    }
    // Statements of the ALTER itself stay part of it.
    for sql in [
        "ALTER TABLE t DROP COLUMN c",
        "ALTER TABLE t ALTER COLUMN c int",
        "ALTER TABLE t ADD CONSTRAINT fk FOREIGN KEY (a) REFERENCES u (id) ON DELETE SET NULL ON UPDATE NO ACTION",
    ] {
        ok(SqlServer, ReadWrite, sql);
    }
    lacks(
        SqlServer,
        "ALTER DATABASE d SET SINGLE_USER WITH ROLLBACK IMMEDIATE",
        P::Transactions,
    );
    lacks(
        SqlServer,
        "ALTER TABLE t SET (LOCK_ESCALATION = AUTO)",
        P::ServerConfig,
    );
    lacks(
        SqlServer,
        "GRANT EXECUTE, DELETE ON SCHEMA::dbo TO app WITH GRANT OPTION",
        P::Delete,
    );
}

#[test]
fn cycle_thirteen_foreign_key_actions_are_matched_by_their_whole_shape() {
    let ms = SplitterOptions::sqlserver();
    let ro_safe = |sql: &str| crate::classifier::is_read_only_safe(sql, SqlServer, &ms);
    for (sql, power) in [
        ("SET NOCOUNT ON DELETE NO FROM dbo.orders AS NO", P::Delete),
        (
            "SET ANSI_NULLS ON UPDATE NO SET price = 0 FROM dbo.items AS NO",
            P::Update,
        ),
        (
            "SET NOCOUNT ON DELETE CASCADE FROM dbo.orders AS CASCADE",
            P::Delete,
        ),
        (
            "SET XACT_ABORT ON UPDATE RESTRICT SET a = 1 FROM t AS RESTRICT",
            P::Update,
        ),
        (
            "SELECT 1 FROM t JOIN u ON DELETE NO FROM dbo.orders AS NO",
            P::Delete,
        ),
    ] {
        needs(SqlServer, sql, power);
        assert!(!ro_safe(sql), "{sql}");
    }
    for e in ALL_ENGINES {
        lacks(
            e,
            "CREATE TABLE t (a INT REFERENCES u (id) ON DELETE CASCADE ON UPDATE SET NULL)",
            P::Delete,
        );
        lacks(
            e,
            "CREATE TABLE t (a INT REFERENCES u (id) ON UPDATE NO ACTION)",
            P::Update,
        );
    }
}

#[test]
fn cycle_thirteen_definitions_run_their_expressions() {
    for sql in [
        "ALTER TABLE t ADD COLUMN c text DEFAULT pg_read_file('/etc/passwd')",
        "ALTER TABLE t ADD COLUMN c text DEFAULT ('x' || pg_read_file('/etc/passwd'))",
        "ALTER TABLE t ALTER COLUMN c TYPE text USING pg_read_file('/etc/passwd')",
        "ALTER TABLE t ADD CONSTRAINT k CHECK (pg_read_file('/etc/passwd') <> '')",
        "ALTER TABLE t ADD CONSTRAINT k CHECK (NOT pg_read_file('/x') = '')",
        "ALTER TABLE t ADD COLUMN c text GENERATED ALWAYS AS (pg_read_file('/x')) STORED",
        "CREATE TABLE t (c text DEFAULT pg_read_file('/etc/passwd'))",
        "CREATE TABLE t (a int, c text CHECK (pg_read_file('/x') IS NOT NULL))",
    ] {
        needs(PostgreSql, sql, P::Files);
        refused(PostgreSql, ReadWrite, sql);
    }
    assert!(
        req(
            PostgreSql,
            "ALTER TABLE t ADD COLUMN c text DEFAULT dblink_exec('x', 'DROP TABLE t')"
        )
        .dynamic
    );
    let r = req(
        PostgreSql,
        "ALTER TABLE t ADD CONSTRAINT k CHECK (app.f(c) > 0)",
    );
    assert!(r.powers.has(P::ExecuteFunctions));
    assert_eq!(r.functions, ["APP.F"]);
    needs(
        MySql,
        "ALTER TABLE t ADD COLUMN c text GENERATED ALWAYS AS (load_file('/etc/passwd')) STORED",
        P::Files,
    );
    needs(
        MySql,
        "ALTER TABLE t ADD c text AS (load_file('/etc/passwd'))",
        P::Files,
    );
    needs(
        DuckDb,
        "ALTER TABLE t ADD COLUMN c VARCHAR DEFAULT read_text('/etc/passwd')",
        P::Files,
    );
    needs(
        SqlServer,
        "ALTER TABLE t ADD c AS dbo.f(a)",
        P::ExecuteFunctions,
    );
    needs(
        SqlServer,
        "CREATE TABLE t (a int, c AS dbo.f(a) PERSISTED)",
        P::ExecuteFunctions,
    );
    // Views are read like queries, created or altered.
    needs(
        MySql,
        "ALTER VIEW v AS SELECT load_file('/etc/passwd')",
        P::Files,
    );
    needs(
        SqlServer,
        "ALTER VIEW v AS SELECT * FROM OPENROWSET('SQLNCLI', 'x', 'SELECT 1')",
        P::Files,
    );
    // CREATE TABLE … SELECT without AS (MySQL).
    for sql in [
        "CREATE TABLE loot SELECT LOAD_FILE('/etc/shadow') AS x",
        "CREATE TABLE loot (x text) SELECT LOAD_FILE('/etc/shadow') AS x",
        "CREATE TABLE loot IGNORE SELECT LOAD_FILE('/etc/shadow') AS x",
        "CREATE TABLE loot REPLACE SELECT LOAD_FILE('/etc/shadow') AS x",
        "CREATE TABLE loot (SELECT LOAD_FILE('/etc/shadow') AS x)",
    ] {
        needs(MySql, sql, P::Files);
        refused(MySql, ReadWrite, sql);
    }
    assert!(req(MySql, "CREATE TABLE loot SELECT sys_exec('id') AS x").dynamic);
    // Column types and structural words are not calls.
    for (e, sql) in [
        (
            PostgreSql,
            "CREATE TABLE t (id INT, n VARCHAR(10), d numeric(10, 2) DEFAULT 0, g geometry(Point, 4326), CONSTRAINT pk PRIMARY KEY (id), UNIQUE (n), CHECK (id > 0))",
        ),
        (PostgreSql, "ALTER TABLE t ADD COLUMN c varchar(10)"),
        (
            PostgreSql,
            "ALTER TABLE t ALTER COLUMN c TYPE numeric(12, 2)",
        ),
        (
            PostgreSql,
            "ALTER TABLE t ALTER COLUMN c SET DATA TYPE character varying(20)",
        ),
        (PostgreSql, "CREATE INDEX i ON t USING gin (a)"),
        (PostgreSql, "CREATE INDEX i ON ONLY t (a) INCLUDE (b)"),
        (
            PostgreSql,
            "ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES u (id) ON DELETE SET NULL (a)",
        ),
        (
            SqlServer,
            "CREATE TABLE t (id int IDENTITY(1, 1), v datetimeoffset(7), CONSTRAINT pk PRIMARY KEY CLUSTERED (id)) ON ps(id)",
        ),
        (SqlServer, "ALTER TABLE t ADD a int, b decimal(10, 2)"),
        (SqlServer, "ALTER TABLE t ALTER COLUMN c nvarchar(100)"),
        (
            SqlServer,
            "CREATE NONCLUSTERED INDEX i ON dbo.t (a) INCLUDE (b)",
        ),
        (
            MySql,
            "CREATE TABLE t (id int, KEY ix (id), UNIQUE KEY u (id)) PARTITION BY HASH (id)",
        ),
        (MySql, "ALTER TABLE t ADD INDEX ix USING BTREE (a)"),
    ] {
        lacks(e, sql, P::ExecuteFunctions);
    }
}

#[test]
fn cycle_thirteen_system_procedures_need_their_system_name() {
    let ms = SplitterOptions::sqlserver();
    for sql in [
        "EXEC app.sp_help",
        "EXEC otherdb.dbo.sp_who2",
        "EXEC app.sp_configure",
        "EXEC [app].[sp_tables] 't'",
    ] {
        let r = req(SqlServer, sql);
        assert!(r.procedure, "{sql}");
        assert_eq!(
            check(SqlServer, ReadOnly, sql),
            Err(Refusal::Procedure),
            "{sql}"
        );
        assert!(!crate::classifier::is_read_only_safe(sql, SqlServer, &ms));
    }
    let r = req(SqlServer, "app.sp_tables");
    assert_eq!(r.bare_calls, ["app.sp_tables"]);
    for sql in [
        "EXEC sp_help 't'",
        "EXEC sys.sp_help 't'",
        "EXEC master..sp_who2",
        "EXEC master.dbo.sp_who",
        "EXEC master.sys.sp_tables",
        "sp_configure",
    ] {
        ok(SqlServer, ReadOnly, sql);
    }
}

#[test]
fn cycle_thirteen_odbc_to_sql_server_reads_t_sql_batches() {
    let tsql = odbc_sql_server();
    let unknown = options(Odbc);
    for o in [&tsql, &unknown] {
        for sql in [
            "SELECT 1 DISABLE TRIGGER ALL ON DATABASE",
            "SELECT 1 WRITETEXT t.c @p 'x'",
            "SELECT 1 UPDATETEXT t.c @p 0 NULL 'x'",
            "SELECT 1 RECEIVE * FROM q",
            "SELECT 1 SET IDENTITY_INSERT t ON",
            "SELECT 1 CHECKPOINT",
            "SELECT 1 SETUSER 'sa'",
            "SELECT 1 EXEC AS USER = 'dbo'",
            "SELECT 1 DROP TABLE t",
            "CREATE TABLE t (a int) DROP DATABASE prod",
        ] {
            let r = classify(sql, Odbc, o);
            assert!(r.check(ReadOnly.preset(), false, Odbc).is_err(), "{sql}");
            assert!(!crate::classifier::is_read_only_safe(sql, Odbc, o), "{sql}");
        }
        ok_with(Odbc, o, "SET NOCOUNT ON SELECT a FROM t");
    }
    // The SQL Server reading of system procedures and options.
    assert!(
        classify("EXEC sp_help 't'", Odbc, &tsql)
            .check(ReadOnly.preset(), false, Odbc)
            .is_ok()
    );
    assert!(
        classify("SELECT * INTO #x FROM t", Odbc, &tsql)
            .powers
            .has(P::Create)
    );
}

fn ok_with(engine: McpEngine, options: &SplitterOptions, sql: &str) {
    assert_eq!(
        classify(sql, engine, options).check(ReadOnly.preset(), false, engine),
        Ok(()),
        "{sql}"
    );
}

#[test]
fn cycle_thirteen_built_ins_need_the_name_the_server_folds() {
    for sql in [
        "SELECT \"Lower\"(x) FROM t",
        "SELECT \"LOWER\"(x) FROM t",
        "SELECT pg_catalog.\"Lower\"(x) FROM t",
        "SELECT \"PG_CATALOG\".lower(x) FROM t",
    ] {
        needs(PostgreSql, sql, P::ExecuteFunctions);
        refused(PostgreSql, ReadOnly, sql);
    }
    lacks(
        PostgreSql,
        "SELECT \"lower\"(x) FROM t",
        P::ExecuteFunctions,
    );
    lacks(
        PostgreSql,
        "SELECT \"pg_catalog\".lower(x) FROM t",
        P::ExecuteFunctions,
    );
    let r = req(Oracle, "SELECT \"abs\"(1) FROM dual");
    assert!(r.powers.has(P::ExecuteFunctions));
    assert_eq!(r.functions, ["abs"]);
    // A quoted call of a built-in's own name still goes to the autonomous-transaction check.
    let r = req(Oracle, "SELECT \"ABS\"(1) FROM dual");
    assert!(!r.powers.has(P::ExecuteFunctions));
    assert_eq!(r.functions, ["ABS"]);
    let r = req(Oracle, "SELECT app.\"evil\"(1), \"Pkg\".f FROM dual");
    assert!(r.functions.contains(&"APP.evil".to_string()));
    assert!(r.names.contains(&"Pkg.F".to_string()));
    for e in [SqlServer, MySql, Sqlite, DuckDb] {
        needs(e, "SELECT \"abs\"(1)", P::ExecuteFunctions);
    }
    needs(MySql, "SELECT `lower`('A')", P::ExecuteFunctions);
    needs(SqlServer, "SELECT [abs](1)", P::ExecuteFunctions);
    // Changing the search path needs the function power.
    for sql in ["SET search_path = app, pg_catalog", "SET SCHEMA 'app'"] {
        needs(PostgreSql, sql, P::ExecuteFunctions);
    }
    needs(
        PostgreSql,
        "SET search_path = app, pg_catalog; SELECT lower(x) FROM t",
        P::ExecuteFunctions,
    );
}

#[test]
fn cycle_thirteen_low_findings() {
    // DISCARD resets the session like RESET.
    for sql in ["DISCARD ALL", "DISCARD PLANS"] {
        let r = req(PostgreSql, sql);
        assert!(r.outside_read_only, "{sql}");
        assert!(!crate::classifier::is_read_only_safe(
            sql,
            PostgreSql,
            &options(PostgreSql)
        ));
    }
    // EXPLAIN ANALYZE … INTO creates the table.
    needs(
        PostgreSql,
        "EXPLAIN ANALYZE SELECT * INTO new_table FROM t",
        P::Create,
    );
    // The UPDATE of a locking clause does not turn later SETs into assignments.
    needs(
        SqlServer,
        "DECLARE c CURSOR FOR SELECT a FROM t FOR UPDATE SET IDENTITY_INSERT t ON",
        P::Insert,
    );
    needs(
        SqlServer,
        "DECLARE c CURSOR FOR SELECT a FROM t FOR UPDATE OF a SET IDENTITY_INSERT t ON",
        P::Insert,
    );
    needs(
        SqlServer,
        "UPDATE t SET a = 1 SET IDENTITY_INSERT t ON",
        P::Insert,
    );
    lacks(
        SqlServer,
        "UPDATE t SET a = 1, b = 2 WHERE c = 3",
        P::Insert,
    );
    // KEY UPDATE is MySQL's upsert only.
    let r = req(SqlServer, "CLOSE MASTER KEY UPDATE dbo.t SET x = 1");
    assert!(r.powers.has(P::Update));
    needs(
        MySql,
        "INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE b = 1",
        P::Merge,
    );
    // A locking clause cannot hide an UPDATE statement.
    needs(SqlServer, "SELECT 1 FOR UPDATE t SET a = 1", P::Update);
    // The session-level functions.
    for (sql, power) in [
        ("SELECT pg_stat_reset()", P::Maintenance),
        ("SELECT pg_stat_reset_shared('bgwriter')", P::Maintenance),
        (
            "SELECT pg_stat_reset_single_table_counters(1)",
            P::Maintenance,
        ),
        (
            "SELECT pg_import_system_collations('pg_catalog')",
            P::Create,
        ),
        ("SELECT pg_logical_emit_message(true, 'x', 'y')", P::Update),
        ("SELECT brin_summarize_new_values('i')", P::Maintenance),
        ("SELECT gin_clean_pending_list('i')", P::Maintenance),
        ("SELECT pg_notify('c', 'x')", P::Update),
    ] {
        needs(PostgreSql, sql, power);
        assert!(!crate::classifier::is_read_only_safe(
            sql,
            PostgreSql,
            &options(PostgreSql)
        ));
    }
    // DuckDB SHOW is DESCRIBE.
    needs(DuckDb, "SHOW 'file.csv'", P::Files);
    needs(DuckDb, "SHOW '/etc/passwd'", P::Files);
    lacks(DuckDb, "SHOW TABLES", P::Files);
}

/// A number glued to a keyword: SQL Server and PostgreSQL end the number where its digits end.
#[test]
fn cycle_thirteen_numbers_glued_to_keywords_are_read_apart() {
    let ms = SplitterOptions::sqlserver();
    for (sql, power) in [
        ("SELECT 1DELETE FROM dbo.orders", P::Delete),
        ("SELECT 1.DELETE FROM dbo.orders", P::Delete),
        ("SELECT 1.5DELETE FROM dbo.orders", P::Delete),
        ("SELECT 1e1DELETE FROM dbo.orders", P::Delete),
        ("SELECT $DELETE FROM dbo.orders", P::Delete),
        ("SELECT $1DELETE FROM dbo.orders", P::Delete),
        ("SELECT 0x1FDROP TABLE t", P::ReadData),
        ("SELECT 1SHUTDOWN", P::MsShutdown),
    ] {
        needs(SqlServer, sql, power);
        if power != P::ReadData {
            assert!(
                !crate::classifier::is_read_only_safe(sql, SqlServer, &ms),
                "{sql}"
            );
        }
    }
    needs(PostgreSql, "SELECT 1DROP TABLE t", P::Drop);
    ok(SqlServer, ReadOnly, "SELECT 1.5e-3, $1.50, 0xFF FROM t");
    ok(
        SqlServer,
        ReadOnly,
        "SELECT a FROM t FOR XML PATH('r'), ROOT('rows')",
    );
    ok(SqlServer, ReadOnly, "SELECT a FROM t FOR JSON PATH");
    needs(SqlServer, "SELECT * FROM path(1)", P::ExecuteFunctions);
}

/// Audit cycle 13, extra: the splitter keeps a routine together by counting BEGIN … END words,
/// so a routine named `begin` swallows the statements after it into one text the driver sends
/// as a batch. The guard reads past the routine's real end.
#[test]
fn cycle_thirteen_statements_after_a_routine_body_are_checked() {
    for (engine, sql) in [
        (MySql, "CREATE PROCEDURE `begin`() SELECT 1; DROP TABLE t"),
        (
            MySql,
            "CREATE PROCEDURE p() begin_x: BEGIN SELECT 1; END begin_x; DROP TABLE t",
        ),
        (
            MySql,
            "CREATE PROCEDURE p() SQL SECURITY INVOKER BEGIN IF 1 THEN SELECT 1; END IF; END; DROP TABLE t",
        ),
        (
            MySql,
            "CREATE FUNCTION f() RETURNS INT DETERMINISTIC RETURN 1; DROP TABLE t",
        ),
        (
            MySql,
            "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1; DROP TABLE t",
        ),
        (
            PostgreSql,
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END; DROP TABLE t",
        ),
        (
            Sqlite,
            "CREATE TRIGGER g AFTER INSERT ON t BEGIN SELECT 1; END; DROP TABLE t",
        ),
    ] {
        let r = req(engine, sql);
        assert!(r.powers.has(P::Drop), "{engine:?}: {sql}");
    }
    // The body itself is still not run.
    for (engine, sql) in [
        (MySql, "CREATE PROCEDURE p() BEGIN DROP TABLE t; END"),
        (
            PostgreSql,
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC DELETE FROM t; SELECT 1; END",
        ),
    ] {
        let r = req(engine, sql);
        assert!(
            !r.powers.has(P::Drop) && !r.powers.has(P::Delete),
            "{engine:?}: {sql}"
        );
    }
}

#[test]
fn server_run_bodies_count_as_run_now() {
    // Plain bodies are read as statements run now.
    for (engine, sql, power) in [
        (
            MySql,
            "CREATE EVENT e ON SCHEDULE AT CURRENT_TIMESTAMP DO DROP DATABASE prod",
            P::MyDropDatabase,
        ),
        (
            MySql,
            "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO DELETE FROM t",
            P::Delete,
        ),
        (MySql, "ALTER EVENT e DO GRANT ALL ON *.* TO x", P::Security),
        (
            MySql,
            "CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW DELETE FROM u",
            P::Delete,
        ),
        (
            Sqlite,
            "CREATE TRIGGER g AFTER INSERT ON t BEGIN DELETE FROM x; END",
            P::Delete,
        ),
        (
            SqlServer,
            "CREATE TRIGGER tr ON t AFTER INSERT AS DELETE FROM u",
            P::Delete,
        ),
        (
            SqlServer,
            "CREATE TRIGGER d ON DATABASE FOR CREATE_TABLE AS BEGIN DROP DATABASE prod END",
            P::MsDropDatabase,
        ),
        (
            PostgreSql,
            "CREATE RULE r AS ON INSERT TO t DO ALSO DELETE FROM u",
            P::Delete,
        ),
        (
            PostgreSql,
            "CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()",
            P::ExecuteFunctions,
        ),
    ] {
        needs(engine, sql, power);
    }
    let r = req(
        SqlServer,
        "CREATE TRIGGER tr ON t AFTER INSERT AS EXEC xp_cmdshell 'dir'",
    );
    assert!(r.procedure && r.powers.has(P::MsXpCmdshell), "{r:?}");
    // Procedural bodies are anonymous blocks.
    for (engine, sql) in [
        (
            Oracle,
            "CREATE OR REPLACE TRIGGER tr AFTER INSERT ON t BEGIN DELETE FROM u; END;",
        ),
        (
            PostgreSql,
            "CREATE RULE r AS ON INSERT TO t DO (DELETE FROM u; DELETE FROM v)",
        ),
    ] {
        let r = req(engine, sql);
        assert!(r.procedure && r.dynamic, "{engine:?}: {sql}");
    }
    // A compound body needs only the powers of its statements; its header names events.
    for (engine, sql) in [
        (
            MySql,
            "CREATE EVENT e ON SCHEDULE AT CURRENT_TIMESTAMP DO BEGIN DELETE FROM t; END",
        ),
        (
            MySql,
            "CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW BEGIN DELETE FROM u; END",
        ),
        (
            MySql,
            "CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW l: BEGIN DECLARE x INT; DELETE FROM u; END l",
        ),
        (
            Sqlite,
            "CREATE TRIGGER g AFTER INSERT ON t BEGIN DELETE FROM x; END",
        ),
    ] {
        let r = req(engine, sql);
        assert!(r.powers.has(P::Delete), "{engine:?}: {sql} {r:?}");
        assert!(
            !r.procedure
                && !r.dynamic
                && r.unrecognised.is_none()
                && !r.powers.has(P::Insert)
                && !r.powers.has(P::Transactions),
            "{engine:?}: {sql} {r:?}"
        );
    }
    // The first body statement is read as itself, not as part of the header.
    needs(
        MySql,
        "CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW REPLACE INTO u VALUES (1)",
        P::Delete,
    );
    needs(
        Sqlite,
        "CREATE TRIGGER g AFTER UPDATE ON t BEGIN REPLACE INTO u VALUES (1); END",
        P::Delete,
    );
    needs(
        MySql,
        "CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW SELECT a INTO OUTFILE '/tmp/x' FROM t",
        P::Files,
    );
    // Flow control in a compound body fails closed; what follows the body is still read.
    let r = req(
        MySql,
        "CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW BEGIN IF NEW.a THEN DELETE FROM u; END IF; END",
    );
    assert!(r.unrecognised.is_some(), "{r:?}");
    needs(
        MySql,
        "CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW BEGIN SET @x = 1; END; DROP TABLE v",
        P::Drop,
    );
    // No body: only the object changes.
    for (engine, sql) in [
        (Oracle, "ALTER TRIGGER tr DISABLE"),
        (MySql, "ALTER EVENT e DISABLE"),
        (
            PostgreSql,
            "CREATE RULE r AS ON INSERT TO t DO INSTEAD NOTHING",
        ),
        (PostgreSql, "ALTER TRIGGER tr ON t RENAME TO tr2"),
    ] {
        let r = req(engine, sql);
        assert!(
            !r.procedure && !r.powers.has(P::Delete),
            "{engine:?}: {sql} {r:?}"
        );
    }
    // Called routines stay stored.
    let r = req(MySql, "CREATE PROCEDURE p() BEGIN DELETE FROM t; END");
    assert!(!r.procedure && !r.powers.has(P::Delete));
}

#[test]
fn tsql_event_sessions_have_no_body() {
    let r = req(
        SqlServer,
        "ALTER EVENT SESSION s ON SERVER STATE = START DROP TABLE t",
    );
    assert!(
        r.powers.has(P::Drop) && r.powers.has(P::ServerConfig),
        "{r:?}"
    );
}

#[test]
fn duckdb_pivot_is_a_read() {
    ok(
        DuckDb,
        McpMode::ReadOnly,
        "PIVOT cities ON year USING sum(population)",
    );
    ok(
        DuckDb,
        McpMode::ReadOnly,
        "UNPIVOT t ON a, b INTO NAME k VALUE v",
    );
    needs(DuckDb, "PIVOT 'data.csv' ON year USING count(*)", P::Files);
}
