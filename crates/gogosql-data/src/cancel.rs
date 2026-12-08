//! Stop and command timeout for the drivers, in one place.
//!
//! Every driver bounds a call that reaches the engine the same way: an `interrupt` (a cancel
//! request, a `KILL QUERY`, an interrupt handle, `SQLCancel`, a socket shutdown) fires when the
//! user presses Stop or when the timeout elapses, and never after the call is over.

use gogosql_abstractions::{CancellationToken, GgsError, GgsResult};
use parking_lot::Mutex;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak, mpsc};
use std::time::{Duration, Instant};

/// SQLSTATE reported when a command is cancelled by its timeout ("query canceled").
pub const TIMEOUT_SQLSTATE: &str = "57014";

/// How many background threads send interrupts. An interrupt can be a network round trip (a
/// cancel request, a new connection for `KILL QUERY`), so it never runs on the thread that
/// pressed Stop; a few workers keep one hung server from delaying the interrupts of the others.
const INTERRUPT_WORKERS: usize = 4;

/// One watched command: the interrupt, whether the command still runs, whether the timeout fired.
struct Watched {
    running: Mutex<bool>,
    timed_out: AtomicBool,
    interrupt: Box<dyn Fn() + Send + Sync>,
}

impl Watched {
    /// Sends the interrupt if the command still runs. Holding `running` while it runs is what
    /// makes [`CancelWatch::finish`] wait for an interrupt already on its way.
    fn fire(&self, by_timeout: bool) {
        let running = self.running.lock();
        if *running {
            if by_timeout {
                self.timed_out.store(true, Ordering::SeqCst);
            }
            (self.interrupt)();
        }
    }
}

/// A request handed to the watchdog thread.
enum Request {
    /// Fire the interrupt now (Stop).
    Interrupt(Arc<Watched>),
    /// Fire the interrupt at the deadline unless the command is over by then.
    Arm(Instant, Weak<Watched>),
}

/// The watchdog: **Singleton** (GoF) that owns every timeout and every interrupt. One timer
/// thread keeps a deadline heap, and a small fixed pool sends the interrupts, so neither Stop
/// (called on the interface thread) nor a script of thousands of statements with a timeout
/// spawns a thread per command.
struct Watchdog {
    timer: Mutex<Option<mpsc::Sender<Request>>>,
}

fn watchdog() -> &'static Watchdog {
    static WATCHDOG: OnceLock<Watchdog> = OnceLock::new();
    WATCHDOG.get_or_init(|| Watchdog {
        timer: Mutex::new(spawn_watchdog()),
    })
}

/// Starts the timer thread and the interrupt workers; `None` when the system refuses threads,
/// in which case interrupts run on the caller's thread (a degraded but still correct path).
fn spawn_watchdog() -> Option<mpsc::Sender<Request>> {
    let (work_tx, work_rx) = mpsc::channel::<(Arc<Watched>, bool)>();
    let work_rx = Arc::new(Mutex::new(work_rx));
    let mut workers = 0;
    for index in 0..INTERRUPT_WORKERS {
        let rx = work_rx.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("gogosql-interrupt-{index}"))
            .spawn(move || {
                loop {
                    let next = rx.lock().recv();
                    match next {
                        Ok((watched, by_timeout)) => watched.fire(by_timeout),
                        Err(_) => break,
                    }
                }
            });
        if spawned.is_ok() {
            workers += 1;
        }
    }
    if workers == 0 {
        return None;
    }
    let (tx, rx) = mpsc::channel::<Request>();
    std::thread::Builder::new()
        .name("gogosql-watchdog".into())
        .spawn(move || run_timer(&rx, &work_tx))
        .ok()?;
    Some(tx)
}

