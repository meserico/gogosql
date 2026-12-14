//! Scheduled tasks inside GoGoSql: a backup, a saved export or a SQL
//! script run once, hourly, daily, weekly or monthly while the application is open. A run that
//! fell due while the application was closed runs at the next launch, marked as missed. Each run
//! keeps its log; a failure raises a notification. The tasks and their runs are persisted with
//! `gogosql_persistence::scheduler`.
//!
//! The scheduler is ticked once a frame by the shell ([`tick`]); a run happens on the background
//! task service, on a private connection opened from the saved connection, so it never borrows
//! a session the user is working in.

use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton, IconButton};
use chrono::{DateTime, Local, TimeZone, Utc};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, CancellationToken, ConnectionDescriptor,
    GgsError, GgsResult, Notification, NotificationSeverity,
};
use gogosql_data::Session;
use gogosql_persistence::scheduler::{Recurrence, SavedExport, ScheduledTask, TaskAction, TaskRun};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

struct Running {
    task: uuid::Uuid,
    started: DateTime<Utc>,
    missed: bool,
    pending: Pending<String>,
}

/// A due task whose connection is being read from the file of the session that owns it.
struct Resolving {
    task: ScheduledTask,
    started: DateTime<Utc>,
    missed: bool,
    pending: Pending<ConnectionDescriptor>,
}

/// Each saved connection's owning work session and name, over every session's file.
type OwnerIndex = HashMap<uuid::Uuid, (uuid::Uuid, String)>;

/// What the index was read for: the sessions' files and the saved connections' revisions.
type IndexKey = (u64, u64);

/// A change asked of the tasks before they were read: applied once they arrive.
enum Op {
    Upsert(Box<ScheduledTask>),
    Remove(uuid::Uuid),
    RunNow(uuid::Uuid),
}

/// The tasks and the saved exports, read together off the UI thread.
type Loaded = (Vec<ScheduledTask>, Vec<SavedExport>);

#[derive(Default)]
struct Scheduler {
    loaded: bool,
    /// The first read of the tasks and saved exports, on the task service.
    loading: Option<Pending<Loaded>>,
    /// Changes made before the first read finished.
    queued: Vec<Op>,
    tasks: Vec<ScheduledTask>,
    /// The saved exports, read with the tasks and kept current by every change made here.
    saved: Vec<SavedExport>,
    running: Vec<Running>,
    /// Due tasks waiting for their connection to be read.
    resolving: Vec<Resolving>,
    /// The cached index of which session owns each connection, and the key it was read for.
    index: Option<(IndexKey, Arc<OwnerIndex>)>,
    /// The index being read again (in the background) after a change.
    indexing: Option<(IndexKey, Pending<OwnerIndex>)>,
    last_check: Option<Instant>,
    launched_at: Option<DateTime<Utc>>,
    /// Counts the changes to `tasks`, `saved` and `running`: the Task center's rows are built
    /// again only when it moves (**Observer** (GoF) by version counter).
    version: u64,
    /// The Task center's rows and the version, privacy mode and connections revision they were
    /// built for.
    view: Option<(ViewKey, Arc<Vec<TaskRow>>)>,
}

/// What the Task center's rows were built for: the scheduler's version, privacy mode and the
/// saved connections' revision (a rename changes the names the rows show).
type ViewKey = (u64, bool, u64);

/// One task as the Task center draws it, its texts written once per change.
struct TaskRow {
    id: uuid::Uuid,
    header: String,
    description: String,
    schedule: String,
    running: bool,
    runs: Vec<(bool, String, String)>,
}

static SCHEDULER: LazyLock<Mutex<Scheduler>> = LazyLock::new(Default::default);

/// Writes the tasks on the ordered background writer: a snapshot is taken here, the file is
/// written off the UI thread, after every write queued before it.
fn save(state: &AppState, s: &mut Scheduler) {
    s.version += 1;
    let store = state.stores.scheduled_tasks();
    let tasks = s.tasks.clone();
    state
        .stores
        .write_file("scheduled tasks", move || store.save(&tasks));
}

/// The tasks as they are now (empty until they have been read).
pub fn tasks(state: &AppState) -> Vec<ScheduledTask> {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    s.tasks.clone()
}

/// Whether the tasks and saved exports have been read.
pub fn is_loaded() -> bool {
    SCHEDULER.lock().loaded
}

/// The saved exports, for the task editor.
pub fn saved(state: &AppState) -> Vec<SavedExport> {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    s.saved.clone()
}

/// Adds an export to the saved ones ("Save as repeatable task"). The list in memory changes at
/// once; the file is changed on the ordered background writer with a read-modify-write, so it
/// never overwrites another change to the list.
pub fn add_saved_export(state: &AppState, export: SavedExport) {
    {
        let mut s = SCHEDULER.lock();
        ensure_loaded(&mut s, state);
        put_saved_export(&mut s.saved, export.clone());
        s.version += 1;
    }
    let store = state.stores.saved_exports();
    let notifications = state.notifications.clone();
    state.stores.write_file("saved exports", move || {
        store.update(|list| put_saved_export(list, export))?;
        notifications.notify(crate::state::simple_notification(
            NotificationSeverity::Success,
            "Export_TaskSaved",
            None,
            &[],
        ));
        Ok(())
    });
}

/// Puts `export` in `list`: one saved again under the same id replaces the old entry, never
/// listed twice. The one rule for the list in memory and in its file.
fn put_saved_export(list: &mut Vec<SavedExport>, export: SavedExport) {
    list.retain(|e| e.id != export.id);
    list.push(export);
}

/// Deletes a saved export, in memory and (read-modify-write, ordered) in its file.
fn remove_saved_export(state: &AppState, id: uuid::Uuid) {
    {
        let mut s = SCHEDULER.lock();
        s.saved.retain(|e| e.id != id);
        s.version += 1;
    }
    let store = state.stores.saved_exports();
    state.stores.write_file("saved exports", move || {
        store.update(|list| list.retain(|e| e.id != id))
    });
}

/// The tasks that run the saved export `id`.
fn tasks_using_export(state: &AppState, id: uuid::Uuid) -> Vec<String> {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    s.tasks
        .iter()
        .filter(
            |t| matches!(t.action, TaskAction::Export { saved_export_id } if saved_export_id == id),
        )
        .map(|t| t.name.clone())
        .collect()
}

/// A scheduler failure with its code and localized message.
fn schedule_error(key: &str, code: &str) -> GgsError {
    GgsError::detailed(gogosql_abstractions::ErrorDetail::new(key).code(code))
}

