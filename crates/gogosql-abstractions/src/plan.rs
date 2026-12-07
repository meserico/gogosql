//! Execution plans: always the engine's own answer, never a reading of the SQL.

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecutionPlanNode {
    pub operation: String,
    pub detail: Option<String>,
    pub estimated_rows: Option<f64>,
    pub estimated_cost: Option<f64>,
    pub children: Vec<ExecutionPlanNode>,
    /// Rows the operator really produced (an analyzed / actual plan), per loop.
    pub actual_rows: Option<f64>,
    /// Inclusive time the operator took, in milliseconds, per loop (an analyzed plan).
    pub actual_time_ms: Option<f64>,
    /// How many times the operator ran.
    pub loops: Option<f64>,
    /// Everything else the engine said about the operator, name and value, as it said it.
    pub properties: Vec<(String, String)>,
}

impl ExecutionPlanNode {
    /// The operator's total inclusive time (per-loop time times loops).
    pub fn total_time_ms(&self) -> Option<f64> {
        self.actual_time_ms
            .map(|t| t * self.loops.unwrap_or(1.0).max(1.0))
    }

    /// Time spent in the operator itself, without its children.
    pub fn exclusive_time_ms(&self) -> Option<f64> {
        let total = self.total_time_ms()?;
        let children: f64 = self
            .children
            .iter()
            .filter_map(ExecutionPlanNode::total_time_ms)
            .sum();
        Some((total - children).max(0.0))
    }

    /// Cost of the operator itself, without its children's cost.
    pub fn exclusive_cost(&self) -> Option<f64> {
        let total = self.estimated_cost?;
        let children: f64 = self.children.iter().filter_map(|c| c.estimated_cost).sum();
        Some((total - children).max(0.0))
    }

    /// How far the estimate was off: actual / estimated rows (or the inverse), at least 1.
    pub fn estimate_error(&self) -> Option<f64> {
        let estimated = self.estimated_rows?.max(1.0);
        let actual = (self.actual_rows? * self.loops.unwrap_or(1.0).max(1.0)).max(1.0);
        let per_loop_estimate = estimated * self.loops.unwrap_or(1.0).max(1.0);
        Some((actual / per_loop_estimate).max(per_loop_estimate / actual))
    }
}

/// How a plan is to be obtained: the explain options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PlanOptions {
    /// Run the statement and report what really happened (EXPLAIN ANALYZE, the actual plan).
    pub analyze: bool,
    pub buffers: bool,
    pub verbose: bool,
    pub settings: bool,
    pub wal: bool,
    pub timing: bool,
}

/// What an engine says it will do. Where it only returns text, `roots` stays empty rather than
/// a tree being invented from the text.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecutionPlan {
    pub text: String,
    pub roots: Vec<ExecutionPlanNode>,
    pub is_estimated: bool,
    /// The engine's own document (PostgreSQL JSON, SQL Server XML) for "copy native plan".
    pub native: Option<String>,
    /// Planning and execution time the engine reported, in milliseconds.
    pub planning_ms: Option<f64>,
    pub execution_ms: Option<f64>,
}

impl ExecutionPlan {
    pub fn has_tree(&self) -> bool {
        !self.roots.is_empty()
    }
}
