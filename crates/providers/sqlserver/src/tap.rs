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
//! The vendored tiberius emits ENVCHANGE tokens on their own target with structured fields
//! (`kind`, `database`), DONE tokens on another with `has_count` and `rows`, and server messages
//! on a third. The tap listens to those three exact targets only: the ROW and COLMETADATA events
//! of the token stream are never enabled, so no row is ever rendered for it.

use gogosql_data::messages::MessageLog;
use parking_lot::Mutex;
use std::fmt::Write as _;
use std::sync::Arc;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Metadata, Subscriber};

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

/// The most row counts listed one by one for a batch; the rest are added up into one note.
pub const COUNT_LIMIT: usize = gogosql_data::messages::MESSAGE_LIMIT;

/// What one batch produced, folded as its events arrive so memory stays bounded whatever the
/// batch prints or counts.
#[derive(Debug, Default)]
struct TapState {
    outcomes: Vec<Outcome>,
    counts: usize,
    /// Row counts past [`COUNT_LIMIT`]: how many statements, and how many rows they changed.
    folded: (u64, u64),
    messages: MessageLog,
    open_result: bool,
    database: Option<Option<String>>,
    transaction: Option<bool>,
}

/// A finished batch as the tap saw it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TapSummary {
    /// Result set `n` or a row count, in the order the batch produced them.
    pub outcomes: Vec<Outcome>,
    /// The engine's messages, ending with a note for any that were only counted.
    pub messages: Vec<String>,
    /// The last database change: `Some(None)` when its name was not readable.
    pub database: Option<Option<String>>,
    /// Whether the outermost transaction was open after the last change the batch reported.
    pub transaction: Option<bool>,
}

/// **Observer** (GoF): the log the subscriber reports into and the driver reads. After result
/// set `n` starts, the first DONE with a count closes it (that count is the number of rows it
/// returned); every other counted DONE is a statement that changed rows.
#[derive(Clone, Default)]
pub struct TapLog(Arc<Mutex<TapState>>);

impl TapLog {
    pub fn push(&self, event: TapEvent) {
        let mut state = self.0.lock();
        match event {
            TapEvent::Info(text) => state.messages.push(text),
            TapEvent::ResultStart(index) => {
                state.outcomes.push(Outcome::Rows(index));
                state.open_result = true;
            }
            TapEvent::Done(Some(count)) => {
                if state.open_result {
                    state.open_result = false;
                } else if state.counts < COUNT_LIMIT {
                    state.counts += 1;
                    state.outcomes.push(Outcome::Affected(count));
                } else {
                    state.folded.0 += 1;
                    state.folded.1 = state.folded.1.saturating_add(count);
                }
            }
            TapEvent::Done(None) => state.open_result = false,
            TapEvent::Context(ContextChange::Database(name)) => state.database = Some(name),
            TapEvent::Context(ContextChange::TransactionBegun) => state.transaction = Some(true),
            TapEvent::Context(ContextChange::TransactionEnded) => state.transaction = Some(false),
        }
    }

    /// What the batch produced; the log starts again empty.
    pub fn take(&self) -> TapSummary {
        let mut state = std::mem::take(&mut *self.0.lock());
        let mut messages = state.messages.take(more_messages_note);
        let (statements, rows) = state.folded;
        if statements > 0 {
            messages.push(gogosql_localization::trf(
                "Messages_MoreRowCounts",
                &[statements.to_string(), rows.to_string()],
            ));
        }
        TapSummary {
            outcomes: state.outcomes,
            messages,
            database: state.database,
            transaction: state.transaction,
        }
    }

    pub fn clear(&self) {
        *self.0.lock() = TapState::default();
    }
}