/// Starts the first read of the tasks and saved exports on the task service, and takes it in
/// when it has finished; the changes asked meanwhile are applied then.
fn ensure_loaded(s: &mut Scheduler, state: &AppState) {
    if s.loaded {
        return;
    }
    if s.loading.is_none() {
        let tasks = state.stores.scheduled_tasks();
        let saved = state.stores.saved_exports();
        let descriptor = BackgroundTaskDescriptor::new("Schedule_Title")
            .category(BackgroundTaskCategory::General)
            .not_cancellable();
        s.loading = Some(state.spawn(descriptor, move |_, _| Ok((tasks.load(), saved.load()))));
        s.launched_at = Some(Utc::now());
    }
    let Some(done) = s.loading.as_ref().and_then(|p| p.poll()) else {
        return;
    };
    s.loading = None;
    s.loaded = true;
    s.version += 1;
    if let Ok((tasks, saved)) = done {
        s.tasks = tasks;
        s.saved = saved;
    }
    let queued = std::mem::take(&mut s.queued);
    if !queued.is_empty() {
        for op in queued {
            apply(s, op);
        }
        save(state, s);
    }
}

/// Applies one change to the tasks in memory.
fn apply(s: &mut Scheduler, op: Op) {
    match op {
        // A replaced task keeps its runs as they are now: a run that ended while the editor
        // was open is not lost.
        Op::Upsert(task) => {
            let mut task = *task;
            match s.tasks.iter_mut().find(|t| t.id == task.id) {
                Some(existing) => {
                    task.runs = std::mem::take(&mut existing.runs);
                    if task.session.is_none() {
                        task.session = existing.session;
                    }
                    *existing = task;
                }
                None => s.tasks.push(task),
            }
        }
        Op::Remove(id) => s.tasks.retain(|t| t.id != id),
        Op::RunNow(id) => {
            if let Some(task) = s.tasks.iter_mut().find(|t| t.id == id) {
                task.enabled = true;
                // A one-off task that already ran is due again; a recurring one keeps its
                // schedule.
                let keep = task.next_run;
                task.next_run = Some(Utc::now());
                if task.recurrence != Recurrence::Once {
                    task.start = keep.unwrap_or(task.start);
                }
            }
            s.last_check = None;
        }
    }
}

/// Applies a change now, or once the tasks have been read.
fn change(state: &AppState, mut op: Op) {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    // A task edited in the window names a connection of the session in front.
    if let Op::Upsert(task) = &mut op
        && task.session.is_none()
        && connection_of(&task.action, &s.saved)
            .is_some_and(|id| state.saved_connections.iter().any(|d| d.id == id))
    {
        task.session = Some(state.work_session);
    }
    if s.loaded {
        apply(&mut s, op);
        save(state, &mut s);
    } else {
        s.queued.push(op);
    }
}

/// Adds or replaces a task.
pub fn upsert(state: &AppState, task: ScheduledTask) {
    change(state, Op::Upsert(Box::new(task)));
}

pub fn remove(state: &AppState, id: uuid::Uuid) {
    change(state, Op::Remove(id));
}

/// Makes a task due now.
pub fn run_now(state: &AppState, id: uuid::Uuid) {
    change(state, Op::RunNow(id));
}

pub fn is_running(id: uuid::Uuid) -> bool {
    let s = SCHEDULER.lock();
    s.running.iter().any(|r| r.task == id) || s.resolving.iter().any(|r| r.task.id == id)
}

/// Called once a frame: starts what is due and records what finished.
pub fn tick(state: &mut AppState) {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    if !s.loaded {
        state.ctx.request_repaint_after(Duration::from_millis(100));
        return;
    }

    // Finished runs.
    refresh_index(state, &mut s);
    let mut index = 0;
    let mut changed = false;
    // Connections read from another session's file: the run starts (or fails) now.
    let mut landed = Vec::new();
    s.resolving.retain_mut(|r| match r.pending.poll() {
        Some(outcome) => {
            landed.push((r.task.clone(), r.started, r.missed, outcome));
            false
        }
        None => true,
    });
    for (task, started, missed, outcome) in landed {
        s.version += 1;
        changed |= match outcome {
            Ok(descriptor) => launch(state, &mut s, &task, descriptor, started, missed),
            Err(error) => {
                record_failure(state, &mut s, task.id, started, missed, &error);
                true
            }
        };
    }
    while index < s.running.len() {
        let Some(outcome) = s.running[index].pending.poll() else {
            index += 1;
            continue;
        };
        let run = s.running.remove(index);
        s.version += 1;
        let now = Utc::now();
        let (succeeded, log) = match outcome {
            Ok(log) => (true, log),
            Err(error) => (false, crate::results::file_io::error_text(&error)),
        };
        if let Some(task) = s.tasks.iter_mut().find(|t| t.id == run.task) {
            if !succeeded {
                state.notify(
                    Notification::new("Schedule_RunFailed", NotificationSeverity::Error)
                        .message("Schedule_RunFailedMessage", &[&task.name, &log]),
                );
            }
            task.record(
                TaskRun {
                    started: run.started,
                    finished: Some(now),
                    succeeded,
                    was_missed: run.missed,
                    log,
                },
                now,
            );
            changed = true;
        }
    }

    // Due tasks, checked every few seconds.
    if s.last_check
        .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
    {
        if changed {
            save(state, &mut s);
        }
        wake_up(state, &s);
        return;
    }
    s.last_check = Some(Instant::now());
    let now = Utc::now();
    let launched = s.launched_at.unwrap_or(now);
    let due: Vec<ScheduledTask> = s
        .tasks
        .iter()
        .filter(|t| t.is_due(now))
        .filter(|t| !s.running.iter().any(|r| r.task == t.id))
        .filter(|t| !s.resolving.iter().any(|r| r.task.id == t.id))
        .cloned()
        .collect();
    for task in due {
        // Due before the application started: it was missed while GoGoSql was closed.
        let missed = task
            .next_run
            .is_some_and(|n| n < launched - chrono::Duration::seconds(30));
        // The saved exports are read from the scheduler already locked here: `start` never
        // takes the lock itself, so a due export cannot block the frame on its own lock.
        match resolve(state, &s, &task) {
            Ok(Source::Ready(descriptor)) => {
                changed |= launch(state, &mut s, &task, descriptor, now, missed);
            }
            Ok(Source::Read(pending)) => {
                s.resolving.push(Resolving {
                    task,
                    started: now,
                    missed,
                    pending,
                });
                s.version += 1;
            }
            Ok(Source::Wait) => {}
            Err(error) => {
                record_failure(state, &mut s, task.id, now, missed, &error);
                changed = true;
            }
        }
    }
    if changed {
        save(state, &mut s);
    }
    wake_up(state, &s);
}

