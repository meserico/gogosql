use super::parse::{Parser, parse_call, parse_routine, tokenize};
use super::*;

const MY_PROC: &str = "CREATE DEFINER=`root`@`%` PROCEDURE `sumto`(IN n INT, OUT total INT)
BEGIN
  DECLARE i INT DEFAULT 1;
  DECLARE done INT DEFAULT 0;
  DECLARE v INT;
  DECLARE c CURSOR FOR SELECT id FROM t WHERE id <= n;
  DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = 1;
  SET total = 0;
  WHILE i <= n DO
    SET total = total + i;
    SET i = i + 1;
  END WHILE;
  OPEN c;
  read_loop: LOOP
    FETCH c INTO v;
    IF done = 1 THEN
      LEAVE read_loop;
    ELSEIF v > 2 THEN
      SELECT v AS big;
    END IF;
  END LOOP;
  CLOSE c;
END";

#[test]
fn tokens_keep_lines_quotes_and_comments_out() {
    let src = "SELECT 'a;b' -- c\n, `x y`, @v, @@ERROR # c\n;";
    let toks = tokenize(src, Flavor::MySql);
    let texts: Vec<&str> = toks.iter().map(|t| &src[t.start..t.end]).collect();
    assert_eq!(
        texts,
        [
            "SELECT", "'a;b'", ",", "`x y`", ",", "@v", ",", "@@ERROR", ";"
        ]
    );
    assert_eq!(toks[2].line, 2);
    let ms = "SELECT N'it''s', [a b], #tmp /* x\n */ FROM t";
    let texts: Vec<String> = tokenize(ms, Flavor::SqlServer)
        .iter()
        .map(|t| ms[t.start..t.end].to_string())
        .collect();
    assert_eq!(
        texts,
        ["SELECT", "N'it''s'", ",", "[a b]", ",", "#tmp", "FROM", "t"]
    );
}

#[test]
fn a_mysql_procedure_is_parsed_and_compiled() {
    let routine = parse_routine(MY_PROC, Flavor::MySql).unwrap();
    assert!(!routine.is_function);
    assert_eq!(routine.params.len(), 2);
    assert_eq!(routine.params[1].mode, "OUT");
    assert_eq!(routine.params[1].type_name, "INT");
    let program = compile(MY_PROC, Flavor::MySql).unwrap();
    // Variables are renamed to session variables everywhere.
    let total = program.vars.iter().find(|v| v.name == "total").unwrap();
    assert!(total.sql_name.starts_with("@ggs_") && total.is_param);
    let sql_of = |line: i64| {
        program
            .ops
            .iter()
            .find(|o| o.line() == Some(line))
            .cloned()
            .unwrap()
    };
    match sql_of(10) {
        Op::Assign { expr, .. } => assert!(expr.contains("@ggs_") && expr.contains("+ @ggs_")),
        other => panic!("{other:?}"),
    }
    match sql_of(9) {
        Op::Branch { cond, .. } => assert!(!cond.contains(" i ") && cond.contains("<= @ggs_")),
        other => panic!("{other:?}"),
    }
    assert_eq!(program.cursors.len(), 1);
    assert!(program.cursors[0].1.contains("id <= @ggs_"));
    assert!(matches!(
        sql_of(15),
        Op::Fetch {
            handler: Some(_),
            ..
        }
    ));
    // The SELECT in the loop keeps its column alias and replaces the variable.
    match sql_of(19) {
        Op::Exec { sql, .. } => assert!(sql.starts_with("SELECT @ggs_") && sql.ends_with("AS big")),
        other => panic!("{other:?}"),
    }
    // LEAVE jumps past the loop, to the CLOSE.
    let leave = program
        .ops
        .iter()
        .position(|o| matches!(o, Op::Branch { line: 16, .. }))
        .unwrap();
    let Op::Jump { target } = program.ops[leave + 1] else {
        panic!("{:?}", program.ops[leave + 1]);
    };
    assert_eq!(program.ops[target].line(), Some(22));
}

