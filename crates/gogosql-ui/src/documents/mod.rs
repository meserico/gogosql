//! Documents: what the centre of the workspace shows (the welcome page, SQL editors, data
//! editors, the designers and object editors, diagrams, monitors, dashboards and reports).
//!
//! **State** pattern (GoF): every document is an object implementing [`Document`]; the shell
//! never asks what concrete kind a tab is, it asks the document for its title, whether it holds
//! unsaved work, and lets it draw itself. A new kind of document (table designer, ER diagram…)
//! is one more implementation, with no change to the dock or the close/quit logic.

pub mod activity_monitor;
pub mod canvas;
pub mod dashboard;
pub mod data_editor;
pub mod er_diagram;
pub mod er_print;
pub mod monitor;
pub mod object_editor;
pub mod pdf_font;
pub mod plugin_panel;
pub mod query_builder;
pub mod query_store;
pub mod reports;
pub mod routine_debugger;
pub mod snapshot;
pub mod source_editing;
pub mod sql_editor;
pub mod table_designer;
pub mod trigger_editor;
pub mod welcome;

use crate::state::AppState;
use gogosql_data::Session;
use std::sync::Arc;

/// A process-unique document id, the dock's stable key for a tab.
pub type DocumentId = u64;

/// What the status bar shows about the document in front.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocumentStatus {
    /// One-based line and column of the caret, for text documents.
    pub caret: Option<(usize, usize)>,
    /// Rows and elapsed time of the last run.
    pub last_run: Option<(usize, std::time::Duration)>,
    /// A transaction is open in manual-commit mode.
    pub pending_transaction: bool,
}

/// One document of the workspace.
pub trait Document {
    fn id(&self) -> DocumentId;

    /// The caption of the tab, already localized. A document with unsaved work is marked by
    /// the shell, not by the title.
    fn title(&self) -> String;

    /// Feeds what the title is made of to `h`, so the tab strip rebuilds a caption only when
    /// it changes (the language is accounted for by the caller). The default hashes the title
    /// itself; documents whose title comes from fields they hold hash those, without
    /// formatting the title every frame.
    fn hash_title(&self, h: &mut dyn std::hash::Hasher) {
        h.write(self.title().as_bytes());
    }

    /// The glyph shown in front of the title.
    fn icon(&self) -> &'static str;

    /// Whether closing the document would lose work. The shell's close path
    /// ([`crate::app::closing`]) asks about it before any tab goes away.
    fn has_unsaved_work(&self) -> bool {
        false
    }

    /// Starts keeping the unsaved work, for "Save" in the close question: in the background
    /// where it writes a file or the database, possibly behind the document's own confirmation.
    /// Returns `false` when nothing could start (the document shows why). SQL editors are saved
    /// by the shell, which owns their file dialogs.
    fn save_work(&mut self, _state: &mut AppState) -> bool {
        false
    }

    /// A save started by [`Self::save_work`] is still running or waits for the user's answer;
    /// the tab closes once it ends with the work saved, and stays open when it does not.
    fn is_saving(&self) -> bool {
        false
    }

    /// Takes in the outcome of a running save; called by the close path every frame, since a
    /// tab in the background draws nothing (and so polls nothing) itself.
    fn poll_save(&mut self, _state: &mut AppState) {}