/// Asks for the next frame only when there is something to do: soon while a task runs, at the
/// earliest next run otherwise (never before the next check is allowed, at most an hour away,
/// so a clock change is noticed), and not at all with no enabled task.
fn wake_up(state: &AppState, s: &Scheduler) {
    if !s.running.is_empty() || !s.resolving.is_empty() || s.indexing.is_some() {
        state.ctx.request_repaint_after(Duration::from_millis(500));
        return;
    }
    let Some(next) = s
        .tasks
        .iter()
        .filter(|t| t.enabled)
        .filter_map(|t| t.next_run)
        .min()
    else {
        return;
    };
    let until = (next - Utc::now()).to_std().unwrap_or_default();
    let check = s.last_check.map_or(Duration::ZERO, |at| {
        Duration::from_secs(5).saturating_sub(at.elapsed())
    });
    state
        .ctx
        .request_repaint_after(until.max(check).min(Duration::from_secs(3600)));
}

/// The connection's safety rules applied to a scheduled script, through the one gate of every
/// operation: what the script does is read from its statements (a file, not read in advance,
/// counts as changing structure and data). Nobody is there to confirm, so a connection whose
/// rules ask first refuses the run as one whose rules block it does.
fn unattended_gate(
    state: &AppState,
    descriptor: &ConnectionDescriptor,
    sql: &str,
    path: Option<&str>,
) -> GgsResult<()> {
    use crate::workspace::safety::{self, Operation};
    let operation = if path.is_some_and(|p| !p.trim().is_empty()) {
        Operation {
            structure: true,
            data: true,
            scripts: true,
            ..Operation::default()
        }
    } else {
        let statements = state
            .registry
            .find(&descriptor.provider_id)
            .map(|p| p.dialect().split(sql))
            .unwrap_or_default();
        let mut op = Operation::of_kinds(statements.iter().map(|s| s.kind));
        op.scripts = statements.len() > 1;
        op
    };
    let gate = safety::gate(state, descriptor, operation);
    if let Some(reason) = gate.refusal_text(descriptor) {
        return Err(GgsError::detailed(
            gogosql_abstractions::ErrorDetail::new("Schedule_SafetyRefused")
                .code("GGS-SCHED-0005")
                .arg(reason),
        ));
    }
    if gate.confirm {
        return Err(GgsError::detailed(
            gogosql_abstractions::ErrorDetail::new("Schedule_NeedsConfirmation")
                .code("GGS-SCHED-0006")
                .arg(crate::workspace::connection_name(descriptor)),
        ));
    }
    Ok(())
}

/// The saved connection a task runs against (a saved export's, for an export).
fn connection_of(action: &TaskAction, saved: &[SavedExport]) -> Option<uuid::Uuid> {
    match action {
        TaskAction::Backup { connection_id, .. } | TaskAction::SqlScript { connection_id, .. } => {
            Some(*connection_id)
        }
        TaskAction::Export { saved_export_id } => saved
            .iter()
            .find(|s| s.id == *saved_export_id)
            .map(|s| s.entry.connection_id),
    }
}

fn connection_gone() -> GgsError {
    schedule_error("Schedule_ConnectionGone", "GGS-SCHED-0001")
}

/// Reads the index of owners again when the sessions' files or the saved connections changed
/// (in the background, every session's file listed without touching a secret); a finished
/// read replaces the cached one, and gives tasks saved before sessions owned connections
/// their session, once.
fn refresh_index(state: &AppState, s: &mut Scheduler) {
    let key = (state.session_files_rev, state.saved_connections_rev);
    if let Some((for_key, pending)) = &s.indexing
        && let Some(done) = pending.poll()
    {
        let for_key = *for_key;
        s.indexing = None;
        if let Ok(index) = done {
            s.index = Some((for_key, Arc::new(index)));
            s.version += 1;
            if sync_owners(s) {
                save(state, s);
            }
        }
    }
    let current = s.index.as_ref().map(|(k, _)| *k) == Some(key);
    let reading = s.indexing.as_ref().map(|(k, _)| *k) == Some(key);
    if current || reading || state.session_files.is_empty() {
        return;
    }
    let stores: Vec<(uuid::Uuid, Arc<gogosql_persistence::ConnectionStore>)> = state
        .session_files
        .iter()
        .map(|(id, file)| (*id, state.stores.connection_store_at(file.clone())))
        .collect();
    let task = BackgroundTaskDescriptor::new("Schedule_Title")
        .category(BackgroundTaskCategory::General)
        .not_cancellable();
    let pending = state.spawn(task, move |_, _| Ok(owner_index(&stores)));
    s.indexing = Some((key, pending));
}

/// Which session owns each connection, from each session's file.
fn owner_index(stores: &[(uuid::Uuid, Arc<gogosql_persistence::ConnectionStore>)]) -> OwnerIndex {
    let mut index = OwnerIndex::new();
    for (session, store) in stores {
        match store.listing() {
            Ok(listing) => {
                for (id, name) in listing {
                    index.entry(id).or_insert((*session, name));
                }
            }
            Err(error) => {
                tracing::warn!(target: "gogosql_ui", "A work session's connections could not be read: {error}")
            }
        }
    }
    index
}

/// Gives every task the session that owns its connection now: a task saved before sessions
/// owned connections gets one, and a task whose connection was moved to another session
/// follows it. `true` when one changed.
fn sync_owners(s: &mut Scheduler) -> bool {
    let Some((_, index)) = &s.index else {
        return false;
    };
    let mut changed = false;
    for task in s.tasks.iter_mut() {
        if let Some((session, _)) =
            connection_of(&task.action, &s.saved).and_then(|id| index.get(&id))
            && task.session != Some(*session)
        {
            task.session = Some(*session);
            changed = true;
        }
    }
    changed
}

/// Where a due task's connection comes from.
enum Source {
    /// The session in front holds it: its descriptor, passwords included.
    Ready(ConnectionDescriptor),
    /// Another session's file holds it: read in the background.
    Read(Pending<ConnectionDescriptor>),
    /// The index of owners is not read yet: tried again at the next check.
    Wait,
}

