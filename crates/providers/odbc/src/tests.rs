//! ODBC provider contract, dialect, DDL generation and object scripting. None needs an
//! installed driver.

use super::*;
use gogosql_abstractions::{
    ColumnDefinition, GgsError, MetadataNode, MetadataNodeKind, ScriptKind, TableDefinition, Value,
};
use gogosql_data::{CommandOptions, DriverResult, ObjectScripter, Parameter};
use odbc_api::handles::DataType;
use std::collections::BTreeMap;

fn descriptor(parameters: &[(&str, &str)]) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "odbc".into(),
        provider_id: ProviderId::new(PROVIDER_KEY),
        parameters: parameters
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<BTreeMap<_, _>>(),
        environment: Default::default(),
        is_read_only: false,
    }
}

fn detail_of(error: GgsError) -> gogosql_abstractions::ErrorDetail {
    match error {
        GgsError::Detailed(detail) => *detail,
        other => panic!("expected a detailed error, got {other:?}"),
    }
}

// ---- provider contract -------------------------------------------------------------------------

#[test]
fn an_explicit_connection_string_wins_over_the_dsn() {
    let built = OdbcProvider::connection_string(&descriptor(&[
        ("Dsn", "ignored"),
        (
            "ConnectionString",
            "Driver={SQLite3 ODBC Driver};Database=c:\\data\\a.db",
        ),
        ("Username", "ada"),
        ("Password", "secret"),
    ]))
    .unwrap();
    assert_eq!(built.get("Driver"), Some("SQLite3 ODBC Driver"));
    assert_eq!(built.get("Dsn"), None);
    assert_eq!(built.get("Uid"), Some("ada"));
    assert_eq!(built.get("Pwd"), Some("secret"));
    assert_eq!(
        built.render(),
        "Driver=SQLite3 ODBC Driver;Database=c:\\data\\a.db;Uid=ada;Pwd=secret"
    );
}

#[test]
fn a_dsn_alone_is_enough() {
    let built = OdbcProvider::connection_string(&descriptor(&[("Dsn", "Warehouse")])).unwrap();
    assert_eq!(built.render(), "Dsn=Warehouse");
}

#[test]
fn the_user_overrides_a_uid_in_the_string_and_the_password_is_masked() {
    let d = descriptor(&[
        ("ConnectionString", "DSN=x;UID=old"),
        ("Username", "new"),
        ("Password", "p;w}d"),
    ]);
    let built = OdbcProvider::connection_string(&d).unwrap();
    assert_eq!(built.render(), "DSN=x;UID=new;Pwd={p;w}}d}");
    let described = OdbcProvider.describe_connection(&d);
    assert!(!described.contains("p;w"), "{described}");
    assert!(described.contains("Pwd=********"));
    // The braced value parses back to what was set.
    assert_eq!(
        OdbcConnectionString::parse(&built.render())
            .unwrap()
            .get("pwd"),
        Some("p;w}d")
    );
}

#[test]
fn no_target_is_a_readable_error() {
    let detail = detail_of(
        OdbcProvider::connection_string(&descriptor(&[("Username", "ada")])).unwrap_err(),
    );
    assert_eq!(detail.message_key, "Error_OdbcTargetRequired");
    assert_eq!(detail.code.as_deref(), Some("GGS-ODBC-0003"));
    assert_eq!(
        detail.remediation_keys,
        ["Remediation_SupplyDsnOrConnectionString"]
    );
    assert!(
        OdbcProvider
            .connect(&descriptor(&[]), &CancellationToken::none())
            .is_err()
    );
    assert_eq!(OdbcProvider.describe_connection(&descriptor(&[])), "");
}

#[test]
fn a_malformed_connection_string_is_a_readable_error() {
    for malformed in ["Driver={unterminated", "JustAWord", "=value", "Driver={x}y"] {
        let error =
            OdbcProvider::connection_string(&descriptor(&[("ConnectionString", malformed)]))
                .unwrap_err();
        let detail = detail_of(error);
        assert_eq!(
            detail.message_key, "Error_InvalidConnectionString",
            "{malformed}"
        );
        assert_eq!(detail.code.as_deref(), Some("GGS-ODBC-0002"));
        assert_eq!(
            detail.remediation_keys,
            ["Remediation_CheckConnectionStringSyntax"]
        );
        assert_eq!(detail.message_arguments.len(), 1);
    }
    // Empty segments are harmless.
    assert!(OdbcConnectionString::parse("Dsn=a;;Uid=b;").is_ok());
}

