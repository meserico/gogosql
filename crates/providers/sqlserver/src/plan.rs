//! Reads a SQL Server plan.
//!
//! SQL Server does not explain a statement on request: it is switched into a mode where
//! statements are described instead of run, and switched back afterwards. The switch has to be
//! turned off even when the plan fails, or every later statement in the session would silently
//! stop executing.
//!
//! The shared plan runner (`gogosql_data::plan`) owns that rule. The plan is asked for as SHOWPLAN_XML,
//! the showplan format, and builds the operator tree from it, so the plan view can draw it.

use gogosql_abstractions::{ExecutionPlan, ExecutionPlanNode, GgsError, GgsResult, PlanOptions};
use gogosql_data::plan::{PlanStatement, StatementPlanReader, run_plan_statements_with};
use gogosql_data::{DriverConnection, PlanLimits, PlanReader};
use gogosql_sql::Dialect;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

#[derive(Debug, Default)]
pub struct SqlServerPlanReader;

/// The statements of a plan: the mode switched on, the statement, the mode switched off. The
/// shared runner owns running them and always switching the mode off, with a bounded timeout and
/// a fresh token, even after a failure or Stop.
struct PlanStatements;

impl StatementPlanReader for PlanStatements {
    fn prepare_statements(&self, dialect: &dyn Dialect, sql: &str) -> Vec<PlanStatement> {
        self.prepare_statements_with(dialect, sql, PlanOptions::default())
    }

    fn prepare_statements_with(
        &self,
        _dialect: &dyn Dialect,
        sql: &str,
        options: PlanOptions,
    ) -> Vec<PlanStatement> {
        // SET SHOWPLAN must be the only statement in its batch.
        let mode = if options.analyze {
            "STATISTICS XML"
        } else {
            "SHOWPLAN_XML"
        };
        vec![
            PlanStatement::command(format!("SET {mode} ON")),
            // Under STATISTICS XML the statement runs and returns its own rows before each plan:
            // one row of each result is kept (a plan is one row), the rest is drained.
            PlanStatement::rows(sql).rows_per_result(1),
            PlanStatement::command(format!("SET {mode} OFF")),
        ]
    }

    fn supports_analyze(&self) -> bool {
        true
    }
}

impl PlanReader for SqlServerPlanReader {
    fn explain(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        sql: &str,
        limits: PlanLimits<'_>,
    ) -> GgsResult<ExecutionPlan> {
        self.explain_with(conn, dialect, sql, PlanOptions::default(), limits)
    }

    fn explain_with(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        sql: &str,
        options: PlanOptions,
        limits: PlanLimits<'_>,
    ) -> GgsResult<ExecutionPlan> {
        let (_, rows) =
            run_plan_statements_with(&PlanStatements, conn, dialect, sql, options, limits)?;
        // A batch of several statements returns one plan per statement, each its own result;
        // with STATISTICS XML the statement's own results come first and are skipped.
        let documents: Vec<String> = rows
            .into_iter()
            .filter_map(|row| row.into_iter().next().and_then(|v| v.to_invariant_string()))
            .filter(|text| text.trim_start().starts_with("<ShowPlanXML"))
            .collect();
        let mut roots = Vec::new();
        for document in &documents {
            roots.extend(parse_showplan(document)?);
        }
        if options.analyze {
            // SQL Server counts rows and time over every execution; the plan model keeps them
            // per loop, as PostgreSQL reports them.
            fn per_loop(node: &mut ExecutionPlanNode) {
                if let Some(loops) = node.loops.filter(|l| *l > 1.0) {
                    node.actual_rows = node.actual_rows.map(|r| r / loops);
                    node.actual_time_ms = node.actual_time_ms.map(|t| t / loops);
                }
                node.children.iter_mut().for_each(per_loop);
            }
            roots.iter_mut().for_each(per_loop);
        }
        Ok(ExecutionPlan {
            text: render(&roots),
            roots,
            is_estimated: !options.analyze,
            native: Some(documents.join("\n")).filter(|d| !d.is_empty()),
            ..Default::default()
        })
    }

