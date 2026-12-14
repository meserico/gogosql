//! Reusable pieces for engines' plan readers.
//!
//! Template Method: [`StatementPlanReader`] owns running the statements and collecting the rows;
//! an engine says only what to run ([`StatementPlanReader::prepare_statements`]) and how to read
//! the answer ([`StatementPlanReader::build`]). Every [`StatementPlanReader`] is a
//! [`PlanReader`]. The session already holds the connection gate around `explain`, so an engine
//! switched into a plan mode runs nobody else's statement until it is switched back.

use crate::driver::{CommandOptions, DriverConnection, DriverResult};
use crate::provider::{PlanLimits, PlanReader};
use gogosql_abstractions::{
    CancellationToken, ExecutionPlan, ExecutionPlanNode, GgsResult, PlanOptions, Value,
};
use gogosql_sql::Dialect;
use std::collections::{HashMap, HashSet};

/// One statement to run while obtaining a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStatement {
    pub sql: String,
    /// Whether its result is the plan. Some engines need a statement run first that returns
    /// nothing: SQL Server's SHOWPLAN switch, Oracle's EXPLAIN PLAN FOR.
    pub returns_rows: bool,
    /// The most rows kept of each of its results, zero for all. An engine whose plan arrives
    /// beside the statement's own rows (SQL Server's STATISTICS XML runs the statement) caps
    /// them, so a plan of a large query does not hold its whole result.
    pub rows_per_result: usize,
}

impl PlanStatement {
    pub fn rows(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            returns_rows: true,
            rows_per_result: 0,
        }
    }
    /// Keeps at most `rows` rows of each result of the statement.
    pub fn rows_per_result(mut self, rows: usize) -> Self {
        self.rows_per_result = rows;
        self
    }
    pub fn command(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            returns_rows: false,
            rows_per_result: 0,
        }
    }
}

pub trait StatementPlanReader: Send + Sync {
    /// The statements to run, the last of which returns the plan. `sql` is already stripped of
    /// its terminator.
    fn prepare_statements(&self, dialect: &dyn Dialect, sql: &str) -> Vec<PlanStatement>;

    /// The statements for a plan with options (EXPLAIN ANALYZE…); by default the options are
    /// not understood and the plain plan is asked for.
    fn prepare_statements_with(
        &self,
        dialect: &dyn Dialect,
        sql: &str,
        _options: PlanOptions,
    ) -> Vec<PlanStatement> {
        self.prepare_statements(dialect, sql)
    }

    /// Whether [`Self::prepare_statements_with`] honours `analyze`.
    fn supports_analyze(&self) -> bool {
        false
    }

    /// Turns the rows the engine returned into a plan; by default the rows rendered as text.
    fn build(&self, columns: &[String], rows: &[Vec<Value>]) -> ExecutionPlan {
        ExecutionPlan {
            text: render_as_text(columns, rows),
            roots: Vec::new(),
            is_estimated: true,
            ..Default::default()
        }
    }
}

impl<T: StatementPlanReader> PlanReader for T {
    fn explain(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        sql: &str,
        limits: PlanLimits<'_>,
    ) -> GgsResult<ExecutionPlan> {
        let (columns, rows) = run_plan_statements(self, conn, dialect, sql, limits)?;
        Ok(self.build(&columns, &rows))
    }

    fn explain_with(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        sql: &str,
        options: PlanOptions,
        limits: PlanLimits<'_>,
    ) -> GgsResult<ExecutionPlan> {
        let (columns, rows) = run_plan_statements_with(self, conn, dialect, sql, options, limits)?;
        let mut plan = self.build(&columns, &rows);
        if options.analyze && self.supports_analyze() {
            plan.is_estimated = false;
        }
        Ok(plan)
    }

    fn supports_analyze(&self) -> bool {
        StatementPlanReader::supports_analyze(self)
    }
}

/// Runs the reader's statements and collects every row of every result set that returns rows.
/// The most seconds one plan-mode cleanup statement may take after a failure.
const CLEANUP_TIMEOUT_SECONDS: u32 = 15;

pub fn run_plan_statements<R: StatementPlanReader + ?Sized>(
    reader: &R,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    sql: &str,
    limits: PlanLimits<'_>,
) -> GgsResult<(Vec<String>, Vec<Vec<Value>>)> {
    run_plan_statements_with(reader, conn, dialect, sql, PlanOptions::default(), limits)
}