/// Finds a due task's connection in the session that owns it.
fn resolve(state: &AppState, s: &Scheduler, task: &ScheduledTask) -> GgsResult<Source> {
    let id = connection_of(&task.action, &s.saved)
        .ok_or_else(|| schedule_error("Schedule_ExportGone", "GGS-SCHED-0003"))?;
    if let Some(d) = state.saved_connections.iter().find(|d| d.id == id) {
        return Ok(Source::Ready(d.clone()));
    }
    // The index knows where the connection is now (it may have moved since the task was
    // saved); the task's own record is the fallback while the index is being read.
    let owner = match (&s.index, task.session) {
        (Some((_, index)), recorded) => index
            .get(&id)
            .map(|(o, _)| *o)
            .or(recorded)
            .ok_or_else(connection_gone)?,
        (None, Some(owner)) => owner,
        (None, None) => return Ok(Source::Wait),
    };
    if owner == state.work_session {
        // The session in front no longer has it.
        return Err(connection_gone());
    }
    let file = state
        .session_files
        .iter()
        .find(|(session, _)| *session == owner)
        .map(|(_, file)| file.clone())
        .ok_or_else(connection_gone)?;
    let store = state.stores.connection_store_at(file);
    let read = BackgroundTaskDescriptor::new("Schedule_Running")
        .category(BackgroundTaskCategory::General)
        .args(&[&task.name]);
    Ok(Source::Read(state.spawn(read, move |_, _| {
        store
            .load()?
            .into_iter()
            .find(|d| d.id == id)
            .ok_or_else(connection_gone)
    })))
}

/// Records a run that could not start.
fn record_failure(
    state: &AppState,
    s: &mut Scheduler,
    task: uuid::Uuid,
    now: DateTime<Utc>,
    missed: bool,
    error: &GgsError,
) {
    let Some(t) = s.tasks.iter_mut().find(|t| t.id == task) else {
        return;
    };
    let log = crate::results::file_io::error_text(error);
    state.notify(
        Notification::new("Schedule_RunFailed", NotificationSeverity::Error)
            .message("Schedule_RunFailedMessage", &[&t.name, &log]),
    );
    t.record(
        TaskRun {
            started: now,
            finished: Some(now),
            succeeded: false,
            was_missed: missed,
            log,
        },
        now,
    );
}

/// Starts a task once its connection is known (the safety gate applied to it first).
fn launch(
    state: &AppState,
    s: &mut Scheduler,
    task: &ScheduledTask,
    descriptor: ConnectionDescriptor,
    started: DateTime<Utc>,
    missed: bool,
) -> bool {
    match start(state, &s.saved, task, descriptor) {
        Ok(pending) => {
            s.running.push(Running {
                task: task.id,
                started,
                missed,
                pending,
            });
            s.version += 1;
            false
        }
        Err(error) => {
            record_failure(state, s, task.id, started, missed, &error);
            true
        }
    }
}

/// A private session for a run, closed when the run ends.
struct PrivateSession(Arc<Session>);

