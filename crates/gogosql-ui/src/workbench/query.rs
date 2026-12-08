//! Running a query in the background for a panel or a widget (dashboards, monitors, reports,
//! grid helpers): every statement's outcome is collected and handed back at once.

use crate::state::AppState;
use crate::tasks::Pending;
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ExecutionOptions, ExecutionRequest, GgsError,
    ResultSet, StatementResult,
};
use gogosql_data::Session;
use std::sync::Arc;

/// Runs `sql` (split by the session's dialect) on the task service; reads up to `max_rows`.
pub fn run(
    state: &AppState,
    session: Arc<Session>,
    sql: &str,
    max_rows: usize,
    title_key: &'static str,
) -> Pending<Vec<StatementResult>> {
    let statements = session.dialect().split(sql);
    let request = ExecutionRequest {
        repeats: Vec::new(),
        statements,
        options: ExecutionOptions {
            max_rows: max_rows.max(1),
            stop_on_error: true,
            // The statement timeout set in the settings, as every other run takes it.
            command_timeout_seconds: crate::workspace::safety::timeout_seconds(state),
            ..Default::default()
        },
    };
    let descriptor = BackgroundTaskDescriptor::new(title_key)
        .category(BackgroundTaskCategory::Query)
        .owner(session.id().to_string())
        .args(&[&crate::workspace::connection_name(session.descriptor())]);
    state.spawn(descriptor, move |ctx, cancel| {
        let mut out = Vec::new();
        session.execute(&request, ctx, cancel, &mut |r| out.push(r))?;
        Ok(out)
    })
}

/// The first result set of an outcome, or the first error as an error.
pub fn first_result_set(results: Vec<StatementResult>) -> Result<Option<ResultSet>, String> {
    let mut first_error = None;
    for r in results {
        match r {
            StatementResult::ResultSet(set) => return Ok(Some(set)),
            StatementResult::Error { error, .. } if first_error.is_none() => {
                first_error = Some(crate::results::cards::error_text(&error));
            }
            _ => {}
        }
    }
    match first_error {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

/// The text of a background failure: localized, with its `GGS-` code.
pub fn failure_text(error: &GgsError) -> String {
    crate::results::file_io::error_text(error)
}
