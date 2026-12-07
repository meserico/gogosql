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
use gogosql_persistence::scheduler::{
    Recurrence, SavedExport, ScheduledTask, TaskAction, TaskRun, saved_exports, scheduled_tasks,
};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

struct Running {
    task: uuid::Uuid,
    started: DateTime<Utc>,
    missed: bool,
    pending: Pending<String>,
}

#[derive(Default)]
struct Scheduler {
    loaded: bool,
    tasks: Vec<ScheduledTask>,
    /// The saved exports, read once and kept current by [`save_exports`] and
    /// [`saved_exports_changed`].
    saved: Option<Vec<SavedExport>>,
    running: Vec<Running>,
    last_check: Option<Instant>,
    launched_at: Option<DateTime<Utc>>,
}

static SCHEDULER: LazyLock<Mutex<Scheduler>> = LazyLock::new(Default::default);

/// Writes the tasks on the ordered background writer: a snapshot is taken here, the file is
/// written off the UI thread, after every write queued before it.
fn save(state: &AppState, tasks: &[ScheduledTask]) {
    let store = scheduled_tasks(&state.paths);
    let tasks = tasks.to_vec();
    state
        .stores
        .write_file("scheduled tasks", move || store.save(&tasks));
}

/// The tasks as they are now.
pub fn tasks(state: &AppState) -> Vec<ScheduledTask> {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    s.tasks.clone()
}

/// The saved exports (read from disk on first use only).
fn saved_list<'a>(s: &'a mut Scheduler, state: &AppState) -> &'a [SavedExport] {
    s.saved
        .get_or_insert_with(|| saved_exports(&state.paths).load())
}

/// The saved exports, for the task editor.
pub fn saved(state: &AppState) -> Vec<SavedExport> {
    saved_list(&mut SCHEDULER.lock(), state).to_vec()
}

/// Called after another view wrote the saved exports: they are read again on next use.
pub fn saved_exports_changed() {
    SCHEDULER.lock().saved = None;
}

/// Adds an export to the saved ones ("Save as repeatable task"). The list is read and written
/// on a background task, so a slow profile folder never stalls a frame; a failure is reported
/// by the task service, success by a notification.
pub fn add_saved_export(state: &AppState, export: SavedExport) {
    let paths = state.paths.clone();
    let notifications = state.notifications.clone();
    let descriptor = gogosql_abstractions::BackgroundTaskDescriptor::new("Export_SaveAsTask")
        .category(gogosql_abstractions::BackgroundTaskCategory::Export);
    state
        .spawn(descriptor, move |_, _| {
            let store = saved_exports(&paths);
            let mut list = store.load();
            list.push(export);
            store.save(&list)?;
            saved_exports_changed();
            notifications.notify(crate::state::simple_notification(
                gogosql_abstractions::NotificationSeverity::Success,
                "Export_TaskSaved",
                None,
                &[],
            ));
            Ok(())
        })
        .detach();
}

/// Replaces the saved exports and writes them.
fn save_exports(state: &AppState, list: Vec<SavedExport>) {
    let store = saved_exports(&state.paths);
    let written = list.clone();
    state
        .stores
        .write_file("saved exports", move || store.save(&written));
    SCHEDULER.lock().saved = Some(list);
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

fn ensure_loaded(s: &mut Scheduler, state: &AppState) {
    if !s.loaded {
        s.loaded = true;
        s.tasks = scheduled_tasks(&state.paths).load();
        s.launched_at = Some(Utc::now());
    }
}

/// Adds or replaces a task. A replaced task keeps its runs as they are now: a run that ended
/// while the editor was open is not lost.
pub fn upsert(state: &AppState, mut task: ScheduledTask) {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    match s.tasks.iter_mut().find(|t| t.id == task.id) {
        Some(existing) => {
            task.runs = std::mem::take(&mut existing.runs);
            *existing = task;
        }
        None => s.tasks.push(task),
    }
    save(state, &s.tasks);
}

pub fn remove(state: &AppState, id: uuid::Uuid) {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    s.tasks.retain(|t| t.id != id);
    save(state, &s.tasks);
}

/// Makes a task due now.
pub fn run_now(state: &AppState, id: uuid::Uuid) {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);
    if let Some(task) = s.tasks.iter_mut().find(|t| t.id == id) {
        task.enabled = true;
        // A one-off task that already ran is due again; a recurring one keeps its schedule.
        let keep = task.next_run;
        task.next_run = Some(Utc::now());
        if task.recurrence != Recurrence::Once {
            task.start = keep.unwrap_or(task.start);
        }
    }
    s.last_check = None;
    save(state, &s.tasks);
}

