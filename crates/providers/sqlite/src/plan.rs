//! Reads a SQLite plan, which comes back as steps naming their parent.

use gogosql_abstractions::{ExecutionPlan, ExecutionPlanNode, Value};
use gogosql_data::information_schema::{int, text_or_empty};
use gogosql_data::plan::render_as_text;
use gogosql_data::{PlanStatement, PlanStep, StatementPlanReader, build_plan_tree};
use gogosql_sql::Dialect;

/// Template Method over [`StatementPlanReader`]: says what to run and how to read the answer.
#[derive(Default)]
pub struct SqlitePlanReader;

impl StatementPlanReader for SqlitePlanReader {
    fn prepare_statements(&self, _dialect: &dyn Dialect, sql: &str) -> Vec<PlanStatement> {
        vec![PlanStatement::rows(format!("EXPLAIN QUERY PLAN {sql}"))]
    }

    fn build(&self, _columns: &[String], rows: &[Vec<Value>]) -> ExecutionPlan {
        // SQLite answers with id, parent, notused and detail, which is a tree already: the only
        // work is putting the steps back together in the shape the engine described.
        let rows: Vec<&Vec<Value>> = rows.iter().filter(|row| row.len() >= 4).collect();
        let steps: Vec<PlanStep> = rows
            .iter()
            .map(|row| {
                let detail = text_or_empty(row, 3);
                let node = match detail.split_once(' ') {
                    Some((operation, rest)) if !operation.is_empty() => ExecutionPlanNode {
                        operation: operation.to_string(),
                        detail: Some(rest.to_string()),
                        ..Default::default()
                    },
                    _ => ExecutionPlanNode {
                        operation: detail.clone(),
                        ..Default::default()
                    },
                };
                PlanStep {
                    id: int(row, 0).unwrap_or(0),
                    parent_id: int(row, 1).unwrap_or(0),
                    node,
                }
            })
            .collect();

        let details: Vec<Vec<Value>> = rows.iter().map(|row| vec![row[3].clone()]).collect();
        ExecutionPlan {
            text: render_as_text(&["detail".to_string()], &details),
            roots: build_plan_tree(&steps),
            is_estimated: true,
            ..Default::default()
        }
    }
}
