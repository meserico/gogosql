//! Reads a MySQL or MariaDB plan.
//!
//! The tree format is MySQL's and recent; MariaDB does not have it. Rather than deciding from a
//! version string, the tree form is tried and the tabular form — which every version has — is
//! used when the server rejects it. (One provider serves MySQL and MariaDB sessions alike, so
//! it is asked each time.) The tree text is also read into nodes: it is the engine's own
//! answer, indented one level per child, with its cost and row estimates on each line.

use gogosql_abstractions::{ExecutionPlan, ExecutionPlanNode, GgsError, GgsResult};
use gogosql_data::plan::render_as_text;
use gogosql_data::{DriverConnection, PlanLimits, PlanReader};
use gogosql_sql::Dialect;
use serde_json::Value as Json;

use crate::dialect::is_mariadb_dialect;

#[derive(Default)]
pub struct MySqlPlanReader;

impl PlanReader for MySqlPlanReader {
    /// EXPLAIN ANALYZE (MySQL 8.0.18+) runs the statement and writes the tree with what really
    /// happened on every line. MariaDB has its own statement for it, `ANALYZE FORMAT=JSON`,
    /// whose document is read into nodes.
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
        if is_mariadb_dialect(dialect) {
            let (_, rows) = limits.query(conn, &format!("ANALYZE FORMAT=JSON {statement}"))?;
            let document = rows
                .first()
                .and_then(|row| row.first())
                .and_then(|value| value.to_invariant_string())
                .unwrap_or_default();
            return Ok(build_mariadb_analyze_plan(&document));
        }
        let (columns, rows) = limits.query(conn, &format!("EXPLAIN ANALYZE {statement}"))?;
        let names: Vec<String> = columns.into_iter().map(|c| c.name).collect();
        let mut plan = build_tree_plan(&render_as_text(&names, &rows));
        plan.is_estimated = false;
        Ok(plan)
    }

    fn supports_analyze(&self) -> bool {
        true
    }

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
        match limits.query(conn, &format!("EXPLAIN FORMAT=TREE {statement}")) {
            Ok((columns, rows)) => {
                let names: Vec<String> = columns.into_iter().map(|c| c.name).collect();
                return Ok(build_tree_plan(&render_as_text(&names, &rows)));
            }
            // Only a refusal of the format falls back, told by its code, not its wording (which a
            // table or column named `format` also carries). A parse error (1064) is ambiguous:
            // servers without FORMAT= say it too, so the plain form is tried, and a statement
            // that is itself wrong fails there with the same, genuine error. Anything else, a
            // cancel or a timeout, is the answer.
            Err(GgsError::Database { engine_code, .. })
                if is_format_refusal(engine_code.as_deref()) => {}
            Err(error) => return Err(error),
        }
        let (columns, rows) = limits.query(conn, &format!("EXPLAIN {statement}"))?;
        let names: Vec<String> = columns.into_iter().map(|c| c.name).collect();
        Ok(ExecutionPlan {
            text: render_as_text(&names, &rows),
            roots: Vec::new(),
            is_estimated: true,
            ..Default::default()
        })
    }
}

/// Reads MariaDB's `ANALYZE FORMAT=JSON` document into nodes. Every object the document nests
/// (`query_block`, `table`, `filesort`, the members of `nested_loop`…) is an operator; its
/// scalar members are its properties, with `rows` the estimate and `r_rows`, `r_loops` and the
/// `r_*_time_ms` figures what really happened. A document that does not parse stays text.
pub fn build_mariadb_analyze_plan(document: &str) -> ExecutionPlan {
    let mut plan = ExecutionPlan {
        text: document.to_string(),
        roots: Vec::new(),
        is_estimated: false,
        native: Some(document.to_string()),
        ..Default::default()
    };
    if let Ok(Json::Object(root)) = serde_json::from_str::<Json>(document) {
        plan.roots = root
            .iter()
            .filter_map(|(key, value)| mariadb_node(key, value))
            .collect();
        plan.execution_ms = plan.roots.first().and_then(|r| r.total_time_ms());
    }
    plan
}

