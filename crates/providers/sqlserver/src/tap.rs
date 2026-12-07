//! Reads what tiberius does not hand to its caller: the engine's informational messages (PRINT,
//! RAISERROR with a low severity, "Changed database context") and the per-statement row counts of
//! a batch.
//!
//! tiberius 0.12 consumes the INFO and DONE tokens inside its query stream and reports them only
//! as `tracing` events (INFO for messages, TRACE for DONE). The driver therefore installs this
//! subscriber as the thread's default dispatcher for exactly the time it drives the connection
//! (the per-connection runtime is current-thread, so every token is decoded on this thread), and
//! reads the events back in order. Observer pattern over tiberius' own instrumentation.
//!
//! The parsing depends on tiberius' event texts, which is why the crate is pinned to 0.12.3; the
//! unit tests below fix the texts this module expects.

use parking_lot::Mutex;
use std::fmt::Write as _;
use std::sync::Arc;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata, Subscriber};

/// One thing observed on the wire, in the order it was decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapEvent {
    /// An informational message from the engine.
    Info(String),
    /// A statement finished; `Some(n)` when it reported a row count.
    Done(Option<u64>),
    /// The driver saw the metadata of result set `n` (pushed by the driver itself).
    ResultStart(usize),
    /// The session's context changed (an ENVCHANGE token).
    Context(ContextChange),
}

/// The ENVCHANGE tokens the driver acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextChange {
    /// The current database changed (USE, or a procedure that ran one), to the named one when
    /// the token's text says it unambiguously.
    Database(Option<String>),
    /// The outermost transaction began.
    TransactionBegun,
    /// The outermost transaction committed, rolled back or was defected.
    TransactionEnded,
}

/// The shared log the subscriber writes to and the driver reads.
#[derive(Clone, Default)]
pub struct TapLog(Arc<Mutex<Vec<TapEvent>>>);

impl TapLog {
    pub fn push(&self, event: TapEvent) {
        self.0.lock().push(event);
    }
    pub fn take(&self) -> Vec<TapEvent> {
        std::mem::take(&mut *self.0.lock())
    }
    pub fn clear(&self) {
        self.0.lock().clear();
    }
}

/// The subscriber. It records only tiberius' token events and ignores everything else, so the
/// application's own log loses nothing it would have shown about the query itself.
pub struct TdsTap {
    log: TapLog,
}

impl TdsTap {
    pub fn new(log: TapLog) -> Self {
        Self { log }
    }

    /// The dispatcher to install around a call into tiberius.
    pub fn dispatch(log: TapLog) -> tracing::Dispatch {
        tracing::Dispatch::new(Self::new(log))
    }
}

/// Environment changes share the INFO level with real messages; these are their texts.
const ENV_CHANGE_PREFIXES: &[&str] = &[
    "Database change from",
    "Packet size change from",
    "SQL collation change",
    "SQL collation changed",
    "Begin transaction",
    "Commit transaction",
    "Rollback transaction",
    "Defect transaction",
    "Server requested routing",
    "Fallback mirror server",
    "Ignored env change",
];

/// The new database of a `Database change from '<old>' to '<new>'` text; `None` when a name
/// itself contains `' to '`, so the split would be a guess.
pub fn new_database(text: &str) -> Option<String> {
    let names = text
        .strip_prefix("Database change from '")?
        .strip_suffix('\'')?;
    let mut parts = names.split("' to '");
    let (_old, new) = (parts.next()?, parts.next()?);
    (parts.next().is_none() && !new.is_empty()).then(|| new.to_string())
}

/// Classifies one event text. Public for the tests.
pub fn classify(level: Level, text: &str) -> Option<TapEvent> {
    if level == Level::INFO {
        if text.starts_with("Database change from") {
            return Some(TapEvent::Context(ContextChange::Database(new_database(
                text,
            ))));
        }
        if text.starts_with("Begin transaction") {
            return Some(TapEvent::Context(ContextChange::TransactionBegun));
        }
        if [
            "Commit transaction",
            "Rollback transaction",
            "Defect transaction",
        ]
        .iter()
        .any(|p| text.starts_with(p))
        {
            return Some(TapEvent::Context(ContextChange::TransactionEnded));
        }
        if ENV_CHANGE_PREFIXES.iter().any(|p| text.starts_with(p)) {
            return None;
        }
        return Some(TapEvent::Info(text.to_string()));
    }
    if level == Level::TRACE && text.starts_with("Done with status") {
        // `Done with status BitFlags<DoneStatus>(0b10000, Count) (3 rows left)`; the count is
        // meaningful only when the Count flag is set.
        if !text.contains("Count") {
            return Some(TapEvent::Done(None));
        }
        let rows = text
            .rsplit_once('(')
            .and_then(|(_, tail)| tail.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|_| text.ends_with("left)"))
            .unwrap_or(0);
        return Some(TapEvent::Done(Some(rows)));
    }
    None
}

#[derive(Default)]
struct MessageVisitor {
    message: String,
}