/// The timer loop: a min-heap of deadlines; an entry whose command is over (its `Weak` no
/// longer upgrades) is simply dropped when it comes due.
fn run_timer(rx: &mpsc::Receiver<Request>, work: &mpsc::Sender<(Arc<Watched>, bool)>) {
    let mut heap: BinaryHeap<Reverse<(Instant, u64)>> = BinaryHeap::new();
    let mut entries: std::collections::HashMap<u64, Weak<Watched>> = Default::default();
    let mut next_id = 0u64;
    loop {
        let now = Instant::now();
        while let Some(Reverse((deadline, id))) = heap.peek().copied() {
            if deadline > now {
                break;
            }
            heap.pop();
            if let Some(watched) = entries.remove(&id).and_then(|w| w.upgrade())
                && let Err(mpsc::SendError((watched, _))) = work.send((watched, true))
            {
                watched.fire(true);
            }
        }
        let request = match heap.peek() {
            Some(Reverse((deadline, _))) => {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(request) => request,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            None => match rx.recv() {
                Ok(request) => request,
                Err(_) => return,
            },
        };
        match request {
            Request::Interrupt(watched) => {
                if let Err(mpsc::SendError((watched, _))) = work.send((watched, false)) {
                    watched.fire(false);
                }
            }
            Request::Arm(deadline, weak) => {
                next_id += 1;
                heap.push(Reverse((deadline, next_id)));
                entries.insert(next_id, weak);
                // Keep the heap bounded by the commands still running.
                if entries.len() > 1024 {
                    entries.retain(|_, w| w.strong_count() > 0);
                    heap.retain(|Reverse((_, id))| entries.contains_key(id));
                }
            }
        }
    }
}

impl Watchdog {
    fn send(&self, request: Request) {
        let sent = match &*self.timer.lock() {
            Some(tx) => match tx.send(request) {
                Ok(()) => return,
                Err(mpsc::SendError(request)) => request,
            },
            None => request,
        };
        // No watchdog thread: fall back to the caller's thread.
        match sent {
            Request::Interrupt(watched) => watched.fire(false),
            Request::Arm(..) => {}
        }
    }
}

/// Interrupts the running command when the token is cancelled or the timeout elapses, and stops
/// doing so as soon as the command is over.
///
/// The cancel callback only queues the interrupt for the watchdog, so Stop returns at once even
/// when the interrupt needs a network round trip. The interrupt runs only while `running` is
/// held and true, and [`CancelWatch::finish`] clears it under the same lock: once `finish`
/// returns, no interrupt for this command is still on its way to hit the next one (or a cursor
/// kept open).
pub struct CancelWatch {
    registration: u64,
    watched: Arc<Watched>,
    timeout_seconds: u32,
}

impl CancelWatch {
    /// Starts watching `cancel` and, when `timeout_seconds > 0`, arms the shared timer.
    pub fn start(
        cancel: &CancellationToken,
        timeout_seconds: u32,
        interrupt: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let watched = Arc::new(Watched {
            running: Mutex::new(true),
            timed_out: AtomicBool::new(false),
            interrupt: Box::new(interrupt),
        });
        let registration = {
            let watched = watched.clone();
            cancel.on_cancel(move || watchdog().send(Request::Interrupt(watched.clone())))
        };
        if timeout_seconds > 0 {
            let deadline = Instant::now() + Duration::from_secs(u64::from(timeout_seconds));
            watchdog().send(Request::Arm(deadline, Arc::downgrade(&watched)));
        }
        Self {
            registration,
            watched,
            timeout_seconds,
        }
    }

    /// Stops watching; whether the timeout fired while the command ran.
    pub fn finish(self, cancel: &CancellationToken) -> bool {
        *self.watched.running.lock() = false;
        cancel.unregister(self.registration);
        self.watched.timed_out.load(Ordering::SeqCst)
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
    crate::errors::command_timed_out(seconds)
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
            Err(GgsError::Detailed(detail)) => {
                assert_eq!(detail.code.as_deref(), Some("GGS-SES-0007"));
                assert_eq!(detail.sql_state.as_deref(), Some(TIMEOUT_SQLSTATE));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn slow_interrupt_never_blocks_the_cancelling_thread() {
        let cancel = CancellationToken::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let watch = CancelWatch::start(&cancel, 0, move || {
            std::thread::sleep(Duration::from_millis(500));
            h.fetch_add(1, Ordering::SeqCst);
        });
        let started = Instant::now();
        cancel.cancel();
        assert!(started.elapsed() < Duration::from_millis(200));
        // `finish` waits for the interrupt already on its way, then nothing fires again.
        std::thread::sleep(Duration::from_millis(50));
        watch.finish(&cancel);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn many_timed_commands_share_the_timer() {
        let cancel = CancellationToken::new();
        for _ in 0..2000 {
            let watch = CancelWatch::start(&cancel, 30, || {});
            assert!(!watch.finish(&cancel));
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
