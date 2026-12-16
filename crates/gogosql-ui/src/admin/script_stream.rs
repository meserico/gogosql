//! Large scripts (a dump, thousands of generated INSERTs) run without ever being held whole or
//! shown in a text box: the text is read in windows, each window is cut into statements by the
//! session's dialect, and the complete ones are run while the last, possibly cut, statement is
//! carried into the next window.
//!
//! The splitter is a forward scan, so the statements before the last one of a window are exactly
//! what a split of the whole text would give: a window that ends inside a string, a comment or a
//! routine body only ever affects its last statement. A MySQL `DELIMITER` directive met in a
//! window is carried too, so the next window splits on the same delimiter.
//!
//! Where the server takes whole batches they are sent whole, as from the editor; a batch larger
//! than the window goes statement by statement, so no script is ever held whole in memory.

use gogosql_abstractions::{
    CancellationToken, ExecutionOptions, ExecutionRequest, GgsResult, StatementInfo,
    StatementResult, TaskContext,
};
use gogosql_data::Session;
use gogosql_sql::Dialect;
use gogosql_sql::splitter::{self, ScriptRun};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Scripts larger than this are never put in a text box: the dialog shows a preview instead.
pub const LARGE_SCRIPT_BYTES: usize = 1024 * 1024;

/// How much of a large script the preview shows.
pub const PREVIEW_BYTES: usize = 64 * 1024;

/// The first window read; it grows while a single statement does not fit.
const WINDOW_BYTES: usize = 4 * 1024 * 1024;

/// Where a large script is read from.
#[derive(Clone)]
pub enum ScriptSource {
    /// A file, read as it runs.
    File(PathBuf),
    /// Text already in memory (generated), shared rather than copied.
    Text(Arc<str>),
    /// A generated script spooled to a temporary file, removed when the last holder drops it.
    Spool(Arc<tempfile::TempPath>),
}

/// The bytes of shared text, for a [`std::io::Cursor`].
struct SharedBytes(Arc<str>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl ScriptSource {
    fn reader(&self) -> std::io::Result<Box<dyn Read + Send>> {
        Ok(match self {
            Self::File(path) => Box::new(std::fs::File::open(path)?),
            Self::Text(text) => Box::new(std::io::Cursor::new(SharedBytes(text.clone()))),
            Self::Spool(path) => Box::new(std::fs::File::open(&***path)?),
        })
    }

    /// The size in bytes (for the progress bar).
    pub fn size(&self) -> u64 {
        match self {
            Self::File(path) => std::fs::metadata(path).map_or(0, |m| m.len()),
            Self::Text(text) => text.len() as u64,
            Self::Spool(path) => std::fs::metadata(&***path).map_or(0, |m| m.len()),
        }
    }
}

/// The start of `text`, at most `max` bytes, cut on a character boundary.
pub fn preview_of(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// How far a streamed run got, read by the dialog each frame.
#[derive(Default)]
pub struct StreamProgress {
    pub bytes_done: AtomicU64,
    pub total: AtomicU64,
    pub statements: AtomicUsize,
}

impl StreamProgress {
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return 0.0;
        }
        (self.bytes_done.load(Ordering::Relaxed) as f64 / total as f64).clamp(0.0, 1.0) as f32
    }
}

/// **Iterator** (GoF): the statements of a script, a window at a time, numbered and placed
/// (offset, line) as in the whole text.
pub struct StatementStream<R: Read> {
    reader: R,
    dialect: Arc<dyn Dialect>,
    /// Decoded text not yet handed out.
    pending: String,
    /// The editor's decoding rule ([`crate::script_files::ScriptDecoder`]): it holds the bytes
    /// that do not make a whole character yet.
    decoder: crate::script_files::ScriptDecoder,
    eof: bool,
    window: usize,
    /// Bytes, lines and statements of the text already handed out.
    offset: usize,
    line: usize,
    index: usize,
    /// The delimiter set by the last `DELIMITER` directive handed out.
    delimiter: Option<String>,
    /// The text starts inside a batch too large to be sent whole.
    in_large_batch: bool,
    read_bytes: u64,
}

impl<R: Read> StatementStream<R> {
    pub fn new(reader: R, dialect: Arc<dyn Dialect>) -> Self {
        Self::with_window(reader, dialect, WINDOW_BYTES)
    }

