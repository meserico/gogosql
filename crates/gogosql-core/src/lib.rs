//! Engine-agnostic application services: the event bus, the notification centre, the background
//! task scheduler, the error reporter, application paths, logging and the clock.
//!
//! An immediate-mode UI has no bindings, so each service here keeps
//! its state behind a lock, exposes snapshots, and bumps a `version()` counter on every change so
//! the UI can tell cheaply whether to rebuild what it shows.

pub mod clock;
pub mod errors;
pub mod events;
pub mod logging;
pub mod notifications;
pub mod paths;
pub mod tasks;

pub use clock::{Clock, FixedClock, SystemClock};
pub use errors::{ErrorReporter, FallbackExceptionTranslator};
pub use events::{EventBus, Subscription};
pub use logging::{LoggingGuard, init_logging};
pub use notifications::NotificationService;
pub use paths::{AppPaths, ShellEnvironment};
pub use tasks::{BackgroundTaskService, TaskHandle, TaskSnapshot};

/// A callback the services call after every change, so the UI can request a repaint.
pub type Waker = Box<dyn Fn() + Send + Sync>;