    fn supports_analyze(&self) -> bool {
        true
    }
}

fn attribute(element: &BytesStart<'_>, name: &str) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name.as_bytes())
        // Decoded by hand: `unescape_value` disappears when another crate in the build turns on
        // quick-xml's `encoding` feature (calamine does), and SHOWPLAN_XML is always UTF-16/8
        // already converted to a Rust string here.
        .and_then(|a| {
            let raw = std::str::from_utf8(&a.value).ok()?;
            quick_xml::escape::unescape(raw)
                .ok()
                .map(|v| v.into_owned())
        })
}

fn number(element: &BytesStart<'_>, name: &str) -> Option<f64> {
    attribute(element, name).and_then(|v| v.parse::<f64>().ok())
}

/// One open statement of a plan and its open operators, innermost last, each with whether it
/// has already named the object it reads.
struct Frame {
    node: ExecutionPlanNode,
    operators: Vec<(ExecutionPlanNode, bool)>,
}

impl Frame {
    /// Closes the innermost operator into its parent operator, or into the statement.
    fn close_operator(&mut self) {
        if let Some((done, _)) = self.operators.pop() {
            match self.operators.last_mut() {
                Some((parent, _)) => parent.children.push(done),
                None => self.node.children.push(done),
            }
        }
    }

    /// The statement with every operator still open closed into it.
    fn finish(mut self) -> ExecutionPlanNode {
        while !self.operators.is_empty() {
            self.close_operator();
        }
        self.node
    }
}

fn is_statement(name: &[u8]) -> bool {
    matches!(
        name,
        b"StmtSimple" | b"StmtCond" | b"StmtCursor" | b"StmtReceive" | b"StmtUseDb"
    )
}

/// A finished statement goes under the statement it is nested in (inside its open operator,
/// if any), or becomes a root.
fn attach(frames: &mut [Frame], roots: &mut Vec<ExecutionPlanNode>, node: ExecutionPlanNode) {
    match frames.last_mut() {
        Some(parent) => match parent.operators.last_mut() {
            Some((operator, _)) => operator.children.push(node),
            None => parent.node.children.push(node),
        },
        None => roots.push(node),
    }
}

