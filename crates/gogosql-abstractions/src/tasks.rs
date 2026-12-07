//! Background work: the descriptor shown in the task centre and the cancellation token every
//! long operation takes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BackgroundTaskCategory {
    #[default]
    General,
    Connection,
    Query,
    Metadata,
    Import,
    Export,
    Ddl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackgroundTaskState {
    Pending,
    Running,
    Completed,
    Cancelled,
    Faulted,
}

impl BackgroundTaskState {
    pub fn key(self) -> &'static str {
        match self {
            Self::Pending => "TaskState_Pending",
            Self::Running => "TaskState_Running",
            Self::Completed => "TaskState_Completed",
            Self::Cancelled => "TaskState_Cancelled",
            Self::Faulted => "TaskState_Faulted",
        }
    }
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Faulted)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundTaskDescriptor {
    pub title_key: String,
    pub title_arguments: Vec<String>,
    pub category: BackgroundTaskCategory,
    pub is_cancellable: bool,
    pub notify_on_completion: bool,
    /// Owning scope, typically a session id, for bulk cancellation.
    pub owner_key: Option<String>,
}

impl BackgroundTaskDescriptor {
    pub fn new(title_key: impl Into<String>) -> Self {
        Self {
            title_key: title_key.into(),
            title_arguments: Vec::new(),
            category: BackgroundTaskCategory::General,
            is_cancellable: true,
            notify_on_completion: false,
            owner_key: None,
        }
    }
    pub fn category(mut self, c: BackgroundTaskCategory) -> Self {
        self.category = c;
        self
    }
    pub fn owner(mut self, key: impl Into<String>) -> Self {
        self.owner_key = Some(key.into());
        self
    }
    pub fn args(mut self, args: &[&dyn ToString]) -> Self {
        self.title_arguments = args.iter().map(|a| a.to_string()).collect();
        self
    }
    pub fn notify(mut self) -> Self {
        self.notify_on_completion = true;
        self
    }
    pub fn not_cancellable(mut self) -> Self {
        self.is_cancellable = false;
        self
    }
}

/// A progress snapshot; a `None` fraction is indeterminate.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskProgress {
    pub fraction: Option<f64>,
    pub message_key: Option<String>,
    pub message_arguments: Vec<String>,
}

/// A callback run when a token is cancelled.
type CancelCallback = Box<dyn Fn() + Send + Sync>;

/// A cooperative cancellation flag, cloned into every piece of work. Drivers that can cancel a
/// running command register a callback through [`CancellationToken::on_cancel`].
#[derive(Clone, Default)]
pub struct CancellationToken {
    inner: Arc<TokenInner>,
}

#[derive(Default)]
struct TokenInner {
    cancelled: AtomicBool,
    callbacks: parking_lot_free::Mutex<Vec<(u64, CancelCallback)>>,
    next_id: std::sync::atomic::AtomicU64,
    parent: Option<CancellationToken>,
    /// The id of the callback registered on `parent`, removed when this token goes away so a
    /// long-lived parent does not accumulate dead callbacks.
    parent_registration: std::sync::atomic::AtomicU64,
}

impl Drop for TokenInner {
    fn drop(&mut self) {
        if let Some(parent) = &self.parent {
            let id = *self.parent_registration.get_mut();
            if id != 0 {
                parent.unregister(id);
            }
        }
    }
}

