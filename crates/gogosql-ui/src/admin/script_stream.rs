//! Large scripts (a dump, thousands of generated INSERTs) run without ever being held whole or
//! shown in a text box: the text is read in windows, each window is cut into statements by the
//! session's dialect, and the complete ones are run while the last, possibly cut, statement is
//! carried into the next window.
//!
//! The splitter is a forward scan, so the statements before the last one of a window are exactly
//! what a split of the whole text would give: a window that ends inside a string, a comment or a
//! routine body only ever affects its last statement. A MySQL `DELIMITER` directive met in a
//! window is carried too, so the next window splits on the same delimiter.

use gogosql_abstractions::{
    CancellationToken, ExecutionOptions, ExecutionRequest, GgsResult, StatementInfo,
    StatementResult, TaskContext,
};
use gogosql_data::Session;
use gogosql_sql::Dialect;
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
    /// Bytes read that do not make a whole character yet.
    undecoded: Vec<u8>,
    eof: bool,
    window: usize,
    /// Bytes, lines and statements of the text already handed out.
    offset: usize,
    line: usize,
    index: usize,
    /// The delimiter set by the last `DELIMITER` directive handed out.
    delimiter: Option<String>,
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
            undecoded: Vec::new(),
            eof: false,
            window: window.max(1),
            offset: 0,
            line: 0,
            index: 0,
            delimiter: None,
            read_bytes: 0,
        }
    }

    /// Bytes of the script consumed so far (handed out as statements).
    pub fn bytes_done(&self) -> u64 {
        self.read_bytes
            .saturating_sub((self.pending.len() + self.undecoded.len()) as u64)
    }

    /// Reads until `pending` holds `window` bytes or the text ends.
    fn fill(&mut self) -> std::io::Result<()> {
        let mut chunk = vec![0u8; 64 * 1024];
        while !self.eof && self.pending.len() < self.window {
            let n = self.reader.read(&mut chunk)?;
            if n == 0 {
                self.eof = true;
                let rest = std::mem::take(&mut self.undecoded);
                self.pending.push_str(&String::from_utf8_lossy(&rest));
                break;
            }
            self.read_bytes += n as u64;
            self.undecoded.extend_from_slice(&chunk[..n]);
            self.decode();
        }
        Ok(())
    }

    /// Moves the whole characters of `undecoded` into `pending` (an invalid byte becomes U+FFFD).
    fn decode(&mut self) {
        let mut start = 0;
        loop {
            match std::str::from_utf8(&self.undecoded[start..]) {
                Ok(text) => {
                    self.pending.push_str(text);
                    start = self.undecoded.len();
                    break;
                }
                Err(e) => {
                    let valid = start + e.valid_up_to();
                    // Valid by the check above.
                    self.pending.push_str(
                        std::str::from_utf8(&self.undecoded[start..valid]).unwrap_or_default(),
                    );
                    match e.error_len() {
                        Some(len) => {
                            self.pending.push('\u{FFFD}');
                            start = valid + len;
                        }
                        None => {
                            start = valid;
                            break;
                        }
                    }
                }
            }
        }
        self.undecoded.drain(..start);
    }

    /// The delimiter after the directives in `text`, starting from `current`.
    fn delimiter_after(&self, text: &str, current: Option<String>) -> Option<String> {
        if !self.dialect.splitter_options().supports_delimiter_directive {
            return None;
        }
        let mut delimiter = current;
        for line in text.lines() {
            let line = line.trim_start();
            // Compared as bytes: byte 10 of a line may fall inside a multi-byte character.
            const DIRECTIVE: &[u8] = b"DELIMITER ";
            let bytes = line.as_bytes();
            if bytes.len() > DIRECTIVE.len()
                && bytes[..DIRECTIVE.len()].eq_ignore_ascii_case(DIRECTIVE)
            {
                // The directive is ASCII, so the rest starts on a character boundary.
                let value = line.get(DIRECTIVE.len()..).unwrap_or_default().trim();
                if !value.is_empty() {
                    delimiter = (value != ";").then(|| value.to_string());
                }
            }
        }
        delimiter
    }

    fn next_batch(&mut self) -> std::io::Result<Option<Vec<StatementInfo>>> {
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
            let mut statements = self.dialect.split(&text);
            let cut = if self.eof {
                self.pending.len()
            } else if statements.len() >= 2 {
                let last = statements.pop().map_or(0, |s| s.start_offset);
                last.saturating_sub(prefix.len())
            } else {
                // One statement larger than the window: read more.
                self.window = self.window.saturating_mul(2);
                continue;
            };
            drop(text);
            let prefix_lines = usize::from(!prefix.is_empty());
            for s in &mut statements {
                s.index = self.index;
                self.index += 1;
                s.start_offset = (s.start_offset + self.offset).saturating_sub(prefix.len());
                s.start_line = (s.start_line + self.line).saturating_sub(prefix_lines);
            }
            let current = self.delimiter.take();
            let consumed = &self.pending[..cut];
            self.delimiter = self.delimiter_after(consumed, current);
            self.line += consumed.matches('\n').count();
            self.offset += cut;
            self.pending.drain(..cut);
            if statements.is_empty() && self.eof {
                return Ok(None);
            }
            return Ok(Some(statements));
        }
    }
}

impl<R: Read> Iterator for StatementStream<R> {
    type Item = std::io::Result<Vec<StatementInfo>>;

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
        let statements = batch.map_err(gogosql_abstractions::GgsError::from)?;
        let count = statements.len();
        let request = ExecutionRequest {
            repeats: Vec::new(),
            statements,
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
            break;
        }
    }
    progress.bytes_done.store(total, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statements(text: &str, dialect: Arc<dyn Dialect>, window: usize) -> Vec<StatementInfo> {
        StatementStream::with_window(text.as_bytes(), dialect, window)
            .flat_map(|b| b.expect("read"))
            .collect()
    }

    fn pg() -> Arc<dyn Dialect> {
        gogosql_provider_postgresql::PostgreSqlDialect::instance()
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
    fn invalid_and_split_characters_are_decoded() {
        let text = "SELECT 'è';\nSELECT 'ü';\n";
        let streamed = statements(text, pg(), 1);
        assert_eq!(streamed.len(), 2);
        assert!(streamed[0].text.contains('è'));
        let bytes: &[u8] = b"SELECT '\xff';";
        let out: Vec<_> = StatementStream::with_window(bytes, pg(), 4)
            .flat_map(|b| b.expect("read"))
            .collect();
        assert!(out[0].text.contains('\u{FFFD}'));
    }

    #[test]
    fn preview_cuts_on_a_character_boundary() {
        assert_eq!(preview_of("aè", 2), "a");
        assert_eq!(preview_of("abc", 10), "abc");
    }
}