/// One operator of MariaDB's analyzed plan, or `None` for a scalar member.
fn mariadb_node(key: &str, value: &Json) -> Option<ExecutionPlanNode> {
    let object = value.as_object()?;
    let mut node = ExecutionPlanNode {
        operation: key.to_string(),
        ..Default::default()
    };
    let number = |name: &str| object.get(name).and_then(Json::as_f64);
    if let Some(table) = object.get("table_name").and_then(Json::as_str) {
        node.operation = format!("{key} {table}");
    }
    node.detail = object
        .get("attached_condition")
        .and_then(Json::as_str)
        .map(str::to_string);
    node.estimated_rows = number("rows");
    node.estimated_cost = number("cost");
    node.actual_rows = number("r_rows");
    node.loops = number("r_loops");
    let total = number("r_total_time_ms").or_else(|| {
        let table = number("r_table_time_ms");
        let other = number("r_other_time_ms");
        (table.is_some() || other.is_some()).then(|| table.unwrap_or(0.0) + other.unwrap_or(0.0))
    });
    // The document gives the total over every loop; the node keeps the time of one.
    node.actual_time_ms = total.map(|t| t / node.loops.unwrap_or(1.0).max(1.0));
    for (name, member) in object {
        match member {
            Json::Object(_) => node.children.extend(mariadb_node(name, member)),
            Json::Array(items) => {
                for item in items {
                    match item.as_object() {
                        // `nested_loop: [{"table": {…}}, …]`: the single member names the node.
                        Some(wrapper) if wrapper.len() == 1 => {
                            for (inner, value) in wrapper {
                                node.children.extend(mariadb_node(inner, value));
                            }
                        }
                        Some(_) => node.children.extend(mariadb_node(name, item)),
                        None => node.properties.push((name.clone(), item.to_string())),
                    }
                }
            }
            Json::String(text) => node.properties.push((name.clone(), text.clone())),
            other => node.properties.push((name.clone(), other.to_string())),
        }
    }
    Some(node)
}

/// 1791 ER_UNKNOWN_EXPLAIN_FORMAT, 1235 ER_NOT_SUPPORTED_YET, 1064 ER_PARSE_ERROR.
fn is_format_refusal(code: Option<&str>) -> bool {
    matches!(code, Some("1791" | "1235" | "1064"))
}

/// Reads `EXPLAIN FORMAT=TREE` text into nodes; text of any other shape stays text only.
pub fn build_tree_plan(text: &str) -> ExecutionPlan {
    let mut plan = ExecutionPlan {
        text: text.to_string(),
        roots: Vec::new(),
        is_estimated: true,
        ..Default::default()
    };
    // (depth, node) in document order; a node's children are the deeper lines that follow it.
    let mut lines: Vec<(usize, ExecutionPlanNode)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let Some(body) = trimmed.strip_prefix("-> ") else {
            if trimmed.is_empty() {
                continue;
            }
            return plan;
        };
        let depth = (line.len() - trimmed.len()) / 4;
        lines.push((depth, parse_line(body)));
    }
    plan.roots = assemble(&mut lines.into_iter().peekable(), 0);
    plan
}

fn assemble(
    lines: &mut std::iter::Peekable<impl Iterator<Item = (usize, ExecutionPlanNode)>>,
    depth: usize,
) -> Vec<ExecutionPlanNode> {
    let mut nodes = Vec::new();
    while let Some((d, _)) = lines.peek() {
        if *d < depth {
            break;
        }
        let (d, mut node) = lines.next().unwrap_or_default();
        node.children = assemble(lines, d + 1);
        nodes.push(node);
    }
    nodes
}

