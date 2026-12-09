//! Saved export definitions, scheduled tasks with their last runs, and deployment carts: kept as
//! readable JSON files in the user data folder (carts wherever the user saves them).

use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Duration, Local, TimeZone, Utc};
use gogosql_abstractions::{ExportHistoryEntry, GgsResult};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::json::{JsonFile, write_atomic};

/// A list of records kept in one JSON file; a file that could not be read is never saved over
/// (see [`JsonFile`]). That rule is remembered by the instance, so each file has one instance
/// for the process, opened by [`crate::Persistence`] and shared.
pub struct JsonListStore<T> {
    file: JsonFile,
    /// Serializes read-modify-write changes ([`Self::update`]).
    gate: parking_lot::Mutex<()>,
    _t: std::marker::PhantomData<fn() -> T>,
}

impl<T: Serialize + DeserializeOwned + Clone> JsonListStore<T> {
    pub(crate) fn at(path: PathBuf) -> Self {
        Self {
            file: JsonFile::new(path),
            gate: parking_lot::Mutex::new(()),
            _t: std::marker::PhantomData,
        }
    }

    pub fn load(&self) -> Vec<T> {
        self.file.load()
    }

    pub fn save(&self, list: &[T]) -> GgsResult<()> {
        let _gate = self.gate.lock();
        self.file.save(list)
    }

    /// Reads the list, edits it and writes it back as one step: two changes at once never
    /// start from the same list and drop each other's work.
    pub fn update(&self, edit: impl FnOnce(&mut Vec<T>)) -> GgsResult<()> {
        let _gate = self.gate.lock();
        let mut list = self.file.try_load::<Vec<T>>()?.unwrap_or_default();
        edit(&mut list);
        self.file.save(&list)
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

impl SavedExportStore {
    /// The store's file; opened once, by [`crate::Persistence`].
    pub(crate) fn new(paths: &gogosql_core::AppPaths) -> Self {
        JsonListStore::at(paths.user_data_dir().join("saved-exports.json"))
    }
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
    /// The work session that owns the task's connection; `None` in tasks saved before each
    /// session had its own connections (found once across the sessions' files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<uuid::Uuid>,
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
            session: None,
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
            .and_then(|due| next_after(self.recurrence, self.start, due, now));
    }
}

/// The first occurrence after `now` (and after `due`, when it was last due) of a schedule that
/// started at `start`.
///
/// Daily and weekly occurrences are counted from `start` in local wall-clock time, so a task at
/// 09:00 stays at 09:00 when the clocks change; hourly ones step in UTC. Monthly occurrences
/// are counted from `start`, in local time too: the n-th is n months after it on
/// the same day of the month, clamped to the month's length, so a task on the 31st runs on the
/// 28th in February and on the 31st again in March. A local time that does not exist (the
/// hour skipped when clocks go forward) moves to the same time one hour later, so a schedule
/// never stops.
pub fn next_after(
    recurrence: Recurrence,
    start: DateTime<Utc>,
    due: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let after = due.max(now);
    match recurrence {
        Recurrence::Once => None,
        Recurrence::Hourly => {
            // Straight to the first hour past `after`: no loop through every missed hour.
            let step = Duration::hours(1);
            let missed = (after - due).num_seconds() / step.num_seconds() + 1;
            Some(due + step * i32::try_from(missed).ok()?)
        }
        Recurrence::Daily => next_by_days(start, after, 1),
        Recurrence::Weekly => next_by_days(start, after, 7),
        Recurrence::Monthly => next_month(start, due, after),
    }
}

/// The first occurrence past `after` of a schedule every `days` days from `start`, at `start`'s
/// local wall-clock time.
fn next_by_days(start: DateTime<Utc>, after: DateTime<Utc>, days: i64) -> Option<DateTime<Utc>> {
    let local = start.with_timezone(&Local).naive_local();
    // Straight to the occurrence just before `after` (a day either way for the clock change).
    let first = ((after - start).num_days() / days - 1).max(0);
    (first..first + 4)
        .filter_map(|n| local_to_utc(local.checked_add_signed(Duration::days(n * days))?))
        .find(|next| *next > after)
}

fn next_month(
    start: DateTime<Utc>,
    due: DateTime<Utc>,
    after: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let start = start.with_timezone(&Local);
    let due_local = due.with_timezone(&Local);
    let months_of = |d: &DateTime<Local>| i64::from(d.year()) * 12 + i64::from(d.month0());
    // The occurrence `due` was, give or take one month, then onwards.
    let first = (months_of(&due_local) - months_of(&start) - 1).max(0);
    (first..first + 10_000)
        .filter_map(|n| month_occurrence(&start, n))
        .find(|next| *next > after)
}

/// The n-th monthly occurrence after `start` (0 is `start`'s own month).
fn month_occurrence(start: &DateTime<Local>, n: i64) -> Option<DateTime<Utc>> {
    let total = i64::from(start.year()) * 12 + i64::from(start.month0()) + n;
    let year = i32::try_from(total.div_euclid(12)).ok()?;
    let month = u32::try_from(total.rem_euclid(12)).ok()? + 1;
    let first = chrono::NaiveDate::from_ymd_opt(year, month, 1)?;
    let last_day = first
        .checked_add_months(chrono::Months::new(1))?
        .pred_opt()?
        .day();
    let date = chrono::NaiveDate::from_ymd_opt(year, month, start.day().min(last_day))?;
    local_to_utc(date.and_time(start.time()))
}

/// A local wall-clock time as UTC: the earlier of two (clocks going back), or one hour later
/// when it does not exist (clocks going forward).
fn local_to_utc(naive: chrono::NaiveDateTime) -> Option<DateTime<Utc>> {
    Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            Local
                .from_local_datetime(&(naive + Duration::hours(1)))
                .earliest()
        })
        .map(|d| d.with_timezone(&Utc))
}

