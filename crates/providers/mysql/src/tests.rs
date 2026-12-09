//! Provider, dialect and splitter tests that concern MySQL and MariaDB.

use super::*;
use gogosql_abstractions::{GgsError, RoutineArgument, RoutineDefinition, Value};
use std::collections::BTreeMap;

fn descriptor(provider: &MySqlProvider) -> ConnectionDescriptor {
    let mut parameters = BTreeMap::new();
    for parameter in provider.connection_parameters() {
        parameters.insert(
            parameter.name.to_string(),
            parameter
                .default_value
                .map_or_else(|| format!("value-{}", parameter.name), str::to_string),
        );
    }
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "test".into(),
        provider_id: provider.id(),
        parameters,
        environment: Default::default(),
        is_read_only: false,
    }
}

fn dialect() -> Arc<MySqlDialect> {
    MySqlDialect::instance()
}

fn function(name: &str, schema: &str) -> RoutineDefinition {
    RoutineDefinition {
        name: name.into(),
        schema_name: Some(schema.into()),
        is_function: true,
        ..Default::default()
    }
}

#[test]
fn the_provider_declares_a_usable_connection_form() {
    let provider = MySqlProvider::new();
    let parameters = provider.connection_parameters();
    for parameter in &parameters {
        assert!(parameter.display_name_key.starts_with("Connection_"));
        if parameter.kind == ConnectionParameterKind::Choice {
            assert_eq!(
                parameter.allowed_values.len(),
                parameter.allowed_value_keys.len()
            );
        }
    }
    let ssl = parameters
        .iter()
        .find(|p| p.name == SSL_MODE_PARAMETER)
        .unwrap();
    assert_eq!(
        ssl.allowed_values,
        vec!["Preferred", "Required", "None", "VerifyCA", "VerifyFull"]
    );
    assert_eq!(ssl.default_value, Some("Preferred"));
    assert!(
        !parameters
            .iter()
            .find(|p| p.name == DATABASE_PARAMETER)
            .unwrap()
            .is_required
    );
}

#[test]
fn the_provider_names_itself_and_its_dialect() {
    let provider = MySqlProvider::new();
    assert_eq!(provider.display_name_key(), "Provider_MySql");
    assert_eq!(provider.id(), ProviderId::new("mysql"));
    assert_eq!(provider.dialect().provider_id(), provider.id());
    let caps = provider.capabilities();
    assert!(
        caps.contains(
            ProviderCapabilities::MULTIPLE_RESULT_SETS | ProviderCapabilities::CANCEL_QUERY
        )
    );
    assert!(!caps.contains(ProviderCapabilities::TRANSACTIONAL_DDL));
    assert!(!caps.contains(ProviderCapabilities::SEQUENCES));
}

#[test]
fn the_connection_options_follow_the_form() {
    let provider = MySqlProvider::new();
    let mut d = descriptor(&provider);
    d.parameters
        .insert(PASSWORD_PARAMETER.into(), "s3cret".into());
    d.parameters.insert(PORT_PARAMETER.into(), "3307".into());
    d.parameters
        .insert(DATABASE_PARAMETER.into(), String::new());
    let opts = MySqlProvider::build_opts(&d, None);
    assert_eq!(opts.get_tcp_port(), 3307);
    assert_eq!(opts.get_db_name(), None);
    assert!(!opts.get_prefer_socket());
    assert!(
        opts.get_additional_capabilities()
            .contains(mysql::consts::CapabilityFlags::CLIENT_FOUND_ROWS)
    );
    assert!(!provider.describe_connection(&d).contains("s3cret"));
}

#[test]
fn ssl_modes_keep_their_saved_meaning() {
    assert_eq!(SslMode::parse("Preferred"), SslMode::Preferred);
    assert_eq!(SslMode::parse("Required"), SslMode::Required);
    assert_eq!(SslMode::parse("None"), SslMode::None);
    assert_eq!(SslMode::parse("VerifyCA"), SslMode::VerifyCa);
    assert_eq!(SslMode::parse("VerifyFull"), SslMode::VerifyFull);
    assert!(SslMode::None.ssl_opts().is_none());
    assert!(SslMode::Required.ssl_opts().unwrap().accept_invalid_certs());
    let ca = SslMode::VerifyCa.ssl_opts().unwrap();
    assert!(!ca.accept_invalid_certs() && ca.skip_domain_validation());
    let full = SslMode::VerifyFull.ssl_opts().unwrap();
    assert!(!full.accept_invalid_certs() && !full.skip_domain_validation());
}