#[test]
fn the_provider_declares_only_what_an_unknown_engine_has() {
    let provider = OdbcProvider;
    assert_eq!(provider.id(), ProviderId::new("odbc"));
    assert_eq!(provider.display_name_key(), "Provider_Odbc");
    assert_eq!(
        provider.capabilities(),
        ProviderCapabilities::VIEWS | ProviderCapabilities::TRANSACTIONS
    );
    assert!(provider.plan_reader().is_none());
    let names: Vec<_> = provider
        .connection_parameters()
        .iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, ["Dsn", "ConnectionString", "Username", "Password"]);
    let params = provider.connection_parameters();
    assert_eq!(params[0].description_key, Some("Connection_Dsn_Hint"));
    assert_eq!(params[1].display_name_key, "Connection_OdbcString");
    assert_eq!(params[3].kind, ConnectionParameterKind::Password);
    assert!(params.iter().all(|p| !p.is_required));
}

// ---- dialect -----------------------------------------------------------------------------------

#[test]
fn the_dialect_assumes_only_standard_sql() {
    let dialect = OdbcDialect::instance();
    assert_eq!(dialect.parameter_reference("p0"), "?");
    assert_eq!(dialect.parameter_binding_name("p0"), "p0");
    assert_eq!(dialect.quote_identifier("a\"b"), "\"a\"\"b\"");
    assert_eq!(dialect.split("SELECT 'a; b'").len(), 1);
    // '#' is no comment in standard SQL, so the semicolon after it ends the statement.
    assert_eq!(dialect.split("SELECT 1 # x\n; SELECT 2").len(), 2);
    assert!(dialect.keywords().contains(&"SELECT"));
}

// ---- DDL ---------------------------------------------------------------------------------------

#[test]
fn a_column_change_is_reported_not_guessed() {
    let dialect = OdbcDialect::instance();
    let mut name = ColumnDefinition::new("name", "VARCHAR(255)");
    name.is_nullable = true;
    let original = TableDefinition {
        name: "people".into(),
        columns: vec![name.clone()],
        ..Default::default()
    };
    let mut modified = original.clone();
    modified.columns[0].type_name = "VARCHAR(500)".into();
    let script = dialect
        .ddl()
        .generate_alter(dialect.as_ref(), &original, &modified);
    assert!(script.statements.is_empty(), "{:?}", script.statements);
    assert_eq!(script.limitations.len(), 1);
    assert_eq!(
        script.limitations[0].message_key,
        "Ddl_UnknownEngineColumnChange"
    );
    assert_eq!(dialect.ddl().column_types().len(), 11);

    let created = dialect
        .ddl()
        .generate_create(dialect.as_ref(), &original)
        .to_script();
    assert!(created.starts_with("CREATE TABLE \"people\""), "{created}");
}

// ---- scripter ----------------------------------------------------------------------------------

#[test]
fn the_scripter_previews_and_drops_but_never_creates() {
    let mut table = MetadataNode::new("folder:tables/.orders", "orders", MetadataNodeKind::Table);
    table.qualified_name = Some("\"orders\"".into());
    let mut view = MetadataNode::new("folder:views/dbo.v", "v", MetadataNodeKind::View);
    view.qualified_name = Some("\"dbo\".\"v\"".into());
    let scripter = OdbcObjectScripter;
    assert!(!scripter.can_script(&table, ScriptKind::Create));
    assert!(scripter.can_script(&table, ScriptKind::SelectRows));
    assert!(scripter.can_script(&view, ScriptKind::Drop));

    let mut conn = NoConnection;
    let dialect = OdbcDialect::instance();
    assert_eq!(
        scripter
            .script(&mut conn, dialect.as_ref(), &table, ScriptKind::Drop)
            .unwrap()
            .as_deref(),
        Some("DROP TABLE \"orders\";")
    );
    assert_eq!(
        scripter
            .script(&mut conn, dialect.as_ref(), &view, ScriptKind::Drop)
            .unwrap()
            .as_deref(),
        Some("DROP VIEW \"dbo\".\"v\";")
    );
    let preview = scripter
        .script(&mut conn, dialect.as_ref(), &table, ScriptKind::SelectRows)
        .unwrap()
        .unwrap();
    assert!(preview.contains("\"orders\""), "{preview}");
    assert_eq!(
        scripter
            .script(&mut conn, dialect.as_ref(), &table, ScriptKind::Create)
            .unwrap(),
        None
    );
}

