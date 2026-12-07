//! The application event bus.
//!
//! **Observer / Mediator** (GoF): publishers and subscribers know only the event type, never each
//! other. The bus holds each handler strongly until its [`Subscription`] guard is dropped:
//! dropping the guard unsubscribes. The guard holds only a weak reference to the bus, so a
//! subscriber never keeps the bus alive.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use parking_lot::Mutex;

type Handler = Arc<dyn Fn(&dyn Any) + Send + Sync>;

#[derive(Default)]
struct Registry {
    next_id: u64,
    handlers: HashMap<TypeId, Vec<(u64, Handler)>>,
}

/// Routes events by their Rust type to every live subscriber of that type.
#[derive(Clone, Default)]
pub struct EventBus {
    registry: Arc<Mutex<Registry>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Delivers `event` to every subscriber of `E`, synchronously, on the calling thread.
    ///
    /// The handler list is copied before the calls, so a handler may subscribe, unsubscribe or
    /// publish again without deadlocking the bus.
    pub fn publish<E: Any + Send + Sync + Clone>(&self, event: E) {
        let handlers: Vec<Handler> = {
            let registry = self.registry.lock();
            match registry.handlers.get(&TypeId::of::<E>()) {
                Some(list) => list.iter().map(|(_, handler)| handler.clone()).collect(),
                None => return,
            }
        };
        for handler in handlers {
            handler(&event);
        }
    }

    /// Subscribes to events of type `E` until the returned guard is dropped.
    #[must_use = "dropping the subscription unsubscribes immediately"]
    pub fn subscribe<E: Any + Send + Sync + Clone>(
        &self,
        handler: impl Fn(&E) + Send + Sync + 'static,
    ) -> Subscription {
        let erased: Handler = Arc::new(move |event: &dyn Any| {
            if let Some(event) = event.downcast_ref::<E>() {
                handler(event);
            }
        });
        let mut registry = self.registry.lock();
        registry.next_id += 1;
        let id = registry.next_id;
        registry
            .handlers
            .entry(TypeId::of::<E>())
            .or_default()
            .push((id, erased));
        Subscription {
            registry: Arc::downgrade(&self.registry),
            type_id: TypeId::of::<E>(),
            id,
        }
    }

    /// The number of live subscribers of `E`.
    pub fn subscriber_count<E: Any>(&self) -> usize {
        self.registry
            .lock()
            .handlers
            .get(&TypeId::of::<E>())
            .map_or(0, Vec::len)
    }
}

/// Keeps one subscription alive; dropping it unsubscribes.
pub struct Subscription {
    registry: Weak<Mutex<Registry>>,
    type_id: TypeId,
    id: u64,
}

impl Subscription {
    /// Unsubscribes now (same as dropping).
    pub fn unsubscribe(self) {}
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            let mut registry = registry.lock();
            if let Some(list) = registry.handlers.get_mut(&self.type_id) {
                list.retain(|(id, _)| *id != self.id);
                if list.is_empty() {
                    registry.handlers.remove(&self.type_id);
                }
            }
        }
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("id", &self.id)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    struct Saved(u32);
    #[derive(Clone)]
    struct Other;

    #[test]
    fn delivers_by_type_and_stops_after_drop() {
        let bus = EventBus::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let subscription = bus.subscribe(move |event: &Saved| {
            h.fetch_add(event.0 as usize, Ordering::SeqCst);
        });
        bus.publish(Saved(2));
        bus.publish(Other);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        drop(subscription);
        bus.publish(Saved(5));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(bus.subscriber_count::<Saved>(), 0);
    }

    #[test]
    fn a_handler_may_publish_again() {
        let bus = EventBus::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let inner_bus = bus.clone();
        let _a = bus.subscribe(move |_: &Saved| inner_bus.publish(Other));
        let h = hits.clone();
        let _b = bus.subscribe(move |_: &Other| {
            h.fetch_add(1, Ordering::SeqCst);
        });
        bus.publish(Saved(1));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}