#[test]
fn mariadb_gets_its_own_dialect() {
    let provider = MySqlProvider::new();
    let maria = ServerInfo::new("MariaDB", "11.4.2-MariaDB-ubu2404", "shop");
    let mysql = ServerInfo::new("MySQL", "8.4.0", "shop");
    assert!(is_mariadb(&maria));
    assert!(!is_mariadb(&mysql));
    let routine = function("double_it", "app");
    let body = "CREATE FUNCTION app.double_it(p INT) RETURNS INT RETURN p * 2";
    assert!(
        provider
            .dialect_for_server(&maria)
            .write_routine_replace(&routine, body)
            .starts_with("CREATE OR REPLACE FUNCTION")
    );
    assert!(
        provider
            .dialect_for_server(&mysql)
            .write_routine_replace(&routine, body)
            .starts_with("DROP FUNCTION IF EXISTS")
    );
}

#[test]
fn mariadb_replace_in_place_skips_leading_comments() {
    let provider = MySqlProvider::new();
    let maria = ServerInfo::new("MariaDB", "11.4.2-MariaDB-ubu2404", "shop");
    let dialect = provider.dialect_for_server(&maria);
    let routine = function("double_it", "app");
    for (body, expected) in [
        (
            "-- header\nCREATE FUNCTION app.double_it(p INT) RETURNS INT RETURN p * 2",
            "-- header\nCREATE OR REPLACE FUNCTION app.double_it",
        ),
        (
            "/* note */ CREATE DEFINER = `u`@`%` FUNCTION app.double_it() RETURNS INT RETURN 1",
            "/* note */ CREATE OR REPLACE DEFINER",
        ),
        (
            "# hash\n create or replace FUNCTION app.double_it() RETURNS INT RETURN 1",
            "# hash\n CREATE OR REPLACE FUNCTION",
        ),
    ] {
        let script = dialect.write_routine_replace_in_place(&routine, body);
        assert!(script.starts_with(expected), "{script}");
        assert!(!script.contains("OR REPLACE OR"), "{script}");
    }
}

#[test]
fn activity_and_kill_are_offered_for_connection_ids_only() {
    let provider = MySqlProvider::new();
    assert!(provider.activity_query().unwrap().contains("processlist"));
    assert_eq!(
        provider.kill_session_sql("17").as_deref(),
        Some("KILL CONNECTION 17")
    );
    assert_eq!(provider.kill_session_sql("17 OR 1"), None);
}

#[test]
fn backticks_quote_identifiers() {
    assert_eq!(dialect().quote_identifier("my table"), "`my table`");
    assert_eq!(dialect().quote_identifier("a`b"), "`a``b`");
    assert_eq!(dialect().qualified_name(Some("shop"), "t"), "`shop`.`t`");
}

#[test]
fn backslashes_are_escaped_inside_a_string() {
    assert_eq!(dialect().escape_literal("C:\\new\\"), "'C:\\\\new\\\\'");
    assert_eq!(dialect().escape_literal("it's"), "'it''s'");
    // Under NO_BACKSLASH_ESCAPES a backslash is written once.
    assert_eq!(
        MySqlDialect::no_backslash_escapes().escape_literal("C:\\new\\"),
        "'C:\\new\\'"
    );
    assert_eq!(
        dialect().format_literal(&Value::Text("a\\".into())),
        "'a\\\\'"
    );
}

#[test]
fn bytes_and_booleans_are_literals_mysql_reads() {
    assert_eq!(
        dialect().format_literal(&Value::Bytes(vec![0xDE, 0xAD])),
        "X'DEAD'"
    );
    assert_eq!(
        dialect().column_type_name(gogosql_abstractions::InferredColumnType::Boolean),
        "TINYINT(1)"
    );
    assert_eq!(
        dialect().column_type_name(gogosql_abstractions::InferredColumnType::Text),
        "VARCHAR(1000)"
    );
}

#[test]
fn an_offset_timestamp_is_written_in_utc_and_moved_to_the_session_zone() {
    use chrono::{FixedOffset, NaiveDate, TimeZone};
    let offset = FixedOffset::east_opt(2 * 3600).unwrap();
    let local = NaiveDate::from_ymd_opt(1970, 1, 1)
        .unwrap()
        .and_hms_opt(1, 0, 0)
        .unwrap();
    let value = offset.from_local_datetime(&local).unwrap();
    assert_eq!(
        dialect().format_literal(&Value::DateTimeTz(value)),
        // Moved by the session zone's offset on 31 December 1975, whose calendar is 1969's.
        "(CAST('1969-12-31 23:00:00' AS DATETIME(6)) + INTERVAL TIMESTAMPDIFF(SECOND, CAST('1975-12-31 23:00:00' AS DATETIME), FROM_UNIXTIME(189298800)) SECOND)"
    );
}