// ---- catalogue ---------------------------------------------------------------------------------

#[test]
fn the_tree_has_the_expected_ids_and_annotations() {
    let roots = OdbcCatalogReader
        .roots(
            &mut NoConnection,
            OdbcDialect::instance().as_ref(),
            &descriptor(&[]),
        )
        .unwrap();
    let ids: Vec<_> = roots.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["folder:tables", "folder:views"]);

    let owned = catalog::relation_node(
        OdbcDialect::instance().as_ref(),
        &roots[0],
        "dbo",
        "orders",
        MetadataNodeKind::Table,
    );
    assert_eq!(owned.id, "folder:tables/dbo.orders");
    assert_eq!(owned.qualified_name.as_deref(), Some("\"dbo\".\"orders\""));
    assert_eq!(owned.annotation.as_deref(), Some("dbo"));
    assert!(owned.has_children);
    let bare = catalog::relation_node(
        OdbcDialect::instance().as_ref(),
        &roots[0],
        "",
        "orders",
        MetadataNodeKind::Table,
    );
    assert_eq!(bare.id, "folder:tables/.orders");
    assert_eq!(bare.schema_name, None);
    assert_eq!(bare.qualified_name.as_deref(), Some("\"orders\""));

    let column = catalog::column_node(
        &owned,
        &catalog::OdbcColumn {
            name: "id".into(),
            type_name: "INTEGER".into(),
            is_nullable: false,
            default: None,
        },
    );
    assert_eq!(column.id, "folder:tables/dbo.orders/col:id");
    assert_eq!(column.annotation.as_deref(), Some("INTEGER NOT NULL"));
    assert_eq!(column.schema_name.as_deref(), Some("dbo"));
}

#[test]
fn the_catalogue_refuses_a_connection_that_is_not_odbc() {
    let mut table = MetadataNode::new("t", "t", MetadataNodeKind::Table);
    table.schema_name = None;
    assert!(
        OdbcCatalogReader
            .children(&mut NoConnection, OdbcDialect::instance().as_ref(), &table)
            .is_err()
    );
}

// ---- values ------------------------------------------------------------------------------------

#[test]
fn field_text_parses_by_sql_type_and_keeps_what_does_not_parse() {
    use driver::parse_value;
    assert_eq!(parse_value("42", &DataType::Integer), Value::Int(42));
    assert_eq!(parse_value("1", &DataType::Bit), Value::Bool(true));
    assert_eq!(parse_value("2.5", &DataType::Double), Value::Float(2.5));
    assert_eq!(
        parse_value(
            "12.50",
            &DataType::Decimal {
                precision: 10,
                scale: 2
            }
        ),
        Value::Decimal("12.50".into())
    );
    assert_eq!(
        parse_value("2024-02-29", &DataType::Date),
        Value::Date(chrono::NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
    );
    assert_eq!(
        parse_value(
            "2024-02-29 13:45:30.250",
            &DataType::Timestamp { precision: 3 }
        ),
        Value::DateTime(
            chrono::NaiveDate::from_ymd_opt(2024, 2, 29)
                .unwrap()
                .and_hms_milli_opt(13, 45, 30, 250)
                .unwrap()
        )
    );
    assert_eq!(
        parse_value("not a number", &DataType::Integer),
        Value::Text("not a number".into())
    );
    assert_eq!(
        driver::type_name(&DataType::Varchar {
            length: std::num::NonZeroUsize::new(20)
        }),
        "VARCHAR(20)"
    );
}

/// A connection that is not ODBC, for code paths that must not need a driver.
struct NoConnection;

impl DriverConnection for NoConnection {
    fn run(
        &mut self,
        _sql: &str,
        _params: &[Parameter],
        _options: &CommandOptions,
        _cancel: &CancellationToken,
    ) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        Err(GgsError::other("no connection"))
    }
    fn server_info(&mut self) -> GgsResult<gogosql_abstractions::ServerInfo> {
        Err(GgsError::other("no connection"))
    }
    fn begin(&mut self) -> GgsResult<()> {
        Ok(())
    }
    fn commit(&mut self) -> GgsResult<()> {
        Ok(())
    }
    fn rollback(&mut self) -> GgsResult<()> {
        Ok(())
    }
}