/// `Table scan on c  (cost=0.45 rows=2)` into an operation and its estimates.
fn parse_line(body: &str) -> ExecutionPlanNode {
    let mut node = ExecutionPlanNode {
        operation: body.trim().to_string(),
        ..Default::default()
    };
    // `(actual time=0.016..0.019 rows=1 loops=1)` from EXPLAIN ANALYZE.
    let mut body = body;
    if let Some(at) = body.rfind("(actual ") {
        let actual = body[at + 1..].trim_end().trim_end_matches(')');
        for part in actual.split_whitespace() {
            if let Some(time) = part.strip_prefix("time=") {
                node.actual_time_ms = time.rsplit("..").next().and_then(|t| t.parse().ok());
            } else if let Some(rows) = part.strip_prefix("rows=") {
                node.actual_rows = rows.parse().ok();
            } else if let Some(loops) = part.strip_prefix("loops=") {
                node.loops = loops.parse().ok();
            }
        }
        body = &body[..at];
        node.operation = body.trim().to_string();
    }
    if let Some(start) = body.rfind("(cost=").or_else(|| body.rfind("(rows=")) {
        let estimates = body[start + 1..].trim_end_matches(')');
        node.operation = body[..start].trim().to_string();
        for part in estimates.split_whitespace() {
            if let Some(cost) = part.strip_prefix("cost=") {
                // `cost=a..b`: the second figure is the total, as PostgreSQL's Total Cost.
                node.estimated_cost = cost.rsplit("..").next().and_then(|c| c.parse().ok());
            } else if let Some(rows) = part.strip_prefix("rows=") {
                node.estimated_rows = rows.trim_end_matches(')').parse().ok();
            }
        }
    }
    node
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = "-> Nested loop inner join  (cost=1.10 rows=2)\n    -> Table scan on c  (cost=0.45 rows=2)\n    -> Filter: (o.total > 10)  (cost=0.26..0.28 rows=1)\n        -> Single-row index lookup on o using PRIMARY (id=c.id)  (cost=0.26 rows=1)\n";

    #[test]
    fn the_tree_text_becomes_nodes() {
        let plan = build_tree_plan(TREE);
        assert_eq!(plan.roots.len(), 1);
        let root = &plan.roots[0];
        assert_eq!(root.operation, "Nested loop inner join");
        assert_eq!(root.estimated_cost, Some(1.10));
        assert_eq!(root.estimated_rows, Some(2.0));
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[1].operation, "Filter: (o.total > 10)");
        assert_eq!(root.children[1].estimated_cost, Some(0.28));
        assert_eq!(
            root.children[1].children[0].operation,
            "Single-row index lookup on o using PRIMARY (id=c.id)"
        );
    }

    #[test]
    fn only_a_format_refusal_falls_back() {
        assert!(is_format_refusal(Some("1791")));
        assert!(is_format_refusal(Some("1064")));
        assert!(!is_format_refusal(Some("1146")));
        assert!(!is_format_refusal(Some("1317")));
        assert!(!is_format_refusal(None));
    }

    #[test]
    fn mariadb_analyze_json_becomes_nodes() {
        let document = r#"{"query_block": {"select_id": 1, "r_loops": 1, "r_total_time_ms": 0.5,
            "nested_loop": [
              {"table": {"table_name": "c", "access_type": "ALL", "r_loops": 1, "rows": 2,
                         "r_rows": 2, "r_table_time_ms": 0.1, "r_other_time_ms": 0.02}},
              {"table": {"table_name": "o", "access_type": "eq_ref", "r_loops": 2, "rows": 1,
                         "r_rows": 1, "r_table_time_ms": 0.2,
                         "attached_condition": "o.total > 10"}}
            ]}}"#;
        let plan = build_mariadb_analyze_plan(document);
        assert!(!plan.is_estimated);
        assert_eq!(plan.roots.len(), 1);
        let root = &plan.roots[0];
        assert_eq!(root.operation, "query_block");
        assert_eq!(root.actual_time_ms, Some(0.5));
        assert_eq!(plan.execution_ms, Some(0.5));
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].operation, "table c");
        assert_eq!(root.children[0].estimated_rows, Some(2.0));
        assert_eq!(root.children[0].actual_rows, Some(2.0));
        let o = &root.children[1];
        assert_eq!(o.detail.as_deref(), Some("o.total > 10"));
        assert_eq!(o.loops, Some(2.0));
        assert_eq!(o.actual_time_ms, Some(0.1));
        assert!(
            o.properties
                .iter()
                .any(|(k, v)| k == "access_type" && v == "eq_ref")
        );
    }

    #[test]
    fn a_document_that_does_not_parse_stays_text() {
        let plan = build_mariadb_analyze_plan("not json");
        assert!(!plan.has_tree());
        assert_eq!(plan.text, "not json");
    }

    #[test]
    fn tabular_text_stays_text() {
        let plan = build_tree_plan("1  SIMPLE  t  ALL");
        assert!(!plan.has_tree());
        assert_eq!(plan.text, "1  SIMPLE  t  ALL");
    }
}