#[test]
fn a_calendar_twin_year_lies_inside_the_timestamp_range() {
    use crate::dialect::twin_year;
    use chrono::{Datelike, NaiveDate};
    for year in [1, 1600, 1900, 1969, 2000, 2038, 2100, 9999] {
        let twin = twin_year(year).unwrap();
        assert!((1971..=2037).contains(&twin), "{year} -> {twin}");
        let a = NaiveDate::from_ymd_opt(year, 1, 1).unwrap();
        let b = NaiveDate::from_ymd_opt(twin, 1, 1).unwrap();
        assert_eq!(a.weekday(), b.weekday());
        assert_eq!(
            NaiveDate::from_ymd_opt(year, 2, 29).is_some(),
            NaiveDate::from_ymd_opt(twin, 2, 29).is_some()
        );
    }
}

#[test]
fn an_offset_timestamp_in_range_uses_the_session_zone_rules_at_its_own_date() {
    // 2024-01-15T10:00:00.25+01:00 is 09:00:00.25 UTC: the server applies the zone's offset of
    // 15 January, whatever the offset on the day the statement runs.
    let value = chrono::DateTime::parse_from_rfc3339("2024-01-15T10:00:00.25+01:00").unwrap();
    assert_eq!(
        dialect().format_literal(&Value::DateTimeTz(value)),
        "FROM_UNIXTIME(1705309200.250000)"
    );
}

#[test]
fn a_procedure_is_called_with_call() {
    let procedure = RoutineDefinition {
        name: "purge".into(),
        schema_name: Some("app".into()),
        ..Default::default()
    };
    let arguments = [RoutineArgument {
        name: "p_value".into(),
        value: "42".into(),
    }];
    assert_eq!(
        dialect().write_routine_call(&procedure, &arguments),
        "CALL `app`.`purge`(42);"
    );
}

#[test]
fn the_routine_templates_exist() {
    assert!(
        dialect()
            .write_routine_template(Some("s"), "p", false)
            .unwrap()
            .starts_with("CREATE PROCEDURE `s`.`p`")
    );
    assert!(
        dialect()
            .write_routine_template(Some("s"), "f", true)
            .unwrap()
            .contains("DETERMINISTIC")
    );
}

#[test]
fn the_lexical_rules_are_mysqls() {
    let options = dialect().splitter_options().clone();
    assert!(options.supports_backtick_identifiers && options.supports_backslash_escapes);
    assert!(options.supports_hash_line_comments && options.supports_delimiter_directive);
    assert!(
        !MySqlDialect::no_backslash_escapes()
            .splitter_options()
            .supports_backslash_escapes
    );
}

// ---- routine replacement: the body is checked first---------------------------------------------------

#[test]
fn a_new_body_is_compiled_under_a_scratch_name_before_the_original_is_dropped() {
    let routine = function("double_it", "app");
    let body = "CREATE FUNCTION app.double_it(p integer) RETURNS integer RETURN p * 2;";
    let script = dialect().write_routine_replace(&routine, body);
    let check = script
        .find("CREATE FUNCTION `app`.`double_it__gogosql_check`(p integer)")
        .expect(&script);
    let drop_check = script
        .find("DROP FUNCTION `app`.`double_it__gogosql_check`;")
        .expect(&script);
    let drop_original = script
        .find("DROP FUNCTION IF EXISTS `app`.`double_it`;")
        .expect(&script);
    let create = script.rfind(body).expect(&script);
    // A body the server refuses fails at the check, before the original is touched.
    assert!(
        script.starts_with("DROP FUNCTION IF EXISTS `app`.`double_it__gogosql_check`;"),
        "{script}"
    );
    assert!(
        check < drop_check && drop_check < drop_original && drop_original < create,
        "{script}"
    );
}

#[test]
fn the_scratch_copy_keeps_the_definer_and_a_begin_end_body() {
    let routine = RoutineDefinition {
        name: "purge".into(),
        schema_name: Some("shop".into()),
        ..Default::default()
    };
    let body = "CREATE DEFINER=`gogosql`@`%` PROCEDURE `purge`(IN p INT)\nBEGIN\n  DELETE FROM t WHERE id = p;\nEND";
    let script = dialect().write_routine_replace(&routine, body);
    assert!(
        script.contains(
            "CREATE DEFINER=`gogosql`@`%` PROCEDURE `shop`.`purge__gogosql_check`(IN p INT)\nBEGIN"
        ),
        "{script}"
    );
    assert!(script.ends_with(body), "{script}");
}