// ---- audit regressions -------------------------------------------------------------------------

#[test]
fn the_row_limit_follows_the_engine_and_is_omitted_when_unknown() {
    use gogosql_abstractions::RowLimitPlacement;
    let mssql = OdbcDialect::for_dbms("Microsoft SQL Server", Some('"'));
    assert_eq!(mssql.row_limit(), Some(RowLimitPlacement::LeadingTop));
    assert_eq!(
        mssql.build_row_limited_select("\"t\"", 5),
        "SELECT TOP (5) *\nFROM \"t\";"
    );
    let oracle = OdbcDialect::for_dbms("Oracle", Some('"'));
    assert_eq!(
        oracle.build_row_limited_select("\"t\"", 5),
        "SELECT *\nFROM \"t\"\nFETCH FIRST 5 ROWS ONLY",
        "Oracle rejects a semicolon on a plain query"
    );
    // The version the driver reports (SQL_DBMS_VER) decides, by the native provider's rule.
    let oracle_19 = OdbcDialect::for_dbms_version("Oracle", "19.00.0000", Some('"'));
    assert_eq!(
        oracle_19.page_row_limit(),
        Some(RowLimitPlacement::TrailingFetchFirst)
    );
    let oracle_11 = OdbcDialect::for_dbms_version("Oracle", "11.02.0040", Some('"'));
    assert_eq!(
        oracle_11.row_limit(),
        Some(RowLimitPlacement::WrappingRownum)
    );
    assert_eq!(
        oracle_11.build_row_limited_select("\"t\"", 5),
        "SELECT *\nFROM (\nSELECT *\nFROM \"t\"\n)\nWHERE ROWNUM <= 5"
    );
    assert_eq!(
        oracle_11.page_row_limit(),
        None,
        "ROWNUM has no OFFSET: pages are capped by max_rows"
    );
    assert_eq!(
        OdbcDialect::for_dbms("DB2/LINUXX8664", None).row_limit(),
        Some(RowLimitPlacement::TrailingFetchFirst)
    );
    assert_eq!(
        OdbcDialect::for_dbms("PostgreSQL", None).row_limit(),
        Some(RowLimitPlacement::TrailingLimit)
    );
    let access = OdbcDialect::for_dbms("ACCESS", Some('`'));
    assert_eq!(access.row_limit(), None);
    assert_eq!(
        access.build_row_limited_select("`t`", 5),
        "SELECT *\nFROM `t`;"
    );
    assert_eq!(OdbcDialect::instance().row_limit(), None);
}

#[test]
fn the_identifier_quote_is_the_drivers() {
    assert_eq!(
        OdbcDialect::for_dbms("MySQL", Some('`')).quote_identifier("a`b"),
        "`a``b`"
    );
    // A space means the driver quotes nothing; the standard quote is the fallback.
    assert_eq!(
        OdbcDialect::for_dbms("x", Some(' ')).quote_identifier("a"),
        "\"a\""
    );
    assert_eq!(
        OdbcDialect::for_dbms("x", None).quote_identifier("a"),
        "\"a\""
    );
}

#[test]
fn flags_parse_in_every_common_spelling() {
    use driver::parse_value;
    for t in ["1", "true", "T", "y", "YES", " Yes "] {
        assert_eq!(parse_value(t, &DataType::Bit), Value::Bool(true), "{t}");
    }
    for f in ["0", "FALSE", "f", "N", "no"] {
        assert_eq!(parse_value(f, &DataType::Bit), Value::Bool(false), "{f}");
    }
    assert_eq!(
        parse_value("maybe", &DataType::Bit),
        Value::Text("maybe".into())
    );
}