/// The note that ends a batch's messages when some were only counted.
pub fn more_messages_note(dropped: u64) -> String {
    gogosql_localization::trf("Messages_MoreNotKept", &[dropped.to_string()])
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

/// The target of the vendored tiberius' ENVCHANGE events (fields `kind` and `database`).
pub const ENVCHANGE_TARGET: &str = "tiberius::tds::envchange";
/// The target of the server's INFO messages (PRINT, low-severity RAISERROR).
pub const INFO_TARGET: &str = "tiberius::tds::info";
/// The target of the DONE, DONEPROC and DONEINPROC tokens (fields `has_count` and `rows`).
pub const DONE_TARGET: &str = "tiberius::tds::done";

/// Classifies an ENVCHANGE event from its structured fields; the message text is never read,
/// so a PRINT that looks like an environment change cannot pass for one.
pub fn classify_env_change(kind: &str, database: &str) -> Option<TapEvent> {
    match kind {
        "database" => Some(TapEvent::Context(ContextChange::Database(
            (!database.is_empty()).then(|| database.to_string()),
        ))),
        "begin_transaction" => Some(TapEvent::Context(ContextChange::TransactionBegun)),
        "end_transaction" => Some(TapEvent::Context(ContextChange::TransactionEnded)),
        _ => None,
    }
}

/// A DONE token's outcome: its count only when the Count flag is set.
pub fn classify_done(has_count: bool, rows: u64) -> TapEvent {
    TapEvent::Done(has_count.then_some(rows))
}

#[derive(Default)]
struct MessageVisitor {
    message: String,
    kind: String,
    database: String,
    has_count: bool,
    rows: u64,
}

impl MessageVisitor {
    fn slot(&mut self, field: &Field) -> Option<&mut String> {
        match field.name() {
            "message" => Some(&mut self.message),
            "kind" => Some(&mut self.kind),
            "database" => Some(&mut self.database),
            _ => None,
        }
    }
}

impl Visit for MessageVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if let Some(slot) = self.slot(field) {
            slot.push_str(value);
        }
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        if field.name() == "has_count" {
            self.has_count = value;
        }
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "rows" {
            self.rows = value;
        }
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if let Some(slot) = self.slot(field) {
            let _ = write!(slot, "{value:?}");
        }
    }
}

