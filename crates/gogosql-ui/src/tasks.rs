//! A handle on background work as an immediate-mode view sees it: polled once per frame until
//! the result lands. The work itself always runs on `gogosql_core::BackgroundTaskService`, so it
//! appears in the Task Center, can be cancelled there, and a failure is reported once, by the
//! service.

use gogosql_abstractions::{BackgroundTaskState, GgsResult};
use gogosql_core::TaskHandle;

/// Work in flight.
pub struct Pending<T> {
    handle: TaskHandle<T>,
}

impl<T> Pending<T> {
    pub fn new(handle: TaskHandle<T>) -> Self {
        Self { handle }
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