    fn with_window(reader: R, dialect: Arc<dyn Dialect>, window: usize) -> Self {
        Self {
            reader,
            dialect,
            pending: String::new(),
            decoder: Default::default(),
            eof: false,
            window: window.max(1),
            offset: 0,
            line: 0,
            index: 0,
            delimiter: None,
            in_large_batch: false,
            read_bytes: 0,
        }
    }

    /// Bytes of the script consumed so far (handed out as statements).
    pub fn bytes_done(&self) -> u64 {
        self.read_bytes
            .saturating_sub((self.pending.len() + self.decoder.held()) as u64)
    }

    /// Reads until `pending` holds `window` bytes or the text ends.
    fn fill(&mut self) -> std::io::Result<()> {
        let mut chunk = vec![0u8; 64 * 1024];
        while !self.eof && self.pending.len() < self.window {
            let n = self.reader.read(&mut chunk)?;
            if n == 0 {
                self.eof = true;
                self.decoder.finish(&mut self.pending, false)?;
                break;
            }
            self.read_bytes += n as u64;
            self.decoder.push(&chunk[..n], &mut self.pending)?;
        }
        Ok(())
    }

    /// The next window where the server takes whole batches.
    fn next_batches(&mut self) -> std::io::Result<Option<ScriptRun>> {
        let dialect = self.dialect.clone();
        let options = dialect.splitter_options();
        loop {
            self.fill()?;
            let (mut statements, ends) = splitter::split_with_batches(&self.pending, options);
            // A separator line at the very end may go on in the next window: only one with
            // something after it has closed its batch for certain.
            let closed = ends.iter().rposition(|e| e.statements < statements.len());
            let was_inside = self.in_large_batch;
            let (cut, loose) = if self.eof {
                let first = ends.first().map_or(statements.len(), |e| e.statements);
                (self.pending.len(), if was_inside { first } else { 0 })
            } else if let Some(last) = closed {
                statements.truncate(ends[last].statements);
                self.in_large_batch = false;
                let loose = if was_inside { ends[0].statements } else { 0 };
                (ends[last].after, loose)
            } else if statements.len() >= 2 {
                let last = statements.pop().map_or(0, |s| s.start_offset);
                self.in_large_batch = true;
                (last, statements.len())
            } else {
                // One statement larger than the window: read more.
                self.window = self.window.saturating_mul(2);
                continue;
            };
            let ends = &ends[..closed.filter(|_| !self.eof).map_or(ends.len(), |c| c + 1)];
            let mut run =
                splitter::join_batches(&self.pending[..cut], statements, ends, loose, options);
            self.hand_out(&mut run.statements, cut, 0, 0);
            if !run.statements.is_empty() {
                return Ok(Some(run));
            }
            if self.eof {
                return Ok(None);
            }
        }
    }

    /// Places `statements` (split from the text still pending, after `prefix` bytes and
    /// `prefix_lines` lines that are not the script's) in the whole text, and drops the `cut`
    /// bytes they come from.
    fn hand_out(
        &mut self,
        statements: &mut [StatementInfo],
        cut: usize,
        prefix: usize,
        prefix_lines: usize,
    ) {
        for s in statements {
            s.index = self.index;
            self.index += 1;
            s.start_offset = (s.start_offset + self.offset).saturating_sub(prefix);
            s.start_line = (s.start_line + self.line).saturating_sub(prefix_lines);
        }
        self.line += self.pending[..cut].matches('\n').count();
        self.offset += cut;
        self.pending.drain(..cut);
    }

    fn next_batch(&mut self) -> std::io::Result<Option<ScriptRun>> {
        if self.dialect.splitter_options().whole_batches {
            return self.next_batches();
        }
        loop {
            self.fill()?;
            if self.pending.trim().is_empty() {
                if self.eof {
                    self.offset += self.pending.len();
                    self.pending.clear();
                    return Ok(None);
                }
                self.window = self.window.saturating_mul(2);
                continue;
            }
            // A directive carried from an earlier window comes first, on its own line.
            let prefix = self
                .delimiter
                .as_ref()
                .map(|d| format!("DELIMITER {d}\n"))
                .unwrap_or_default();
            let text = if prefix.is_empty() {
                std::borrow::Cow::Borrowed(self.pending.as_str())
            } else {
                std::borrow::Cow::Owned(format!("{prefix}{}", self.pending))
            };
            // The splitter says which delimiter is in force where it cuts: a directive inside
            // a string or a comment is never taken for one.
            let (mut statements, delimiters) =
                splitter::split_with_delimiters(&text, self.dialect.splitter_options());
            let mut next_delimiter = None;
            let cut = if self.eof {
                self.pending.len()
            } else if statements.len() >= 2 {
                let last = statements.pop().map_or(0, |s| s.start_offset);
                next_delimiter = delimiters
                    .get(statements.len())
                    .filter(|d| d.as_str() != ";")
                    .cloned();
                last.saturating_sub(prefix.len())
            } else {
                // One statement larger than the window: read more.
                self.window = self.window.saturating_mul(2);
                continue;
            };
            drop(text);
            let prefix_lines = usize::from(!prefix.is_empty());
            self.delimiter = next_delimiter;
            self.hand_out(&mut statements, cut, prefix.len(), prefix_lines);
            if statements.is_empty() && self.eof {
                return Ok(None);
            }
            return Ok(Some(ScriptRun {
                statements,
                repeats: Vec::new(),
            }));
        }
    }
}