/// [`run_plan_statements`] with explain options.
pub fn run_plan_statements_with<R: StatementPlanReader + ?Sized>(
    reader: &R,
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    sql: &str,
    options: PlanOptions,
    limits: PlanLimits<'_>,
) -> GgsResult<(Vec<String>, Vec<Vec<Value>>)> {
    let trimmed = sql.trim_end_matches([';', ' ', '\n', '\r', '\t']);
    if trimmed.trim().is_empty() {
        return Err(crate::errors::nothing_to_explain());
    }
    let mut columns: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let statements = reader.prepare_statements_with(dialect, trimmed, options);
    // The commands after the last statement that returns rows switch a plan mode back off
    // (SHOWPLAN, EXPLAIN settings): they run even when an earlier statement fails.
    let cleanup_from = statements
        .iter()
        .rposition(|s| s.returns_rows)
        .map_or(statements.len(), |i| i + 1);
    for (index, statement) in statements.iter().enumerate() {
        let (results, _) = match limits.run_capped(conn, &statement.sql, statement.rows_per_result)
        {
            Ok(answer) => answer,
            Err(error) => {
                // The cleanup runs with the plan's timeout (never unbounded on a hung server)
                // and a fresh token: the failure may have been a cancellation, and the mode
                // must still be switched off.
                let cleanup_options = CommandOptions {
                    timeout_seconds: if limits.timeout_seconds == 0 {
                        CLEANUP_TIMEOUT_SECONDS
                    } else {
                        limits.timeout_seconds.min(CLEANUP_TIMEOUT_SECONDS)
                    },
                    ..limits.options()
                };
                let fresh = CancellationToken::new();
                for cleanup in statements.iter().skip(cleanup_from.max(index + 1)) {
                    if let Err(reset) = conn.run(&cleanup.sql, &[], &cleanup_options, &fresh) {
                        tracing::warn!("switching the plan mode off failed: {reset}");
                    }
                }
                return Err(error);
            }
        };
        if !statement.returns_rows {
            continue;
        }
        // A batch of several statements returns one plan per statement, each its own result;
        // reading only the first showed part of the plan as if it were the whole.
        for result in results {
            if let DriverResult::Rows {
                columns: cols,
                rows: r,
                ..
            } = result
            {
                if cols.is_empty() {
                    continue;
                }
                if columns.is_empty() {
                    columns = cols.into_iter().map(|c| c.name).collect();
                }
                rows.extend(r);
            }
        }
    }
    Ok((columns, rows))
}

/// Renders rows as readable text, the fallback every engine can manage.
pub fn render_as_text(columns: &[String], rows: &[Vec<Value>]) -> String {
    let text = |v: &Value| v.to_invariant_string().unwrap_or_default();
    // A plan of one column is already text; adding headers to it would only get in the way.
    if columns.len() == 1 {
        return rows
            .iter()
            .map(|r| r.first().map(text).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
    }
    let mut out = String::new();
    for row in rows {
        out.push_str(&row.iter().map(text).collect::<Vec<_>>().join("  "));
        out.push('\n');
    }
    out.trim_end().to_string()
}

/// One step of a plan that names its parent by number.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanStep {
    pub id: i64,
    pub parent_id: i64,
    pub node: ExecutionPlanNode,
}

/// Builder: assembles steps that name their parent into a tree. The root is whatever nothing
/// else claims as a child; engines disagree on whether that is zero or a null, so it is found
/// rather than assumed.
pub fn build_plan_tree(steps: &[PlanStep]) -> Vec<ExecutionPlanNode> {
    let mut children: HashMap<i64, Vec<&PlanStep>> = HashMap::new();
    for step in steps {
        children.entry(step.parent_id).or_default().push(step);
    }
    let ids: HashSet<i64> = steps.iter().map(|s| s.id).collect();
    let mut visiting = HashSet::new();
    steps
        .iter()
        .filter(|s| !ids.contains(&s.parent_id))
        .map(|s| attach(s, &children, &mut visiting))
        .collect()
}