#[test]
fn declared_types_carry_their_length_or_precision() {
    use catalog::declared_type;
    assert_eq!(declared_type("varchar", 12, Some(50), None), "varchar(50)");
    assert_eq!(declared_type("bpchar", 1, Some(1), None), "bpchar(1)");
    assert_eq!(
        declared_type("numeric", 2, Some(10), Some(2)),
        "numeric(10, 2)"
    );
    assert_eq!(declared_type("int4", 4, Some(10), Some(0)), "int4");
    assert_eq!(declared_type("text", -1, Some(8190), None), "text");
    assert_eq!(declared_type("varchar(9)", 12, Some(9), None), "varchar(9)");
    // A driver reporting no size leaves the name bare.
    assert_eq!(declared_type("varchar", 12, None, None), "varchar");
}

#[test]
fn foreign_key_rules_map_to_actions() {
    use catalog::foreign_key_action;
    use gogosql_abstractions::ForeignKeyAction as A;
    assert_eq!(foreign_key_action(Some(0)), A::Cascade);
    assert_eq!(foreign_key_action(Some(1)), A::Restrict);
    assert_eq!(foreign_key_action(Some(2)), A::SetNull);
    assert_eq!(foreign_key_action(Some(3)), A::NoAction);
    assert_eq!(foreign_key_action(Some(4)), A::SetDefault);
    assert_eq!(foreign_key_action(None), A::NoAction);
}

#[test]
fn statistics_rows_group_into_indexes_without_the_key() {
    use ffi::StatisticsRow;
    let row = |index: &str, unique: bool, ordinal: i16, column: &str| StatisticsRow {
        index_name: index.into(),
        is_unique: unique,
        ordinal,
        column: column.into(),
        is_descending: column == "b",
        filter: None,
    };
    let indexes = catalog::group_indexes(
        vec![
            row("t_pkey", true, 1, "id"),
            row("ix_ab", false, 2, "b"),
            row("ix_ab", false, 1, "a"),
            row("uq_c", true, 1, "c"),
        ],
        &["id".to_string()],
        &["id", "a", "b", "c"].map(String::from),
    );
    assert_eq!(indexes.len(), 2, "{indexes:?}");
    assert_eq!(indexes[0].name, "ix_ab");
    assert!(!indexes[0].is_unique);
    let columns: Vec<_> = indexes[0]
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.is_descending))
        .collect();
    assert_eq!(columns, [("a", false), ("b", true)]);
    assert_eq!(indexes[1].name, "uq_c");
    assert!(indexes[1].is_unique);
    assert_eq!(indexes[1].original_name.as_deref(), Some("uq_c"));
}

#[test]
fn odbc_failures_carry_the_provider_code_and_a_remedy() {
    use gogosql_abstractions::CorrelationId;
    let translators = OdbcProvider.exception_translators();
    let chain = gogosql_data::diagnostics::TranslatorChain::for_engine(translators);
    let fail = |state: &str| GgsError::Database {
        message: "failed".into(),
        sql_state: Some(state.into()),
        engine_code: Some("1".into()),
        position: None,
    };
    let detail = chain
        .try_translate(&fail("08001"), CorrelationId::new())
        .unwrap();
    assert_eq!(detail.code.as_deref(), Some(errors::ERROR_CODE));
    assert_eq!(
        detail.remediation_keys,
        ["Remediation_CheckServerAndCredentials"]
    );
    for (state, key) in [
        ("IM002", "Remediation_CheckOdbcDriver"),
        ("28000", "Remediation_CheckCredentials"),
        ("42S02", "Remediation_CheckObjectName"),
        ("42S22", "Remediation_CheckColumnName"),
    ] {
        assert_eq!(errors::remediation(Some(state), None), [key], "{state}");
    }
    assert!(errors::remediation(Some("HY000"), None).is_empty());
}

#[test]
fn the_designer_is_told_check_constraints_are_not_read() {
    use gogosql_sql::DdlGenerator;
    assert_eq!(
        OdbcDdlGenerator.unread_constraints_reason(),
        Some("Designer_ConstraintsUnread_Odbc")
    );
}