    /// The localization key of the button that keeps the work in the close question.
    fn save_label(&self) -> &'static str {
        "Common_Save"
    }

    /// The session the document works against, for the status bar and the database menu.
    fn session(&self) -> Option<Arc<Session>> {
        None
    }

    /// Draws the document.
    fn ui(&mut self, ui: &mut egui::Ui, state: &mut AppState);

    /// Called once the tab is really going away: running work is cancelled here.
    fn on_close(&mut self, _state: &mut AppState) {}

    /// The status-bar facts about this document.
    fn status(&self) -> DocumentStatus {
        DocumentStatus::default()
    }

    /// The SQL editor behind this document, when it is one; the shell's Query and Edit menus
    /// act on it.
    fn as_sql_editor(&mut self) -> Option<&mut sql_editor::SqlEditorDocument> {
        None
    }

    /// A run shortcut or the Execute menu (`AppCommand::Execute`) reached a document that is not
    /// a SQL editor: a document that runs something (a monitor) runs it and returns `true`.
    /// **Command** pattern: the shell's execute gestures stay in `gestures.rs`, whatever runs.
    fn execute(&mut self, _state: &mut AppState) -> bool {
        false
    }

    /// The routine debugger behind this document, when it is one; the debugger's commands
    /// ([`crate::commands::AppCommand::Debugger`]) act on it.
    fn as_debugger(&mut self) -> Option<&mut routine_debugger::RoutineDebuggerDocument> {
        None
    }

    /// Whether this is the welcome page (reset-layout reopens it only when nothing else is open).
    fn is_welcome(&self) -> bool {
        false
    }

    /// Called when the language changes, for documents that cache translated text.
    fn relocalize(&mut self) {}

    /// Lets a document know a session went away so it can drop it.
    fn on_session_closed(&mut self, _session_id: uuid::Uuid) {}

    /// Something the document asked for through the shell came back, for example a confirmation
    /// the user accepted ([`crate::commands::AppCommand::DocumentAction`]). **Command** pattern:
    /// the action is a name the document itself chose, so the shell needs no knowledge of it.
    fn on_action(&mut self, _action: &str, _state: &mut AppState) {}

    /// What the document needs to be opened again (work sessions, reopen closed tab); `None` for
    /// a document that is not worth restoring.
    fn snapshot(&self) -> Option<snapshot::DocumentSnapshot> {
        None
    }

    /// Whether the document's unsaved work comes back from its snapshot (a script's text, a
    /// data editor's pending edits): quitting keeps it in the work session instead of asking.
    fn restores_unsaved_work(&self) -> bool {
        false
    }

    /// Grid edits that were never applied to the database and do not come back from the
    /// snapshot (a result grid edited in place). They are not a transaction: quitting offers to
    /// review or discard them, never to commit them.
    fn has_unapplied_grid_edits(&self) -> bool {
        false
    }

    /// Forgets those unapplied grid edits (the user chose to discard them when quitting).
    fn discard_grid_edits(&mut self) {}

    /// The file a script document is bound to, if any (cheap: no snapshot).
    fn file_path(&self) -> Option<&std::path::Path> {
        None
    }

    /// A script document's current text, borrowed (no snapshot copy).
    fn script_text(&self) -> Option<&str> {
        None
    }
}

/// The saved-connection id behind a session (sessions opened from the form share it once saved).
pub fn connection_id(session: &Session) -> uuid::Uuid {
    session.descriptor().id
}

/// The database a document on `session` is positioned on, when the explorer added it beside the
/// connection's own (kept in the document's snapshot).
pub fn database_of(session: &Session) -> Option<String> {
    session.scope_database().map(str::to_string)
}

/// Hands out document ids.
#[derive(Debug, Default)]
pub struct DocumentIds {
    next: DocumentId,
}

impl DocumentIds {
    pub fn next_id(&mut self) -> DocumentId {
        self.next += 1;
        self.next
    }
}

/// `prefix` followed by the first ordinal from `start` that no name in `taken` holds (compared
/// without case): the one rule every generated constraint, index or column name follows.
pub fn unique_name<S: AsRef<str>>(taken: &[S], prefix: &str, start: usize) -> String {
    let mut ordinal = start;
    loop {
        let candidate = format!("{prefix}{ordinal}");
        if !taken
            .iter()
            .any(|e| e.as_ref().eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
        ordinal += 1;
    }
}

/// Test helpers shared by the document tests: a throwaway state, and work that runs until it
/// is cancelled and says so.
#[cfg(test)]
pub(crate) mod test_support {
    use crate::state::AppState;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    pub fn state(dir: &std::path::Path) -> AppState {
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir);
        let stores = crate::stores::Stores::open(&paths, gogosql_providers::registry());
        AppState::new(egui::Context::default(), paths, stores)
    }

    /// Work that waits for its cancellation, and the flag it raises when cancelled.
    #[allow(clippy::type_complexity)]
    pub fn until_cancelled<T: Send + 'static>() -> (
        Arc<AtomicBool>,
        impl FnOnce(
            &dyn gogosql_abstractions::TaskContext,
            &gogosql_abstractions::CancellationToken,
        ) -> gogosql_abstractions::GgsResult<T>
        + Send
        + 'static,
    ) {
        let flag = Arc::new(AtomicBool::new(false));
        let raised = flag.clone();
        (
            flag,
            move |_: &dyn gogosql_abstractions::TaskContext,
                  cancel: &gogosql_abstractions::CancellationToken| {
                let start = Instant::now();
                while !cancel.is_cancelled() && start.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                raised.store(cancel.is_cancelled(), Ordering::Release);
                Err(gogosql_abstractions::GgsError::Cancelled)
            },
        )
    }

    /// Waits up to two seconds for `flag`.
    pub fn raised(flag: &AtomicBool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if flag.load(Ordering::Acquire) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unique_names_skip_the_taken_ones() {
        assert_eq!(
            super::unique_name(&["ck_t_1", "CK_T_2"], "ck_t_", 1),
            "ck_t_3"
        );
        assert_eq!(super::unique_name::<&str>(&[], "fk_", 2), "fk_2");
    }
}
