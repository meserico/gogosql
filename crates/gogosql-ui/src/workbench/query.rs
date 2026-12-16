//! Running a query in the background for a panel or a widget (dashboards, monitors, reports,
//! grid helpers): every statement's outcome is collected and handed back at once.

use crate::commands::{AppCommand, ExecuteScope};
use crate::state::AppState;
use crate::tasks::Pending;
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ExecutionOptions, ExecutionRequest, GgsError,
    ResultSet, StatementInfo, StatementRepeat, StatementResult,
};
use gogosql_data::Session;
use gogosql_sql::splitter::ScriptRun;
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
    repeats: Vec<StatementRepeat>,
}

impl UserRun {
    pub fn new(session: Arc<Session>, sql: &str) -> Self {
        let script = session.dialect().split_script(sql);
        Self {
            session,
            statements: script.statements,
            repeats: script.repeats,
        }
    }

    /// Starts the run on the task service; reads up to `max_rows`.
    pub fn start(
        self,
        state: &AppState,
        max_rows: usize,
        title_key: &'static str,
    ) -> Pending<Vec<StatementResult>> {
        let script = ScriptRun {
            statements: self.statements,
            repeats: self.repeats,
        };
        run_script(state, self.session, script, max_rows, title_key)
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
    review_pairs(state, &pairs(runs), document)
}

fn review_pairs(
    state: &mut AppState,
    runs: &[(&Arc<Session>, &[StatementInfo])],
    document: crate::documents::DocumentId,
) -> crate::workspace::safety::Verdict {
    crate::workspace::safety::review(
        state,
        runs,
        ExecuteScope::Script,
        AppCommand::ExecuteForced {
            document,
            scope: ExecuteScope::Script,
            new_tab: false,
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
/// holds the timer, so no tick asks again; accepting the confirmation starts it again. What the
/// user accepted is remembered per run (one tile's or lane's session and statements), until the
/// timer is paused or its interval changes: a tick made of accepted runs passes without asking,
/// whichever of them are idle (a slow tile still running leaves the others' tick unchanged), and
/// a run not accepted yet is asked about alone. A refusal is never lifted.
#[derive(Debug, Default)]
pub struct AutoRefresh {
    hold: Option<Hold>,
    /// The runs the user accepted for this start of the timer, each by its own
    /// [`crate::workspace::safety::approval_key`].
    approved: std::collections::HashSet<u64>,
}

/// At most this many accepted runs are remembered (variables edited on a dashboard make new
/// ones); past it the set starts again, so a run is asked about once more.
const MAX_APPROVED: usize = 1024;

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
        self.approved.clear();
    }

    /// The interval changed: a new start of the timer, asked about again.
    pub fn restart(&mut self) {
        self.approved.clear();
    }

    /// Reviews `runs` (see [`review`]); `tick` is a run the timer started. A tick, or the run
    /// that follows an accepted confirmation, asks only about the runs not accepted yet.
    pub fn review(
        &mut self,
        state: &mut AppState,
        runs: &[UserRun],
        document: crate::documents::DocumentId,
        tick: bool,
    ) -> crate::workspace::safety::Verdict {
        use crate::workspace::safety::{self, Verdict};
        let all = pairs(runs);
        let keys: Vec<u64> = all
            .iter()
            .map(|run| safety::approval_key(std::slice::from_ref(run), ExecuteScope::Script))
            .collect();
        let trusted = tick || self.hold == Some(Hold::Confirming);
        let fresh: Vec<_> = all
            .iter()
            .zip(&keys)
            .filter(|(_, key)| !trusted || !self.approved.contains(*key))
            .map(|(run, _)| *run)
            .collect();
        let verdict = if fresh.len() < all.len() {
            // Some runs were accepted: the others are asked about alone, then the whole run
            // goes through the rules once more (a block still refuses) without asking.
            let verdict = if fresh.is_empty() {
                Verdict::Run
            } else {
                review_pairs(state, &fresh, document)
            };
            if verdict == Verdict::Run {
                safety::approve_next_run(
                    &state.ctx,
                    safety::approval_key(&all, ExecuteScope::Script),
                );
                review_pairs(state, &all, document)
            } else {
                verdict
            }
        } else {
            review_pairs(state, &all, document)
        };
        match verdict {
            Verdict::Run => {
                if self.hold == Some(Hold::Confirming) {
                    // The confirmation was accepted: the timer runs again, these runs with it.
                    self.hold = None;
                    if self.approved.len() + keys.len() > MAX_APPROVED {
                        self.approved.clear();
                    }
                    self.approved.extend(keys);
                }
            }
            // A timer the user paused stays paused: only the timer's own stop is lifted.
            Verdict::Asked if self.hold != Some(Hold::User) => self.hold = Some(Hold::Confirming),
            Verdict::Refused if self.hold != Some(Hold::User) => {
                self.hold = Some(Hold::Refused);
                self.approved.clear();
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
    let script = session.dialect().split_script(sql);
    run_script(state, session, script, max_rows, title_key)
}

fn run_script(
    state: &AppState,
    session: Arc<Session>,
    script: ScriptRun,
    max_rows: usize,
    title_key: &'static str,
) -> Pending<Vec<StatementResult>> {
    let request = ExecutionRequest {
        repeats: script.repeats,
        statements: script.statements,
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
    nth_result_set(results, 0)
}

/// Like [`first_result_set`], for the result set at `index`.
pub fn nth_result_set(
    results: Vec<StatementResult>,
    index: usize,
) -> Result<Option<ResultSet>, String> {
    let mut first_error = None;
    let mut seen = 0;
    for r in results {
        match r {
            StatementResult::ResultSet(set) if seen == index => return Ok(Some(set)),
            StatementResult::ResultSet(_) => seen += 1,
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

#[cfg(test)]
mod auto_refresh_tests {
    use super::*;
    use crate::workspace::safety::{self, Verdict};

    fn session(name: &str) -> Arc<Session> {
        let provider = gogosql_providers::all()
            .into_iter()
            .find(|p| p.id() == gogosql_abstractions::ProviderId::new("sqlite"))
            .expect("sqlite provider");
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: name.into(),
            provider_id: provider.id(),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        Arc::new(Session::new(provider, descriptor))
    }

    /// The user accepts the confirmation `runs` raised: the command it queued, then the rerun.
    fn accept(state: &mut AppState, auto: &mut AutoRefresh, runs: &[UserRun], asked: &[&UserRun]) {
        let asked: Vec<_> = asked
            .iter()
            .map(|r| (&r.session, r.statements.as_slice()))
            .collect();
        safety::approve_next_run(
            &state.ctx,
            safety::approval_key(&asked, ExecuteScope::Script),
        );
        let id = crate::documents::DocumentId::default();
        assert_eq!(auto.review(state, runs, id, false), Verdict::Run);
    }

    #[test]
    fn a_slow_tile_keeps_the_others_approved_and_a_new_one_asks_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = crate::documents::test_support::state(dir.path());
        state.settings.ext.environments.development.confirm =
            gogosql_abstractions::ConfirmStatements::All;
        let id = crate::documents::DocumentId::default();
        let (a, b, c) = (session("a"), session("b"), session("c"));
        let run = |s: &Arc<Session>| UserRun::new(s.clone(), "SELECT 1");
        let (ra, rb, rc) = (run(&a), run(&b), run(&c));
        let mut auto = AutoRefresh::default();

        let both = [run(&a), run(&b)];
        assert_eq!(auto.review(&mut state, &both, id, true), Verdict::Asked);
        assert_eq!(auto.hold(), Some(Hold::Confirming));
        accept(&mut state, &mut auto, &both, &[&ra, &rb]);
        assert!(auto.is_running());

        // Tile `a` is still running at the tick: `b` alone passes without asking.
        assert_eq!(auto.review(&mut state, &[run(&b)], id, true), Verdict::Run);
        assert_eq!(auto.review(&mut state, &both, id, true), Verdict::Run);

        // A new tile asks, about itself only: accepting it lets the three through.
        let three = [run(&a), run(&b), run(&c)];
        assert_eq!(auto.review(&mut state, &three, id, true), Verdict::Asked);
        accept(&mut state, &mut auto, &three, &[&rc]);
        assert_eq!(auto.review(&mut state, &three, id, true), Verdict::Run);

        // Paused and resumed, the timer asks again.
        auto.toggle();
        auto.toggle();
        assert_eq!(auto.review(&mut state, &both, id, true), Verdict::Asked);
    }
}