impl Subscriber for TdsTap {
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if matches!(
            metadata.target(),
            ENVCHANGE_TARGET | INFO_TARGET | DONE_TARGET
        ) {
            Interest::sometimes()
        } else {
            Interest::never()
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let target = metadata.target();
        metadata.is_event()
            && (target == ENVCHANGE_TARGET || target == INFO_TARGET || target == DONE_TARGET)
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
        let metadata = event.metadata();
        let found = match metadata.target() {
            ENVCHANGE_TARGET => classify_env_change(&visitor.kind, &visitor.database),
            INFO_TARGET => Some(TapEvent::Info(visitor.message)),
            DONE_TARGET => Some(classify_done(visitor.has_count, visitor.rows)),
            _ => None,
        };
        if let Some(found) = found {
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

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::Level;

    #[test]
    fn environment_changes_come_from_their_fields() {
        assert_eq!(
            classify_env_change("database", "My Sales"),
            Some(TapEvent::Context(ContextChange::Database(Some(
                "My Sales".into()
            ))))
        );
        assert_eq!(
            classify_env_change("begin_transaction", ""),
            Some(TapEvent::Context(ContextChange::TransactionBegun))
        );
        assert_eq!(
            classify_env_change("end_transaction", ""),
            Some(TapEvent::Context(ContextChange::TransactionEnded))
        );
        assert_eq!(classify_env_change("other", ""), None);
    }

    #[test]
    fn done_tokens_carry_their_count_only_with_the_count_flag() {
        assert_eq!(classify_done(true, 3), TapEvent::Done(Some(3)));
        assert_eq!(classify_done(true, 0), TapEvent::Done(Some(0)));
        assert_eq!(classify_done(false, 7), TapEvent::Done(None));
    }

    #[test]
    fn counts_are_told_apart_from_result_sets() {
        let log = TapLog::default();
        for event in [
            TapEvent::Done(Some(2)),
            TapEvent::Info("printed".into()),
            TapEvent::ResultStart(0),
            TapEvent::Done(Some(10)),
            TapEvent::Done(Some(4)),
            TapEvent::ResultStart(1),
            TapEvent::Done(Some(0)),
        ] {
            log.push(event);
        }
        let summary = log.take();
        assert_eq!(
            summary.outcomes,
            vec![
                Outcome::Affected(2),
                Outcome::Rows(0),
                Outcome::Affected(4),
                Outcome::Rows(1)
            ]
        );
        assert_eq!(summary.messages, vec!["printed".to_string()]);
        assert_eq!(log.take(), TapSummary::default());
    }

    #[test]
    fn a_batch_that_prints_and_counts_without_end_stays_bounded() {
        let _culture = gogosql_localization::test_culture("en");
        let log = TapLog::default();
        for _ in 0..COUNT_LIMIT + 5 {
            log.push(TapEvent::Done(Some(2)));
            log.push(TapEvent::Info("line".into()));
        }
        log.push(TapEvent::Context(ContextChange::TransactionBegun));
        log.push(TapEvent::Context(ContextChange::TransactionEnded));
        let summary = log.take();
        assert_eq!(summary.outcomes.len(), COUNT_LIMIT);
        assert_eq!(summary.messages.len(), COUNT_LIMIT + 2);
        assert!(summary.messages[COUNT_LIMIT].contains('5'));
        assert!(summary.messages[COUNT_LIMIT + 1].contains("10"));
        assert_eq!(summary.transaction, Some(false));
    }

    #[test]
    fn the_subscriber_sees_events_from_the_tiberius_target_only() {
        let log = TapLog::default();
        let dispatch = TdsTap::dispatch(log.clone());
        tracing::dispatcher::with_default(&dispatch, || {
            tracing::event!(target: "tiberius::tds::info", Level::INFO, "{}", "from the server");
            // A PRINT whose text looks like an environment change stays a message.
            tracing::event!(target: "tiberius::tds::info", Level::INFO, "{}", "Commit transaction");
            tracing::event!(target: "tiberius::tds::info", Level::INFO, "{}", "Database change from 'a' to 'prod'");
            tracing::event!(target: "tiberius::tds::envchange", Level::INFO, kind = "begin_transaction", database = "", "{}", "Begin transaction");
            tracing::event!(target: "tiberius::tds::envchange", Level::INFO, kind = "other", database = "", "{}", "Packet size change");
            tracing::event!(target: "tiberius::tds::done", Level::TRACE, has_count = true, rows = 5u64);
            tracing::event!(target: "tiberius::tds::done", Level::TRACE, has_count = false, rows = 0u64);
            tracing::event!(target: "somewhere_else", Level::INFO, "ignored");
        });
        let summary = log.take();
        assert_eq!(
            summary.messages,
            vec![
                "from the server".to_string(),
                "Commit transaction".to_string(),
                "Database change from 'a' to 'prod'".to_string(),
            ]
        );
        // A PRINT never passes for a context change; the token does.
        assert_eq!(summary.database, None);
        assert_eq!(summary.transaction, Some(true));
        assert_eq!(summary.outcomes, vec![Outcome::Affected(5)]);
    }

    /// A value whose Debug rendering records that it ran.
    struct Tracked(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl std::fmt::Debug for Tracked {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            f.write_str("row")
        }
    }

    #[test]
    fn a_row_event_of_the_token_stream_is_never_rendered() {
        let log = TapLog::default();
        let rendered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let dispatch = TdsTap::dispatch(log.clone());
        tracing::dispatcher::with_default(&dispatch, || {
            let row = Tracked(rendered.clone());
            tracing::event!(target: "tiberius::tds::stream::token", Level::TRACE, message = ?row);
        });
        assert!(!rendered.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(log.take(), TapSummary::default());
    }
}