pub fn is_running(id: uuid::Uuid) -> bool {
    SCHEDULER.lock().running.iter().any(|r| r.task == id)
}

/// Called once a frame: starts what is due and records what finished.
pub fn tick(state: &mut AppState) {
    let mut s = SCHEDULER.lock();
    ensure_loaded(&mut s, state);

    // Finished runs.
    let mut index = 0;
    let mut changed = false;
    while index < s.running.len() {
        let Some(outcome) = s.running[index].pending.poll() else {
            index += 1;
            continue;
        };
        let run = s.running.remove(index);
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
            save(state, &s.tasks);
        }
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
        .cloned()
        .collect();
    for task in due {
        // Due before the application started: it was missed while GoGoSql was closed.
        let missed = task
            .next_run
            .is_some_and(|n| n < launched - chrono::Duration::seconds(30));
        // The saved exports are read from the scheduler already locked here: `start` never
        // takes the lock itself, so a due export cannot block the frame on its own lock.
        let started = start(state, saved_list(&mut s, state), &task);
        match started {
            Ok(pending) => s.running.push(Running {
                task: task.id,
                started: now,
                missed,
                pending,
            }),
            Err(error) => {
                if let Some(t) = s.tasks.iter_mut().find(|t| t.id == task.id) {
                    state.notify(
                        Notification::new("Schedule_RunFailed", NotificationSeverity::Error)
                            .message(
                                "Schedule_RunFailedMessage",
                                &[&t.name, &crate::results::file_io::error_text(&error)],
                            ),
                    );
                    t.record(
                        TaskRun {
                            started: now,
                            finished: Some(now),
                            succeeded: false,
                            was_missed: missed,
                            log: crate::results::file_io::error_text(&error),
                        },
                        now,
                    );
                }
                changed = true;
            }
        }
    }
    if changed {
        save(state, &s.tasks);
    }
    if !s.running.is_empty() {
        state.ctx.request_repaint_after(Duration::from_millis(500));
    } else {
        state.ctx.request_repaint_after(Duration::from_secs(5));
    }
}

