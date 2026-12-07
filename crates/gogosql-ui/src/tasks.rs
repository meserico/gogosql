//! A handle on background work as an immediate-mode view sees it: polled once per frame until
//! the result lands. The work itself always runs on `gogosql_core::BackgroundTaskService`, so it
//! appears in the Task Center, can be cancelled there, and a failure is reported once, by the
//! service.

use gogosql_abstractions::{BackgroundTaskState, GgsResult};
use gogosql_core::TaskHandle;

/// Work in flight, owned by the view that started it.
///
/// **Proxy** (GoF): stands in for the task handle and owns its lifetime. Dropping a `Pending`
/// whose work is still running cancels it (a no-op once the work ended or when the task is not
/// cancellable), so replacing or discarding a slot never leaves stale work keeping a session
/// busy. Fire-and-forget work calls [`Pending::detach`] instead.
pub struct Pending<T> {
    handle: TaskHandle<T>,
    detached: bool,
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        if !self.detached {
            self.handle.cancel();
        }
    }
}

impl<T> Pending<T> {
    pub fn new(handle: TaskHandle<T>) -> Self {
        Self {
            handle,
            detached: false,
        }
    }

    /// Lets the work run to its end with nobody polling it: the service still reports a
    /// failure once.
    pub fn detach(mut self) {
        self.detached = true;
    }

    /// The result once the work has finished; `None` while it runs (and after it was taken).
    pub fn poll(&self) -> Option<GgsResult<T>> {
        self.handle.try_take()
    }

    pub fn cancel(&self) {
        self.handle.cancel();
    }

    pub fn id(&self) -> uuid::Uuid {
        self.handle.id()
    }

    pub fn state(&self) -> BackgroundTaskState {
        self.handle.state()
    }

    pub fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }
}

/// Polls an optional pending slot: when its work has finished the slot is emptied and the
/// result returned.
pub fn take_finished<T>(slot: &mut Option<Pending<T>>) -> Option<GgsResult<T>> {
    let result = slot.as_ref()?.poll()?;
    *slot = None;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::BackgroundTaskDescriptor;
    use gogosql_core::{BackgroundTaskService, ErrorReporter, NotificationService};
    use std::sync::Arc;
    use std::time::Duration;

    fn service() -> BackgroundTaskService {
        let notifications = Arc::new(NotificationService::new());
        let reporter = Arc::new(ErrorReporter::new(notifications.clone()));
        BackgroundTaskService::new(notifications, reporter)
    }

    /// Work that runs until its token is cancelled; it reports whether it was.
    fn until_cancelled(
        tasks: &BackgroundTaskService,
    ) -> (Pending<()>, Arc<std::sync::atomic::AtomicBool>) {
        let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = seen.clone();
        let handle = tasks.run(BackgroundTaskDescriptor::new("t"), move |_, cancel| {
            for _ in 0..500 {
                if cancel.is_cancelled() {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        });
        (Pending::new(handle), seen)
    }

    #[test]
    fn dropping_pending_work_cancels_it_and_detach_does_not() {
        let tasks = service();
        let (pending, seen) = until_cancelled(&tasks);
        drop(pending);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !seen.load(std::sync::atomic::Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "not cancelled on drop"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let (pending, seen) = until_cancelled(&tasks);
        pending.detach();
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !seen.load(std::sync::atomic::Ordering::SeqCst),
            "detached work kept going"
        );
        tasks.shutdown();
    }
}
