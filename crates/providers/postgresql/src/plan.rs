//! Reads a PostgreSQL plan, asking for JSON so it
//! can be shown as a tree.

use gogosql_abstractions::{ExecutionPlan, ExecutionPlanNode, PlanOptions, Value};
use gogosql_data::plan::render_as_text;
use gogosql_data::{PlanStatement, StatementPlanReader};
use gogosql_sql::Dialect;

/// Template Method: the shared plan reader runs the statement; this says what to run and how to
/// read the JSON it returns.
#[derive(Default)]
pub struct PostgreSqlPlanReader;

impl StatementPlanReader for PostgreSqlPlanReader {
    fn prepare_statements(&self, _dialect: &dyn Dialect, sql: &str) -> Vec<PlanStatement> {
        // ANALYZE is deliberately not used: it runs the statement, and asking for a plan must
        // never be a way to execute something the user did not run.
        vec![PlanStatement::rows(format!(
            "EXPLAIN (FORMAT JSON, COSTS true, VERBOSE false) {sql}"
        ))]
    }

    /// With ANALYZE the statement really runs: the user asked for
    /// it by name, from its own menu entry, never from the plain Explain.
    fn prepare_statements_with(
        &self,
        dialect: &dyn Dialect,
        sql: &str,
        options: PlanOptions,
    ) -> Vec<PlanStatement> {
        if options == PlanOptions::default() {
            return self.prepare_statements(dialect, sql);
        }
        let mut parts = vec!["FORMAT JSON".to_string(), "COSTS true".to_string()];
        parts.push(format!("VERBOSE {}", options.verbose));
        if options.analyze {
            parts.push("ANALYZE true".into());
            parts.push(format!("BUFFERS {}", options.buffers));
            parts.push(format!("TIMING {}", options.timing));
            if options.wal {
                parts.push("WAL true".into());
            }
        } else if options.buffers {
            // BUFFERS without ANALYZE is accepted from PostgreSQL 13 on (planning buffers).
            parts.push("BUFFERS true".into());
        }
        if options.settings {
            parts.push("SETTINGS true".into());
        }
        vec![PlanStatement::rows(format!(
            "EXPLAIN ({}) {sql}",
            parts.join(", ")
        ))]
    }

    fn supports_analyze(&self) -> bool {
        true
    }

    fn build(&self, columns: &[String], rows: &[Vec<Value>]) -> ExecutionPlan {
        build_plan(&render_as_text(columns, rows))
    }
}

/// Parses `EXPLAIN (FORMAT JSON)` output; text that is not a plan is still shown as text.
pub fn build_plan(json: &str) -> ExecutionPlan {
    let mut plan = ExecutionPlan {
        text: json.to_string(),
        roots: Vec::new(),
        is_estimated: true,
        ..Default::default()
    };
    if let Ok(serde_json::Value::Array(entries)) = serde_json::from_str::<serde_json::Value>(json) {
        plan.roots = entries
            .iter()
            .filter_map(|e| e.get("Plan"))
            .map(read_node)
            .collect();
        plan.native = Some(json.to_string());
        if let Some(first) = entries.first() {
            plan.planning_ms = first
                .get("Planning Time")
                .and_then(serde_json::Value::as_f64);
            plan.execution_ms = first
                .get("Execution Time")
                .and_then(serde_json::Value::as_f64);
        }
        // An analyzed plan carries what really happened.
        plan.is_estimated = !plan.roots.iter().any(|r| r.actual_rows.is_some());
    }
    plan
}

fn read_node(element: &serde_json::Value) -> ExecutionPlanNode {
    let children = element
        .get("Plans")
        .and_then(serde_json::Value::as_array)
        .map(|plans| plans.iter().map(read_node).collect())
        .unwrap_or_default();
    ExecutionPlanNode {
        operation: text(element, "Node Type").unwrap_or_else(|| "Plan".into()),
        detail: detail(element),
        estimated_rows: element.get("Plan Rows").and_then(serde_json::Value::as_f64),
        estimated_cost: element
            .get("Total Cost")
            .and_then(serde_json::Value::as_f64),
        actual_rows: element
            .get("Actual Rows")
            .and_then(serde_json::Value::as_f64),
        actual_time_ms: element
            .get("Actual Total Time")
            .and_then(serde_json::Value::as_f64),
        loops: element
            .get("Actual Loops")
            .and_then(serde_json::Value::as_f64),
        properties: properties(element),
        children,
    }
}

/// Every scalar the engine wrote about the node, for the plan's property list and comparison.
fn properties(element: &serde_json::Value) -> Vec<(String, String)> {
    let Some(map) = element.as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter(|(k, _)| k.as_str() != "Plans")
        .filter_map(|(k, v)| {
            let text = match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                serde_json::Value::Array(a) => a
                    .iter()
                    .map(|x| {
                        x.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| x.to_string())
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
                _ => return None,
            };
            Some((k.clone(), text))
        })
        .collect()
}

fn text(element: &serde_json::Value, name: &str) -> Option<String> {
    element
        .get(name)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn detail(element: &serde_json::Value) -> Option<String> {
    let parts = [
        text(element, "Relation Name"),
        text(element, "Index Name"),
        text(element, "Filter").map(|f| format!("filter: {f}")),
        text(element, "Join Type").map(|j| format!("join: {j}")),
    ];
    let detail = parts
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    (!detail.is_empty()).then_some(detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"[{"Plan": {"Node Type": "Hash Join", "Join Type": "Inner", "Total Cost": 42.5, "Plan Rows": 10,
        "Plans": [
          {"Node Type": "Seq Scan", "Relation Name": "orders", "Filter": "(total > 10)", "Total Cost": 20.0, "Plan Rows": 100},
          {"Node Type": "Hash", "Total Cost": 5.0, "Plan Rows": 3,
           "Plans": [{"Node Type": "Index Scan", "Relation Name": "customers", "Index Name": "customers_pkey", "Total Cost": 4.0, "Plan Rows": 3}]}
        ]}}]"#;

    #[test]
    fn the_json_plan_becomes_a_tree() {
        let plan = build_plan(SAMPLE);
        assert!(plan.has_tree());
        let root = &plan.roots[0];
        assert_eq!(root.operation, "Hash Join");
        assert_eq!(root.detail.as_deref(), Some("join: Inner"));
        assert_eq!(root.estimated_cost, Some(42.5));
        assert_eq!(root.estimated_rows, Some(10.0));
        assert_eq!(root.children.len(), 2);
        assert_eq!(
            root.children[0].detail.as_deref(),
            Some("orders, filter: (total > 10)")
        );
        assert_eq!(
            root.children[1].children[0].detail.as_deref(),
            Some("customers, customers_pkey")
        );
    }

    #[test]
    fn text_that_is_not_json_is_kept_as_text() {
        let plan = build_plan("Seq Scan on t");
        assert!(!plan.has_tree());
        assert_eq!(plan.text, "Seq Scan on t");
    }

    #[test]
    fn explain_never_analyzes() {
        let dialect = crate::PostgreSqlDialect::instance();
        let statements = PostgreSqlPlanReader.prepare_statements(dialect.as_ref(), "SELECT 1");
        assert_eq!(
            statements,
            vec![PlanStatement::rows(
                "EXPLAIN (FORMAT JSON, COSTS true, VERBOSE false) SELECT 1"
            )]
        );
        let plan = PostgreSqlPlanReader.build(
            &["QUERY PLAN".to_string()],
            &[vec![Value::Text(SAMPLE.into())]],
        );
        assert!(plan.has_tree());
    }
}
