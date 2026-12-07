//! Stop and command timeout for the drivers, in one place.
//!
//! Every driver bounds a call that reaches the engine the same way: an `interrupt` (a cancel
//! request, a `KILL QUERY`, an interrupt handle, `SQLCancel`, a socket shutdown) fires when the
//! user presses Stop or when the timeout elapses, and never after the call is over.

use gogosql_abstractions::{CancellationToken, GgsError, GgsResult};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// SQLSTATE reported when a command is cancelled by its timeout ("query canceled").
pub const TIMEOUT_SQLSTATE: &str = "57014";

/// Interrupts the running command when the token is cancelled or the timeout elapses, and stops
/// doing so as soon as the command is over.
///
/// Both the cancel callback and the timer interrupt only while `running` is held and true, and
/// [`CancelWatch::finish`] clears it under the same lock: once `finish` returns, no interrupt
/// for this command is still on its way to hit the next one (or a cursor kept open).
pub struct CancelWatch {
    registration: u64,
    stop: Option<mpsc::Sender<()>>,
    timed_out: Arc<AtomicBool>,
    running: Arc<Mutex<bool>>,
    timeout_seconds: u32,
}

impl CancelWatch {
    /// Starts watching `cancel` and, when `timeout_seconds > 0`, a timer.
    pub fn start(
        cancel: &CancellationToken,
        timeout_seconds: u32,
        interrupt: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let running = Arc::new(Mutex::new(true));
        let interrupt = Arc::new(interrupt);
        let guarded = {
            let running = running.clone();
            let interrupt = interrupt.clone();
            move || {
                let running = running.lock();
                if *running {
                    interrupt();
                }
            }
        };
        let registration = cancel.on_cancel(guarded);
        let timed_out = Arc::new(AtomicBool::new(false));
        let stop = (timeout_seconds > 0).then(|| {
            let (tx, rx) = mpsc::channel::<()>();
            let flag = timed_out.clone();
            let running = running.clone();
            std::thread::spawn(move || {
                if let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_secs(u64::from(timeout_seconds)))
                {
                    let running = running.lock();
                    if *running {
                        flag.store(true, Ordering::SeqCst);
                        interrupt();
                    }
                }
            });
            tx
        });
        Self {
            registration,
            stop,
            timed_out,
            running,
            timeout_seconds,
        }
    }

    /// Stops watching; whether the timeout fired while the command ran.
    pub fn finish(mut self, cancel: &CancellationToken) -> bool {
        *self.running.lock() = false;
        cancel.unregister(self.registration);
        drop(self.stop.take());
        self.timed_out.load(Ordering::SeqCst)
    }

    /// Stops watching and maps a failed `outcome`: [`GgsError::Cancelled`] after Stop, the
    /// [`timeout_error`] after the timeout, the error itself otherwise.
    pub fn conclude<T>(self, cancel: &CancellationToken, outcome: GgsResult<T>) -> GgsResult<T> {
        let seconds = self.timeout_seconds;
        let timed_out = self.finish(cancel);
        map_outcome(outcome, cancel, timed_out, seconds)
    }
}

/// How a failed call reads once Stop or the timeout is known.
pub fn map_outcome<T>(
    outcome: GgsResult<T>,
    cancel: &CancellationToken,
    timed_out: bool,
    timeout_seconds: u32,
) -> GgsResult<T> {
    match outcome {
        Err(_) if cancel.is_cancelled() => Err(GgsError::Cancelled),
        Err(_) if timed_out => Err(timeout_error(timeout_seconds)),
        outcome => outcome,
    }
}

/// Runs `call` under a [`CancelWatch`]: **Decorator** (GoF) over every call that reaches the
/// engine, so Stop and the timeout bound each of them and their errors read the same way.
pub fn guarded<T>(
    cancel: &CancellationToken,
    timeout_seconds: u32,
    interrupt: impl Fn() + Send + Sync + 'static,
    call: impl FnOnce() -> GgsResult<T>,
) -> GgsResult<T> {
    let watch = CancelWatch::start(cancel, timeout_seconds, interrupt);
    let outcome = call();
    watch.conclude(cancel, outcome)
}

/// The error of a command cancelled by its timeout, the same for every engine.
pub fn timeout_error(seconds: u32) -> GgsError {
    GgsError::Database {
        message: format!("The command did not finish within {seconds} seconds and was cancelled."),
        sql_state: Some(TIMEOUT_SQLSTATE.into()),
        engine_code: None,
        position: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn no_interrupt_after_finish() {
        let cancel = CancellationToken::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let watch = CancelWatch::start(&cancel, 1, move || {
            h.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!watch.finish(&cancel));
        cancel.cancel();
        std::thread::sleep(Duration::from_millis(1300));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn timeout_interrupts_and_maps_the_error() {
        let cancel = CancellationToken::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let outcome: GgsResult<()> = guarded(
            &cancel,
            1,
            move || {
                h.fetch_add(1, Ordering::SeqCst);
            },
            || {
                std::thread::sleep(Duration::from_millis(1300));
                Err(GgsError::database("interrupted"))
            },
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        match outcome {
            Err(GgsError::Database { sql_state, .. }) => {
                assert_eq!(sql_state.as_deref(), Some(TIMEOUT_SQLSTATE))
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn stop_maps_to_cancelled() {
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        let outcome: GgsResult<()> = guarded(
            &cancel,
            0,
            || {},
            move || {
                c.cancel();
                Err(GgsError::database("interrupted"))
            },
        );
        assert!(matches!(outcome, Err(GgsError::Cancelled)));
    }
}