impl Visit for MessageVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        }
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        }
    }
}

impl Subscriber for TdsTap {
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if metadata.target().starts_with("tiberius") {
            Interest::sometimes()
        } else {
            Interest::never()
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event() && metadata.target().starts_with("tiberius::tds::stream")
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        if let Some(found) = classify(*event.metadata().level(), &visitor.message) {
            self.log.push(found);
        }
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

/// What a finished batch produced, in order: result set `n`, or a row count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Rows(usize),
    Affected(u64),
}

/// Reads the tap's events back into the order of the batch's outcomes, and its messages.
///
/// After result set `n` starts, the first DONE with a count closes it (that count is the number
/// of rows it returned); every other counted DONE is a statement that changed rows.
pub fn interpret(events: &[TapEvent]) -> (Vec<Outcome>, Vec<String>) {
    let mut outcomes = Vec::new();
    let mut messages = Vec::new();
    let mut open_result = false;
    for event in events {
        match event {
            TapEvent::Info(text) => messages.push(text.clone()),
            TapEvent::ResultStart(index) => {
                outcomes.push(Outcome::Rows(*index));
                open_result = true;
            }
            TapEvent::Done(Some(count)) => {
                if open_result {
                    open_result = false;
                } else {
                    outcomes.push(Outcome::Affected(*count));
                }
            }
            TapEvent::Done(None) => {
                open_result = false;
            }
            TapEvent::Context(_) => {}
        }
    }
    (outcomes, messages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_messages_are_kept_and_environment_changes_are_not() {
        assert_eq!(
            classify(Level::INFO, "hello"),
            Some(TapEvent::Info("hello".into()))
        );
        assert_eq!(
            classify(Level::INFO, "Database change from 'a' to 'b'"),
            Some(TapEvent::Context(ContextChange::Database(Some("b".into()))))
        );
        assert_eq!(
            new_database("Database change from 'master' to 'My Sales'"),
            Some("My Sales".into())
        );
        assert_eq!(new_database("Database change from 'a' to 'b' to 'c'"), None);
        assert_eq!(
            classify(Level::INFO, "Begin transaction"),
            Some(TapEvent::Context(ContextChange::TransactionBegun))
        );
        assert_eq!(
            classify(Level::INFO, "Rollback transaction"),
            Some(TapEvent::Context(ContextChange::TransactionEnded))
        );
        assert_eq!(
            classify(Level::INFO, "Packet size change from 4096 to 8000"),
            None
        );
    }

    #[test]
    fn done_tokens_carry_their_count_only_with_the_count_flag() {
        assert_eq!(
            classify(
                Level::TRACE,
                "Done with status BitFlags<DoneStatus>(0b10000, Count) (3 rows left)"
            ),
            Some(TapEvent::Done(Some(3)))
        );
        assert_eq!(
            classify(
                Level::TRACE,
                "Done with status BitFlags<DoneStatus>(0b10000, Count) (1 row left)"
            ),
            Some(TapEvent::Done(Some(1)))
        );
        assert_eq!(
            classify(
                Level::TRACE,
                "Done with status BitFlags<DoneStatus>(0b10000, Count)"
            ),
            Some(TapEvent::Done(Some(0)))
        );
        assert_eq!(
            classify(Level::TRACE, "Done with status BitFlags<DoneStatus>(0b0)"),
            Some(TapEvent::Done(None))
        );
        assert_eq!(classify(Level::TRACE, "something else"), None);
    }

    #[test]
    fn counts_are_told_apart_from_result_sets() {
        let events = vec![
            TapEvent::Done(Some(2)),
            TapEvent::Info("printed".into()),
            TapEvent::ResultStart(0),
            TapEvent::Done(Some(10)),
            TapEvent::Done(Some(4)),
            TapEvent::ResultStart(1),
            TapEvent::Done(Some(0)),
        ];
        let (outcomes, messages) = interpret(&events);
        assert_eq!(
            outcomes,
            vec![
                Outcome::Affected(2),
                Outcome::Rows(0),
                Outcome::Affected(4),
                Outcome::Rows(1)
            ]
        );
        assert_eq!(messages, vec!["printed".to_string()]);
    }

    #[test]
    fn the_subscriber_sees_events_from_the_tiberius_target_only() {
        let log = TapLog::default();
        let dispatch = TdsTap::dispatch(log.clone());
        tracing::dispatcher::with_default(&dispatch, || {
            tracing::event!(target: "tiberius::tds::stream::token", Level::INFO, "{}", "from the server");
            tracing::event!(target: "tiberius::tds::stream::token", Level::TRACE, "{}", "Done with status BitFlags<DoneStatus>(0b10000, Count) (5 rows left)");
            tracing::event!(target: "somewhere_else", Level::INFO, "ignored");
        });
        assert_eq!(
            log.take(),
            vec![
                TapEvent::Info("from the server".into()),
                TapEvent::Done(Some(5))
            ]
        );
    }
}
