//! Saved export definitions, scheduled tasks with their last runs, and deployment carts: kept as
//! readable JSON files in the user data folder (carts wherever the user saves them).

use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Duration, Local, TimeZone, Utc};
use gogosql_abstractions::{ExportHistoryEntry, GgsError, GgsResult};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::json::{set_aside, write_atomic};

/// A list of records kept in one JSON file.
pub struct JsonListStore<T> {
    path: PathBuf,
    gate: Mutex<()>,
    _t: std::marker::PhantomData<fn() -> T>,
}

impl<T: Serialize + DeserializeOwned + Clone> JsonListStore<T> {
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            gate: Mutex::new(()),
            _t: std::marker::PhantomData,
        }
    }

    pub fn load(&self) -> Vec<T> {
        let _gate = self.gate.lock();
        let Ok(bytes) = std::fs::read(&self.path) else {
            return Vec::new();
        };
        match serde_json::from_slice(&bytes) {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(target: "gogosql_persistence", "{} is unreadable: {error}", self.path.display());
                set_aside(&self.path);
                Vec::new()
            }
        }
    }

    pub fn save(&self, list: &[T]) -> GgsResult<()> {
        let _gate = self.gate.lock();
        let bytes = serde_json::to_vec_pretty(list).map_err(|e| GgsError::other(e.to_string()))?;
        write_atomic(&self.path, &bytes)
            .map_err(|e| GgsError::other(format!("{}: {e}", self.path.display())))
    }
}

// ---- saved exports -----------------------------------------------------------------------------

/// An export saved under a name, to be run again by hand or by a scheduled task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedExport {
    pub id: uuid::Uuid,
    pub name: String,
    pub entry: ExportHistoryEntry,
}

pub type SavedExportStore = JsonListStore<SavedExport>;

pub fn saved_exports(paths: &gogosql_core::AppPaths) -> SavedExportStore {
    JsonListStore::at(paths.user_data_dir().join("saved-exports.json"))
}

// ---- scheduled tasks ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Recurrence {
    #[default]
    Once,
    Hourly,
    Daily,
    Weekly,
    Monthly,
}

impl Recurrence {
    pub const ALL: [Self; 5] = [
        Self::Once,
        Self::Hourly,
        Self::Daily,
        Self::Weekly,
        Self::Monthly,
    ];
    pub fn key(self) -> String {
        format!("Enum_Recurrence_{self:?}")
    }
}

/// What a scheduled task does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TaskAction {
    /// The engine's native backup of `database` into `folder`.
    Backup {
        connection_id: uuid::Uuid,
        database: String,
        folder: String,
        compressed: bool,
        schema_only: bool,
    },
    /// A saved export, run again.
    Export { saved_export_id: uuid::Uuid },
    /// A SQL script (typed, or read from `path` when it is set).
    SqlScript {
        connection_id: uuid::Uuid,
        sql: String,
        path: Option<String>,
    },
}

/// One run of a task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRun {
    pub started: DateTime<Utc>,
    pub finished: Option<DateTime<Utc>>,
    pub succeeded: bool,
    /// The run was due while the application was closed and ran at the next launch.
    pub was_missed: bool,
    pub log: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledTask {
    pub id: uuid::Uuid,
    pub name: String,
    pub enabled: bool,
    pub action: TaskAction,
    pub recurrence: Recurrence,
    /// The first time it is due.
    pub start: DateTime<Utc>,
    pub next_run: Option<DateTime<Utc>>,
    /// Newest first, at most [`ScheduledTask::KEPT_RUNS`].
    pub runs: Vec<TaskRun>,
}

impl ScheduledTask {
    pub const KEPT_RUNS: usize = 20;

    pub fn new(
        name: String,
        action: TaskAction,
        recurrence: Recurrence,
        start: DateTime<Utc>,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            name,
            enabled: true,
            action,
            recurrence,
            start,
            next_run: Some(start),
            runs: Vec::new(),
        }
    }

    pub fn is_due(&self, now: DateTime<Utc>) -> bool {
        self.enabled && self.next_run.is_some_and(|n| n <= now)
    }

    /// Records a run and moves the next one past `now` (a run missed several times runs once).
    pub fn record(&mut self, run: TaskRun, now: DateTime<Utc>) {
        self.runs.insert(0, run);
        self.runs.truncate(Self::KEPT_RUNS);
        self.next_run = self
            .next_run
            .and_then(|due| next_after(self.recurrence, due, now));
    }
}

/// The first occurrence after `now` of a schedule last due at `due`.
pub fn next_after(
    recurrence: Recurrence,
    due: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let step = |at: DateTime<Utc>| -> Option<DateTime<Utc>> {
        match recurrence {
            Recurrence::Once => None,
            Recurrence::Hourly => Some(at + Duration::hours(1)),
            Recurrence::Daily => Some(at + Duration::days(1)),
            Recurrence::Weekly => Some(at + Duration::weeks(1)),
            Recurrence::Monthly => {
                // Same day of the month in local time, clamped to the month's length.
                let local = at.with_timezone(&Local);
                let (y, m) = if local.month() == 12 {
                    (local.year() + 1, 1)
                } else {
                    (local.year(), local.month() + 1)
                };
                let mut day = local.day();
                loop {
                    if let Some(date) = chrono::NaiveDate::from_ymd_opt(y, m, day) {
                        let naive = date.and_time(local.time());
                        return Local
                            .from_local_datetime(&naive)
                            .earliest()
                            .map(|d| d.with_timezone(&Utc));
                    }
                    day -= 1;
                }
            }
        }
    };
    let mut next = step(due)?;
    // Hourly tasks after a long pause: jump rather than loop through every missed hour.
    let mut guard = 0;
    while next <= now && guard < 100_000 {
        next = step(next)?;
        guard += 1;
    }
    Some(next)
}

pub type ScheduledTaskStore = JsonListStore<ScheduledTask>;

pub fn scheduled_tasks(paths: &gogosql_core::AppPaths) -> ScheduledTaskStore {
    JsonListStore::at(paths.user_data_dir().join("scheduled-tasks.json"))
}

// ---- deployment cart ---------------------------------------------------------------------------

/// One object put in the cart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CartItem {
    pub connection_id: uuid::Uuid,
    pub connection_name: String,
    pub node: gogosql_abstractions::MetadataNode,
    pub include_ddl: bool,
    pub include_data: bool,
    /// Limits the rows scripted or copied (`WHERE` without the keyword).
    pub filter: String,
}

/// The deployment cart: objects from several connections and what to do around them.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Cart {
    pub items: Vec<CartItem>,
    pub pre_script: String,
    pub post_script: String,
}

impl Cart {
    pub fn load_from(path: &Path) -> GgsResult<Self> {
        let bytes =
            std::fs::read(path).map_err(|e| GgsError::other(format!("{}: {e}", path.display())))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| GgsError::other(format!("{}: {e}", path.display())))
    }

    pub fn save_to(&self, path: &Path) -> GgsResult<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| GgsError::other(e.to_string()))?;
        write_atomic(path, &bytes).map_err(|e| GgsError::other(format!("{}: {e}", path.display())))
    }

    /// The cart kept between launches.
    pub fn default_path(paths: &gogosql_core::AppPaths) -> PathBuf {
        paths.user_data_dir().join("deployment-cart.json")
    }
}