pub type ScheduledTaskStore = JsonListStore<ScheduledTask>;

impl ScheduledTaskStore {
    /// The store's file; opened once, by [`crate::Persistence`].
    pub(crate) fn new(paths: &gogosql_core::AppPaths) -> Self {
        JsonListStore::at(paths.user_data_dir().join("scheduled-tasks.json"))
    }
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
        let bytes = std::fs::read(path).map_err(|e| crate::errors::file_failed(path, e))?;
        serde_json::from_slice(&bytes).map_err(|e| crate::errors::file_failed(path, e))
    }

    pub fn save_to(&self, path: &Path) -> GgsResult<()> {
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|e| crate::errors::file_failed(path, e))?;
        write_atomic(path, &bytes).map_err(|e| crate::errors::file_failed(path, e))
    }

    /// The cart kept between launches.
    pub fn default_path(paths: &gogosql_core::AppPaths) -> PathBuf {
        paths.user_data_dir().join("deployment-cart.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::GgsError;

    fn local(y: i32, m: u32, d: u32, h: u32) -> DateTime<Utc> {
        Local
            .with_ymd_and_hms(y, m, d, h, 0, 0)
            .earliest()
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn daily_and_weekly_tasks_keep_their_local_time_across_a_year() {
        use chrono::Timelike;
        let start = local(2027, 1, 4, 9);
        for (recurrence, step) in [(Recurrence::Daily, 1), (Recurrence::Weekly, 7)] {
            let mut due = start;
            for n in 1..=(365 / step) {
                due = next_after(recurrence, start, due, due).unwrap();
                let at = due.with_timezone(&Local);
                assert_eq!((at.hour(), at.minute()), (9, 0), "{recurrence:?} #{n}");
                assert_eq!(
                    at.date_naive(),
                    start.with_timezone(&Local).date_naive() + Duration::days(n * step)
                );
            }
        }
        // A run missed for ten days runs once, at the next occurrence.
        let next = next_after(Recurrence::Daily, start, start, start + Duration::days(10)).unwrap();
        assert_eq!(
            next.with_timezone(&Local).date_naive(),
            start.with_timezone(&Local).date_naive() + Duration::days(11)
        );
    }

    #[test]
    fn a_monthly_task_on_the_31st_keeps_its_day() {
        let start = local(2027, 1, 31, 10);
        let mut due = start;
        let mut days = Vec::new();
        for _ in 0..4 {
            due = next_after(Recurrence::Monthly, start, due, due).unwrap();
            days.push(due.with_timezone(&Local).day());
        }
        assert_eq!(days, [28, 31, 30, 31]);
    }

    #[test]
    fn missed_runs_jump_past_now_once() {
        let start = local(2027, 3, 1, 9);
        let now = start + Duration::hours(50) + Duration::minutes(5);
        let next = next_after(Recurrence::Hourly, start, start, now).unwrap();
        assert_eq!(next, start + Duration::hours(51));
        let monthly = next_after(Recurrence::Monthly, start, start, local(2027, 7, 15, 0));
        assert_eq!(
            monthly.map(|d| (
                d.with_timezone(&Local).month(),
                d.with_timezone(&Local).day()
            )),
            Some((8, 1))
        );
        assert_eq!(next_after(Recurrence::Once, start, start, now), None);
    }

    #[test]
    fn a_time_skipped_by_the_clock_moves_on_rather_than_stopping() {
        // Whatever the zone, a missing local time resolves; an existing one is kept.
        let naive = chrono::NaiveDate::from_ymd_opt(2027, 3, 28)
            .unwrap()
            .and_hms_opt(2, 30, 0)
            .unwrap();
        assert!(local_to_utc(naive).is_some());
    }

    #[test]
    fn a_list_that_could_not_be_read_is_not_saved_over() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the file should be: reading it fails with something other than
        // "not found", as a locked file does.
        let path = dir.path().join("tasks.json");
        std::fs::create_dir(&path).unwrap();
        let store: JsonListStore<String> = JsonListStore::at(path.clone());
        assert!(store.load().is_empty());
        let refused = store.save(&["new".to_string()]).unwrap_err();
        match refused {
            GgsError::Detailed(d) => assert_eq!(d.code.as_deref(), Some("GGS-STORE-0002")),
            other => panic!("{other:?}"),
        }
        // A second value over the same file refuses too.
        let again: JsonListStore<String> = JsonListStore::at(path.clone());
        assert!(again.save(&[]).is_err());
        // Once it reads, saving works again.
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"[\"old\"]").unwrap();
        assert_eq!(again.load(), vec!["old".to_string()]);
        again.save(&["old".to_string(), "new".to_string()]).unwrap();
    }

    /// Audit cycle 10: the shared store remembers that its file could not be read, so a save
    /// later (from any caller holding the same instance) does not write over the tasks.
    #[cfg(unix)]
    #[test]
    fn the_shared_task_store_refuses_to_save_over_an_unreadable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path().to_path_buf());
        let persistence = crate::Persistence::with_secret_store(
            &paths,
            std::sync::Arc::new(|_: &gogosql_abstractions::ProviderId| Vec::new()),
            std::sync::Arc::new(crate::MemorySecretStore::new("Secrets_Test")),
        );
        let path = dir.path().join("scheduled-tasks.json");
        std::fs::write(&path, b"[]").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&path).is_ok() {
            // Running as root: permissions do not stop the read.
            return;
        }
        let shared = persistence.scheduled_tasks.clone();
        assert!(persistence.scheduled_tasks.load().is_empty());
        let refused = shared.save(&[]).unwrap_err();
        match refused {
            GgsError::Detailed(d) => assert_eq!(d.code.as_deref(), Some("GGS-STORE-0002")),
            other => panic!("{other:?}"),
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
}