impl Drop for PrivateSession {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn open(
    registry: &gogosql_data::ProviderRegistry,
    descriptor: &ConnectionDescriptor,
    cancel: &CancellationToken,
) -> GgsResult<PrivateSession> {
    let provider = registry.get_required(&descriptor.provider_id)?;
    let session = Arc::new(Session::new(provider, descriptor.clone()));
    session.open(cancel)?;
    Ok(PrivateSession(session))
}

/// Starts one run. The caller holds the scheduler and hands in the saved exports, so this
/// function never takes [`SCHEDULER`] (it is not re-entrant).
fn start(
    state: &AppState,
    saved_exports: &[SavedExport],
    task: &ScheduledTask,
    descriptor: ConnectionDescriptor,
) -> GgsResult<Pending<String>> {
    let registry = state.registry.clone();
    let name = task.name.clone();
    let task_descriptor = BackgroundTaskDescriptor::new("Schedule_Running")
        .category(BackgroundTaskCategory::General)
        .args(&[&name]);
    match task.action.clone() {
        TaskAction::Backup {
            connection_id: _,
            database,
            folder,
            compressed,
            schema_only,
        } => {
            let ctx = state.ctx.clone();
            Ok(state.spawn(task_descriptor, move |_, cancel| {
                let session = open(&registry, &descriptor, cancel)?;
                let admin = session.0.provider().admin();
                let extension = admin.backup_extension(compressed);
                let base = if database.is_empty() {
                    // Named as the interface shows the connection: privacy mode keeps the
                    // real name out of the file name too.
                    crate::workspace::connection_name(&descriptor)
                } else {
                    database.clone()
                };
                let path = gogosql_data::admin::default_backup_path(
                    std::path::Path::new(&folder),
                    &base,
                    extension,
                );
                let options = gogosql_data::admin::BackupOptions {
                    database: database.clone(),
                    path: path.clone(),
                    schema_only,
                    data_only: false,
                    compressed,
                    clean: false,
                };
                let plan = admin
                    .backup(&session.0.connected_descriptor(), &options)
                    .ok_or_else(|| schedule_error("Schedule_NoBackup", "GGS-SCHED-0002"))?;
                let log = Arc::new(Mutex::new(super::run_log::RunLog::default()));
                match plan {
                    gogosql_data::admin::BackupPlan::Sql(sql) => {
                        log.lock().push(true, &sql);
                        session
                            .0
                            .with_connection_cancellable(cancel, |c| c.execute(&sql, &[]))?;
                    }
                    gogosql_data::admin::BackupPlan::Command(cmd) => {
                        let code = super::backup::run_native(&cmd, &log, &ctx, cancel)?;
                        if code != 0 {
                            let text = log.lock().text();
                            return Err(GgsError::other(format!(
                                "{}\n{text}",
                                tf("Admin_ExitCode", &[&code])
                            )));
                        }
                    }
                }
                let mut text = log.lock().text();
                text.push_str(&format!("\n→ {}", path.display()));
                Ok(text)
            }))
        }
        TaskAction::Export { saved_export_id } => {
            let saved = saved_exports
                .iter()
                .find(|s| s.id == saved_export_id)
                .cloned()
                .ok_or_else(|| schedule_error("Schedule_ExportGone", "GGS-SCHED-0003"))?;
            let transfer = state.transfer.clone();
            Ok(state.spawn(task_descriptor, move |ctx, cancel| {
                let session = open(&registry, &descriptor, cancel)?;
                gogosql_transfer::saved::run_saved_export(
                    &transfer,
                    &session.0,
                    &saved.entry,
                    ctx,
                    cancel,
                )
            }))
        }
        TaskAction::SqlScript {
            connection_id: _,
            sql,
            path,
        } => {
            unattended_gate(state, &descriptor, &sql, path.as_deref())?;
            Ok(state.spawn(task_descriptor, move |ctx, cancel| {
                // A file is streamed a window at a time, never read whole.
                let source = match path.as_deref().filter(|p| !p.trim().is_empty()) {
                    Some(p) => super::script_stream::ScriptSource::File(p.into()),
                    None => super::script_stream::ScriptSource::Text(Arc::from(sql)),
                };
                let session = open(&registry, &descriptor, cancel)?;
                if session.0.descriptor().is_read_only {
                    return Err(schedule_error("Admin_ReadOnlyBlocked", "GGS-SCHED-0004"));
                }
                let mut log = super::run_log::RunLog::default();
                let mut count = 0usize;
                let mut failed = None;
                let progress = super::script_stream::StreamProgress::default();
                super::script_stream::run(
                    &session.0,
                    &source,
                    true,
                    ctx,
                    cancel,
                    &progress,
                    &mut |r| {
                        count += 1;
                        let head: String = r
                            .statement()
                            .text
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(120)
                            .collect();
                        let line = match &r {
                            gogosql_abstractions::StatementResult::Error { error, .. } => {
                                let text: String = crate::results::cards::coded_error_text(error)
                                    .chars()
                                    .take(400)
                                    .collect();
                                format!("× {head}: {text}")
                            }
                            gogosql_abstractions::StatementResult::AffectedRows {
                                affected_rows,
                                ..
                            } => format!("✓ {head} ({affected_rows})"),
                            _ => format!("✓ {head}"),
                        };
                        let ok = !line.starts_with('×');
                        if !ok && failed.is_none() {
                            failed = Some(line.clone());
                        }
                        log.push(ok, &line);
                    },
                )
                .map_err(|e| {
                    if e.is_cancelled() {
                        e
                    } else {
                        GgsError::other(crate::results::file_io::error_text(&e))
                    }
                })?;
                match failed {
                    Some(error) => Err(GgsError::other(error)),
                    None => Ok(format!(
                        "{}\n{}",
                        tf("Schedule_StatementsRun", &[&count]),
                        log.text()
                    )),
                }
            }))
        }
    }
}

fn when(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

fn describe(
    state: &AppState,
    saved: &[SavedExport],
    index: Option<&OwnerIndex>,
    action: &TaskAction,
) -> String {
    // The session in front names its own; another session's come from the index of owners.
    let connection = |id: uuid::Uuid| {
        state
            .saved_connections
            .iter()
            .find(|d| d.id == id)
            .map(crate::workspace::connection_name)
            .or_else(|| {
                index
                    .and_then(|i| i.get(&id))
                    .map(|(_, name)| crate::workspace::stored_connection_name(name, &id))
            })
            .unwrap_or_else(|| "?".into())
    };
    match action {
        TaskAction::Backup {
            connection_id,
            database,
            ..
        } => tf(
            "Schedule_DescribeBackup",
            &[&connection(*connection_id), database],
        ),
        TaskAction::Export { saved_export_id } => {
            let name = saved
                .iter()
                .find(|s| s.id == *saved_export_id)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "?".into());
            tf("Schedule_DescribeExport", &[&name])
        }
        TaskAction::SqlScript { connection_id, .. } => {
            tf("Schedule_DescribeScript", &[&connection(*connection_id)])
        }
    }
}

/// What the user asked of a task in the Task center, done once the list is drawn.
enum TaskCommand {
    RunNow(uuid::Uuid),
    Edit(uuid::Uuid),
    Delete(uuid::Uuid),
}

/// The Task center's rows, built again only when the tasks, the saved exports, the runs,
/// privacy mode or the saved connections changed; the lock is held only to fetch them.
fn task_rows(state: &AppState) -> Option<Arc<Vec<TaskRow>>> {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    if !s.loaded {
        return None;
    }
    let key = (
        s.version,
        crate::workspace::prefs::privacy(),
        state.saved_connections_rev,
    );
    if let Some((built, rows)) = &s.view
        && *built == key
    {
        return Some(rows.clone());
    }
    let index = s.index.as_ref().map(|(_, i)| i.clone());
    let rows: Vec<TaskRow> = s
        .tasks
        .iter()
        .map(|task| TaskRow {
            id: task.id,
            header: format!(
                "{} {}",
                if task.enabled {
                    icons::PLAY
                } else {
                    icons::STOP
                },
                task.name
            ),
            description: describe(state, &s.saved, index.as_deref(), &task.action),
            schedule: format!(
                "{} · {}",
                t(&task.recurrence.key()),
                task.next_run
                    .map(|n| tf("Schedule_Next", &[&when(n)]))
                    .unwrap_or_else(|| t("Schedule_NoNext").to_string())
            ),
            running: s.running.iter().any(|r| r.task == task.id)
                || s.resolving.iter().any(|r| r.task.id == task.id),
            runs: task
                .runs
                .iter()
                .map(|run| {
                    let mark = if run.succeeded { "✓" } else { "×" };
                    let missed = if run.was_missed {
                        format!(" ({})", t("Schedule_Missed"))
                    } else {
                        String::new()
                    };
                    (
                        run.succeeded,
                        format!("{mark} {}{missed}", when(run.started)),
                        run.log.clone(),
                    )
                })
                .collect(),
        })
        .collect();
    let rows = Arc::new(rows);
    s.view = Some((key, rows.clone()));
    Some(rows)
}

/// The Task center's section: scheduled tasks, their next and last runs, drawn from rows
/// built once per change ([`task_rows`]), never under the scheduler's lock.
pub fn task_center_section(ui: &mut Ui, state: &mut AppState) {
    let p = Palette::of(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(RichText::new(t("Schedule_Title")).family(theme::semibold_family()));
        // Offered once the saved exports are read: the editor lists them when it opens.
        if ui
            .add_enabled(is_loaded(), IconButton::new(icons::PLUS, t("Schedule_New")))
            .clicked()
        {
            state.send(crate::commands::AppCommand::ShowOverlay(Box::new(
                ScheduleEditor::new(state, None),
            )));
        }
    });
    let confirm_id = egui::Id::unique("schedule_confirm_delete");
    let mut confirming: Option<uuid::Uuid> = ui.data(|d| d.get_temp(confirm_id));
    let mut command = None;
    let Some(rows) = task_rows(state) else {
        ui.spinner();
        return;
    };
    if rows.is_empty() {
        ui.label(
            RichText::new(t("Schedule_Empty"))
                .size(12.0)
                .color(p.ink_muted),
        );
        return;
    }
    for task in rows.iter() {
        egui::CollapsingHeader::new(&task.header)
            .id_salt(("schedule", task.id))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(&task.description)
                        .size(12.0)
                        .color(p.ink_muted),
                );
                ui.label(RichText::new(&task.schedule).size(12.0));
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!task.running, egui::Button::new(t("Schedule_RunNow")))
                        .clicked()
                    {
                        command = Some(TaskCommand::RunNow(task.id));
                    }
                    if task.running {
                        ui.spinner();
                    }
                    if ui.button(t("Schedule_Edit")).clicked() {
                        command = Some(TaskCommand::Edit(task.id));
                    }
                    // Deleting asks once more: the task and its run history go for good.
                    if confirming == Some(task.id) {
                        if ui
                            .button(RichText::new(t("Schedule_ConfirmDelete")).color(p.danger))
                            .clicked()
                        {
                            command = Some(TaskCommand::Delete(task.id));
                            confirming = None;
                        }
                        if ui.button(t("Common_Cancel")).clicked() {
                            confirming = None;
                        }
                    } else if ui.button(t("Schedule_Delete")).clicked() {
                        confirming = Some(task.id);
                    }
                });
                for (k, (succeeded, title, log)) in task.runs.iter().enumerate() {
                    let color = if *succeeded { p.success } else { p.danger };
                    egui::CollapsingHeader::new(RichText::new(title).color(color))
                        .id_salt(("schedule_run", task.id, k))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(log).monospace().size(11.5))
                                    .selectable(true),
                            );
                        });
                }
            });
    }
    ui.data_mut(|d| match confirming {
        Some(id) => {
            d.insert_temp(confirm_id, id);
        }
        None => d.remove::<uuid::Uuid>(confirm_id),
    });
    match command {
        Some(TaskCommand::RunNow(id)) => run_now(state, id),
        Some(TaskCommand::Delete(id)) => remove(state, id),
        Some(TaskCommand::Edit(id)) => {
            let task = SCHEDULER.lock().tasks.iter().find(|t| t.id == id).cloned();
            if let Some(task) = task {
                state.send(crate::commands::AppCommand::ShowOverlay(Box::new(
                    ScheduleEditor::new(state, Some(task)),
                )));
            }
        }
        None => {}
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionKind {
    Backup,
    Export,
    Script,
}

/// Creates or edits a scheduled task.
pub struct ScheduleEditor {
    id: Option<uuid::Uuid>,
    name: String,
    enabled: bool,
    kind: ActionKind,
    recurrence: Recurrence,
    start: String,
    connection: Option<uuid::Uuid>,
    database: String,
    folder: String,
    compressed: bool,
    schema_only: bool,
    saved_export: Option<uuid::Uuid>,
    sql: String,
    script_path: String,
    saved: Vec<SavedExport>,
    /// The saved connections as the combo box lists them, with the privacy mode and the
    /// connections revision they were named for: built when either changes, not every frame.
    connections: (bool, u64, Vec<(uuid::Uuid, String)>),
    /// The saved export whose delete waits for a second click.
    confirm_delete: Option<uuid::Uuid>,
    error: Option<String>,
}

impl ScheduleEditor {
    pub fn new(state: &AppState, task: Option<ScheduledTask>) -> Self {
        let saved = saved(state);
        let start = Local::now() + chrono::Duration::minutes(5);
        let mut editor = Self {
            id: None,
            name: String::new(),
            enabled: true,
            kind: ActionKind::Backup,
            recurrence: Recurrence::Daily,
            start: start.format("%Y-%m-%d %H:%M").to_string(),
            connection: state.saved_connections.first().map(|d| d.id),
            database: String::new(),
            folder: state
                .paths
                .user_data_dir()
                .join("backups")
                .display()
                .to_string(),
            compressed: true,
            schema_only: false,
            saved_export: saved.first().map(|s| s.id),
            sql: String::new(),
            script_path: String::new(),
            saved,
            connections: (false, 0, Vec::new()),
            confirm_delete: None,
            error: None,
        };
        editor.connections = (
            crate::workspace::prefs::privacy(),
            state.saved_connections_rev,
            Self::connection_names(state),
        );
        if let Some(task) = task {
            editor.id = Some(task.id);
            editor.name = task.name;
            editor.enabled = task.enabled;
            editor.recurrence = task.recurrence;
            editor.start = when(task.next_run.unwrap_or(task.start));
            match task.action {
                TaskAction::Backup {
                    connection_id,
                    database,
                    folder,
                    compressed,
                    schema_only,
                } => {
                    editor.kind = ActionKind::Backup;
                    editor.connection = Some(connection_id);
                    editor.database = database;
                    editor.folder = folder;
                    editor.compressed = compressed;
                    editor.schema_only = schema_only;
                }
                TaskAction::Export { saved_export_id } => {
                    editor.kind = ActionKind::Export;
                    editor.saved_export = Some(saved_export_id);
                }
                TaskAction::SqlScript {
                    connection_id,
                    sql,
                    path,
                } => {
                    editor.kind = ActionKind::Script;
                    editor.connection = Some(connection_id);
                    editor.sql = sql;
                    editor.script_path = path.unwrap_or_default();
                }
            }
        }
        editor
    }

    fn connection_names(state: &AppState) -> Vec<(uuid::Uuid, String)> {
        state
            .saved_connections
            .iter()
            .map(|d| (d.id, crate::workspace::connection_name(d)))
            .collect()
    }

    fn build(&self) -> Result<ScheduledTask, String> {
        let naive = chrono::NaiveDateTime::parse_from_str(self.start.trim(), "%Y-%m-%d %H:%M")
            .map_err(|_| t("Schedule_BadStart"))?;
        let start = Local
            .from_local_datetime(&naive)
            .earliest()
            .ok_or_else(|| t("Schedule_BadStart"))?
            .with_timezone(&Utc);
        let action = match self.kind {
            ActionKind::Backup => TaskAction::Backup {
                connection_id: self
                    .connection
                    .ok_or_else(|| t("Schedule_NeedConnection"))?,
                database: self.database.trim().to_string(),
                folder: self.folder.trim().to_string(),
                compressed: self.compressed,
                schema_only: self.schema_only,
            },
            ActionKind::Export => TaskAction::Export {
                saved_export_id: self.saved_export.ok_or_else(|| t("Schedule_NeedExport"))?,
            },
            ActionKind::Script => {
                if self.sql.trim().is_empty() && self.script_path.trim().is_empty() {
                    return Err(t("Schedule_NeedScript").to_string());
                }
                TaskAction::SqlScript {
                    connection_id: self
                        .connection
                        .ok_or_else(|| t("Schedule_NeedConnection"))?,
                    sql: self.sql.clone(),
                    path: (!self.script_path.trim().is_empty())
                        .then(|| self.script_path.trim().to_string()),
                }
            }
        };
        let name = if self.name.trim().is_empty() {
            t("Schedule_Untitled").to_string()
        } else {
            self.name.trim().to_string()
        };
        let mut task = ScheduledTask::new(name, action, self.recurrence, start);
        if let Some(id) = self.id {
            task.id = id;
        }
        task.enabled = self.enabled;
        Ok(task)
    }
}

impl Overlay for ScheduleEditor {
    fn width(&self) -> f32 {
        620.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        ui.label(RichText::new(t("Schedule_Title")).font(crate::theme::font::title()));
        ui.add_space(6.0);
        widgets::field(ui, t("Schedule_Name"), None, |ui| {
            crate::widgets::name_field(
                ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(360.0)),
                t("Schedule_Name"),
            );
        });
        ui.checkbox(&mut self.enabled, t("Schedule_Enabled"));
        widgets::field(ui, t("Schedule_Action"), None, |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(
                    &mut self.kind,
                    ActionKind::Backup,
                    t("Schedule_Action_Backup"),
                );
                ui.radio_value(
                    &mut self.kind,
                    ActionKind::Export,
                    t("Schedule_Action_Export"),
                );
                ui.radio_value(
                    &mut self.kind,
                    ActionKind::Script,
                    t("Schedule_Action_Script"),
                );
            });
        });
        if self.kind != ActionKind::Export {
            let privacy = crate::workspace::prefs::privacy();
            if (self.connections.0, self.connections.1) != (privacy, state.saved_connections_rev) {
                self.connections = (
                    privacy,
                    state.saved_connections_rev,
                    Self::connection_names(state),
                );
            }
            let connections = &self.connections.2;
            widgets::field(ui, t("Wizard_Connection"), None, |ui| {
                let selected = connections
                    .iter()
                    .find(|(id, _)| Some(*id) == self.connection)
                    .map(|(_, n)| n.clone())
                    .unwrap_or_default();
                let named = egui::ComboBox::from_id_salt("schedule_connection")
                    .selected_text(selected)
                    .width(300.0)
                    .show_ui(ui, |ui| {
                        for (id, name) in connections {
                            ui.selectable_value(&mut self.connection, Some(*id), name);
                        }
                    });
                crate::widgets::name_combo(&named.response, t("Wizard_Connection"));
            });
        }
        match self.kind {
            ActionKind::Backup => {
                widgets::field(ui, t("Schedule_Database"), None, |ui| {
                    crate::widgets::name_field(
                        ui.add(egui::TextEdit::singleline(&mut self.database).desired_width(300.0)),
                        t("Schedule_Database"),
                    );
                });
                widgets::field(ui, t("Schedule_Folder"), None, |ui| {
                    crate::widgets::name_field(
                        ui.add(egui::TextEdit::singleline(&mut self.folder).desired_width(420.0)),
                        t("Schedule_Folder"),
                    );
                });
                ui.checkbox(&mut self.compressed, t("Admin_BackupCompressed"));
                ui.checkbox(&mut self.schema_only, t("Admin_BackupSchemaOnly"));
            }
            ActionKind::Export => {
                if self.saved.is_empty() {
                    ui.label(RichText::new(t("Schedule_NoSavedExports")).color(p.ink_muted));
                }
                let mut delete = None;
                for saved in &self.saved {
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.saved_export, Some(saved.id), &saved.name);
                        if self.confirm_delete == Some(saved.id) {
                            if ui
                                .button(RichText::new(t("Schedule_ConfirmDelete")).color(p.danger))
                                .clicked()
                            {
                                delete = Some(saved.id);
                            }
                        } else if ui
                            .add(
                                IconButton::new(icons::DELETE, t("Schedule_Delete"))
                                    .color(p.ink_muted),
                            )
                            .clicked()
                        {
                            // An export a task still runs is kept: deleting it would break
                            // the task silently.
                            let users = tasks_using_export(state, saved.id);
                            if users.is_empty() {
                                self.confirm_delete = Some(saved.id);
                                self.error = None;
                            } else {
                                self.error = Some(tf("Schedule_ExportInUse", &[&users.join(", ")]));
                            }
                        }
                    });
                }
                if let Some(id) = delete {
                    self.confirm_delete = None;
                    self.saved.retain(|s| s.id != id);
                    if self.saved_export == Some(id) {
                        self.saved_export = self.saved.first().map(|s| s.id);
                    }
                    remove_saved_export(state, id);
                }
            }
            ActionKind::Script => {
                widgets::field(ui, t("Schedule_ScriptPath"), None, |ui| {
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut self.script_path)
                                .hint_text(t("Schedule_ScriptPathHint"))
                                .desired_width(420.0),
                        ),
                        t("Schedule_ScriptPath"),
                    );
                });
                crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::multiline(&mut self.sql)
                            .code_editor()
                            .desired_rows(6)
                            .desired_width(f32::INFINITY),
                    ),
                    t("A11y_SqlText"),
                );
            }
        }
        widgets::field(ui, t("Schedule_Recurrence"), None, |ui| {
            ui.horizontal(|ui| {
                for r in Recurrence::ALL {
                    ui.radio_value(&mut self.recurrence, r, t(&r.key()));
                }
            });
        });
        widgets::field(ui, t("Schedule_Start"), None, |ui| {
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.start)
                        .hint_text("YYYY-MM-DD HH:MM")
                        .desired_width(160.0),
                ),
                t("Schedule_Start"),
            );
        });
        widgets::hint(ui, t("Schedule_Hint"));
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(p.danger));
        }
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui.add(AccentButton::new(t("Common_Ok"))).clicked() {
                    match self.build() {
                        Ok(task) => {
                            upsert(state, task);
                            result = OverlayResult::Close;
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                if ui.button(t("Common_Cancel")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{ConnectionEnvironment, ProviderId};

    fn state(dir: &std::path::Path) -> AppState {
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir);
        let stores = crate::stores::Stores::open(&paths, gogosql_providers::registry());
        AppState::new(egui::Context::default(), paths, stores)
    }

    fn descriptor(environment: ConnectionEnvironment) -> ConnectionDescriptor {
        ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "db".into(),
            provider_id: ProviderId::new("sqlite"),
            parameters: Default::default(),
            environment,
            is_read_only: false,
        }
    }

    fn code(r: GgsResult<()>) -> Option<String> {
        match r {
            Err(GgsError::Detailed(d)) => d.code.clone(),
            _ => None,
        }
    }

    #[test]
    fn a_saved_export_saved_again_replaces_itself() {
        let export = |id, name: &str| SavedExport {
            id,
            name: name.into(),
            entry: Default::default(),
        };
        let id = uuid::Uuid::new_v4();
        let mut list = vec![export(uuid::Uuid::new_v4(), "other")];
        put_saved_export(&mut list, export(id, "first"));
        put_saved_export(&mut list, export(id, "second"));
        assert_eq!(list.len(), 2);
        assert_eq!(list.iter().filter(|e| e.id == id).count(), 1);
        assert_eq!(list.last().map(|e| e.name.as_str()), Some("second"));
    }

    #[test]
    fn a_renamed_connection_is_named_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = state(dir.path());
        let d = descriptor(ConnectionEnvironment::Development);
        let id = d.id;
        app.set_saved_connections(vec![d]);
        let editor = ScheduleEditor::new(&app, None);
        let before = editor.connections.1;
        app.saved_connections_mut()[0].display_name = "renamed".into();
        // Same count, new revision: the cached names are stale.
        assert_ne!(before, app.saved_connections_rev);
        let names = ScheduleEditor::connection_names(&app);
        assert_eq!(names, [(id, "renamed".to_string())]);
    }

    #[test]
    fn scheduled_scripts_go_through_the_safety_gate() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = state(dir.path());
        let dev = descriptor(ConnectionEnvironment::Development);
        assert!(unattended_gate(&app, &dev, "DROP TABLE t", None).is_ok());
        // Production asks before writes: nobody is there to answer.
        let prod = descriptor(ConnectionEnvironment::Production);
        assert_eq!(
            code(unattended_gate(&app, &prod, "DROP TABLE t", None)).as_deref(),
            Some("GGS-SCHED-0006")
        );
        assert!(unattended_gate(&app, &prod, "SELECT 1", None).is_ok());
        // A blocked kind of change is refused, a file counting as one.
        app.settings
            .ext
            .environments
            .of_mut(ConnectionEnvironment::Development)
            .block_structure = true;
        assert_eq!(
            code(unattended_gate(&app, &dev, "CREATE TABLE t (x int)", None)).as_deref(),
            Some("GGS-SCHED-0005")
        );
        assert_eq!(
            code(unattended_gate(&app, &dev, "", Some("/tmp/x.sql"))).as_deref(),
            Some("GGS-SCHED-0005")
        );
    }

    fn wait<T>(pending: &Pending<T>) -> GgsResult<T> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(done) = pending.poll() {
                return done;
            }
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn settle_index(app: &AppState, s: &mut Scheduler) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let key = (app.session_files_rev, app.saved_connections_rev);
        while s.index.as_ref().map(|(k, _)| *k) != Some(key) {
            assert!(Instant::now() < deadline, "timed out");
            refresh_index(app, s);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Session A in front (empty), session B owning `owned` in its own file.
    fn two_sessions(dir: &std::path::Path, owned: &ConnectionDescriptor) -> (AppState, uuid::Uuid) {
        let mut app = state(dir);
        let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        app.set_work_session(a);
        let file_b = gogosql_persistence::session_dir(&app.paths, b).join("connections.json");
        app.stores
            .connection_store_at(file_b.clone())
            .save(owned)
            .unwrap();
        app.session_files = Arc::new(vec![(a, app.stores.connections_file()), (b, file_b)]);
        app.session_files_rev += 1;
        (app, b)
    }

    fn script_task(connection_id: uuid::Uuid, sql: &str) -> ScheduledTask {
        ScheduledTask::new(
            "nightly".into(),
            TaskAction::SqlScript {
                connection_id,
                sql: sql.into(),
                path: None,
            },
            Recurrence::Once,
            Utc::now(),
        )
    }

    #[test]
    fn a_task_follows_its_connection_to_another_session() {
        let dir = tempfile::tempdir().unwrap();
        let owned = descriptor(ConnectionEnvironment::Development);
        let (mut app, b) = two_sessions(dir.path(), &owned);
        let mut s = Scheduler {
            loaded: true,
            tasks: vec![script_task(owned.id, "SELECT 1")],
            ..Default::default()
        };
        settle_index(&app, &mut s);
        assert_eq!(s.tasks[0].session, Some(b));
        // The connection moves into A, the session in front.
        let (a, file_a) = app.session_files[0].clone();
        let file_b = app.session_files[1].1.clone();
        app.stores
            .connection_store_at(file_b)
            .move_to(&app.stores.connection_store_at(file_a), owned.id)
            .unwrap();
        app.session_files_rev += 1;
        settle_index(&app, &mut s);
        assert_eq!(s.tasks[0].session, Some(a));
    }

    #[test]
    fn a_task_finds_its_connection_in_the_session_that_owns_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut owned = descriptor(ConnectionEnvironment::Production);
        owned.display_name = "billing".into();
        let (app, b) = two_sessions(dir.path(), &owned);
        let mut s = Scheduler {
            loaded: true,
            tasks: vec![script_task(owned.id, "DROP TABLE t")],
            ..Default::default()
        };
        // A task saved before sessions owned connections is given its owner once.
        settle_index(&app, &mut s);
        assert_eq!(s.tasks[0].session, Some(b));
        assert!(
            describe(
                &app,
                &[],
                s.index.as_ref().map(|(_, i)| &**i),
                &s.tasks[0].action
            )
            .contains("billing")
        );

        // Read from B's file in the background, though A is in front.
        let task = s.tasks[0].clone();
        let Ok(Source::Read(pending)) = resolve(&app, &s, &task) else {
            panic!("the connection is read from its session's file");
        };
        let found = wait(&pending).unwrap();
        assert_eq!(found.display_name, "billing");

        // The safety gate applies to the owner's descriptor: production asks first, so the
        // unattended run is refused and recorded.
        assert!(launch(&app, &mut s, &task, found, Utc::now(), false));
        assert!(s.running.is_empty());
        assert!(!s.tasks[0].runs[0].succeeded);
        assert!(
            s.tasks[0].runs[0].log.contains("GGS-SCHED-0006"),
            "{}",
            s.tasks[0].runs[0].log
        );
    }

    #[test]
    fn the_index_is_read_again_when_a_session_changes() {
        let dir = tempfile::tempdir().unwrap();
        let first = descriptor(ConnectionEnvironment::Development);
        let (mut app, b) = two_sessions(dir.path(), &first);
        let mut s = Scheduler {
            loaded: true,
            ..Default::default()
        };
        settle_index(&app, &mut s);
        let later = descriptor(ConnectionEnvironment::Development);
        let file_b = app.session_files[1].1.clone();
        app.stores.connection_store_at(file_b).save(&later).unwrap();
        app.session_files_rev += 1;
        settle_index(&app, &mut s);
        let index = &s.index.as_ref().unwrap().1;
        assert_eq!(index.get(&later.id).map(|(o, _)| *o), Some(b));

        // A connection no session owns any more is gone.
        let orphan = script_task(uuid::Uuid::new_v4(), "SELECT 1");
        let Err(error) = resolve(&app, &s, &orphan) else {
            panic!("an unknown connection is refused");
        };
        assert_eq!(code(Err(error)).as_deref(), Some("GGS-SCHED-0001"));
    }
}