#[test]
fn a_header_that_cannot_be_read_falls_back_to_drop_and_create() {
    let routine = function("f", "s");
    let body = "DELIMITER //\nCREATE FUNCTION f() RETURNS INT RETURN 1 //";
    let script = dialect().write_routine_replace_in_place(&routine, body);
    assert_eq!(
        script,
        format!("DROP FUNCTION IF EXISTS `s`.`f`;\n\n{body}")
    );
}

#[test]
fn the_scratch_name_stays_within_64_characters() {
    let long = "x".repeat(70);
    assert_eq!(dialect::scratch_name(&long).chars().count(), 64);
    assert_eq!(dialect::scratch_name("f"), "f__gogosql_check");
    assert_eq!(
        dialect::rename_routine_in_header(
            "create   function if not exists `a`.`b` () returns int return 1",
            "`x`"
        )
        .as_deref(),
        Some("create   function if not exists `x` () returns int return 1")
    );
}

#[test]
fn a_body_under_another_name_renames_the_routine() {
    let routine = function("count_orders", "shop");
    let script = dialect().write_routine_replace(
        &routine,
        "CREATE DEFINER=`gogosql`@`%` FUNCTION `count_orders_v2`(p INT) RETURNS INT RETURN 1",
    );
    assert_eq!(
        script,
        "CREATE DEFINER=`gogosql`@`%` FUNCTION `count_orders_v2`(p INT) RETURNS INT RETURN 1;\n\nDROP FUNCTION `shop`.`count_orders`;"
    );
}

// ---- views (needs gogosql-sql's view statement parser) -----------------------------------------

#[test]
fn a_view_is_changed_in_place_keeping_its_definer() {
    assert!(
        dialect()
            .write_view_replace(
                Some("shop"),
                "v_orders",
                "CREATE VIEW v_orders AS SELECT 1 AS n"
            )
            .starts_with("ALTER VIEW")
    );
    let script = dialect().write_view_replace(
        Some("shop"),
        "v",
        "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `shop`.`v` AS select 1",
    );
    assert!(script.starts_with("ALTER ALGORITHM=UNDEFINED"), "{script}");
    assert!(script.contains("DEFINER=`root`@`%`"), "{script}");
    assert!(script.contains("VIEW `shop`.`v` AS"), "{script}");
}

// ---- splitter behaviour (needs gogosql-sql's splitter) -----------------------------------------

fn texts(d: &MySqlDialect, sql: &str) -> Vec<String> {
    d.split(sql).into_iter().map(|s| s.text).collect()
}

#[test]
fn hash_comments_and_escaped_quotes_do_not_end_a_statement() {
    assert_eq!(
        texts(&dialect(), "SELECT 1 # a; comment\n; SELECT 2").len(),
        2
    );
    assert_eq!(texts(&dialect(), r"SELECT 'a\'; b' AS v").len(), 1);
    // Under NO_BACKSLASH_ESCAPES a string ending in a backslash ends there.
    assert_eq!(
        texts(
            &MySqlDialect::no_backslash_escapes(),
            r"SELECT 'a\'; SELECT 2"
        )
        .len(),
        2
    );
}

#[test]
fn the_delimiter_directive_and_begin_end_bodies_are_honoured() {
    let script = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END //\nDELIMITER ;\nSELECT 3;";
    let statements = texts(&dialect(), script);
    assert_eq!(statements.len(), 2);
    assert!(statements[0].starts_with("CREATE PROCEDURE") && statements[0].ends_with("END"));
    assert_eq!(statements[1], "SELECT 3");

    let script =
        "CREATE PROCEDURE p() BEGIN SELECT CASE WHEN 1 THEN 1 END; SELECT 2; END; SELECT 3;";
    let statements = texts(&dialect(), script);
    assert_eq!(statements.len(), 2);
    assert!(statements[0].ends_with("END"));
}

#[test]
fn the_checked_replace_script_splits_into_its_five_statements() {
    let routine = RoutineDefinition {
        name: "purge".into(),
        schema_name: Some("shop".into()),
        ..Default::default()
    };
    let body =
        "CREATE PROCEDURE `shop`.`purge`(IN p INT)\nBEGIN\n  DELETE FROM t WHERE id = p;\nEND";
    let statements = texts(&dialect(), &dialect().write_routine_replace(&routine, body));
    assert_eq!(statements.len(), 5, "{statements:#?}");
    assert!(statements[1].contains("purge__gogosql_check") && statements[1].ends_with("END"));
}

