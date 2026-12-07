//! The application-wide scheduler.
//!
//! Every long-running operation is registered here, which makes the task centre authoritative and
//! guarantees that a failing task is logged and reported rather than disappearing on a thread.
//! Each task runs on its own std thread; the UI polls [`TaskHandle::try_take`] for the result and
//! reads [`BackgroundTaskService::active`] / [`BackgroundTaskService::completed`] snapshots.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use gogosql_abstractions::{
    BackgroundTaskDescriptor, BackgroundTaskState, CancellationToken, CorrelationId, ErrorDetail,
    ErrorSeverity, GgsError, GgsResult, Notification, NotificationSeverity, TaskContext,
    TaskProgress,
};
use parking_lot::{Condvar, Mutex};

use crate::{Clock, ErrorReporter, NotificationService, SystemClock, Waker};

/// How many finished tasks the centre remembers.
pub const COMPLETED_HISTORY_CAPACITY: usize = 100;

/// A read-only picture of one task, for the task centre.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskSnapshot {
    pub id: uuid::Uuid,
    pub descriptor: BackgroundTaskDescriptor,
    pub correlation_id: CorrelationId,
    pub state: BackgroundTaskState,
    pub progress: TaskProgress,
    pub started_at: Option<DateTime<Local>>,
    pub finished_at: Option<DateTime<Local>>,
    pub elapsed: Duration,
    pub failure: Option<ErrorDetail>,
}

struct Mutable {
    state: BackgroundTaskState,
    progress: TaskProgress,
    started_at: Option<DateTime<Local>>,
    finished_at: Option<DateTime<Local>>,
    started: Option<Instant>,
    elapsed: Option<Duration>,
    failure: Option<ErrorDetail>,
}

/// The state one task shares between its thread, its handle and the service.
struct TaskShared {
    id: uuid::Uuid,
    descriptor: BackgroundTaskDescriptor,
    correlation_id: CorrelationId,
    token: CancellationToken,
    mutable: Mutex<Mutable>,
    finished: Condvar,
}

impl TaskShared {
    fn snapshot(&self) -> TaskSnapshot {
        let m = self.mutable.lock();
        TaskSnapshot {
            id: self.id,
            descriptor: self.descriptor.clone(),
            correlation_id: self.correlation_id,
            state: m.state,
            progress: m.progress.clone(),
            started_at: m.started_at,
            finished_at: m.finished_at,
            elapsed: m
                .elapsed
                .or_else(|| m.started.map(|started| started.elapsed()))
                .unwrap_or_default(),
            failure: m.failure.clone(),
        }
    }

    fn state(&self) -> BackgroundTaskState {
        self.mutable.lock().state
    }

    fn cancel(&self) {
        if !self.descriptor.is_cancellable {
            return;
        }
        if matches!(
            self.state(),
            BackgroundTaskState::Pending | BackgroundTaskState::Running
        ) {
            self.token.cancel();
        }
    }
}

struct Lists {
    active: Vec<Arc<TaskShared>>,
    /// Newest first.
    completed: VecDeque<Arc<TaskShared>>,
}

struct Inner {
    lists: Mutex<Lists>,
    shutdown: CancellationToken,
    clock: Arc<dyn Clock>,
    reporter: Arc<ErrorReporter>,
    notifications: Arc<NotificationService>,
    version: AtomicU64,
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// The shortest gap between two UI wake-ups caused by progress reports alone; state changes
/// always wake immediately.
const PROGRESS_WAKE_INTERVAL: Duration = Duration::from_millis(100);

impl Inner {
    fn changed(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
        self.wake();
    }

    fn wake(&self) {
        let waker = self.waker.lock().clone();
        if let Some(waker) = waker {
            waker();
        }
    }
}

/// Runs, tracks and reports background work. Cheap to clone: clones share one scheduler.
#[derive(Clone)]
pub struct BackgroundTaskService {
    inner: Arc<Inner>,
}

impl BackgroundTaskService {
    pub fn new(notifications: Arc<NotificationService>, reporter: Arc<ErrorReporter>) -> Self {
        Self::with_clock(notifications, reporter, Arc::new(SystemClock))
    }