#[test]
fn an_interrupted_operation_reads_as_cancelled() {
    use gogosql_abstractions::CancellationToken;
    let interrupted = GgsError::Database {
        message: "Operation canceled".into(),
        sql_state: Some("HY008".into()),
        engine_code: Some("0".into()),
        position: None,
    };
    let none = CancellationToken::none();
    assert!(matches!(
        crate::driver::stopped(interrupted.clone(), &none, false, 0),
        GgsError::Cancelled
    ));
    let other = GgsError::database("syntax");
    assert!(matches!(
        crate::driver::stopped(other.clone(), &none, false, 5),
        GgsError::Database { .. }
    ));
    let stopped = CancellationToken::new();
    stopped.cancel();
    assert!(matches!(
        crate::driver::stopped(other.clone(), &stopped, true, 5),
        GgsError::Cancelled
    ));
    // The client-side deadline sent SQLCancel (HY008): it reads as the shared timeout error.
    let timeout = gogosql_data::cancel::timeout_error(5).to_string();
    assert_eq!(
        crate::driver::stopped(interrupted, &none, true, 5).to_string(),
        timeout
    );
    // The driver's own query timeout (HYT00) reads the same way.
    let driver_timeout = GgsError::Database {
        message: "Timeout expired".into(),
        sql_state: Some("HYT00".into()),
        engine_code: None,
        position: None,
    };
    assert_eq!(
        crate::driver::stopped(driver_timeout, &none, false, 5).to_string(),
        timeout
    );
}

#[test]
fn a_driver_named_by_path_is_an_executable_parameter() {
    let provider = OdbcProvider;
    let by_path = descriptor(&[(CONNECTION_STRING_PARAMETER, "Driver=/tmp/x.so;Server=h")]);
    assert_eq!(
        provider.executable_parameters(&by_path),
        vec![CONNECTION_STRING_PARAMETER.to_string()]
    );
    let by_name = descriptor(&[(
        CONNECTION_STRING_PARAMETER,
        "Driver={ODBC Driver 18 for SQL Server};Server=h",
    )]);
    assert!(provider.executable_parameters(&by_name).is_empty());
    assert!(
        provider
            .executable_parameters(&descriptor(&[(DATA_SOURCE_NAME_PARAMETER, "x")]))
            .is_empty()
    );
}

#[test]
fn file_dsns_save_files_and_library_files_are_executable_parameters() {
    let provider = OdbcProvider;
    let flagged = |text: &str| {
        !provider
            .executable_parameters(&descriptor(&[(CONNECTION_STRING_PARAMETER, text)]))
            .is_empty()
    };
    assert!(flagged("FileDSN=\\\\host\\share\\x.dsn"));
    assert!(flagged("filedsn=x.dsn;Uid=a"));
    assert!(flagged("Dsn=x;SAVEFILE=out.dsn"));
    assert!(flagged("Driver=evil.dll;Server=h"));
    assert!(flagged("Driver={libevil.so.2};Server=h"));
    assert!(flagged("Driver=x;Setup=libsetup.dylib"));
    assert!(!flagged("Driver={PostgreSQL Unicode};Server=h;SaveFile="));
    assert!(!flagged("Dsn=x;Server=so.example.com"));
}

#[test]
fn exact_catalogue_arguments_are_absent_when_empty() {
    assert_eq!(catalog::absent_if_empty(""), None);
    assert_eq!(catalog::absent_if_empty("dbo"), Some("dbo"));
}

#[test]
fn truncated_info_text_leaves_out_the_terminator() {
    use ffi::text::{Unit, encode, written_text};
    let mut buffer: Vec<Unit> = encode("abcd");
    buffer.push(0);
    // The whole text fits.
    assert_eq!(written_text(&buffer, 4), &buffer[..4]);
    // The driver reports more than fits: the last unit is its terminator.
    assert_eq!(written_text(&buffer, 9), &buffer[..4]);
    assert!(written_text(&[], 3).is_empty());
}

#[test]
fn every_secret_looking_key_is_masked() {
    let parsed = OdbcConnectionString::parse(
        "Dsn=x;Uid=ada;Token=t1;AccessToken=t2;ClientSecret=s1;KeyPassword=k1;SecretKey=s2;PrivateKeyPassphrase=p1",
    )
    .unwrap();
    let masked = parsed.render_masked();
    for secret in ["t1", "t2", "s1", "k1", "s2", "p1"] {
        assert!(!masked.contains(secret), "{masked}");
    }
    assert!(masked.contains("Dsn=x;Uid=ada;"), "{masked}");
}

#[test]
fn the_splitter_follows_the_drivers_identifier_quote() {
    use gogosql_sql::Dialect;
    let backtick = OdbcDialect::for_dbms("MySQL", Some('`'));
    assert_eq!(backtick.split("SELECT `a;--b` FROM t; SELECT 2").len(), 2);
    let bracket = OdbcDialect::for_dbms("Microsoft SQL Server", Some('['));
    assert_eq!(bracket.split("SELECT [a;--b] FROM t; SELECT 2").len(), 2);
}