// ---- live server (scripts/dev-databases.py) ---------------------------------------------------

/// `GOGOSQL_TEST_MYSQL_HOST` (and optional `_PORT`, `_DATABASE`, `_USER`, `_PASSWORD`) point the
/// live tests at a server; dev/compose.yaml starts MySQL on 3306 and MariaDB on 3307.
fn live_descriptor() -> ConnectionDescriptor {
    let env =
        |name: &str, fallback: &str| std::env::var(name).unwrap_or_else(|_| fallback.to_string());
    let mut parameters = BTreeMap::new();
    parameters.insert(
        HOST_PARAMETER.into(),
        env("GOGOSQL_TEST_MYSQL_HOST", "127.0.0.1"),
    );
    parameters.insert(
        PORT_PARAMETER.into(),
        env("GOGOSQL_TEST_MYSQL_PORT", "3306"),
    );
    parameters.insert(
        DATABASE_PARAMETER.into(),
        env("GOGOSQL_TEST_MYSQL_DATABASE", "shop"),
    );
    parameters.insert(
        USERNAME_PARAMETER.into(),
        env("GOGOSQL_TEST_MYSQL_USER", "gogosql"),
    );
    parameters.insert(
        PASSWORD_PARAMETER.into(),
        env("GOGOSQL_TEST_MYSQL_PASSWORD", "GoGoSql2026"),
    );
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "live".into(),
        provider_id: ProviderId::new(PROVIDER_KEY),
        parameters,
        environment: Default::default(),
        is_read_only: false,
    }
}

fn live() -> Box<dyn DriverConnection> {
    MySqlProvider::new()
        .connect(&live_descriptor(), &CancellationToken::none())
        .expect("connect")
}

#[test]
#[ignore = "needs a MySQL or MariaDB server (GOGOSQL_TEST_MYSQL_*)"]
fn live_values_identity_truncation_and_parameters() {
    use gogosql_data::{CommandOptions, DriverResult};
    let mut conn = live();
    conn.execute("DROP TABLE IF EXISTS ggs_rust_probe", &[])
        .unwrap();
    conn.execute(
        "CREATE TABLE ggs_rust_probe (id INT AUTO_INCREMENT PRIMARY KEY, amount DECIMAL(12,3), flag TINYINT(1), \
         doc JSON, at DATETIME(3), span TIME, bin VARBINARY(4))",
        &[],
    )
    .unwrap();
    for _ in 0..3 {
        conn.execute(
            "INSERT INTO ggs_rust_probe (amount, flag, doc, at, span, bin) VALUES (@a, 1, '{\"k\": 1}', NOW(3), '-01:02:03', 0xDEAD)",
            &[("@a".into(), Value::Decimal("12.500".into()))],
        )
        .unwrap();
    }
    let options = CommandOptions {
        max_rows: 2,
        timeout_seconds: 30,
        ..Default::default()
    };
    let (results, _) = conn
        .run("SELECT id AS ident, amount, flag, doc, span, bin, id + 1 AS calc FROM ggs_rust_probe ORDER BY id", &[], &options, &CancellationToken::none())
        .unwrap();
    let DriverResult::Rows {
        columns,
        rows,
        truncated,
        ..
    } = &results[0]
    else {
        panic!()
    };
    assert!(*truncated);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1], Value::Decimal("12.500".into()));
    assert_eq!(rows[0][2], Value::Bool(true));
    assert_eq!(
        rows[0][4],
        Value::Interval(gogosql_abstractions::Interval::from_micros(
            -(3600 + 120 + 3) * 1_000_000
        ))
    );
    assert_eq!(rows[0][5], Value::Bytes(vec![0xDE, 0xAD]));
    let id = columns[0].origin.as_ref().unwrap();
    assert_eq!(
        (id.table.as_str(), id.column.as_str()),
        ("ggs_rust_probe", "id")
    );
    assert!(id.is_key && id.is_auto_increment);
    assert!(columns[6].origin.is_none());

    let (_, rows) = conn
        .query(
            "SELECT COUNT(*) FROM ggs_rust_probe WHERE amount = @p0",
            &[("@p0".into(), Value::Decimal("12.5".into()))],
        )
        .unwrap();
    assert_eq!(rows[0][0], Value::Int(3));

    // The connection is still usable after a truncated read.
    assert_eq!(
        conn.query_strings("SELECT 'ok'", &[]).unwrap(),
        vec!["ok".to_string()]
    );
    conn.execute("DROP TABLE ggs_rust_probe", &[]).unwrap();
}