    pub fn with_clock(
        notifications: Arc<NotificationService>,
        reporter: Arc<ErrorReporter>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                lists: Mutex::new(Lists {
                    active: Vec::new(),
                    completed: VecDeque::new(),
                }),
                shutdown: CancellationToken::new(),
                clock,
                reporter,
                notifications,
                version: AtomicU64::new(0),
                waker: Mutex::new(None),
            }),
        }
    }

    /// Sets the callback run after every change of any task (the UI requests a repaint).
    pub fn set_waker(&self, waker: Waker) {
        *self.inner.waker.lock() = Some(Arc::from(waker));
    }

    /// Schedules `work` on a new thread and returns its handle at once.
    ///
    /// The work receives its context (progress) and a token that is cancelled when the user
    /// cancels the task or the service shuts down; it should return `Err(GgsError::Cancelled)`
    /// once it notices. A panic in the work is caught and reported like any other failure.
    pub fn run<T: Send + 'static>(
        &self,
        descriptor: BackgroundTaskDescriptor,
        work: impl FnOnce(&dyn TaskContext, &CancellationToken) -> GgsResult<T> + Send + 'static,
    ) -> TaskHandle<T> {
        let shared = Arc::new(TaskShared {
            id: uuid::Uuid::new_v4(),
            descriptor,
            correlation_id: CorrelationId::new(),
            token: CancellationToken::child_of(&self.inner.shutdown),
            mutable: Mutex::new(Mutable {
                state: BackgroundTaskState::Pending,
                progress: TaskProgress::default(),
                started_at: None,
                finished_at: None,
                started: None,
                elapsed: None,
                failure: None,
            }),
            finished: Condvar::new(),
        });
        let slot: Arc<Mutex<Option<GgsResult<T>>>> = Arc::new(Mutex::new(None));

        self.inner.lists.lock().active.push(shared.clone());
        self.inner.changed();

        let inner = self.inner.clone();
        let task = shared.clone();
        let result_slot = slot.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("ggs-task-{}", shared.descriptor.title_key))
            .spawn(move || execute(inner, task, result_slot, work));

        if let Err(error) = spawned {
            // The thread could not even start: the task fails like any other, never silently.
            let error = GgsError::other(format!("The task thread could not be started: {error}"));
            let detail = build_failure(&self.inner.reporter, &shared, &error);
            self.inner.reporter.report_detail(detail.clone());
            *slot.lock() = Some(Err(error));
            complete(
                &self.inner,
                &shared,
                BackgroundTaskState::Faulted,
                Some(detail),
            );
        }

        TaskHandle { shared, slot }
    }

    /// Snapshots of the running tasks, in start order.
    /// How many tasks are running, without snapshotting them (cheap enough for every frame).
    pub fn active_count(&self) -> usize {
        self.inner.lists.lock().active.len()
    }

    pub fn active(&self) -> Vec<TaskSnapshot> {
        let tasks: Vec<_> = self.inner.lists.lock().active.clone();
        tasks.iter().map(|task| task.snapshot()).collect()
    }

    /// Snapshots of the finished tasks, newest first, at most 100.
    pub fn completed(&self) -> Vec<TaskSnapshot> {
        let tasks: Vec<_> = self.inner.lists.lock().completed.iter().cloned().collect();
        tasks.iter().map(|task| task.snapshot()).collect()
    }

    /// Requests cancellation of one active task; ignored for a non-cancellable task.
    pub fn cancel(&self, id: uuid::Uuid) {
        let task = self
            .inner
            .lists
            .lock()
            .active
            .iter()
            .find(|task| task.id == id)
            .cloned();
        if let Some(task) = task {
            task.cancel();
        }
    }

    /// Cancels every active task owned by `owner_key` (typically a session id).
    pub fn cancel_owned_by(&self, owner_key: &str) {
        if owner_key.is_empty() {
            return;
        }
        let tasks: Vec<_> = self.inner.lists.lock().active.clone();
        for task in tasks {
            if task.descriptor.owner_key.as_deref() == Some(owner_key) {
                task.cancel();
            }
        }
    }

    pub fn clear_completed(&self) {
        self.inner.lists.lock().completed.clear();
        self.inner.changed();
    }

    /// A counter bumped on every change of any task.
    pub fn version(&self) -> u64 {
        self.inner.version.load(Ordering::SeqCst)
    }

    /// Cancels everything still running; called at shutdown.
    pub fn shutdown(&self) {
        self.inner.shutdown.cancel();
    }
}

/// The caller's view of one task and the slot its result lands in.
pub struct TaskHandle<T> {
    shared: Arc<TaskShared>,
    slot: Arc<Mutex<Option<GgsResult<T>>>>,
}

impl<T> TaskHandle<T> {
    pub fn id(&self) -> uuid::Uuid {
        self.shared.id
    }