fn descriptor_of(state: &AppState, id: uuid::Uuid) -> GgsResult<ConnectionDescriptor> {
    state
        .saved_connections
        .iter()
        .find(|d| d.id == id)
        .cloned()
        .ok_or_else(|| schedule_error("Schedule_ConnectionGone", "GGS-SCHED-0001"))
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
) -> GgsResult<Pending<String>> {
    let registry = state.registry.clone();
    let name = task.name.clone();
    let task_descriptor = BackgroundTaskDescriptor::new("Schedule_Running")
        .category(BackgroundTaskCategory::General)
        .args(&[&name]);
    match task.action.clone() {
        TaskAction::Backup {
            connection_id,
            database,
            folder,
            compressed,
            schema_only,
        } => {
            let descriptor = descriptor_of(state, connection_id)?;
            let ctx = state.ctx.clone();
            Ok(state.spawn(task_descriptor, move |_, cancel| {
                let session = open(&registry, &descriptor, cancel)?;
                let admin = session.0.provider().admin();
                let extension = admin.backup_extension(compressed);
                let base = if database.is_empty() {
                    descriptor.display_name.clone()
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
            let descriptor = descriptor_of(state, saved.entry.connection_id)?;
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
            connection_id,
            sql,
            path,
        } => {
            let descriptor = descriptor_of(state, connection_id)?;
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
                                format!("✗ {head}: {text}")
                            }
                            gogosql_abstractions::StatementResult::AffectedRows {
                                affected_rows,
                                ..
                            } => format!("✓ {head} ({affected_rows})"),
                            _ => format!("✓ {head}"),
                        };
                        let ok = !line.starts_with('✗');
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

fn describe(state: &AppState, saved: &[SavedExport], action: &TaskAction) -> String {
    let connection = |id: uuid::Uuid| {
        state
            .saved_connections
            .iter()
            .find(|d| d.id == id)
            .map(|d| d.display_name.clone())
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

/// What the user asked of a task in the Task Center, done once the list is drawn.
enum TaskCommand {
    RunNow(uuid::Uuid),
    Edit(uuid::Uuid),
    Delete(uuid::Uuid),
}

/// The Task Center's section: scheduled tasks, their next and last runs. The tasks are drawn
/// under the scheduler's lock, borrowed, never cloned per frame.
pub fn task_center_section(ui: &mut Ui, state: &mut AppState) {
    let p = Palette::of(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(RichText::new(t("Schedule_Title")).family(theme::semibold_family()));
        if ui
            .add(IconButton::new(icons::PLUS, t("Schedule_New")))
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
    {
        let mut s = SCHEDULER.lock();
        ensure_loaded(&mut s, state);
        saved_list(&mut s, state);
        let s = &*s;
        let saved = s.saved.as_deref().unwrap_or_default();
        if s.tasks.is_empty() {
            ui.label(RichText::new(t("Schedule_Empty")).size(12.0).color(p.muted));
            return;
        }
        for task in &s.tasks {
            egui::CollapsingHeader::new(format!(
                "{} {}",
                if task.enabled {
                    icons::PLAY
                } else {
                    icons::STOP
                },
                task.name
            ))
            .id_salt(("schedule", task.id))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(describe(state, saved, &task.action))
                        .size(12.0)
                        .color(p.muted),
                );
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        t(&task.recurrence.key()),
                        task.next_run
                            .map(|n| tf("Schedule_Next", &[&when(n)]))
                            .unwrap_or_else(|| t("Schedule_NoNext").to_string())
                    ))
                    .size(12.0),
                );
                ui.horizontal(|ui| {
                    let running = s.running.iter().any(|r| r.task == task.id);
                    if ui
                        .add_enabled(!running, egui::Button::new(t("Schedule_RunNow")))
                        .clicked()
                    {
                        command = Some(TaskCommand::RunNow(task.id));
                    }
                    if running {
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
                for run in &task.runs {
                    let mark = if run.succeeded { "✓" } else { "✗" };
                    let color = if run.succeeded { p.success } else { p.danger };
                    let missed = if run.was_missed {
                        format!(" ({})", t("Schedule_Missed"))
                    } else {
                        String::new()
                    };
                    egui::CollapsingHeader::new(
                        RichText::new(format!("{mark} {}{missed}", when(run.started))).color(color),
                    )
                    .id_salt(("schedule_run", task.id, run.started.timestamp_millis()))
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(&run.log).monospace().size(11.5))
                                .selectable(true),
                        );
                    });
                }
            });
        }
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
            confirm_delete: None,
            error: None,
        };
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
        ui.label(
            RichText::new(t("Schedule_Title"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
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
            let connections: Vec<(uuid::Uuid, String)> = state
                .saved_connections
                .iter()
                .map(|d| (d.id, d.display_name.clone()))
                .collect();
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
                        for (id, name) in &connections {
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
                    ui.label(RichText::new(t("Schedule_NoSavedExports")).color(p.muted));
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
                                IconButton::new(icons::DELETE, t("Schedule_Delete")).color(p.muted),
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
                    save_exports(state, self.saved.clone());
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