fn attach(
    step: &PlanStep,
    children: &HashMap<i64, Vec<&PlanStep>>,
    visiting: &mut HashSet<i64>,
) -> ExecutionPlanNode {
    let mut node = step.node.clone();
    // A step naming itself (or a cycle) would recurse for ever on a malformed plan.
    if !visiting.insert(step.id) {
        return node;
    }
    if let Some(found) = children.get(&step.id) {
        node.children = found
            .iter()
            .map(|c| attach(c, children, visiting))
            .collect();
    }
    visiting.remove(&step.id);
    node
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(op: &str) -> ExecutionPlanNode {
        ExecutionPlanNode {
            operation: op.into(),
            ..Default::default()
        }
    }

    struct Switching;
    impl StatementPlanReader for Switching {
        fn prepare_statements(&self, _: &dyn Dialect, sql: &str) -> Vec<PlanStatement> {
            vec![
                PlanStatement::command("PLAN ON"),
                PlanStatement::rows(sql.to_string()),
                PlanStatement::command("PLAN OFF"),
            ]
        }
    }

    #[test]
    fn the_plan_mode_is_switched_off_after_a_failure() {
        let server = crate::testing::FakeServer::new();
        let mut conn = crate::testing::FakeConnection {
            server: server.clone(),
        };
        let outcome = run_plan_statements(
            &Switching,
            &mut conn,
            &crate::testing::TestDialect,
            "SELECT FAIL",
            PlanLimits::new(&CancellationToken::none(), 0),
        );
        assert!(outcome.is_err());
        assert_eq!(server.log(), vec!["PLAN ON", "SELECT FAIL", "PLAN OFF"]);
    }

    #[test]
    fn stop_ends_the_plan_and_still_switches_the_mode_off() {
        let server = crate::testing::FakeServer::new();
        let mut conn = crate::testing::FakeConnection {
            server: server.clone(),
        };
        let cancel = CancellationToken::new();
        cancel.cancel();
        let outcome = run_plan_statements(
            &Switching,
            &mut conn,
            &crate::testing::TestDialect,
            "SELECT 1",
            PlanLimits::new(&cancel, 30),
        );
        assert!(
            matches!(outcome, Err(gogosql_abstractions::GgsError::Cancelled)),
            "{outcome:?}"
        );
        assert_eq!(server.log(), vec!["PLAN OFF"]);
    }

    #[test]
    fn a_capped_statement_keeps_only_its_first_rows() {
        struct Capped;
        impl StatementPlanReader for Capped {
            fn prepare_statements(&self, _: &dyn Dialect, sql: &str) -> Vec<PlanStatement> {
                vec![PlanStatement::rows(sql.to_string()).rows_per_result(1)]
            }
        }
        let server = crate::testing::FakeServer::new();
        let mut conn = crate::testing::FakeConnection {
            server: server.clone(),
        };
        let _ = run_plan_statements(
            &Capped,
            &mut conn,
            &crate::testing::TestDialect,
            "SELECT 1",
            PlanLimits::new(&CancellationToken::none(), 0),
        );
        let options = server
            .last_options
            .lock()
            .clone()
            .expect("the statement ran");
        assert_eq!(options.max_rows, 1);
    }

    #[test]
    fn plan_statements_carry_the_command_timeout() {
        let cancel = CancellationToken::none();
        assert_eq!(PlanLimits::new(&cancel, 42).options().timeout_seconds, 42);
    }

    #[test]
    fn the_root_is_the_step_nothing_names() {
        let steps = vec![
            PlanStep {
                id: 2,
                parent_id: 1,
                node: n("CHILD"),
            },
            PlanStep {
                id: 1,
                parent_id: 0,
                node: n("ROOT"),
            },
            PlanStep {
                id: 3,
                parent_id: 2,
                node: n("GRANDCHILD"),
            },
        ];
        let roots = build_plan_tree(&steps);
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].operation, "ROOT");
        assert_eq!(roots[0].children[0].operation, "CHILD");
        assert_eq!(roots[0].children[0].children[0].operation, "GRANDCHILD");
    }

    #[test]
    fn one_column_is_rendered_without_separators() {
        let text = render_as_text(
            &["plan".into()],
            &[vec![Value::Text("a".into())], vec![Value::Text("b".into())]],
        );
        assert_eq!(text, "a\nb");
        let text = render_as_text(
            &["a".into(), "b".into()],
            &[vec![Value::Int(1), Value::Null]],
        );
        assert_eq!(text, "1");
    }
}