    pub fn correlation_id(&self) -> CorrelationId {
        self.shared.correlation_id
    }

    /// Requests cancellation; ignored when the descriptor is not cancellable or the task ended.
    pub fn cancel(&self) {
        self.shared.cancel();
    }

    /// The token handed to the work, for callers that chain cancellation.
    pub fn token(&self) -> &CancellationToken {
        &self.shared.token
    }

    pub fn state(&self) -> BackgroundTaskState {
        self.shared.state()
    }

    pub fn is_finished(&self) -> bool {
        self.state().is_finished()
    }

    /// The result, once: `None` while the task runs and after the result has been taken.
    pub fn try_take(&self) -> Option<GgsResult<T>> {
        if !self.is_finished() {
            return None;
        }
        self.slot.lock().take()
    }

    pub fn snapshot(&self) -> TaskSnapshot {
        self.shared.snapshot()
    }

    /// Blocks until the task has finished or `timeout` passes; `true` when it finished. Meant
    /// for tests and shutdown, never for the UI thread.
    pub fn wait(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut m = self.shared.mutable.lock();
        while !m.state.is_finished() {
            if self
                .shared
                .finished
                .wait_until(&mut m, deadline)
                .timed_out()
            {
                return m.state.is_finished();
            }
        }
        true
    }
}

impl<T> std::fmt::Debug for TaskHandle<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskHandle")
            .field("id", &self.shared.id)
            .field("state", &self.state())
            .finish()
    }
}

/// The context handed to the work: progress goes to the task's shared state.
struct Context {
    inner: Arc<Inner>,
    task: Arc<TaskShared>,
    last_wake: Mutex<Option<Instant>>,
}

impl TaskContext for Context {
    fn task_id(&self) -> uuid::Uuid {
        self.task.id
    }

    fn report(&self, progress: TaskProgress) {
        self.task.mutable.lock().progress = progress;
        // Bump the version every time (pollers see the latest progress) but wake the UI at most
        // every PROGRESS_WAKE_INTERVAL: a tight loop reporting per row must not flood it.
        self.inner.version.fetch_add(1, Ordering::SeqCst);
        let now = Instant::now();
        let should_wake = {
            let mut last = self.last_wake.lock();
            let due = last.is_none_or(|t| now.duration_since(t) >= PROGRESS_WAKE_INTERVAL);
            if due {
                *last = Some(now);
            }
            due
        };
        if should_wake {
            self.inner.wake();
        }
    }
}

fn execute<T>(
    inner: Arc<Inner>,
    task: Arc<TaskShared>,
    slot: Arc<Mutex<Option<GgsResult<T>>>>,
    work: impl FnOnce(&dyn TaskContext, &CancellationToken) -> GgsResult<T>,
) {
    {
        let mut m = task.mutable.lock();
        m.started = Some(Instant::now());
        m.started_at = Some(inner.clock.utc_now().with_timezone(&Local));
        m.state = BackgroundTaskState::Running;
    }
    inner.changed();
    tracing::debug!(
        target: "gogosql_core::tasks",
        "Background task {} ({}) started.",
        task.descriptor.title_key,
        task.id
    );

    let context = Context {
        inner: inner.clone(),
        task: task.clone(),
        last_wake: Mutex::new(None),
    };
    let token = task.token.clone();
    let outcome = catch_unwind(AssertUnwindSafe(|| work(&context, &token)))
        .unwrap_or_else(|panic| Err(GgsError::other(panic_message(&panic))));

    match outcome {
        Ok(value) => {
            // Notify before completing the handle: whoever sees a finished task must never see
            // one whose outcome has not been surfaced yet.
            notify_completion(&inner, &task);
            *slot.lock() = Some(Ok(value));
            complete(&inner, &task, BackgroundTaskState::Completed, None);
        }
        // A Cancelled error is a cancellation even if this task's token was not the one tripped
        // (e.g. a driver-level or nested cancellation): it is never a fault.
        Err(error) if error.is_cancelled() => {
            *slot.lock() = Some(Err(error));
            complete(&inner, &task, BackgroundTaskState::Cancelled, None);
        }
        Err(error) => {
            let detail = build_failure(&inner.reporter, &task, &error);
            inner.reporter.report_detail(detail.clone());
            *slot.lock() = Some(Err(error));
            complete(&inner, &task, BackgroundTaskState::Faulted, Some(detail));
        }
    }
}

fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    let text = panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_owned());
    format!("The task panicked: {text}")
}

/// A described failure keeps its description, re-stamped with the task's correlation id; any
/// other error is first offered to the translator chain (so a driver error reads as the engine
/// translator describes it) and otherwise becomes `Error_BackgroundTaskFailed` naming the task.
fn build_failure(reporter: &ErrorReporter, task: &TaskShared, error: &GgsError) -> ErrorDetail {
    let mut detail = match error {
        GgsError::Detailed(detail) => (**detail).clone(),
        _ => reporter
            .try_translate(error, task.correlation_id)
            .unwrap_or_else(|| {
                ErrorDetail::new("Error_BackgroundTaskFailed")
                    .arg(&task.descriptor.title_key)
                    .severity(ErrorSeverity::Error)
                    .technical(error.to_string())
            }),
    };
    detail.correlation_id = task.correlation_id;
    detail
}

fn notify_completion(inner: &Inner, task: &TaskShared) {
    if !task.descriptor.notify_on_completion {
        return;
    }
    inner.notifications.notify(Notification {
        title_key: task.descriptor.title_key.clone(),
        title_arguments: task.descriptor.title_arguments.clone(),
        message_key: Some("Notification_TaskCompleted".to_owned()),
        message_arguments: Vec::new(),
        severity: NotificationSeverity::Success,
        auto_dismiss_after: Some(Duration::from_secs(5)),
        error: None,
        correlation_id: task.correlation_id,
    });
}