#[test]
fn unsupported_constructs_name_their_line() {
    let src = "CREATE PROCEDURE p()\nBEGIN\n  DECLARE EXIT HANDLER FOR SQLEXCEPTION ROLLBACK;\nEND";
    let e = compile(src, Flavor::MySql).unwrap_err();
    assert_eq!(e.line, 3);
    assert!(e.to_string().starts_with("line 3:"), "{e}");
    let src = "CREATE PROCEDURE p()\nBEGIN\n  CASE 1 WHEN 1 THEN SELECT 1; END CASE;\nEND";
    assert_eq!(compile(src, Flavor::MySql).unwrap_err().line, 3);
    let src = "CREATE PROCEDURE p AS\nBEGIN\n  DECLARE @t TABLE (a int);\nEND";
    assert_eq!(compile(src, Flavor::SqlServer).unwrap_err().line, 3);
    let src = "CREATE PROCEDURE p AS\nBEGIN TRY\n SELECT 1\nEND TRY\nBEGIN CATCH\nEND CATCH";
    assert_eq!(compile(src, Flavor::SqlServer).unwrap_err().line, 2);
}

const MS_PROC: &str = "CREATE PROCEDURE [dbo].[sumto] @n int, @total int = 0 OUTPUT
AS
BEGIN
  SET NOCOUNT ON
  DECLARE @i int = 1, @name nvarchar(20)
  WHILE @i <= @n
  BEGIN
    SET @total = @total + @i
    IF @i % 2 = 0 PRINT 'even' ELSE SELECT @i AS odd
    SET @i += 1
  END
  DECLARE c CURSOR LOCAL FOR SELECT name FROM sys.objects WHERE object_id < 10
  OPEN c
  FETCH NEXT FROM c INTO @name
  WHILE @@FETCH_STATUS = 0
  BEGIN
    FETCH NEXT FROM c INTO @name
  END
  CLOSE c
  DEALLOCATE c
  INSERT INTO t (a) SELECT 1 UNION ALL SELECT 2
  UPDATE t SET a = 2 WHERE a = 1
  DROP TABLE IF EXISTS #x
  RETURN 0
END";

#[test]
fn a_tsql_procedure_without_semicolons_is_split() {
    let routine = parse_routine(MS_PROC, Flavor::SqlServer).unwrap();
    assert_eq!(routine.params.len(), 2);
    assert_eq!(routine.params[0].name, "@n");
    assert_eq!(routine.params[1].mode, "INOUT");
    assert_eq!(routine.params[1].default.as_deref(), Some("0"));
    let program = compile(MS_PROC, Flavor::SqlServer).unwrap();
    let lines: Vec<i64> = program.ops.iter().filter_map(Op::line).collect();
    for l in [4, 5, 6, 8, 9, 10, 13, 14, 15, 17, 19, 20, 21, 22, 23, 24] {
        assert!(lines.contains(&l), "line {l} in {:?}", program.ops);
    }
    let exec = |line: i64| {
        program
            .ops
            .iter()
            .find_map(|o| match o {
                Op::Exec { sql, line: l } if *l == line => Some(sql.clone()),
                _ => None,
            })
            .unwrap_or_default()
    };
    assert_eq!(exec(4), "SET NOCOUNT ON");
    assert_eq!(exec(8), "SET @total = @total + @i");
    assert_eq!(exec(21), "INSERT INTO t (a) SELECT 1 UNION ALL SELECT 2");
    assert_eq!(exec(22), "UPDATE t SET a = 2 WHERE a = 1");
    assert_eq!(exec(23), "DROP TABLE IF EXISTS #x");
    // IF … ELSE on one line: a branch and both statements.
    assert!(
        program
            .ops
            .iter()
            .any(|o| matches!(o, Op::Branch { line: 9, cond, .. } if cond == "@i % 2 = 0"))
    );
    assert_eq!(
        program.cursors[0].1,
        "SELECT name FROM sys.objects WHERE object_id < 10"
    );
    assert!(
        program
            .ops
            .iter()
            .any(|o| matches!(o, Op::Return { expr: Some(e), .. } if e == "0"))
    );
    // The two declared variables: two steps of one statement.
    assert_eq!(program.vars.iter().filter(|v| !v.is_param).count(), 2);
    assert_eq!(program.continued.len(), 1);
}