impl<R: Read> Iterator for StatementStream<R> {
    type Item = std::io::Result<ScriptRun>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_batch().transpose()
    }
}

/// Runs a large script on `session` window by window, each outcome handed to `on_result`.
/// With `stop_on_error`, the first failure ends the run; cancelling stops it between statements
/// (and interrupts the one running).
pub fn run(
    session: &Session,
    source: &ScriptSource,
    stop_on_error: bool,
    context: &dyn TaskContext,
    cancel: &CancellationToken,
    progress: &StreamProgress,
    on_result: &mut dyn FnMut(StatementResult),
) -> GgsResult<()> {
    let reader = source
        .reader()
        .map_err(gogosql_abstractions::GgsError::from)?;
    let total = source.size();
    progress.total.store(total, Ordering::Relaxed);
    let mut stream = StatementStream::new(std::io::BufReader::new(reader), session.dialect());
    let options = ExecutionOptions {
        max_rows: 500,
        command_timeout_seconds: 0,
        stop_on_error,
        ..Default::default()
    };
    while let Some(batch) = stream.next() {
        if cancel.is_cancelled() {
            return Err(gogosql_abstractions::GgsError::Cancelled);
        }
        let script = batch.map_err(gogosql_abstractions::GgsError::from)?;
        let count = script.statements.len();
        let request = ExecutionRequest {
            repeats: script.repeats,
            statements: script.statements,
            options: options.clone(),
        };
        let mut failed = false;
        session.execute(&request, context, cancel, &mut |r| {
            failed |= matches!(r, StatementResult::Error { .. });
            on_result(r);
        })?;
        progress.statements.fetch_add(count, Ordering::Relaxed);
        progress
            .bytes_done
            .store(stream.bytes_done(), Ordering::Relaxed);
        if total > 0 {
            context.report_fraction(stream.bytes_done() as f64 / total as f64, None, &[]);
        }
        if failed && stop_on_error {
            // Stopped early: the bar stays where the run stopped.
            return Ok(());
        }
    }
    progress.bytes_done.store(total, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader handing over a few bytes at a time, so small windows are really met.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(7);
            self.0.read(&mut buf[..n])
        }
    }

    fn statements(text: &str, dialect: Arc<dyn Dialect>, window: usize) -> Vec<StatementInfo> {
        StatementStream::with_window(Trickle(text.as_bytes()), dialect, window)
            .flat_map(|b| b.expect("read").statements)
            .collect()
    }

    fn pg() -> Arc<dyn Dialect> {
        gogosql_provider_postgresql::PostgreSqlDialect::instance()
    }

    #[test]
    fn batches_are_sent_whole_unless_larger_than_the_window() {
        let dialect: Arc<dyn Dialect> = gogosql_provider_sqlserver::SqlServerDialect::instance();
        let batch = "DECLARE @x int = 1;\nSELECT @x;";
        let large = "INSERT INTO t VALUES (1);\n".repeat(20);
        let text = format!("{batch}\nGO\n{batch}\nGO\n{large}GO\n{batch}\nGO\nSELECT 'end'");
        let whole = statements(&text, dialect.clone(), 64 * 1024);
        assert_eq!(whole.len(), 5);
        assert_eq!(whole[0].text, batch);
        let streamed = statements(&text, dialect, 120);
        assert_eq!(streamed.iter().filter(|s| s.text == batch).count(), 3);
        assert_eq!(streamed.len(), 4 + 20, "the large batch goes by statement");
        for (i, s) in streamed.iter().enumerate() {
            assert_eq!(s.index, i);
            assert!(text[s.start_offset..].starts_with(&s.text), "{s:?}");
            let line = 1 + text[..s.start_offset].matches('\n').count();
            assert_eq!(s.start_line, line);
        }
    }

    #[test]
    fn non_ascii_text_at_the_directive_boundary_never_panics() {
        let dialect: Arc<dyn Dialect> = gogosql_provider_mysql::MySqlDialect::instance();
        // Byte 10 of the first line falls inside "è"; the next lines inside "€" and "ö".
        let mut text = String::from("SELECT 'aè…' AS x;\nSELECT 'bbbbbbbb€' AS y;\n");
        text.push_str("DELIMITERö 1;\nDELIMITER $$\nSELECT 'çç' $$\nDELIMITER ;\nSELECT 1;\n");
        for window in [5, 11, 64, 4096] {
            let streamed = statements(&text, dialect.clone(), window);
            assert!(streamed.len() >= 4, "window {window}: {}", streamed.len());
            assert!(streamed[0].text.contains("aè…"));
        }
    }

    #[test]
    fn windows_give_the_same_statements_as_one_split() {
        let mut text = String::new();
        for i in 0..200 {
            text.push_str(&format!(
                "INSERT INTO t VALUES ({i}, 'a;b', $$x;\ny$$); -- ;\n"
            ));
        }
        text.push_str(
            "CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END $$ LANGUAGE plpgsql;\n",
        );
        let whole = pg().split(&text);
        for window in [7, 64, 333, 4096, 1 << 20] {
            let streamed = statements(&text, pg(), window);
            assert_eq!(streamed.len(), whole.len(), "window {window}");
            for (a, b) in streamed.iter().zip(&whole) {
                assert_eq!(a.text, b.text, "window {window}");
                assert_eq!(a.index, b.index);
                assert_eq!(a.start_line, b.start_line, "window {window}: {}", a.text);
                assert_eq!(a.start_offset, b.start_offset);
            }
        }
    }

    #[test]
    fn a_delimiter_directive_carries_into_the_next_window() {
        let dialect: Arc<dyn Dialect> = gogosql_provider_mysql::MySqlDialect::instance();
        let mut text = String::from("DELIMITER $$\n");
        for i in 0..50 {
            text.push_str(&format!(
                "CREATE PROCEDURE p{i}() BEGIN SELECT 1; SELECT 2; END$$\n"
            ));
        }
        text.push_str("DELIMITER ;\nSELECT 3;\n");
        let whole = dialect.split(&text);
        let streamed = statements(&text, dialect.clone(), 100);
        let texts = |v: &[StatementInfo]| v.iter().map(|s| s.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&streamed), texts(&whole));
        assert_eq!(streamed.len(), 51);
    }

    #[test]
    fn a_directive_inside_a_string_is_not_carried() {
        let dialect: Arc<dyn Dialect> = gogosql_provider_mysql::MySqlDialect::instance();
        let mut text = String::new();
        for i in 0..40 {
            text.push_str(&format!("INSERT INTO t VALUES ('a\nDELIMITER $$\n{i}');\n"));
        }
        let whole = dialect.split(&text);
        let streamed = statements(&text, dialect.clone(), 60);
        let texts = |v: &[StatementInfo]| v.iter().map(|s| s.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&streamed), texts(&whole));
        assert_eq!(streamed.len(), 40);
    }

    #[test]
    fn split_characters_are_decoded_and_invalid_ones_refused() {
        let text = "SELECT 'è';\nSELECT 'ü';\n";
        let streamed = statements(text, pg(), 1);
        assert_eq!(streamed.len(), 2);
        assert!(streamed[0].text.contains('è'));
        let bytes: &[u8] = b"SELECT '\xff';";
        let error = StatementStream::with_window(bytes, pg(), 4)
            .find_map(|b| b.err())
            .expect("an invalid byte is refused");
        assert!(error.to_string().contains("GGS-SCR-0001"), "{error}");
        // A byte-order mark never reaches the first statement.
        let marked = "\u{FEFF}SELECT 1;\nSELECT 2;\n";
        assert_eq!(statements(marked, pg(), 4)[0].text, "SELECT 1");
    }

    #[test]
    fn preview_cuts_on_a_character_boundary() {
        assert_eq!(preview_of("aè", 2), "a");
        assert_eq!(preview_of("abc", 10), "abc");
    }
}