/// Unnamed foreign keys (FK_NAME NULL, as file drivers report them) stay apart: a new key starts
/// where KEY_SEQ restarts or the referenced table changes, and columns follow KEY_SEQ.
#[test]
fn unnamed_foreign_keys_are_kept_apart() {
    let row = |pk_table: &str, pk_col: &str, fk_col: &str, seq: &str, name: Option<&str>| {
        vec![
            None,
            Some(pk_table.to_string()),
            Some(pk_col.to_string()),
            Some("order_line".to_string()),
            Some(fk_col.to_string()),
            Some(seq.to_string()),
            Some("1".to_string()),
            Some("0".to_string()),
            name.map(str::to_string),
        ]
    };
    let keys = catalog::group_foreign_keys(
        vec![
            row("orders", "id", "order_id", "1", None),
            row("products", "id", "product_id", "1", None),
            row("lots", "b", "lot_b", "2", None),
            row("lots", "a", "lot_a", "1", None),
            row("lots", "x", "lot_x", "1", None),
            row("named", "k2", "n2", "2", Some("fk_n")),
            row("named", "k1", "n1", "1", Some("fk_n")),
        ],
        "order_line",
    );
    let shape: Vec<(String, Vec<String>, Vec<String>)> = keys
        .iter()
        .map(|k| {
            (
                k.referenced_table.clone(),
                k.columns.clone(),
                k.referenced_columns.clone(),
            )
        })
        .collect();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(
        shape,
        vec![
            ("orders".into(), s(&["order_id"]), s(&["id"])),
            ("products".into(), s(&["product_id"]), s(&["id"])),
            ("lots".into(), s(&["lot_b"]), s(&["b"])),
            ("lots".into(), s(&["lot_a"]), s(&["a"])),
            ("lots".into(), s(&["lot_x"]), s(&["x"])),
            ("named".into(), s(&["n1", "n2"]), s(&["k1", "k2"])),
        ]
    );
}

/// A key the driver reports without a name is never dropped by name: left alone it generates
/// nothing, and a change or removal of it is reported instead of `DROP CONSTRAINT ""`.
#[test]
fn an_unnamed_foreign_key_is_never_dropped_by_name() {
    let dialect = OdbcDialect::instance();
    let row = |pk_table: &str, pk_col: &str, fk_col: &str| {
        vec![
            None,
            Some(pk_table.to_string()),
            Some(pk_col.to_string()),
            Some("order_line".to_string()),
            Some(fk_col.to_string()),
            Some("1".to_string()),
            Some("1".to_string()),
            Some("1".to_string()),
            None,
        ]
    };
    let foreign_keys = catalog::group_foreign_keys(
        vec![
            row("orders", "id", "order_id"),
            row("products", "id", "product_id"),
        ],
        "order_line",
    );
    let original = TableDefinition {
        name: "order_line".into(),
        columns: vec![
            ColumnDefinition::new("order_id", "INTEGER"),
            ColumnDefinition::new("product_id", "INTEGER"),
        ],
        foreign_keys,
        ..Default::default()
    };
    let ddl = dialect.ddl();
    let unchanged = ddl.generate_alter(dialect.as_ref(), &original, &original);
    assert!(
        unchanged.statements.is_empty(),
        "{:?}",
        unchanged.statements
    );
    assert!(
        unchanged.limitations.is_empty(),
        "{:?}",
        unchanged.limitations
    );

    let mut added = original.clone();
    added
        .columns
        .push(ColumnDefinition::new("note", "VARCHAR(20)"));
    let script = ddl.generate_alter(dialect.as_ref(), &original, &added);
    assert_eq!(script.statements.len(), 1, "{:?}", script.statements);
    assert!(
        script.statements[0].contains("ADD"),
        "{:?}",
        script.statements
    );
    assert!(script.limitations.is_empty(), "{:?}", script.limitations);

    let mut removed = original.clone();
    removed.foreign_keys.remove(0);
    let script = ddl.generate_alter(dialect.as_ref(), &original, &removed);
    assert!(
        script.statements.iter().all(|s| !s.contains("DROP")),
        "{:?}",
        script.statements
    );
    assert_eq!(script.limitations.len(), 1, "{:?}", script.limitations);
    assert_eq!(script.limitations[0].message_key, "Ddl_ForeignKeyUnnamed");
}