#[test]
#[ignore = "needs a MySQL or MariaDB server (GOGOSQL_TEST_MYSQL_*)"]
fn live_errors_results_sets_warnings_and_cancel() {
    use gogosql_data::{CommandOptions, DriverResult};
    let mut conn = live();
    match conn
        .query("SELECT * FROM no_such_table_here", &[])
        .unwrap_err()
    {
        GgsError::Database { engine_code, .. } => assert_eq!(engine_code.as_deref(), Some("1146")),
        other => panic!("{other:?}"),
    }
    let (results, _) = conn
        .run(
            "SELECT 1; SELECT 2, 3",
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .unwrap();
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, DriverResult::Rows { .. }))
            .count(),
        2
    );
    let (_, messages) = conn
        .run(
            "SELECT CAST('x' AS SIGNED)",
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .unwrap();
    assert!(!messages.is_empty());

    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        trigger.cancel();
    });
    let outcome = conn.run("SELECT SLEEP(10)", &[], &CommandOptions::default(), &cancel);
    // KILL QUERY ends SLEEP early with a result of 1 rather than an error, so either answer is a
    // cancelled command.
    assert!(outcome.is_err() || cancel.is_cancelled());
    assert!(conn.is_alive());
}

#[test]
#[ignore = "needs a MySQL or MariaDB server (GOGOSQL_TEST_MYSQL_*)"]
fn live_checked_routine_replace_keeps_the_routine_when_the_body_is_refused() {
    let provider = MySqlProvider::new();
    let mut conn = live();
    let info = conn.server_info().unwrap();
    let none = gogosql_abstractions::CancellationToken::none();
    let dialect = provider
        .dialect_for_connection(
            &info,
            conn.as_mut(),
            gogosql_data::provider::PlanLimits::new(&none, 0),
        )
        .unwrap();
    conn.execute("DROP FUNCTION IF EXISTS ggs_rust_double", &[])
        .unwrap();
    conn.execute(
        "CREATE FUNCTION ggs_rust_double(p INT) RETURNS INT DETERMINISTIC RETURN p * 2",
        &[],
    )
    .unwrap();
    let routine = RoutineDefinition {
        name: "ggs_rust_double".into(),
        schema_name: Some("shop".into()),
        is_function: true,
        ..Default::default()
    };
    let script = dialect.write_routine_replace(
        &routine,
        "CREATE FUNCTION ggs_rust_double(p INT) RETURNS INT DETERMINISTIC RETURN p * * 2",
    );
    let mut failed = false;
    for statement in dialect.split(&script) {
        if conn.execute(&statement.text, &[]).is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed);
    assert_eq!(
        conn.query_strings("SELECT ggs_rust_double(21)", &[])
            .unwrap(),
        vec!["42".to_string()]
    );
    conn.execute("DROP FUNCTION ggs_rust_double", &[]).unwrap();
}

/// "Load more" interleaved with other work on the connection: each catalogue-style call closes
/// the open cursor first, and a later fetch finds no cursor instead of reading another
/// statement's rows.
#[test]
#[ignore = "needs a MySQL or MariaDB server (GOGOSQL_TEST_MYSQL_*)"]
fn live_cursor_interleaved_with_other_calls() {
    use gogosql_data::{CommandOptions, DriverResult};
    let mut conn = live();
    let cancel = CancellationToken::none();
    let options = CommandOptions {
        max_rows: 2,
        timeout_seconds: 30,
        ..Default::default()
    };
    let sql = "SELECT seq FROM (SELECT 1 AS seq UNION ALL SELECT 2 UNION ALL SELECT 3 \
               UNION ALL SELECT 4 UNION ALL SELECT 5) AS t ORDER BY seq";
    let opened = conn.open_row_cursor(sql, &options, &cancel).unwrap();
    assert!(matches!(
        opened,
        Some(DriverResult::Rows { ref rows, truncated: true, .. }) if rows.len() == 2
    ));
    let more = conn.fetch_row_cursor(1, &cancel).unwrap().expect("rows");
    assert_eq!(more.len(), 1);
    // Another command on the connection closes the cursor rather than desyncing the protocol.
    assert!(conn.server_info().is_ok());
    assert!(conn.fetch_row_cursor(1, &cancel).unwrap().is_none());
    assert!(conn.is_alive());
    // And again, with a fresh cursor and a plain statement in between.
    conn.open_row_cursor(sql, &options, &cancel).unwrap();
    assert_eq!(conn.execute("DO 1", &[]).unwrap(), 0);
    assert!(conn.fetch_row_cursor(1, &cancel).unwrap().is_none());
}