fn complete(
    inner: &Inner,
    task: &Arc<TaskShared>,
    state: BackgroundTaskState,
    failure: Option<ErrorDetail>,
) {
    {
        let mut m = task.mutable.lock();
        m.elapsed = Some(
            m.started
                .map(|started| started.elapsed())
                .unwrap_or_default(),
        );
        m.finished_at = Some(inner.clock.utc_now().with_timezone(&Local));
        m.failure = failure;
        m.state = state;
    }
    {
        let mut lists = inner.lists.lock();
        lists
            .active
            .retain(|candidate| !Arc::ptr_eq(candidate, task));
        lists.completed.push_front(task.clone());
        lists.completed.truncate(COMPLETED_HISTORY_CAPACITY);
    }
    task.finished.notify_all();
    inner.changed();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FixedClock;
    use std::sync::mpsc;

    const WAIT: Duration = Duration::from_secs(10);

    fn create() -> (BackgroundTaskService, Arc<NotificationService>) {
        let clock: Arc<dyn Clock> = Arc::new(FixedClock::default());
        let notifications = Arc::new(NotificationService::with_clock(clock.clone(), 500));
        let reporter = Arc::new(ErrorReporter::new(notifications.clone()));
        (
            BackgroundTaskService::with_clock(notifications.clone(), reporter, clock),
            notifications,
        )
    }

    #[test]
    fn run_moves_task_from_active_to_completed() {
        let (service, _) = create();
        let handle = service.run(BackgroundTaskDescriptor::new("Test_Task"), |_, _| Ok(42));
        assert!(handle.wait(WAIT));
        assert!(service.active().is_empty());
        assert!(
            service
                .completed()
                .iter()
                .any(|task| task.id == handle.id())
        );
        assert_eq!(handle.state(), BackgroundTaskState::Completed);
        assert_eq!(handle.try_take().unwrap().unwrap(), 42);
        assert!(handle.try_take().is_none(), "the result is handed out once");
    }

    #[test]
    fn run_reports_progress() {
        let (service, _) = create();
        let handle = service.run(BackgroundTaskDescriptor::new("Test_Task"), |context, _| {
            context.report_fraction(0.5, Some("Step"), &[]);
            Ok(())
        });
        assert!(handle.wait(WAIT));
        let snapshot = handle.snapshot();
        assert_eq!(snapshot.progress.fraction, Some(0.5));
        assert_eq!(snapshot.progress.message_key.as_deref(), Some("Step"));
    }

    #[test]
    fn run_surfaces_failure_as_notification() {
        let (service, notifications) = create();
        let handle: TaskHandle<()> = service
            .run(BackgroundTaskDescriptor::new("Test_Task"), |_, _| {
                Err(GgsError::other("boom"))
            });
        assert!(handle.wait(WAIT));
        assert_eq!(handle.state(), BackgroundTaskState::Faulted);
        let failure = handle.snapshot().failure.expect("failure");
        assert_eq!(failure.message_key, "Error_BackgroundTaskFailed");
        assert_eq!(failure.message_arguments, vec!["Test_Task".to_owned()]);
        assert_eq!(failure.correlation_id, handle.correlation_id());
        let history = notifications.history();
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0].notification.severity,
            NotificationSeverity::Error
        );
        assert!(handle.try_take().unwrap().is_err());
    }

    #[test]
    fn a_panic_is_reported_not_lost() {
        let (service, notifications) = create();
        let handle: TaskHandle<()> = service
            .run(BackgroundTaskDescriptor::new("Test_Task"), |_, _| {
                panic!("kaboom")
            });
        assert!(handle.wait(WAIT));
        assert_eq!(handle.state(), BackgroundTaskState::Faulted);
        assert_eq!(notifications.history().len(), 1);
    }

    #[test]
    fn cancel_transitions_task_to_cancelled() {
        let (service, _) = create();
        let (started_tx, started_rx) = mpsc::channel();
        let handle: TaskHandle<()> = service.run(
            BackgroundTaskDescriptor::new("Test_Task"),
            move |_, token| {
                started_tx.send(()).unwrap();
                while !token.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(GgsError::Cancelled)
            },
        );
        started_rx.recv_timeout(WAIT).unwrap();
        handle.cancel();
        assert!(handle.wait(WAIT));
        assert_eq!(handle.state(), BackgroundTaskState::Cancelled);
    }

    #[test]
    fn cancelled_error_without_token_is_cancelled_not_faulted() {
        let (service, notifications) = create();
        let handle: TaskHandle<()> = service
            .run(BackgroundTaskDescriptor::new("Test_Task"), |_, _| {
                Err(GgsError::Cancelled)
            });
        assert!(handle.wait(WAIT));
        assert_eq!(handle.state(), BackgroundTaskState::Cancelled);
        assert!(notifications.history().is_empty());
    }

    #[test]
    fn progress_wakes_are_throttled() {
        let (service, _) = create();
        let wakes = Arc::new(AtomicU64::new(0));
        let w = wakes.clone();
        service.set_waker(Box::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        let handle = service.run(BackgroundTaskDescriptor::new("Test_Task"), |context, _| {
            for i in 0..1000 {
                context.report_fraction(i as f64 / 1000.0, None, &[]);
            }
            Ok(())
        });
        assert!(handle.wait(WAIT));
        assert!(
            wakes.load(Ordering::SeqCst) < 50,
            "too many wakes: {}",
            wakes.load(Ordering::SeqCst)
        );
        assert_eq!(handle.snapshot().progress.fraction, Some(0.999));
    }

    #[test]
    fn run_honours_non_cancellable_descriptor() {
        let (service, _) = create();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let handle = service.run(
            BackgroundTaskDescriptor::new("Test_Task").not_cancellable(),
            move |_, token| {
                go_rx.recv_timeout(WAIT).ok();
                token.check()
            },
        );
        handle.cancel();
        go_tx.send(()).unwrap();
        assert!(handle.wait(WAIT));
        assert_eq!(handle.state(), BackgroundTaskState::Completed);
    }

    #[test]
    fn cancel_owned_by_reaches_only_that_owner() {
        let (service, _) = create();
        let spin = |_: &dyn TaskContext, token: &CancellationToken| -> GgsResult<()> {
            let deadline = Instant::now() + WAIT;
            while !token.is_cancelled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            token.check()
        };
        let mine = service.run(BackgroundTaskDescriptor::new("A").owner("session-1"), spin);
        let theirs = service.run(BackgroundTaskDescriptor::new("B").owner("session-2"), spin);
        service.cancel_owned_by("session-1");
        assert!(mine.wait(WAIT));
        assert_eq!(mine.state(), BackgroundTaskState::Cancelled);
        assert!(!theirs.is_finished());
        service.cancel(theirs.id());
        assert!(theirs.wait(WAIT));
        assert_eq!(service.completed().len(), 2);
        service.clear_completed();
        assert!(service.completed().is_empty());
    }

    #[test]
    fn completion_is_notified_when_asked() {
        let (service, notifications) = create();
        let handle = service.run(
            BackgroundTaskDescriptor::new("Test_Task").notify(),
            |_, _| Ok(()),
        );
        assert!(handle.wait(WAIT));
        let history = notifications.history();
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0].notification.message_key.as_deref(),
            Some("Notification_TaskCompleted")
        );
        assert_eq!(
            history[0].notification.severity,
            NotificationSeverity::Success
        );
    }
}
