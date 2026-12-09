//! Changes to the saved connections, always off the interface thread.
//!
//! Saving or forgetting a connection touches the system secret store (on Linux a D-Bus call
//! that may wait on an unlock prompt) and rewrites the connections file; reloading reads and
//! parses it. None of that may freeze the window, so every change goes through here: queued as
//! a **Command** (GoF), run in order by one background task at a time, and the list the
//! interface shows is swapped when the task lands.

use crate::state::AppState;
use crate::stores::ConnectionSaver;
use crate::tasks::{Pending, take_finished};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ConnectionDescriptor, GgsError,
};

/// One change to the saved connections.
pub enum Change {
    /// Saves (or replaces) a connection.
    Save(Box<ConnectionDescriptor>),
    /// Forgets a connection and its kept password.
    Delete(uuid::Uuid),
    /// Only reads the list again (changed by someone else, or by an import).
    Reload,
}

impl Change {
    fn apply(self, saver: &ConnectionSaver) -> Option<(GgsError, &'static str)> {
        match self {
            Self::Save(descriptor) => saver
                .save(&descriptor)
                .err()
                .map(|e| (e, "Connection_SaveFailed")),
            Self::Delete(id) => saver
                .delete(id)
                .err()
                .map(|e| (e, "Connection_ForgetFailed")),
            Self::Reload => None,
        }
    }
}

/// What a run of changes produced: the failures, then the list read afterwards.
struct Landed {
    /// The connections file the batch ran on: a list read for a session no longer in front
    /// is not shown.
    file: std::path::PathBuf,
    failures: Vec<(GgsError, &'static str)>,
    saved: Result<Vec<ConnectionDescriptor>, GgsError>,
}

/// The changes waiting, and the one batch running.
#[derive(Default)]
pub struct SavedConnections {
    queued: Vec<Change>,
    running: Option<Pending<Landed>>,
}

impl SavedConnections {
    /// Queues a change; it starts at once unless a batch is running, then right after it.
    pub fn push(&mut self, state: &AppState, change: Change) {
        self.queued.push(change);
        self.start(state);
    }

    fn start(&mut self, state: &AppState) {
        if self.running.is_some() || self.queued.is_empty() {
            return;
        }
        let changes = std::mem::take(&mut self.queued);
        let saver = state.stores.connection_saver();
        let task = BackgroundTaskDescriptor::new("Connection_SavingList")
            .category(BackgroundTaskCategory::General)
            .not_cancellable();
        self.running = Some(state.spawn(task, move |_, _| {
            let failures = changes
                .into_iter()
                .filter_map(|change| change.apply(&saver))
                .collect();
            Ok(Landed {
                file: saver.file().to_path_buf(),
                failures,
                saved: saver.load(),
            })
        }));
    }

    /// Once per frame: takes in the list when a batch landed, and starts the next one.
    pub fn poll(&mut self, state: &mut AppState) {
        // A failed task was already reported by the task service.
        if let Some(Ok(landed)) = take_finished(&mut self.running) {
            for (error, key) in &landed.failures {
                state.report(error, key);
            }
            match landed.saved {
                Ok(saved) if landed.file == state.stores.connections_file() => {
                    state.set_saved_connections(saved)
                }
                Ok(_) => {}
                Err(error) => {
                    state.report(&error, "Connection_SavedLoadFailed");
                }
            }
        }
        self.start(state);
    }
}
