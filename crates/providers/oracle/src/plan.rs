//! Reads an Oracle plan. The plan is produced into
//! PLAN_TABLE by `EXPLAIN PLAN` and formatted by the database itself through `DBMS_XPLAN`; the
//! same rows are also read back as a tree.
//!
//! The statement id keeps this session's plan apart from anyone else's in the shared plan table,
//! which is otherwise a place where two users explaining at the same time read each other's rows.

use crate::util::{int, text};
use gogosql_abstractions::{
    CancellationToken, ExecutionPlan, ExecutionPlanNode, GgsError, GgsResult, Value,
};
use gogosql_data::{
    CommandOptions, DriverConnection, DriverResult, PlanLimits, PlanReader, PlanStep,
    build_plan_tree,
};
use gogosql_sql::Dialect;

#[derive(Debug)]
pub struct OraclePlanReader {
    statement_id: String,
}

impl Default for OraclePlanReader {
    fn default() -> Self {
        // A statement id is at most 30 characters.
        let mut id = format!("ggs{}", uuid::Uuid::new_v4().simple());
        id.truncate(30);
        Self { statement_id: id }
    }
}

fn rows_of(results: Vec<DriverResult>) -> Vec<Vec<Value>> {
    results
        .into_iter()
        .filter_map(|r| match r {
            DriverResult::Rows { rows, .. } => Some(rows),
            DriverResult::Affected(_) => None,
        })
        .flatten()
        .collect()
}

/// One PLAN_TABLE row (id, parent_id, operation, options, object_owner, object_name,
/// cardinality, cost) as a step of the tree.
pub fn plan_step(row: &[Value]) -> PlanStep {
    let operation = [text(row.get(2)), text(row.get(3))]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let object = match (text(row.get(4)), text(row.get(5))) {
        (Some(owner), Some(name)) => Some(format!("{owner}.{name}")),
        (None, name) => name,
        (Some(_), None) => None,
    };
    let number = |i: usize| {
        row.get(i)
            .and_then(Value::to_invariant_string)
            .and_then(|v| v.parse::<f64>().ok())
    };
    PlanStep {
        id: int(row.first()).unwrap_or(0),
        // The root has no parent; -1 is never an id, so it stays a root.
        parent_id: int(row.get(1)).unwrap_or(-1),
        node: ExecutionPlanNode {
            operation,
            detail: object,
            estimated_rows: number(6),
            estimated_cost: number(7),
            children: Vec::new(),
            ..Default::default()
        },
    }
}