#[test]
fn a_definer_of_current_user_keeps_the_in_place_replace() {
    assert_eq!(
        dialect::rename_routine_in_header(
            "CREATE DEFINER=CURRENT_USER() PROCEDURE `p`() SELECT 1",
            "`x`"
        )
        .as_deref(),
        Some("CREATE DEFINER=CURRENT_USER() PROCEDURE `x`() SELECT 1")
    );
    assert_eq!(
        dialect::rename_routine_in_header(
            "CREATE DEFINER = CURRENT_USER PROCEDURE p() SELECT 1",
            "x"
        )
        .as_deref(),
        Some("CREATE DEFINER = CURRENT_USER PROCEDURE x() SELECT 1")
    );
}

#[test]
fn auto_increment_is_the_identity_and_never_restated_from_the_attributes() {
    assert_eq!(
        ddl::restatable_attributes(Some("auto_increment")),
        String::new()
    );
    assert_eq!(
        ddl::restatable_attributes(Some("DEFAULT_GENERATED on update CURRENT_TIMESTAMP")),
        "on update CURRENT_TIMESTAMP"
    );
    use gogosql_sql::DdlGenerator;
    let generator = ddl::MySqlDdlGenerator::new();
    let d = dialect();
    let mut column = gogosql_abstractions::ColumnDefinition::new("id", "BIGINT");
    column.is_nullable = false;
    column.engine_attributes = Some("auto_increment".into());
    column.identity = Some(gogosql_abstractions::ColumnIdentity::default());
    let with = generator.column_clause(d.as_ref(), &column);
    assert_eq!(with.matches("AUTO_INCREMENT").count(), 1, "{with}");
    assert!(!with.contains("auto_increment"), "{with}");
    column.identity = None;
    let without = generator.column_clause(d.as_ref(), &column);
    assert!(
        !without.to_ascii_uppercase().contains("AUTO_INCREMENT"),
        "{without}"
    );
}

#[test]
fn two_dashes_without_a_space_are_not_a_comment_in_a_routine_header() {
    // `-- ` followed by whitespace is a comment and is skipped.
    assert_eq!(
        dialect::rename_routine_in_header("CREATE -- note\nPROCEDURE p() SELECT 1", "x").as_deref(),
        Some("CREATE -- note\nPROCEDURE x() SELECT 1")
    );
    // `--x` is not: the header is not of the expected shape and must not be misread.
    assert_eq!(
        dialect::rename_routine_in_header("CREATE --x\nPROCEDURE p() SELECT 1", "x"),
        None
    );
    assert!(params::starts_dash_comment(b"--"));
    assert!(!params::starts_dash_comment(b"--1"));
}

#[test]
fn a_server_that_never_greets_fails_the_handshake_instead_of_hanging() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // Accepts the connection and keeps it open without ever writing.
    let holder = std::thread::spawn(move || listener.accept().map(|(socket, _)| socket));
    let provider = MySqlProvider::new();
    let mut d = descriptor(&provider);
    d.parameters
        .insert(HOST_PARAMETER.into(), "127.0.0.1".into());
    d.parameters.insert(PORT_PARAMETER.into(), port.to_string());
    let opts = MySqlProvider::build_opts(&d, None);
    assert!(opts.get_read_timeout().is_some() && opts.get_write_timeout().is_some());
    let short = mysql::OptsBuilder::from_opts(opts)
        .read_timeout(Some(std::time::Duration::from_millis(300)))
        .into();
    let started = std::time::Instant::now();
    assert!(connect_live(short).is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    drop(holder.join());
}