impl std::fmt::Debug for CancellationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CancellationToken({})", self.is_cancelled())
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// A token that is cancelled when either it or `parent` is.
    pub fn child_of(parent: &CancellationToken) -> Self {
        let child = Self {
            inner: Arc::new(TokenInner {
                cancelled: AtomicBool::new(false),
                callbacks: Default::default(),
                next_id: Default::default(),
                parent: Some(parent.clone()),
                parent_registration: Default::default(),
            }),
        };
        let weak = Arc::downgrade(&child.inner);
        let id = parent.on_cancel(move || {
            if let Some(inner) = weak.upgrade() {
                CancellationToken { inner }.cancel();
            }
        });
        child.inner.parent_registration.store(id, Ordering::SeqCst);
        child
    }

    pub fn none() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        if self.inner.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        let callbacks = std::mem::take(&mut *self.inner.callbacks.lock());
        for (_, cb) in callbacks {
            cb();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
            || self.inner.parent.as_ref().is_some_and(|p| p.is_cancelled())
    }

    /// Fails with [`crate::GgsError::Cancelled`] when cancelled.
    pub fn check(&self) -> crate::GgsResult<()> {
        if self.is_cancelled() {
            Err(crate::GgsError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Registers a callback run once on cancellation (immediately if already cancelled).
    /// Returns a registration id for [`CancellationToken::unregister`].
    pub fn on_cancel(&self, callback: impl Fn() + Send + Sync + 'static) -> u64 {
        // The check and the push happen under the lock `cancel` takes after setting the flag, so a
        // concurrent cancel either sees this callback or this call sees the flag: never neither.
        let mut callbacks = self.inner.callbacks.lock();
        if self.is_cancelled() {
            drop(callbacks);
            callback();
            return 0;
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        callbacks.push((id, Box::new(callback)));
        id
    }

    /// How many callbacks are registered (diagnostics and tests).
    pub fn registered_callbacks(&self) -> usize {
        self.inner.callbacks.lock().len()
    }

    pub fn unregister(&self, id: u64) {
        self.inner.callbacks.lock().retain(|(i, _)| *i != id);
    }
}

/// The ambient context handed to background work.
pub trait TaskContext: Send + Sync {
    fn task_id(&self) -> uuid::Uuid;
    fn report(&self, progress: TaskProgress);
    fn report_fraction(&self, fraction: f64, message_key: Option<&str>, args: &[String]) {
        self.report(TaskProgress {
            fraction: Some(fraction.clamp(0.0, 1.0)),
            message_key: message_key.map(str::to_string),
            message_arguments: args.to_vec(),
        });
    }
}

/// A context that reports nowhere, for work run outside the task centre and for tests.
pub struct NullTaskContext;

impl TaskContext for NullTaskContext {
    fn task_id(&self) -> uuid::Uuid {
        uuid::Uuid::nil()
    }
    fn report(&self, _progress: TaskProgress) {}
}

/// A minimal mutex so this crate needs no lock crate; poisoning is ignored on purpose, since a
/// panic in a callback must not wedge cancellation.
mod parking_lot_free {
    pub struct Mutex<T>(std::sync::Mutex<T>);
    impl<T: Default> Default for Mutex<T> {
        fn default() -> Self {
            Self(std::sync::Mutex::new(T::default()))
        }
    }
    impl<T> Mutex<T> {
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_follows_parent() {
        let parent = CancellationToken::new();
        let child = CancellationToken::child_of(&parent);
        assert!(!child.is_cancelled());
        parent.cancel();
        assert!(child.is_cancelled());
    }

    #[test]
    fn callbacks_fire_once() {
        let t = CancellationToken::new();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        t.on_cancel(move || {
            h.fetch_add(1, Ordering::SeqCst);
        });
        t.cancel();
        t.cancel();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropped_child_unregisters_from_parent() {
        let parent = CancellationToken::new();
        for _ in 0..100 {
            let c = CancellationToken::child_of(&parent);
            let _c2 = c.clone();
        }
        assert_eq!(parent.registered_callbacks(), 0);
        let live = CancellationToken::child_of(&parent);
        assert_eq!(parent.registered_callbacks(), 1);
        parent.cancel();
        assert!(live.is_cancelled());
    }

    #[test]
    fn on_cancel_never_lost_under_race() {
        for _ in 0..200 {
            let t = CancellationToken::new();
            let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let t2 = t.clone();
            let th = std::thread::spawn(move || t2.cancel());
            let h = hits.clone();
            t.on_cancel(move || {
                h.fetch_add(1, Ordering::SeqCst);
            });
            th.join().unwrap();
            assert_eq!(hits.load(Ordering::SeqCst), 1);
        }
    }
}
