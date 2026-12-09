//! Running a query in the background for a panel or a widget (dashboards, monitors, reports,
//! grid helpers): every statement's outcome is collected and handed back at once.

use crate::commands::{AppCommand, ExecuteScope};
use crate::state::AppState;
use crate::tasks::Pending;
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ExecutionOptions, ExecutionRequest, GgsError,
    ResultSet, StatementInfo, StatementResult,
};
use gogosql_data::Session;
use std::sync::Arc;

/// How a read the user started from a panel, a page or a grid runs: up to `max_rows` rows (at
/// least one), stopping at the first error, with the statement timeout of the settings. The one
/// place those reads take their options from, so none falls back to a built-in timeout.
pub fn read_options(state: &AppState, max_rows: usize) -> ExecutionOptions {
    ExecutionOptions {
        max_rows: max_rows.max(1),
        stop_on_error: true,
        command_timeout_seconds: crate::workspace::safety::timeout_seconds(state),
        ..Default::default()
    }
}

/// SQL the user wrote, to run from a page (a monitor lane, a report, a dashboard tile): split
/// once by its session's dialect, reviewed by the safety rules, then run as it was reviewed.
pub struct UserRun {
    pub session: Arc<Session>,
    pub statements: Vec<StatementInfo>,
}

impl UserRun {
    pub fn new(session: Arc<Session>, sql: &str) -> Self {
        let statements = session.dialect().split(sql);
        Self {
            session,
            statements,
        }
    }

    /// Starts the run on the task service; reads up to `max_rows`.
    pub fn start(
        self,
        state: &AppState,
        max_rows: usize,
        title_key: &'static str,
    ) -> Pending<Vec<StatementResult>> {
        run_statements(state, self.session, self.statements, max_rows, title_key)
    }
}

/// The safety rules on SQL the user wrote in a page, every connection of it at once (see
/// [`crate::workspace::safety::review`]). Accepting a confirmation runs `document` again
/// through [`crate::commands::AppCommand::ExecuteForced`] (its [`crate::documents::Document::execute`]).
pub fn review(
    state: &mut AppState,
    runs: &[UserRun],
    document: crate::documents::DocumentId,
) -> crate::workspace::safety::Verdict {
    crate::workspace::safety::review(
        state,
        &pairs(runs),
        ExecuteScope::Script,
        AppCommand::ExecuteForced {
            document,
            scope: ExecuteScope::Script,
        },
    )
}

/// Why a page's timer stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The user pressed Pause.
    User,
    /// A run waits for the user's confirmation; accepting it starts the timer again.
    Confirming,
    /// A connection's safety rules refused the run.
    Refused,
}

/// **State** (GoF): the timer of a page that runs the user's SQL on its own (a monitor, a
/// dashboard), and the one place its runs meet the safety rules. A run that asks or is refused
/// holds the timer, so no tick asks again; accepting the confirmation starts it again, and the
/// run accepted is let through on the following ticks without asking, as long as it is the same
/// run (same connections, same statements), until the timer is paused or its interval changes.
/// A refusal is never lifted.
#[derive(Debug, Default)]
pub struct AutoRefresh {
    hold: Option<Hold>,
    /// The run the user accepted for this start of the timer ([`crate::workspace::safety::approval_key`]).
    approved: Option<u64>,
}

impl AutoRefresh {
    /// Whether ticks run.
    pub fn is_running(&self) -> bool {
        self.hold.is_none()
    }

    pub fn hold(&self) -> Option<Hold> {
        self.hold
    }

    /// Pause / Resume: resuming starts the timer again, so it asks again once.
    pub fn toggle(&mut self) {
        self.hold = if self.hold.is_some() {
            None
        } else {
            Some(Hold::User)
        };
        self.approved = None;
    }

    /// The interval changed: a new start of the timer, asked about again.
    pub fn restart(&mut self) {
        self.approved = None;
    }

    /// Reviews `runs` (see [`review`]); `tick` is a run the timer started.
    pub fn review(
        &mut self,
        state: &mut AppState,
        runs: &[UserRun],
        document: crate::documents::DocumentId,
        tick: bool,
    ) -> crate::workspace::safety::Verdict {
        use crate::workspace::safety::{self, Verdict};
        let key = safety::approval_key(&pairs(runs), ExecuteScope::Script);
        if tick && self.approved == Some(key) {
            safety::approve_next_run(&state.ctx, key);
        }
        let verdict = review(state, runs, document);
        match verdict {
            Verdict::Run => {
                if self.hold == Some(Hold::Confirming) {
                    // The confirmation was accepted: the timer runs again, this run with it.
                    self.hold = None;
                    self.approved = Some(key);
                }
            }
            // A timer the user paused stays paused: only the timer's own stop is lifted.
            Verdict::Asked if self.hold != Some(Hold::User) => self.hold = Some(Hold::Confirming),
            Verdict::Refused if self.hold != Some(Hold::User) => {
                self.hold = Some(Hold::Refused);
                self.approved = None;
            }
            Verdict::Asked | Verdict::Refused => {}
        }
        verdict
    }

    /// "Auto refresh paused: …" with Resume, when the safety rules stopped the timer.
    pub fn banner(&mut self, ui: &mut egui::Ui) {
        let key = match self.hold {
            Some(Hold::Confirming) => "AutoRefresh_PausedConfirm",
            Some(Hold::Refused) => "AutoRefresh_PausedRefused",
            _ => return,
        };
        let p = crate::theme::Palette::of(ui.ctx());
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::t(key)).color(p.warning));
            if ui.button(crate::i18n::t("Dashboard_Resume")).clicked() {
                self.toggle();
            }
        });
    }
}

fn pairs(runs: &[UserRun]) -> Vec<(&Arc<Session>, &[StatementInfo])> {
    runs.iter()
        .map(|r| (&r.session, r.statements.as_slice()))
        .collect()
}

/// Runs `sql` (split by the session's dialect) on the task service; reads up to `max_rows`.
/// For SQL the application builds; SQL the user wrote goes through [`UserRun`] and [`review`].
pub fn run(
    state: &AppState,
    session: Arc<Session>,
    sql: &str,
    max_rows: usize,
    title_key: &'static str,
) -> Pending<Vec<StatementResult>> {
    let statements = session.dialect().split(sql);
    run_statements(state, session, statements, max_rows, title_key)
}

fn run_statements(
    state: &AppState,
    session: Arc<Session>,
    statements: Vec<StatementInfo>,
    max_rows: usize,
    title_key: &'static str,
) -> Pending<Vec<StatementResult>> {
    let request = ExecutionRequest {
        repeats: Vec::new(),
        statements,
        options: read_options(state, max_rows),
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

#[cfg(test)]
mod read_options_tests {
    use super::read_options;

    /// Pages, grid helpers and panels read with the statement timeout of the settings, never a
    /// built-in one.
    #[test]
    fn reads_take_the_statement_timeout_of_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
        let stores = crate::stores::Stores::open(&paths, gogosql_providers::registry());
        let mut state = crate::state::AppState::new(egui::Context::default(), paths, stores);
        for seconds in [0, 7, 900] {
            state.settings.ext.statement_timeout_seconds = seconds;
            let options = read_options(&state, 0);
            assert_eq!(options.command_timeout_seconds, seconds);
            assert_eq!(options.max_rows, 1);
            assert!(options.stop_on_error);
        }
    }
}