#[test]
fn functions_and_their_bodies() {
    let my = "CREATE FUNCTION `f`(a INT) RETURNS int(11)\n    DETERMINISTIC\nBEGIN\n  RETURN a * 2;\nEND";
    let p = compile(my, Flavor::MySql).unwrap();
    assert!(p.is_function);
    assert!(matches!(&p.ops[0], Op::Return { expr: Some(e), line: 4 } if e.starts_with("@ggs_")));
    let one = "CREATE FUNCTION f(a INT) RETURNS INT DETERMINISTIC RETURN a + 1";
    assert!(matches!(
        &compile(one, Flavor::MySql).unwrap().ops[0],
        Op::Return { .. }
    ));
    let ms = "CREATE FUNCTION dbo.f(@a int) RETURNS int WITH SCHEMABINDING AS\nBEGIN\n  RETURN @a * 2\nEND";
    let p = compile(ms, Flavor::SqlServer).unwrap();
    assert_eq!(p.vars[0].name, "@a");
    assert!(matches!(&p.ops[0], Op::Return { expr: Some(e), line: 3 } if e == "@a * 2"));
    let tvf = "CREATE FUNCTION dbo.f() RETURNS TABLE AS RETURN SELECT 1 AS a";
    assert!(compile(tvf, Flavor::SqlServer).is_err());
}

#[test]
fn call_arguments_are_read() {
    assert_eq!(
        parse_call("CALL `s`.`p`(1, 'a,b', @out);", Flavor::MySql),
        vec![
            (None, "1".into()),
            (None, "'a,b'".into()),
            (None, "@out".into())
        ]
    );
    assert_eq!(
        parse_call("SELECT `s`.`f`(f2(1, 2));", Flavor::MySql),
        vec![(None, "f2(1, 2)".into())]
    );
    assert_eq!(
        parse_call("EXEC [dbo].[p] @n = 3, @total = NULL;", Flavor::SqlServer),
        vec![
            (Some("@n".into()), "3".into()),
            (Some("@total".into()), "NULL".into())
        ]
    );
    assert_eq!(parse_call("EXEC [dbo].[p];", Flavor::SqlServer), vec![]);
}

#[test]
fn literals_are_cast_to_the_declared_type() {
    assert_eq!(cast_type(Flavor::MySql, "INT").as_deref(), Some("SIGNED"));
    assert_eq!(
        cast_type(Flavor::MySql, "int unsigned").as_deref(),
        Some("UNSIGNED")
    );
    assert_eq!(
        cast_type(Flavor::MySql, "DECIMAL(10,2)").as_deref(),
        Some("DECIMAL(10,2)")
    );
    assert_eq!(
        cast_type(Flavor::MySql, "varchar(20) CHARSET utf8mb4").as_deref(),
        Some("CHAR(20)")
    );
    assert_eq!(cast_type(Flavor::MySql, "GEOMETRY"), None);
    assert_eq!(literal(Flavor::MySql, &Value::Int(3), "INT"), "3");
    assert_eq!(literal(Flavor::MySql, &Value::Null, "INT"), "NULL");
    assert_eq!(
        literal(Flavor::MySql, &Value::Text("it's".into()), "VARCHAR(5)"),
        "CAST('it''s' AS CHAR(5))"
    );
    assert_eq!(
        literal(Flavor::SqlServer, &Value::Text("x".into()), "nvarchar(20)"),
        "CAST(N'x' AS nvarchar(20))"
    );
    assert_eq!(
        literal(
            Flavor::SqlServer,
            &Value::Bytes(vec![1, 255]),
            "varbinary(2)"
        ),
        "0x01FF"
    );
    assert_eq!(
        ScopeState::default().substitute("WHILE @@fetch_status = 0"),
        "WHILE (-1) = 0"
    );
}