/// Parses one SHOWPLAN_XML document: a root per statement, its operators nested as SQL Server
/// nested them.
pub fn parse_showplan(xml: &str) -> GgsResult<Vec<ExecutionPlanNode>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut roots: Vec<ExecutionPlanNode> = Vec::new();
    // The open statements, innermost last: a statement nests inside another (the branches of
    // an IF, a procedure's body), and each holds its own open operators.
    let mut frames: Vec<Frame> = Vec::new();

    loop {
        let event = reader
            .read_event()
            .map_err(|e| GgsError::other(format!("The plan could not be read: {e}")))?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(event, Event::Empty(_));
                match e.local_name().as_ref() {
                    name if is_statement(name) => {
                        let node = ExecutionPlanNode {
                            operation: attribute(e, "StatementType")
                                .unwrap_or_else(|| "STATEMENT".into()),
                            detail: attribute(e, "StatementText").map(|t| t.trim().to_string()),
                            estimated_rows: number(e, "StatementEstRows"),
                            estimated_cost: number(e, "StatementSubTreeCost"),
                            ..Default::default()
                        };
                        if is_empty {
                            attach(&mut frames, &mut roots, node);
                        } else {
                            frames.push(Frame {
                                node,
                                operators: Vec::new(),
                            });
                        }
                    }
                    b"RelOp" => {
                        let Some(frame) = frames.last_mut() else {
                            continue;
                        };
                        let physical = attribute(e, "PhysicalOp").unwrap_or_default();
                        let logical = attribute(e, "LogicalOp").unwrap_or_default();
                        let operation = if logical.is_empty() || logical == physical {
                            physical
                        } else {
                            format!("{physical} ({logical})")
                        };
                        frame.operators.push((
                            ExecutionPlanNode {
                                operation,
                                estimated_rows: number(e, "EstimateRows"),
                                estimated_cost: number(e, "EstimatedTotalSubtreeCost"),
                                ..Default::default()
                            },
                            false,
                        ));
                        if is_empty {
                            frame.close_operator();
                        }
                    }
                    b"RunTimeCountersPerThread" => {
                        // One element per thread: rows and executions add up, time is the
                        // slowest thread's.
                        if let Some((op, _)) =
                            frames.last_mut().and_then(|f| f.operators.last_mut())
                        {
                            if let Some(rows) = number(e, "ActualRows") {
                                op.actual_rows = Some(op.actual_rows.unwrap_or(0.0) + rows);
                            }
                            if let Some(n) = number(e, "ActualExecutions") {
                                op.loops = Some(op.loops.unwrap_or(0.0) + n);
                            }
                            if let Some(ms) = number(e, "ActualElapsedms") {
                                op.actual_time_ms = Some(op.actual_time_ms.unwrap_or(0.0).max(ms));
                            }
                        }
                    }
                    b"Object" => {
                        // The first object inside an operator is the one it reads or writes.
                        if let Some((op, named)) =
                            frames.last_mut().and_then(|f| f.operators.last_mut())
                            && !*named
                        {
                            let parts: Vec<String> = ["Database", "Schema", "Table", "Index"]
                                .iter()
                                .filter_map(|name| attribute(e, name))
                                .collect();
                            if !parts.is_empty() {
                                op.detail = Some(parts.join("."));
                                *named = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => match e.local_name().as_ref() {
                b"RelOp" => {
                    if let Some(frame) = frames.last_mut() {
                        frame.close_operator();
                    }
                }
                name if is_statement(name) => {
                    if let Some(frame) = frames.pop() {
                        attach(&mut frames, &mut roots, frame.finish());
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    while let Some(frame) = frames.pop() {
        attach(&mut frames, &mut roots, frame.finish());
    }
    Ok(roots)
}

/// The tree as indented text, for the plain view and the clipboard.
pub fn render(roots: &[ExecutionPlanNode]) -> String {
    fn walk(node: &ExecutionPlanNode, depth: usize, out: &mut String) {
        out.push_str(&"  ".repeat(depth));
        out.push_str(&node.operation);
        if let Some(detail) = &node.detail {
            out.push_str("  ");
            out.push_str(&detail.replace(['\r', '\n'], " "));
        }
        let mut facts = Vec::new();
        if let Some(rows) = node.estimated_rows {
            facts.push(format!("rows={rows}"));
        }
        if let Some(cost) = node.estimated_cost {
            facts.push(format!("cost={cost}"));
        }
        if !facts.is_empty() {
            out.push_str(&format!("  ({})", facts.join(", ")));
        }
        out.push('\n');
        for child in &node.children {
            walk(child, depth + 1, out);
        }
    }
    let mut out = String::new();
    for root in roots {
        walk(root, 0, &mut out);
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="utf-16"?>
<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan" Version="1.564" Build="16.0.4135.4">
  <BatchSequence>
    <Batch>
      <Statements>
        <StmtSimple StatementText="SELECT o.id, c.name FROM dbo.orders o JOIN dbo.customers c ON c.id = o.customer_id" StatementId="1" StatementCompId="1" StatementType="SELECT" StatementSubTreeCost="0.0132" StatementEstRows="42">
          <QueryPlan DegreeOfParallelism="1">
            <RelOp NodeId="0" PhysicalOp="Hash Match" LogicalOp="Inner Join" EstimateRows="42" EstimatedTotalSubtreeCost="0.0132">
              <OutputList />
              <Hash>
                <RelOp NodeId="1" PhysicalOp="Clustered Index Scan" LogicalOp="Clustered Index Scan" EstimateRows="10" EstimatedTotalSubtreeCost="0.0032">
                  <OutputList><ColumnReference Database="[shop]" Schema="[dbo]" Table="[customers]" Alias="[c]" Column="id" /></OutputList>
                  <IndexScan Ordered="0">
                    <Object Database="[shop]" Schema="[dbo]" Table="[customers]" Index="[PK_customers]" Alias="[c]" />
                  </IndexScan>
                </RelOp>
                <RelOp NodeId="2" PhysicalOp="Table Scan" LogicalOp="Table Scan" EstimateRows="42" EstimatedTotalSubtreeCost="0.0041">
                  <TableScan><Object Database="[shop]" Schema="[dbo]" Table="[orders]" Alias="[o]" /></TableScan>
                </RelOp>
              </Hash>
            </RelOp>
          </QueryPlan>
        </StmtSimple>
        <StmtSimple StatementText="SELECT 1" StatementType="SELECT WITHOUT QUERY" StatementId="2" />
      </Statements>
    </Batch>
  </BatchSequence>
</ShowPlanXML>"#;

    #[test]
    fn a_showplan_document_becomes_a_tree_per_statement() {
        let roots = parse_showplan(SAMPLE).unwrap();
        assert_eq!(roots.len(), 2);
        let select = &roots[0];
        assert_eq!(select.operation, "SELECT");
        assert_eq!(select.estimated_rows, Some(42.0));
        assert_eq!(select.estimated_cost, Some(0.0132));
        assert_eq!(select.children.len(), 1);

        let join = &select.children[0];
        assert_eq!(join.operation, "Hash Match (Inner Join)");
        assert_eq!(join.children.len(), 2);
        assert_eq!(join.children[0].operation, "Clustered Index Scan");
        assert_eq!(
            join.children[0].detail.as_deref(),
            Some("[shop].[dbo].[customers].[PK_customers]")
        );
        assert_eq!(join.children[1].operation, "Table Scan");
        assert_eq!(
            join.children[1].detail.as_deref(),
            Some("[shop].[dbo].[orders]")
        );

        assert_eq!(roots[1].operation, "SELECT WITHOUT QUERY");
        assert!(roots[1].children.is_empty());
    }

    #[test]
    fn the_tree_renders_as_indented_text() {
        let text = render(&parse_showplan(SAMPLE).unwrap());
        assert!(text.starts_with("SELECT  SELECT o.id"), "{text}");
        assert!(
            text.contains("\n  Hash Match (Inner Join)  (rows=42, cost=0.0132)"),
            "{text}"
        );
        assert!(
            text.contains("\n    Table Scan  [shop].[dbo].[orders]"),
            "{text}"
        );
    }

    #[test]
    fn a_broken_document_is_an_error_not_a_panic() {
        assert!(parse_showplan("<ShowPlanXML><StmtSimple></Wrong>").is_err());
    }

    #[test]
    fn the_branches_of_an_if_stay_under_it() {
        let xml = r#"<ShowPlanXML><BatchSequence><Batch><Statements>
            <StmtCond StatementType="COND" StatementText="IF @a = 1">
              <Condition/>
              <Then><Statements>
                <StmtSimple StatementType="SELECT" StatementText="SELECT 1">
                  <QueryPlan><RelOp PhysicalOp="Constant Scan" LogicalOp="Constant Scan"></RelOp></QueryPlan>
                </StmtSimple>
              </Statements></Then>
              <Else><Statements><StmtSimple StatementType="SELECT WITHOUT QUERY"/></Statements></Else>
            </StmtCond>
            <StmtSimple StatementType="SELECT" StatementText="SELECT 2"/>
        </Statements></Batch></BatchSequence></ShowPlanXML>"#;
        let roots = parse_showplan(xml).unwrap();
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].operation, "COND");
        assert_eq!(roots[0].children.len(), 2);
        assert_eq!(roots[0].children[0].children[0].operation, "Constant Scan");
        assert_eq!(roots[0].children[1].operation, "SELECT WITHOUT QUERY");
    }

    #[test]
    fn an_analysed_plan_keeps_one_row_per_result() {
        let statements = PlanStatements.prepare_statements_with(
            crate::SqlServerDialect::instance().as_ref(),
            "SELECT * FROM big",
            PlanOptions {
                analyze: true,
                ..Default::default()
            },
        );
        assert_eq!(statements[1].rows_per_result, 1);
    }
}