impl PlanReader for OraclePlanReader {
    fn explain(
        &self,
        conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        sql: &str,
        limits: PlanLimits<'_>,
    ) -> GgsResult<ExecutionPlan> {
        let statement = sql.trim_end_matches([';', ' ', '\n', '\r', '\t']);
        if statement.trim().is_empty() {
            return Err(GgsError::other("There is no statement to explain."));
        }
        let cancel = limits.cancel;
        let options = limits.options();
        let id = self.statement_id.replace('\'', "''");
        conn.run(
            &format!("EXPLAIN PLAN SET STATEMENT_ID = '{id}' FOR {statement}"),
            &[],
            &options,
            cancel,
        )?;
        let formatted = conn.run(
            &format!("SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY('PLAN_TABLE', '{id}', 'TYPICAL'))"),
            &[],
            &options,
            cancel,
        );
        // The tree is a bonus over the text: a plan table without these columns (a very old one)
        // still gives the text.
        let tree_rows = match &formatted {
            Ok(_) => conn
                .run(
                    &format!(
                        "SELECT id, parent_id, operation, options, object_owner, object_name, cardinality, cost \
                         FROM plan_table WHERE statement_id = '{id}' \
                         AND plan_id = (SELECT MAX(plan_id) FROM plan_table WHERE statement_id = '{id}') ORDER BY id"
                    ),
                    &[],
                    &options,
                    cancel,
                )
                .map(|(r, _)| rows_of(r))
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        // Removing the rows keeps the plan table from growing with every explain, on every path
        // once EXPLAIN PLAN wrote them: after a failed or stopped DISPLAY as well. A failure here
        // loses nothing the user asked for. It runs even after Stop: the rows are this reader's
        // own, not the user's statement.
        if let Err(error) = conn.run(
            &format!("DELETE FROM plan_table WHERE statement_id = '{id}'"),
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        ) {
            tracing::debug!("plan rows were not removed: {error}");
        }
        let (formatted, _) = formatted?;

        let text = rows_of(formatted)
            .iter()
            .map(|r| text(r.first()).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        let steps: Vec<PlanStep> = tree_rows.iter().map(|r| plan_step(r)).collect();
        Ok(ExecutionPlan {
            text,
            roots: build_plan_tree(&steps),
            is_estimated: true,
            ..Default::default()
        })
    }

    /// The actual plan: the statement runs with row-source statistics on (the session-wide
    /// equivalent of the GATHER_PLAN_STATISTICS hint, which also works for WITH and DML), then
    /// `DBMS_XPLAN.DISPLAY_CURSOR(…, 'ALLSTATS LAST')` formats what really happened. The tree
    /// comes from V$SQL_PLAN_STATISTICS_ALL when the user may read it; otherwise only the text.
    fn explain_with(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        sql: &str,
        options: gogosql_abstractions::PlanOptions,
        limits: PlanLimits<'_>,
    ) -> GgsResult<ExecutionPlan> {
        if !options.analyze {
            return self.explain(conn, dialect, sql, limits);
        }
        let statement = sql.trim_end_matches([';', ' ', '\n', '\r', '\t']);
        if statement.trim().is_empty() {
            return Err(GgsError::other("There is no statement to explain."));
        }
        let cancel = limits.cancel;
        let opts = limits.options();
        // The session's own setting, put back afterwards (TYPICAL when it cannot be read).
        let previous_level = conn
            .query_strings(
                "SELECT value FROM v$parameter WHERE name = 'statistics_level'",
                &[],
            )
            .ok()
            .and_then(|v| v.into_iter().next())
            .filter(|v| ["ALL", "TYPICAL", "BASIC"].contains(&v.to_ascii_uppercase().as_str()))
            .unwrap_or_else(|| "TYPICAL".to_string());
        conn.run(
            "ALTER SESSION SET statistics_level = ALL",
            &[],
            &opts,
            cancel,
        )?;
        let ran = conn.run(statement, &[], &opts, cancel);
        // The cursor just run, told before anything else runs in the session.
        let cursor = conn
            .run(
                "SELECT prev_sql_id, prev_child_number FROM v$session WHERE sid = SYS_CONTEXT('USERENV', 'SID')",
                &[],
                &opts,
                cancel,
            )
            .ok()
            .and_then(|(r, _)| rows_of(r).into_iter().next())
            .and_then(|row| Some((text(row.first())?, int(row.get(1)).unwrap_or(0))));
        let formatted = match &cursor {
            Some((sql_id, child)) => conn.run(
                &format!(
                    "SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY_CURSOR('{}', {child}, 'ALLSTATS LAST'))",
                    sql_id.replace('\'', "''")
                ),
                &[],
                &opts,
                cancel,
            ),
            None => conn.run(
                "SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY_CURSOR(NULL, NULL, 'ALLSTATS LAST'))",
                &[],
                &opts,
                cancel,
            ),
        };
        let tree_rows = cursor
            .as_ref()
            .and_then(|(sql_id, child)| {
                conn.run(
                    &format!(
                        "SELECT id, parent_id, operation, options, object_owner, object_name, cardinality, cost, \
                         last_output_rows, last_elapsed_time, last_starts \
                         FROM v$sql_plan_statistics_all WHERE sql_id = '{}' AND child_number = {child} ORDER BY id",
                        sql_id.replace('\'', "''")
                    ),
                    &[],
                    &opts,
                    cancel,
                )
                .ok()
            })
            .map(|(r, _)| rows_of(r))
            .unwrap_or_default();
        // Restored even after Stop: the setting is this reader's, not the user's statement.
        if let Err(error) = conn.run(
            &format!("ALTER SESSION SET statistics_level = {previous_level}"),
            &[],
            &CommandOptions::default(),
            &CancellationToken::none(),
        ) {
            tracing::debug!("statistics_level was not restored: {error}");
        }
        ran?;
        let text = rows_of(formatted?.0)
            .iter()
            .map(|r| text(r.first()).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        let steps: Vec<PlanStep> = tree_rows
            .iter()
            .map(|r| {
                let mut step = plan_step(r);
                let number = |i: usize| {
                    r.get(i)
                        .and_then(Value::to_invariant_string)
                        .and_then(|v| v.parse::<f64>().ok())
                };
                let starts = number(10).filter(|s| *s > 0.0);
                // Oracle's counts are totals over every start; the node keeps them per loop.
                step.node.loops = starts;
                step.node.actual_rows = number(8).map(|r| r / starts.unwrap_or(1.0));
                step.node.actual_time_ms = number(9).map(|us| us / 1000.0 / starts.unwrap_or(1.0));
                step
            })
            .collect();
        Ok(ExecutionPlan {
            text,
            roots: build_plan_tree(&steps),
            is_estimated: false,
            ..Default::default()
        })
    }

    fn supports_analyze(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_statement_id_fits_in_thirty_characters() {
        let reader = OraclePlanReader::default();
        assert_eq!(reader.statement_id.len(), 30);
        assert!(reader.statement_id.starts_with("ggs"));
    }

    #[test]
    fn plan_table_rows_become_a_tree() {
        let t = |s: &str| Value::Text(s.into());
        let rows = [
            vec![
                Value::Int(0),
                Value::Null,
                t("SELECT STATEMENT"),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Int(1),
                Value::Int(3),
            ],
            vec![
                Value::Int(1),
                Value::Int(0),
                t("TABLE ACCESS"),
                t("FULL"),
                t("HR"),
                t("EMP"),
                Value::Int(14),
                Value::Int(3),
            ],
        ];
        let steps: Vec<PlanStep> = rows.iter().map(|r| plan_step(r)).collect();
        let roots = build_plan_tree(&steps);
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].operation, "SELECT STATEMENT");
        let child = &roots[0].children[0];
        assert_eq!(child.operation, "TABLE ACCESS FULL");
        assert_eq!(child.detail.as_deref(), Some("HR.EMP"));
        assert_eq!(child.estimated_rows, Some(14.0));
    }
}