#[test]
fn a_cursor_cut_at_the_row_limit_stops_the_run() {
    use crate::testing::{FakeConnection, FakeServer, people_rows};
    const PROC: &str = "CREATE PROCEDURE `p`()
BEGIN
  DECLARE v INT;
  DECLARE c CURSOR FOR SELECT id FROM big;
  OPEN c;
  FETCH c INTO v;
END";
    let server = FakeServer::new();
    server.respond(|sql, _| {
        let row = |cells: Vec<Value>| DriverResult::Rows {
            columns: Vec::new(),
            rows: vec![cells],
            truncated: false,
            describes_source: false,
        };
        Ok(if sql.contains("information_schema.ROUTINES") {
            (vec![row(vec![Value::Text("PROCEDURE".into())])], vec![])
        } else if sql.starts_with("SHOW CREATE") {
            (
                vec![row(vec![
                    Value::Text("p".into()),
                    Value::Text(String::new()),
                    Value::Text(PROC.into()),
                ])],
                vec![],
            )
        } else if sql.contains("FROM big") {
            (vec![people_rows(vec![vec![Value::Int(1)]], true)], vec![])
        } else {
            (vec![DriverResult::Affected(0)], vec![])
        })
    });
    let debugger = EmulatedDebugger {
        flavor: Flavor::MySql,
    };
    let mut protocol = debugger
        .prepare(
            Box::new(FakeConnection { server }),
            "",
            "it.p",
            "CALL `it`.`p`();",
            None,
        )
        .unwrap();
    protocol.wait_for_target().unwrap();
    let error = protocol.resume().unwrap_err();
    match error {
        GgsError::Detailed(d) => {
            assert_eq!(d.code.as_deref(), Some("GGS-DBG-0012"));
            assert_eq!(d.message_arguments.first().map(String::as_str), Some("5"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn mysql_text_with_a_backslash_reads_the_same_in_every_sql_mode() {
    assert_eq!(
        literal(Flavor::MySql, &Value::Text("a\\b".into()), ""),
        "_utf8mb4 X'615C62'"
    );
    assert_eq!(
        literal(Flavor::MySql, &Value::Text("ab".into()), ""),
        "'ab'"
    );
}

#[test]
fn stop_ends_a_run_between_two_statements() {
    use crate::testing::{FakeConnection, FakeServer};
    const PROC: &str = "CREATE PROCEDURE `p`()
BEGIN
  DECLARE v INT DEFAULT 0;
  SET v = v + 1;
  SET v = v + 1;
END";
    let server = FakeServer::new();
    server.respond(|sql, _| {
        let row = |cells: Vec<Value>| DriverResult::Rows {
            columns: Vec::new(),
            rows: vec![cells],
            truncated: false,
            describes_source: false,
        };
        Ok(if sql.contains("information_schema.ROUTINES") {
            (vec![row(vec![Value::Text("PROCEDURE".into())])], vec![])
        } else if sql.starts_with("SHOW CREATE") {
            (
                vec![row(vec![
                    Value::Text("p".into()),
                    Value::Text(String::new()),
                    Value::Text(PROC.into()),
                ])],
                vec![],
            )
        } else {
            (vec![DriverResult::Affected(0)], vec![])
        })
    });
    let debugger = EmulatedDebugger {
        flavor: Flavor::MySql,
    };
    let mut protocol = debugger
        .prepare(
            Box::new(FakeConnection { server }),
            "",
            "it.p",
            "CALL `it`.`p`();",
            None,
        )
        .unwrap();
    protocol.wait_for_target().unwrap();
    // Stop pressed while no statement runs: the run still ends at the next step.
    (protocol.interrupt_handle().unwrap())();
    match protocol.resume().unwrap_err() {
        GgsError::Detailed(d) => assert_eq!(d.code.as_deref(), Some("GGS-DBG-0007")),
        other => panic!("{other:?}"),
    }
}

/// A fake MySQL server serving `proc` as the routine `schema`.`p`, and `big` rows for any
/// other SELECT; every statement it saw is logged.
fn mysql_server(
    schema: &'static str,
    proc: &'static str,
    big: usize,
) -> (
    std::sync::Arc<crate::testing::FakeServer>,
    std::sync::Arc<parking_lot::Mutex<Vec<String>>>,
) {
    let server = crate::testing::FakeServer::new();
    let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = seen.clone();
    server.respond(move |sql, _| {
        log.lock().push(sql.to_string());
        let rows = |rows: Vec<Vec<Value>>| DriverResult::Rows {
            columns: Vec::new(),
            rows,
            truncated: false,
            describes_source: false,
        };
        Ok(if sql.contains("information_schema.ROUTINES") {
            if sql.contains(&format!("ROUTINE_SCHEMA = '{schema}'")) {
                (
                    vec![rows(vec![vec![Value::Text("PROCEDURE".into())]])],
                    vec![],
                )
            } else {
                (vec![rows(Vec::new())], vec![])
            }
        } else if sql.starts_with("SHOW CREATE") {
            (
                vec![rows(vec![vec![
                    Value::Text("p".into()),
                    Value::Text(String::new()),
                    Value::Text(proc.into()),
                ]])],
                vec![],
            )
        } else if sql.contains("FROM big") {
            (
                vec![rows((0..big).map(|i| vec![Value::Int(i as i64)]).collect())],
                vec!["note".into()],
            )
        } else {
            (vec![DriverResult::Affected(0)], vec![])
        })
    });
    (server, seen)
}

#[test]
fn a_schema_with_a_dot_in_its_name_is_found() {
    const PROC: &str = "CREATE PROCEDURE `p`()
BEGIN
  SELECT 1;
END";
    let (server, seen) = mysql_server("my.db", PROC, 0);
    let debugger = EmulatedDebugger {
        flavor: Flavor::MySql,
    };
    assert_eq!(
        routine_readings("my.db.p"),
        vec![
            ("my".to_string(), "db.p".to_string()),
            ("my.db".to_string(), "p".to_string())
        ]
    );
    assert!(routine_readings("nodot").is_empty());
    debugger
        .prepare(
            Box::new(crate::testing::FakeConnection { server }),
            "",
            "my.db.p",
            "CALL p();",
            None,
        )
        .unwrap();
    assert!(
        seen.lock().iter().any(|s| s == "USE `my.db`"),
        "{:?}",
        seen.lock()
    );
}

#[test]
fn the_results_of_a_run_are_bounded_and_the_rest_is_noted() {
    const PROC: &str = "CREATE PROCEDURE `p`()
BEGIN
  SELECT id FROM big;
  SELECT id FROM big;
  SELECT id FROM big;
END";
    let (server, _) = mysql_server("it", PROC, 6_000);
    let debugger = EmulatedDebugger {
        flavor: Flavor::MySql,
    };
    let mut protocol = debugger
        .prepare(
            Box::new(crate::testing::FakeConnection { server }),
            "",
            "it.p",
            "CALL p();",
            None,
        )
        .unwrap();
    protocol.wait_for_target().unwrap();
    assert!(protocol.resume().is_err());
    let outcome = protocol.take_outcome().unwrap();
    let kept: usize = outcome.row_sets.iter().map(|(_, rows)| rows.len()).sum();
    assert_eq!(kept, MAX_KEPT_ROWS);
    assert_eq!(outcome.messages.iter().filter(|m| *m == "note").count(), 3);
    assert!(
        outcome.messages.last().unwrap().contains("8000"),
        "{:?}",
        outcome.messages.last()
    );
}

#[test]
fn scope_functions_carry_from_one_batch_to_the_next() {
    let mut scope = ScopeState::default();
    scope.record(Value::Int(3), Value::Int(0), Value::Decimal("42".into()));
    assert_eq!(
        scope.substitute("IF @@rowcount = 0 OR @@ERROR <> 0 SET @id = scope_identity()"),
        "IF (3) = 0 OR (0) <> 0 SET @id = CAST(42 AS numeric(38,0))"
    );
    // A later statement that inserts nothing keeps the scope's last identity.
    scope.record(Value::Int(1), Value::Int(0), Value::Null);
    assert_eq!(scope.identity.as_deref(), Some("42"));
    assert_eq!(
        scope.substitute("SELECT ROWCOUNT_BIG()"),
        "SELECT CAST(1 AS bigint)"
    );
}

#[test]
fn scope_functions_are_not_replaced_inside_strings_or_comments() {
    let mut scope = ScopeState::default();
    scope.record(Value::Int(2), Value::Int(0), Value::Int(7));
    assert_eq!(
        scope.substitute(
            "PRINT 'check @@ERROR and SCOPE_IDENTITY()' -- @@ROWCOUNT\nSELECT [@@ROWCOUNT], @@ROWCOUNT"
        ),
        "PRINT 'check @@ERROR and SCOPE_IDENTITY()' -- @@ROWCOUNT\nSELECT [@@ROWCOUNT], (2)"
    );
    assert_eq!(
        scope.substitute("SELECT rowcount_big ( ), Scope_Identity( ) /* @@ERROR */"),
        "SELECT CAST(2 AS bigint), CAST(7 AS numeric(38,0)) /* @@ERROR */"
    );
    // A column named like a function, without parentheses, is left alone.
    assert_eq!(
        scope.substitute("SELECT rowcount_big FROM t"),
        "SELECT rowcount_big FROM t"
    );
}

#[test]
fn a_fetch_sets_the_row_count_like_the_server() {
    let mut scope = ScopeState::default();
    scope.record(Value::Int(500), Value::Int(0), Value::Null);
    scope.fetched(true);
    assert_eq!(
        scope.substitute("IF @@ROWCOUNT = 0 OR @@FETCH_STATUS <> 0 BREAK"),
        "IF (1) = 0 OR (0) <> 0 BREAK"
    );
    scope.fetched(false);
    assert_eq!(
        scope.substitute("IF @@ROWCOUNT = 0 OR @@FETCH_STATUS <> 0 BREAK"),
        "IF (0) = 0 OR (-1) <> 0 BREAK"
    );
}

#[test]
fn the_unsupported_hint_quotes_the_routine_line() {
    let source = "CREATE PROCEDURE p AS\nBEGIN\n  BEGIN TRY\n  SELECT 1\n  END TRY\nEND";
    let e = compile(source, Flavor::SqlServer).unwrap_err();
    assert_eq!(
        unsupported_hint(source, &e),
        format!("{}: BEGIN TRY", e.line)
    );
}

#[test]
fn a_declare_keeps_the_select_on_the_next_line() {
    let src = "CREATE PROCEDURE p AS\nBEGIN\n  DECLARE @a INT\n  SELECT @a = COUNT(*) FROM t WHERE x = 1\n  SELECT @a AS a\nEND";
    let routine = parse_routine(src, Flavor::SqlServer).unwrap();
    let Node::Block { body, .. } = &routine.body[0] else {
        panic!("{:?}", routine.body);
    };
    assert_eq!(body.len(), 3, "{body:?}");
    let Node::Declare {
        type_name, default, ..
    } = &body[0]
    else {
        panic!("{:?}", body[0]);
    };
    assert_eq!(type_name, "INT");
    assert!(default.is_none());
    assert!(
        matches!(&body[1], Node::Simple { sql, line: 4 } if sql.text.starts_with("SELECT @a = COUNT"))
    );
}

#[test]
fn call_arguments_drop_output_as_a_word() {
    let args = parse_call(
        "EXEC p @a = @lastoutput, @b = @x Output, @y OUT",
        Flavor::SqlServer,
    );
    let values: Vec<&str> = args.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(values, ["@lastoutput", "@x", "@y"]);
}

#[test]
fn quoted_names_unescape_and_survive_an_unterminated_end() {
    let p = Parser::new("[a]]b] `x``y` [città", Flavor::MySql);
    assert_eq!(p.name(0), "a]b");
    assert_eq!(p.name(1), "x`y");
    assert_eq!(p.name(2), "città");
}

#[test]
fn mysql_double_dash_needs_a_blank_to_start_a_comment() {
    let src = "SET x = y--1;\nSET z = 2; -- note\nSELECT 1 --";
    let texts: Vec<&str> = tokenize(src, Flavor::MySql)
        .iter()
        .map(|t| &src[t.start..t.end])
        .collect();
    assert_eq!(
        texts,
        [
            "SET", "x", "=", "y", "-", "-", "1", ";", "SET", "z", "=", "2", ";", "SELECT", "1"
        ]
    );
}

#[test]
fn a_variable_named_like_a_column_stays_a_column_where_mysql_reads_one() {
    let src = "CREATE PROCEDURE p(IN qty INT)
BEGIN
  UPDATE stock SET qty = qty, note = 'x' WHERE qty > 0;
  INSERT INTO stock (qty) VALUES (qty);
  SELECT qty + 1 AS qty FROM dual;
  INSERT INTO t2 (a) VALUES (1) ON DUPLICATE KEY UPDATE qty = qty;
END";
    let program = compile(src, Flavor::MySql).unwrap();
    let sqls: Vec<&str> = program
        .ops
        .iter()
        .filter_map(|o| match o {
            Op::Exec { sql, .. } => Some(sql.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        sqls[0],
        "UPDATE stock SET qty = @ggs_1_qty, note = 'x' WHERE @ggs_1_qty > 0"
    );
    assert_eq!(sqls[1], "INSERT INTO stock (qty) VALUES (@ggs_1_qty)");
    assert_eq!(sqls[2], "SELECT @ggs_1_qty + 1 AS qty FROM dual");
    assert!(
        sqls[3].ends_with("ON DUPLICATE KEY UPDATE qty = @ggs_1_qty"),
        "{}",
        sqls[3]
    );
}