/// An expression part is read with its text; one the driver cannot spell, or a filter, keeps
/// the whole index as it is (read-only, with the reason), never dropped or rebuilt narrower.
#[test]
fn expression_and_filtered_indexes_are_kept() {
    let row = |name: &str, ordinal: &str, column: Option<&str>, filter: Option<&str>| {
        vec![
            Some("0".to_string()),
            Some(name.to_string()),
            Some("3".to_string()),
            Some(ordinal.to_string()),
            column.map(str::to_string),
            Some("A".to_string()),
            filter.map(str::to_string),
        ]
    };
    let rows = vec![
        // The table statistics row.
        vec![None, None, Some("0".into()), None, None, None, None],
        row("ux_email", "1", None, None),
        row("ux_email", "2", Some("tenant"), None),
        row("ix_lower", "1", Some("lower(code)"), None),
        row("ix_active", "1", Some("code"), Some("active = 1")),
        row("ix_plain", "1", Some("code"), None),
    ];
    let read = ffi::index_rows(rows);
    assert_eq!(read.len(), 5);
    let columns = ["tenant", "code"].map(String::from);
    let indexes = catalog::group_indexes(read, &[], &columns);
    let by = |n: &str| indexes.iter().find(|i| i.name == n).unwrap();
    assert_eq!(by("ux_email").columns.len(), 2);
    assert_eq!(
        by("ux_email").read_only_reason.as_deref(),
        Some(catalog::UNDESCRIBED_PART)
    );
    assert_eq!(
        by("ix_lower").columns[0].expression.as_deref(),
        Some("lower(code)")
    );
    assert!(by("ix_lower").read_only_reason.is_none());
    assert_eq!(
        by("ix_active").read_only_reason.as_deref(),
        Some(catalog::FILTERED)
    );
    assert!(by("ix_plain").read_only_reason.is_none());
}

#[test]
fn hy000_ends_only_its_statement_and_values_go_one_row_at_a_time() {
    use gogosql_sql::{Dialect, ErrorScope};
    let d = OdbcDialect::instance();
    let general = GgsError::Database {
        message: "no such table: t".into(),
        sql_state: Some("HY000".into()),
        engine_code: None,
        position: None,
    };
    assert_eq!(d.error_scope(&general), ErrorScope::Statement);
    assert_eq!(
        d.error_scope(&GgsError::connection_lost("gone")),
        ErrorScope::Session
    );
    assert!(!d.multi_row_values());
    // A dead connection's HY000 is restated as a lost connection and ends the session.
    let lost = driver::connection_lost(general);
    assert_eq!(d.error_scope(&lost), ErrorScope::Session);
    assert!(lost.to_string().contains("no such table"));
    assert!(matches!(
        driver::connection_lost(GgsError::Cancelled),
        GgsError::Cancelled
    ));
}

#[test]
fn several_rows_per_insert_only_on_known_engines() {
    use gogosql_sql::Dialect;
    for (name, version, expected) in [
        ("Microsoft SQL Server", "16.00.1000", true),
        ("PostgreSQL", "16.2", true),
        ("MySQL", "8.0.36", true),
        ("Oracle", "19.0.0.0.0", false),
        ("Oracle", "23.4.0.24.05", true),
        ("Oracle", "", false),
        ("ACCESS", "04.00.0000", false),
        ("", "", false),
    ] {
        assert_eq!(
            OdbcDialect::for_dbms_version(name, version, None).multi_row_values(),
            expected,
            "{name} {version}"
        );
    }
}

#[test]
fn no_collation_is_offered_or_written() {
    let d = OdbcDialect::instance();
    assert!(!d.ddl().supports_column_collation());
    let mut name = ColumnDefinition::new("name", "VARCHAR(10)");
    name.collation = Some("anything".into());
    let table = TableDefinition {
        name: "t".into(),
        columns: vec![name],
        ..Default::default()
    };
    let script = d.ddl().generate_create(d.as_ref(), &table);
    assert!(
        !script.statements[0].contains("COLLATE"),
        "{:?}",
        script.statements
    );
}
