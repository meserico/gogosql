//! Provider, dialect and splitter tests that concern PostgreSQL.

use super::*;
use chrono::NaiveDate;
use gogosql_abstractions::{RoutineArgument, RoutineDefinition, Value};
use std::collections::BTreeMap;

fn descriptor(provider: &PostgreSqlProvider) -> ConnectionDescriptor {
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

fn dialect() -> Arc<PostgreSqlDialect> {
    PostgreSqlDialect::instance()
}

#[test]
fn the_provider_declares_a_usable_connection_form() {
    let provider = PostgreSqlProvider::new();
    let parameters = provider.connection_parameters();
    assert!(!parameters.is_empty());
    for parameter in &parameters {
        assert!(!parameter.name.trim().is_empty());
        assert!(parameter.display_name_key.starts_with("Connection_"));
        if parameter.kind == ConnectionParameterKind::Choice {
            assert!(!parameter.allowed_values.is_empty());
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
        vec!["Prefer", "Require", "Disable", "VerifyCA", "VerifyFull"]
    );
    assert_eq!(ssl.default_value, Some("Prefer"));
}

#[test]
fn the_provider_names_itself_through_a_localization_key() {
    let provider = PostgreSqlProvider::new();
    assert!(provider.display_name_key().starts_with("Provider_"));
    assert_eq!(provider.id(), ProviderId::new("postgresql"));
    assert_eq!(provider.dialect().provider_id(), provider.id());
}

#[test]
fn the_capabilities_match_the_engine() {
    let caps = PostgreSqlProvider::new().capabilities();
    assert!(caps.contains(
        ProviderCapabilities::MATERIALIZED_VIEWS | ProviderCapabilities::TRANSACTIONAL_DDL
    ));
    assert!(
        caps.contains(ProviderCapabilities::SERVER_MESSAGES | ProviderCapabilities::EXECUTION_PLAN)
    );
    assert!(!caps.contains(ProviderCapabilities::MULTIPLE_RESULT_SETS));
    assert!(!caps.contains(ProviderCapabilities::PACKAGES));
}

#[test]
fn the_connection_description_never_carries_the_password() {
    let provider = PostgreSqlProvider::new();
    let mut d = descriptor(&provider);
    d.parameters
        .insert(PASSWORD_PARAMETER.into(), "s3cret".into());
    let text = provider.describe_connection(&d);
    assert!(!text.contains("s3cret"));
    assert!(text.contains("Host=localhost"));
    assert!(!text.contains("read_only"));
    d.is_read_only = true;
    assert!(
        provider
            .describe_connection(&d)
            .contains("default_transaction_read_only=on")
    );
}

#[test]
fn a_read_only_connection_is_pushed_down_to_the_engine() {
    let provider = PostgreSqlProvider::new();
    let mut d = descriptor(&provider);
    d.is_read_only = true;
    let config = PostgreSqlProvider::build_config(&d).unwrap();
    assert_eq!(
        config.get_options(),
        Some("-c default_transaction_read_only=on")
    );
    d.is_read_only = false;
    assert_eq!(
        PostgreSqlProvider::build_config(&d).unwrap().get_options(),
        None
    );
}

#[test]
fn an_invalid_port_is_refused_instead_of_replaced() {
    let provider = PostgreSqlProvider::new();
    let mut d = descriptor(&provider);
    d.parameters.insert(PORT_PARAMETER.into(), "54x32".into());
    let Err(gogosql_abstractions::GgsError::Detailed(detail)) =
        PostgreSqlProvider::build_config(&d)
    else {
        panic!("an invalid port must be refused");
    };
    assert_eq!(detail.code.as_deref(), Some("GGS-PG-0006"));
    d.parameters.insert(PORT_PARAMETER.into(), " 6543 ".into());
    assert_eq!(
        PostgreSqlProvider::build_config(&d).unwrap().get_ports(),
        &[6543]
    );
}

#[test]
fn ssl_modes_keep_their_saved_meaning() {
    assert_eq!(SslMode::parse("Prefer"), SslMode::Prefer);
    assert_eq!(SslMode::parse("Require"), SslMode::Require);
    assert_eq!(SslMode::parse("Disable"), SslMode::Disable);
    assert_eq!(SslMode::parse("VerifyCA"), SslMode::VerifyCa);
    assert_eq!(SslMode::parse("VerifyFull"), SslMode::VerifyFull);
    assert_eq!(SslMode::parse("nonsense"), SslMode::Prefer);
    for mode in [
        SslMode::Prefer,
        SslMode::Require,
        SslMode::Disable,
        SslMode::VerifyCa,
        SslMode::VerifyFull,
    ] {
        assert!(tls_connector(mode, &crate::TlsFiles::default()).is_ok());
    }
}

#[test]
fn activity_and_kill_are_offered_for_process_ids_only() {
    let provider = PostgreSqlProvider::new();
    assert!(
        provider
            .activity_query()
            .unwrap()
            .contains("pg_stat_activity")
    );
    assert_eq!(
        provider.kill_session_sql("4242").as_deref(),
        Some("SELECT pg_terminate_backend(4242)")
    );
    assert_eq!(provider.kill_session_sql("1; DROP TABLE x"), None);
    assert_eq!(provider.kill_session_sql(""), None);
}

#[test]
fn identifiers_are_double_quoted_and_rows_limited_with_limit() {
    let d = dialect();
    assert_eq!(d.quote_identifier("my \"table\""), "\"my \"\"table\"\"\"");
    let sql = d.build_row_limited_select("\"public\".\"t\"", 50);
    assert!(sql.ends_with("LIMIT 50;"), "{sql}");
}

#[test]
fn bytes_are_written_as_bytea_rather_than_a_bit_string() {
    assert_eq!(
        dialect().format_literal(&Value::Bytes(vec![0xDE, 0xAD])),
        r"E'\\xDEAD'::bytea"
    );
    assert_eq!(dialect().format_literal(&Value::Bool(true)), "TRUE");
}

#[test]
fn a_timestamp_carries_only_the_digits_it_has() {
    let value = NaiveDate::from_ymd_opt(2024, 1, 2)
        .unwrap()
        .and_hms_milli_opt(3, 4, 5, 120)
        .unwrap();
    assert_eq!(
        dialect().format_literal(&Value::DateTime(value)),
        "'2024-01-02 03:04:05.12'"
    );
}

#[test]
fn a_number_that_is_not_finite_is_written_as_text() {
    assert_eq!(dialect().format_literal(&Value::Float(f64::NAN)), "'NaN'");
}

#[test]
fn a_routine_is_called_with_select_or_call() {
    let function = RoutineDefinition {
        name: "double_it".into(),
        schema_name: Some("app".into()),
        is_function: true,
        return_type_name: Some("integer".into()),
        parameters: vec![],
    };
    let procedure = RoutineDefinition {
        name: "purge".into(),
        is_function: false,
        return_type_name: None,
        ..function.clone()
    };
    let arguments = [RoutineArgument {
        name: "p_value".into(),
        value: "42".into(),
    }];
    assert_eq!(
        dialect().write_routine_call(&function, &arguments),
        "SELECT \"app\".\"double_it\"(42);"
    );
    assert_eq!(
        dialect().write_routine_call(&procedure, &arguments),
        "CALL \"app\".\"purge\"(42);"
    );
}

#[test]
fn the_routine_templates_exist() {
    assert!(
        dialect()
            .write_routine_template(Some("s"), "new_procedure", false)
            .unwrap()
            .contains("PROCEDURE \"s\".\"new_procedure\"")
    );
    assert!(
        dialect()
            .write_routine_template(Some("s"), "new_function", true)
            .unwrap()
            .contains("$$")
    );
}

#[test]
fn a_view_is_created_over_a_query() {
    assert_eq!(
        dialect().write_create_view(Some("public"), "busy_cities", "SELECT 1;"),
        "CREATE VIEW \"public\".\"busy_cities\" AS\nSELECT 1;"
    );
}

#[test]
fn inferred_types_have_postgresql_names() {
    use gogosql_abstractions::InferredColumnType as T;
    assert_eq!(dialect().column_type_name(T::WholeNumber), "bigint");
    assert_eq!(dialect().column_type_name(T::FractionalNumber), "numeric");
    assert_eq!(dialect().column_type_name(T::Text), "text");
}

#[test]
fn the_lexical_rules_are_postgresqls() {
    let options = dialect().splitter_options().clone();
    assert!(options.supports_dollar_quoting);
    assert!(options.supports_escape_string_prefix);
    assert!(options.supports_nested_block_comments);
    assert!(!options.supports_backslash_escapes);
    assert!(!options.supports_hash_line_comments);
    assert_eq!(
        options.routine_bodies,
        gogosql_abstractions::RoutineBodyRule::BeginEnd
    );
}

// ---- splitter behaviour (needs gogosql-sql's splitter) -----------------------------------------

fn texts(sql: &str) -> Vec<String> {
    dialect().split(sql).into_iter().map(|s| s.text).collect()
}

#[test]
fn a_dollar_quoted_body_is_kept_intact() {
    assert_eq!(
        texts("CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END; $$;\nSELECT 1").len(),
        2
    );
    let sql = "CREATE FUNCTION f() RETURNS int AS $body$ BEGIN RETURN 1; END; $body$ LANGUAGE plpgsql;\nSELECT f();";
    assert_eq!(texts(sql).len(), 2);
}

#[test]
fn a_literal_ending_in_a_backslash_is_complete() {
    assert_eq!(
        texts(r"SELECT 'C:\'; SELECT 2;"),
        vec![r"SELECT 'C:\'".to_string(), "SELECT 2".to_string()]
    );
}

#[test]
fn an_escape_string_still_honours_its_backslashes() {
    let statements = texts(r"SELECT E'it\'s; fine'; SELECT 2;");
    assert_eq!(statements.len(), 2);
    assert_eq!(statements[0], r"SELECT E'it\'s; fine'");
}

#[test]
fn an_identifier_ending_in_e_is_not_an_escape_prefix() {
    assert_eq!(texts(r"SELECT 1 AS some'\'; SELECT 2;").len(), 2);
}

#[test]
fn a_dollar_inside_an_identifier_or_a_positional_parameter_opens_no_body() {
    assert_eq!(texts("SELECT foo$bar$baz FROM t; SELECT 2;").len(), 2);
    assert_eq!(texts("SELECT $1, $2; SELECT 3;").len(), 2);
}

// ---- view and routine replacement (needs gogosql-sql's view statement / routine header) -------

#[test]
fn a_view_is_written_again_with_or_replace() {
    assert!(
        dialect()
            .write_view_replace(
                Some("public"),
                "v_orders",
                "CREATE VIEW public.v_orders AS SELECT 1 AS n"
            )
            .starts_with("CREATE OR REPLACE VIEW")
    );
}

#[test]
fn a_routine_is_replaced_with_or_replace() {
    let function = RoutineDefinition {
        name: "double_it".into(),
        schema_name: Some("app".into()),
        is_function: true,
        ..Default::default()
    };
    let body = "CREATE FUNCTION app.double_it(p integer) RETURNS integer AS 'SELECT p * 2';";
    assert!(
        dialect()
            .write_routine_replace(&function, body)
            .starts_with("CREATE OR REPLACE FUNCTION")
    );
}

#[test]
fn a_body_under_another_name_renames_the_routine() {
    let routine = RoutineDefinition {
        name: "count_orders".into(),
        schema_name: Some("public".into()),
        is_function: true,
        ..Default::default()
    };
    let script = dialect().write_routine_replace(
        &routine,
        "CREATE OR REPLACE FUNCTION public.count_orders_v2(p integer) RETURNS integer AS $$ SELECT 1 $$ LANGUAGE sql",
    );
    // A plain CREATE, never OR REPLACE: a rename onto another routine's name is refused rather
    // than overwriting that routine.
    assert!(
        script.starts_with("CREATE FUNCTION public.count_orders_v2"),
        "{script}"
    );
    assert!(
        script.ends_with("DROP FUNCTION \"public\".\"count_orders\";"),
        "{script}"
    );
}

// ---- live server (scripts/dev-databases.py) ---------------------------------------------------

/// `GOGOSQL_TEST_PG_HOST` (and optional `_PORT`, `_DATABASE`, `_USER`, `_PASSWORD`) point the
/// live tests at a server; `scripts/dev-databases.py` starts one from `dev/compose.yaml`.
fn live_descriptor() -> ConnectionDescriptor {
    let env =
        |name: &str, fallback: &str| std::env::var(name).unwrap_or_else(|_| fallback.to_string());
    let mut parameters = BTreeMap::new();
    parameters.insert(
        HOST_PARAMETER.into(),
        env("GOGOSQL_TEST_PG_HOST", "localhost"),
    );
    parameters.insert(PORT_PARAMETER.into(), env("GOGOSQL_TEST_PG_PORT", "5432"));
    parameters.insert(
        DATABASE_PARAMETER.into(),
        env("GOGOSQL_TEST_PG_DATABASE", "shop"),
    );
    parameters.insert(
        USERNAME_PARAMETER.into(),
        env("GOGOSQL_TEST_PG_USER", "gogosql"),
    );
    parameters.insert(
        PASSWORD_PARAMETER.into(),
        env("GOGOSQL_TEST_PG_PASSWORD", "GoGoSql2026"),
    );
    parameters.insert(SSL_MODE_PARAMETER.into(), "Prefer".into());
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
    PostgreSqlProvider::new()
        .connect(&live_descriptor(), &CancellationToken::none())
        .expect("connect")
}

#[test]
#[ignore = "needs a PostgreSQL server (GOGOSQL_TEST_PG_*)"]
fn live_values_identity_and_truncation() {
    use gogosql_data::{CommandOptions, DriverResult};
    let mut conn = live();
    let info = conn.server_info().unwrap();
    assert_eq!(info.product_name, "PostgreSQL");
    conn.execute("DROP TABLE IF EXISTS ggs_rust_probe", &[])
        .unwrap();
    conn.execute(
        "CREATE TABLE ggs_rust_probe (id serial PRIMARY KEY, amount numeric(12,3), tags text[], doc jsonb, \
         at timestamptz, span interval, uid uuid, twice int GENERATED ALWAYS AS (id * 2) STORED)",
        &[],
    )
    .unwrap();
    for _ in 0..3 {
        conn.execute(
            "INSERT INTO ggs_rust_probe (amount, tags, doc, at, span, uid) \
             VALUES (@a, ARRAY['x','y z'], '{\"k\":1}', now(), '1 day 2 hours', gen_random_uuid())",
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
        .run("SELECT id, amount, tags, doc, span, twice, id + 1 AS calc FROM ggs_rust_probe ORDER BY id", &[], &options, &CancellationToken::none())
        .unwrap();
    let DriverResult::Rows {
        columns,
        rows,
        truncated,
        describes_source,
    } = &results[0]
    else {
        panic!()
    };
    assert!(*truncated && *describes_source);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1], Value::Decimal("12.500".into()));
    assert_eq!(rows[0][2], Value::Text("{x,\"y z\"}".into()));
    assert_eq!(
        rows[0][4],
        Value::Interval(gogosql_abstractions::Interval::new(0, 1, 2 * 3_600_000_000))
    );
    let id = columns[0].origin.as_ref().unwrap();
    assert!(id.is_key && id.is_auto_increment);
    assert_eq!(id.table, "ggs_rust_probe");
    assert!(columns[5].origin.as_ref().unwrap().is_read_only);
    assert!(columns[6].origin.is_none());
    conn.execute("DROP TABLE ggs_rust_probe", &[]).unwrap();
}

#[test]
#[ignore = "needs a PostgreSQL server (GOGOSQL_TEST_PG_*)"]
fn live_notices_errors_batches_and_cancel() {
    use gogosql_data::{CommandOptions, DriverResult};
    let mut conn = live();
    let (_, messages) = conn
        .run(
            "DO $$ BEGIN RAISE NOTICE 'hello'; END $$",
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        )
        .unwrap();
    assert_eq!(messages, vec!["NOTICE: hello".to_string()]);

    let error = conn
        .query("SELECT * FROM no_such_table_here", &[])
        .unwrap_err();
    match error {
        gogosql_abstractions::GgsError::Database {
            sql_state,
            position,
            ..
        } => {
            assert_eq!(sql_state.as_deref(), Some("42P01"));
            assert_eq!(position, Some(14));
        }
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

    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        trigger.cancel();
    });
    let error = conn
        .run(
            "SELECT pg_sleep(10)",
            &[],
            &CommandOptions::default(),
            &cancel,
        )
        .unwrap_err();
    assert!(error.is_cancelled(), "{error:?}");
    assert!(conn.is_alive());
}

#[test]
#[ignore = "needs a PostgreSQL server (GOGOSQL_TEST_PG_*)"]
fn live_catalogue_and_scripts() {
    let provider = PostgreSqlProvider::new();
    let mut conn = live();
    let d = dialect();
    let roots = provider
        .catalog()
        .roots(conn.as_mut(), d.as_ref(), &live_descriptor())
        .unwrap();
    let public = roots
        .iter()
        .find(|n| n.name == "public")
        .expect("public schema");
    let folders = provider
        .catalog()
        .children(conn.as_mut(), d.as_ref(), public)
        .unwrap();
    assert_eq!(folders[0].id, "schema:public/tables");
    conn.execute("DROP VIEW IF EXISTS ggs_rust_view", &[])
        .unwrap();
    conn.execute("CREATE VIEW ggs_rust_view AS SELECT 1 AS n", &[])
        .unwrap();
    let views = provider
        .catalog()
        .children(conn.as_mut(), d.as_ref(), &folders[1])
        .unwrap();
    let view = views.iter().find(|n| n.name == "ggs_rust_view").unwrap();
    let script = provider
        .scripter()
        .script(
            conn.as_mut(),
            d.as_ref(),
            view,
            gogosql_abstractions::ScriptKind::Create,
        )
        .unwrap()
        .unwrap();
    assert!(script.starts_with("CREATE OR REPLACE VIEW \"public\".\"ggs_rust_view\""));
    let plan = provider
        .plan_reader()
        .unwrap()
        .explain(
            conn.as_mut(),
            d.as_ref(),
            "SELECT * FROM ggs_rust_view;",
            gogosql_data::PlanLimits::new(&gogosql_abstractions::CancellationToken::none(), 0),
        )
        .unwrap();
    assert!(plan.has_tree());
    conn.execute("DROP VIEW ggs_rust_view", &[]).unwrap();
}

#[test]
fn catalogue_columns_newer_than_the_server_are_gated() {
    let sql = "SELECT a.attgenerated, a.attidentity FROM pg_catalog.pg_attribute a";
    assert_eq!(crate::catalog::gate_columns(sql, 160_000), sql);
    assert_eq!(
        crate::catalog::gate_columns(sql, 110_000),
        "SELECT ''::\"char\", a.attidentity FROM pg_catalog.pg_attribute a"
    );
    assert!(!crate::catalog::gate_columns(sql, 90_600).contains("a.att"));
}

#[test]
fn the_sequence_catalogue_is_left_out_before_postgresql_10() {
    let sql = "SELECT dep.objid AS seqrelid, s.seqstart, s.seqincrement FROM pg_catalog.pg_depend dep \
               JOIN pg_catalog.pg_sequence s ON s.seqrelid = dep.objid WHERE true";
    assert_eq!(crate::catalog::gate_columns(sql, 100_000), sql);
    let old = crate::catalog::gate_columns(sql, 90_600);
    assert!(!old.contains("pg_sequence"), "{old}");
    assert!(
        old.contains("NULL::bigint AS seqstart, NULL::bigint AS seqincrement"),
        "{old}"
    );
}

#[test]
fn only_a_positionless_syntax_error_means_several_commands() {
    assert!(crate::driver::is_multiple_commands_parts("42601", false));
    assert!(!crate::driver::is_multiple_commands_parts("42601", true));
    assert!(!crate::driver::is_multiple_commands_parts("42P01", false));
}

#[test]
fn the_database_level_comes_with_show_all_databases_only() {
    let provider = PostgreSqlProvider::new();
    let mut d = descriptor(&provider);
    d.parameters
        .insert(DATABASE_PARAMETER.to_string(), "shop".to_string());
    // Off: the tree stays the schemas of the connection's database.
    assert_eq!(provider.default_database(&d), None);
    gogosql_abstractions::connection_options::set_show_all_databases(&mut d, true);
    assert_eq!(provider.default_database(&d).as_deref(), Some("shop"));
    let other = provider.database_descriptor(&d, "hr").unwrap();
    assert_eq!(other.parameter(DATABASE_PARAMETER, ""), "hr");
    assert!(provider.can_show_all_databases());
}
