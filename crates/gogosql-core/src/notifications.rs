//! The in-memory notification centre with a bounded history.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gogosql_abstractions::{Notification, NotificationEntry};
use parking_lot::Mutex;

use crate::{Clock, SystemClock, Waker};

/// The number of entries kept by default.
pub const DEFAULT_CAPACITY: usize = 500;

#[derive(Default)]
struct State {
    /// Newest first.
    entries: VecDeque<NotificationEntry>,
    unread: usize,
    /// Entries posted since the last [`NotificationService::drain_new`], oldest first.
    fresh: VecDeque<NotificationEntry>,
    /// The history shared with readers, built on first read after a change.
    snapshot: Option<Arc<[NotificationEntry]>>,
}

/// Keeps every notification, newest first, up to a capacity; the UI reads snapshots and shows
/// toasts for what [`NotificationService::drain_new`] hands it.
pub struct NotificationService {
    state: Mutex<State>,
    clock: Arc<dyn Clock>,
    capacity: usize,
    version: AtomicU64,
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Default for NotificationService {
    fn default() -> Self {
        Self::new()
    }
}

impl NotificationService {
    /// A service on the system clock with the default capacity of 500.
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock), DEFAULT_CAPACITY)
    }

    /// A service with an explicit clock and capacity; a capacity below one is raised to one.
    pub fn with_clock(clock: Arc<dyn Clock>, capacity: usize) -> Self {
        Self {
            state: Mutex::new(State::default()),
            clock,
            capacity: capacity.max(1),
            version: AtomicU64::new(0),
            waker: Mutex::new(None),
        }
    }

    /// Sets the callback run after every change (the UI requests a repaint from it).
    pub fn set_waker(&self, waker: Waker) {
        *self.waker.lock() = Some(Arc::from(waker));
    }

    /// Posts a notification and returns the entry it became.
    pub fn notify(&self, notification: Notification) -> NotificationEntry {
        let entry = NotificationEntry {
            id: uuid::Uuid::new_v4(),
            notification,
            timestamp: self.clock.utc_now().with_timezone(&chrono::Local),
            is_read: false,
        };
        self.edit(|state| {
            state.entries.push_front(entry.clone());
            state.unread += 1;
            // Trim from the oldest end; an unread entry that falls off no longer counts.
            while state.entries.len() > self.capacity {
                if let Some(removed) = state.entries.pop_back()
                    && !removed.is_read
                {
                    state.unread = state.unread.saturating_sub(1);
                }
            }
            state.fresh.push_back(entry.clone());
            // Toasts nobody drained are not worth keeping beyond the history itself.
            while state.fresh.len() > self.capacity {
                state.fresh.pop_front();
            }
            true
        });
        entry
    }

    /// Every retained entry, newest first.
    pub fn history(&self) -> Vec<NotificationEntry> {
        self.state.lock().entries.iter().cloned().collect()
    }

    /// The history, newest first, shared: built once per change, so a panel drawn every frame
    /// costs one reference count, not a copy of every entry.
    pub fn snapshot(&self) -> Arc<[NotificationEntry]> {
        let mut state = self.state.lock();
        if let Some(snapshot) = &state.snapshot {
            return snapshot.clone();
        }
        let snapshot: Arc<[NotificationEntry]> = state.entries.iter().cloned().collect();
        state.snapshot = Some(snapshot.clone());
        snapshot
    }

    /// Whether the history holds nothing.
    pub fn is_empty(&self) -> bool {
        self.state.lock().entries.is_empty()
    }

    pub fn unread_count(&self) -> usize {
        self.state.lock().unread
    }

    /// Marks one entry read; marking it twice counts once.
    pub fn mark_as_read(&self, id: uuid::Uuid) {
        self.edit(
            |state| match state.entries.iter_mut().find(|entry| entry.id == id) {
                Some(entry) if !entry.is_read => {
                    entry.is_read = true;
                    state.unread = state.unread.saturating_sub(1);
                    true
                }
                _ => false,
            },
        );
    }

    pub fn mark_all_as_read(&self) {
        self.edit(|state| {
            for entry in state.entries.iter_mut() {
                entry.is_read = true;
            }
            state.unread = 0;
            true
        });
    }

    pub fn clear(&self) {
        self.edit(|state| {
            state.entries.clear();
            state.fresh.clear();
            state.unread = 0;
            true
        });
    }

    /// A counter bumped on every change.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// The entries posted since the previous call, oldest first: what the UI shows as toasts.
    pub fn drain_new(&self) -> Vec<NotificationEntry> {
        self.state.lock().fresh.drain(..).collect()
    }

    /// Every change goes through here: `edit` (which says whether it changed anything), the
    /// shared snapshot dropped and the version bumped all under one lock, so no reader can see
    /// the new version with the old snapshot or the reverse. The waker runs after the lock.
    fn edit(&self, edit: impl FnOnce(&mut State) -> bool) {
        {
            let mut state = self.state.lock();
            if !edit(&mut state) {
                return;
            }
            state.snapshot = None;
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        let waker = self.waker.lock().clone();
        if let Some(waker) = waker {
            waker();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FixedClock;
    use gogosql_abstractions::NotificationSeverity;

    fn service(capacity: usize) -> NotificationService {
        NotificationService::with_clock(Arc::new(FixedClock::default()), capacity)
    }

    fn notification(title: &str) -> Notification {
        Notification::new(title, NotificationSeverity::Error)
    }

    #[test]
    fn notify_adds_entry_and_increments_unread_count() {
        let service = service(500);
        let entry = service.notify(notification("Notification_Error"));
        assert_eq!(service.history(), vec![entry]);
        assert_eq!(service.unread_count(), 1);
    }

    #[test]
    fn notify_keeps_newest_entry_first() {
        let service = service(500);
        service.notify(notification("First"));
        let second = service.notify(notification("Second"));
        assert_eq!(service.history()[0], second);
    }

    #[test]
    fn mark_as_read_decrements_unread_count_only_once() {
        let service = service(500);
        let entry = service.notify(notification("Notification_Error"));
        service.notify(notification("Other"));
        let before = service.snapshot();
        assert!(std::sync::Arc::ptr_eq(&before, &service.snapshot()));
        service.mark_as_read(entry.id);
        service.mark_as_read(entry.id);
        assert_eq!(service.unread_count(), 1);
        assert!(!before.iter().any(|e| e.is_read));
        assert!(service.snapshot().iter().any(|e| e.is_read));
        assert!(
            service
                .history()
                .iter()
                .find(|e| e.id == entry.id)
                .unwrap()
                .is_read
        );
    }

    /// Audit cycle 17: the snapshot and the version change together, and a change that changes
    /// nothing moves neither.
    #[test]
    fn snapshot_and_version_move_together() {
        let service = service(500);
        let entry = service.notify(notification("A"));
        let (version, before) = (service.version(), service.snapshot());
        service.mark_as_read(uuid::Uuid::new_v4());
        assert_eq!(service.version(), version);
        assert!(Arc::ptr_eq(&before, &service.snapshot()));
        service.mark_as_read(entry.id);
        assert!(service.version() > version);
        assert!(service.snapshot()[0].is_read);
    }

    #[test]
    fn notify_trims_history_to_capacity() {
        let service = service(2);
        service.notify(notification("A"));
        service.notify(notification("B"));
        service.notify(notification("C"));
        assert_eq!(service.history().len(), 2);
        assert_eq!(service.unread_count(), 2);
    }

    #[test]
    fn clear_removes_everything() {
        let service = service(500);
        service.notify(notification("A"));
        service.clear();
        assert!(service.history().is_empty());
        assert!(service.is_empty());
        assert!(service.snapshot().is_empty());
        assert_eq!(service.unread_count(), 0);
    }

    #[test]
    fn drain_new_hands_each_entry_out_once_and_version_moves() {
        let service = service(500);
        let before = service.version();
        service.notify(notification("A"));
        service.notify(notification("B"));
        assert!(service.version() > before);
        let drained = service.drain_new();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].notification.title_key, "A");
        assert!(service.drain_new().is_empty());
        service.mark_all_as_read();
        assert_eq!(service.unread_count(), 0);
    }
}