#[test]
fn a_zoned_value_outside_the_timestamp_range_uses_the_session_zone_rules() {
    use crate::dialect::SessionZone;
    // 1969-07-20T20:17:00Z: Rome was on summer time (+02:00) that day.
    let value = chrono::DateTime::parse_from_rfc3339("1969-07-20T20:17:00+00:00").unwrap();
    let rome =
        MySqlDialect::for_session(false, true, SessionZone::parse("Europe/Rome", ""), "8.0.36");
    assert_eq!(
        rome.format_literal(&Value::DateTimeTz(value)),
        "CAST('1969-07-20 22:17:00' AS DATETIME(6))"
    );
    // SYSTEM reads the server's own zone; a fixed offset is used as it is.
    assert_eq!(
        SessionZone::parse("SYSTEM", "UTC"),
        SessionZone::Named(chrono_tz::UTC)
    );
    let fixed = MySqlDialect::for_session(false, true, SessionZone::parse("-05:30", ""), "8.0.36");
    assert_eq!(
        fixed.format_literal(&Value::DateTimeTz(value)),
        "CAST('1969-07-20 14:47:00' AS DATETIME(6))"
    );
    // A zone name the database does not hold keeps the server-side fallback.
    assert_eq!(SessionZone::parse("CEST", ""), SessionZone::Unknown);
    // SYSTEM named by an abbreviation (`EST` is also a tz zone without daylight saving time)
    // is not trusted: the server converts it with its own rules.
    assert_eq!(SessionZone::parse("SYSTEM", "EST"), SessionZone::Unknown);
    assert_eq!(SessionZone::parse("SYSTEM", "CET"), SessionZone::Unknown);
    assert_eq!(
        SessionZone::parse("SYSTEM", "Europe/Rome"),
        SessionZone::Named(chrono_tz::Europe::Rome)
    );
}

#[test]
fn a_set_of_the_zone_or_mode_refreshes_the_dialect() {
    use crate::changes_dialect;
    assert!(changes_dialect("SET time_zone = 'Europe/Rome'"));
    assert!(changes_dialect(
        "set @@session.sql_mode = 'NO_BACKSLASH_ESCAPES'"
    ));
    assert!(changes_dialect(
        "SET SESSION TIME_ZONE='+02:00', autocommit = 1"
    ));
    assert!(!changes_dialect("SET autocommit = 1"));
    assert!(!changes_dialect("SETTINGS time_zone"));
    assert!(!changes_dialect("SELECT @@time_zone"));
}

/// Audit cycle 19: a MariaDB dialect bound to a session's time zone is a fresh instance, and it
/// is still told apart as MariaDB (the plan reader picks `ANALYZE FORMAT=JSON` from it).
#[test]
fn mariadb_flavour_survives_a_session_zone() {
    use crate::dialect::{SessionZone, is_mariadb_dialect};
    let zoned = MySqlDialect::for_session(true, true, SessionZone::parse("UTC", ""), "8.0.36");
    assert!(is_mariadb_dialect(zoned.as_ref()));
    let fixed = MySqlDialect::for_session(true, false, SessionZone::parse("+02:00", ""), "8.0.36");
    assert!(is_mariadb_dialect(fixed.as_ref()));
    let mysql = MySqlDialect::for_session(false, true, SessionZone::parse("UTC", ""), "8.0.36");
    assert!(!is_mariadb_dialect(mysql.as_ref()));
    assert!(!is_mariadb_dialect(MySqlDialect::instance().as_ref()));
}

#[test]
fn row_errors_under_hy000_end_only_their_statement() {
    use gogosql_sql::{Dialect, ErrorScope};
    let error = |state: &str, code: &str| GgsError::Database {
        message: "x".into(),
        sql_state: Some(state.into()),
        engine_code: Some(code.into()),
        position: None,
    };
    let d = MySqlDialect::instance();
    // 1366: a value the column refuses; 1364: no default.
    assert_eq!(
        d.error_scope(&error("HY000", "1366")),
        ErrorScope::Statement
    );
    assert_eq!(
        d.error_scope(&error("HY000", "1364")),
        ErrorScope::Statement
    );
    // Any other HY000 still ends the session, and so does a lost connection.
    assert_eq!(d.error_scope(&error("HY000", "1205")), ErrorScope::Session);
    assert_eq!(
        d.error_scope(&GgsError::connection_lost("gone")),
        ErrorScope::Session
    );
    // A missing table (42S02) is the statement's own.
    assert_eq!(
        d.error_scope(&error("42S02", "1146")),
        ErrorScope::Statement
    );
}

#[test]
fn column_names_match_in_any_case_while_table_names_stay_exact() {
    use gogosql_sql::Dialect;
    let d = MySqlDialect::instance();
    assert!(d.column_rules().same("Total", "TOTAL"));
    assert!(!d.identifier_rules().same("Orders", "orders"));
}

/// A session's dialect carries the server version, so the catalogue does not ask for it again.
#[test]
fn a_session_dialect_knows_its_server_version() {
    use crate::dialect::SessionZone;
    use gogosql_sql::Dialect;
    let session = MySqlDialect::for_session(true, true, SessionZone::Unknown, "10.1.48-MariaDB");
    assert_eq!(session.server_version(), Some("10.1.48-MariaDB"));
    assert!(!crate::catalog::mariadb_quotes_defaults(
        session.server_version().unwrap()
    ));
    assert_eq!(MySqlDialect::instance().server_version(), None);
}
