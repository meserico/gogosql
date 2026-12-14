//! Every executed statement, searchable and re-openable (new in 0.2).
//!
//! Unlike the export/import histories, nothing is merged: each run is its own entry. The list is
//! kept in memory once read, so a search never touches the disk, and written as one JSON file
//! (`query-history.json`) beside the other stores, capped at [`QueryHistoryStore::CAPACITY`].

use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gogosql_abstractions::GgsResult;
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::json::JsonFile;

/// One executed statement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct QueryHistoryEntry {
    pub id: uuid::Uuid,
    pub executed_at: DateTime<Utc>,
    pub connection_id: uuid::Uuid,
    pub connection_name: String,
    pub sql: String,
    pub duration_ms: u64,
    /// Rows returned or affected; `None` when the engine did not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_count: Option<u64>,
    pub succeeded: bool,
    /// The engine's message when the statement failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The database it ran in, when that was a database the explorer added beside the
    /// connection's own (reopening the entry positions the editor there again).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
}

impl Default for QueryHistoryEntry {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            executed_at: Utc::now(),
            connection_id: uuid::Uuid::nil(),
            connection_name: String::new(),
            sql: String::new(),
            duration_ms: 0,
            row_count: None,
            succeeded: true,
            error: None,
            database: None,
        }
    }
}

/// The query history. Keeps the file in memory after the first read, so it must be opened once
/// per file in the process and shared (the interface hands its instance to the MCP tools).
pub struct QueryHistoryStore {
    file: JsonFile,
    capacity: usize,
    /// Newest first; `None` until first read.
    cache: Mutex<Option<Entries>>,
    /// When the file was last written, and whether the cache holds runs not yet on disk.
    flush_state: Mutex<FlushState>,
}

/// The entries in memory and the bytes of text they hold, so the size cap costs nothing per run.
#[derive(Default)]
struct Entries {
    list: VecDeque<QueryHistoryEntry>,
    bytes: usize,
}

impl Entries {
    fn new(list: VecDeque<QueryHistoryEntry>) -> Self {
        let bytes = list.iter().map(text_bytes).sum();
        Self { list, bytes }
    }

    /// Drops the oldest entries past `capacity` entries or [`MAX_TOTAL_BYTES`] of text.
    fn trim(&mut self, capacity: usize) {
        while self.list.len() > capacity || (self.bytes > MAX_TOTAL_BYTES && self.list.len() > 1) {
            match self.list.pop_back() {
                Some(old) => self.bytes -= text_bytes(&old),
                None => break,
            }
        }
    }

    fn retain(&mut self, keep: impl FnMut(&QueryHistoryEntry) -> bool) {
        self.list.retain(keep);
        self.bytes = self.list.iter().map(text_bytes).sum();
    }
}

fn text_bytes(entry: &QueryHistoryEntry) -> usize {
    entry.sql.len() + entry.connection_name.len() + entry.error.as_ref().map_or(0, String::len)
}

/// The most statement text one entry keeps: a dump of large INSERTs must not fill memory and
/// the file with copies of itself. Longer text is cut (on a character boundary) and ends with
/// [`TRUNCATED_MARK`].
pub const MAX_ENTRY_SQL_BYTES: usize = 64 * 1024;
/// The most text the whole history keeps, in memory and on disk; the oldest entries go first.
pub const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
/// What ends a statement cut at [`MAX_ENTRY_SQL_BYTES`].
pub const TRUNCATED_MARK: &str = "\n/* … truncated */";

/// `sql` cut to [`MAX_ENTRY_SQL_BYTES`] (mark included), on a character boundary.
fn cap_text(mut sql: String) -> String {
    if sql.len() <= MAX_ENTRY_SQL_BYTES {
        return sql;
    }
    let cut = sql.floor_char_boundary(MAX_ENTRY_SQL_BYTES - TRUNCATED_MARK.len());
    sql.truncate(cut);
    sql.push_str(TRUNCATED_MARK);
    sql
}

#[derive(Default)]
struct FlushState {
    last_write: Option<Instant>,
    dirty: bool,
}

/// Runs recorded closer together than this are written together: rewriting the whole file for
/// every statement of a long script was the cost of the history. What is pending is written by
/// the next add after the interval, by [`QueryHistoryStore::flush`], and when the store is dropped.
const FLUSH_INTERVAL: Duration = Duration::from_secs(2);

/// Hides the passwords a statement carries (`PASSWORD 'x'`, `PASSWORD = N'x'`,
/// `IDENTIFIED BY x`, `PWD = 'x'`, `password = "x"`, and `Pwd=x` inside a connection string
/// written as a literal) before it is stored: the history file is plain text.
pub fn mask_secrets(sql: &str) -> String {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)(\b(?:PASSWORD|PASSWD|PWD|SECRET|IDENTIFIED\s+(?:BY|WITH\s+\w+\s+(?:BY|AS)))\s*(?:=\s*|\s+)?)((?:N|E|_\w+\s*)?'(?:[^']|'')*'|"(?:[^"]|"")*"|\{[^}]*\}|[^\s;,)'"]+)"#,
        )
        .expect("the secret pattern is valid")
    });
    // Whether a match starts inside a single-quoted literal is tracked as the matches go by
    // (they come in order), counting the quotes once over the whole text: counting from the
    // start for every match made a long script with many matches quadratic.
    let mut scanned = 0;
    let mut quotes = 0usize;
    SECRET
        .replace_all(sql, |c: &regex::Captures<'_>| {
            let value = &c[2];
            // A literal (with or without an `N`/`E`/`_charset` prefix) or a braced connection
            // string value is always a secret. A bare value is one inside a string literal (a
            // connection string: `'…;Pwd=x;…'`) and after Oracle's IDENTIFIED BY; elsewhere a
            // bare word after PASSWORD is a column name or a keyword (PASSWORD NULL, SELECT
            // password FROM ...).
            let bare = !value.ends_with(['\'', '"', '}']);
            let whole = c.get(0).map_or(0..0, |m| m.range());
            quotes += count_quotes(&sql.as_bytes()[scanned..whole.start]);
            let inside_literal = quotes % 2 == 1;
            quotes += count_quotes(&sql.as_bytes()[whole.clone()]);
            scanned = whole.end;
            if bare
                && !inside_literal
                && (!c[1].to_ascii_uppercase().starts_with("IDENTIFIED")
                    || is_password_keyword(value))
            {
                return c[0].to_string();
            }
            format!("{}'***'", &c[1])
        })
        .into_owned()
}

/// The single quotes in `bytes` (a doubled `''` keeps the count even, so parity reads right).
fn count_quotes(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\'').count()
}

/// The one secret-skipping rule, shared by the query history and every log that records a
/// statement: `None` when `skip_secrets` (the "Don't keep statements with passwords" preference)
/// is on and the text carries a password, else the text unchanged.
pub fn keep_statement(sql: &str, skip_secrets: bool) -> Option<&str> {
    (!(skip_secrets && carries_secret(sql))).then_some(sql)
}

/// Whether a statement carries a password: such statements are left out
/// of the history entirely when the preference asks for it, not just masked.
pub fn carries_secret(sql: &str) -> bool {
    static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)\b(CREATE|ALTER)\s+(USER|LOGIN|ROLE)\b.*\b(PASSWORD|IDENTIFIED)\b|\bSET\s+PASSWORD\b|\bIDENTIFIED\s+BY\b|\bsp_password\b|\bsp_addlogin\b")
            .expect("the credential pattern is valid")
    });
    CREDENTIAL.is_match(sql) || mask_secrets(sql) != sql
}

fn is_password_keyword(word: &str) -> bool {
    matches!(
        word.to_ascii_uppercase().as_str(),
        "NULL"
            | "EXPIRE"
            | "HISTORY"
            | "REUSE"
            | "REQUIRE"
            | "LOCK"
            | "UNLOCK"
            | "VALID"
            | "FROM"
            | "WITH"
            | "IDENTIFIED"
    )
}

impl QueryHistoryStore {
    pub const CAPACITY: usize = 5000;
    pub const FILE_NAME: &'static str = "query-history.json";

    pub fn new(paths: &gogosql_core::AppPaths) -> Self {
        Self::with_capacity(paths, Self::CAPACITY)
    }

    pub fn with_capacity(paths: &gogosql_core::AppPaths, capacity: usize) -> Self {
        Self {
            file: JsonFile::new(paths.user_data_dir().join(Self::FILE_NAME)),
            capacity: capacity.max(1),
            cache: Mutex::new(None),
            flush_state: Mutex::new(FlushState::default()),
        }
    }

    /// Every entry, newest first.
    pub fn load(&self) -> GgsResult<Vec<QueryHistoryEntry>> {
        self.with_entries(|entries| Ok(entries.list.iter().cloned().collect()))
    }

    /// Records a run at the top; the oldest entries fall off past the capacity. Passwords in
    /// the statement are masked first. The file is written at most every [`FLUSH_INTERVAL`].
    ///
    /// The text kept is capped: [`MAX_ENTRY_SQL_BYTES`] per statement (and per error message),
    /// [`MAX_TOTAL_BYTES`] for the whole history.
    pub fn add(&self, mut entry: QueryHistoryEntry) -> GgsResult<()> {
        entry.sql = cap_text(mask_secrets(&entry.sql));
        if let Some(error) = entry.error.take() {
            entry.error = Some(cap_text(mask_secrets(&error)));
        }
        self.change(false, |entries| {
            entries.bytes += text_bytes(&entry);
            entries.list.push_front(entry);
            entries.trim(self.capacity);
            true
        })
    }

    pub fn delete(&self, id: uuid::Uuid) -> GgsResult<()> {
        self.change(true, |entries| {
            let before = entries.list.len();
            entries.retain(|entry| entry.id != id);
            entries.list.len() != before
        })
    }

    pub fn clear(&self) -> GgsResult<()> {
        self.change(true, |entries| {
            *entries = Entries::default();
            true
        })
    }

    /// Writes any runs recorded since the last write.
    pub fn flush(&self) -> GgsResult<()> {
        let cache = self.cache.lock();
        let mut state = self.flush_state.lock();
        if !state.dirty {
            return Ok(());
        }
        if let Some(entries) = cache.as_ref() {
            self.write_file(&entries.list)?;
        }
        state.dirty = false;
        state.last_write = Some(Instant::now());
        Ok(())
    }

    /// Applies `edit` and writes the file when it is due. An `immediate` change (a delete, a
    /// clear: rare user actions) edits a copy that the cache takes only once it is on disk, so a
    /// failed write leaves the list as the file holds it. A recorded run edits the list in place:
    /// copying up to [`QueryHistoryStore::CAPACITY`] entries for every statement of a script was
    /// the cost; if its write fails the run stays pending and the next write retries it.
    fn change(&self, immediate: bool, edit: impl FnOnce(&mut Entries) -> bool) -> GgsResult<()> {
        self.with_entries(|entries| {
            let mut state = self.flush_state.lock();
            if immediate {
                let mut edited = Entries {
                    list: entries.list.clone(),
                    bytes: entries.bytes,
                };
                if !edit(&mut edited) {
                    return Ok(());
                }
                self.write_file(&edited.list)?;
                *entries = edited;
                state.last_write = Some(Instant::now());
                state.dirty = false;
                return Ok(());
            }
            if !edit(entries) {
                return Ok(());
            }
            state.dirty = true;
            if state
                .last_write
                .is_none_or(|t| t.elapsed() >= FLUSH_INTERVAL)
            {
                self.write_file(&entries.list)?;
                state.last_write = Some(Instant::now());
                state.dirty = false;
            }
            Ok(())
        })
    }

    /// Entries whose statement, connection name or error contains `text`, ignoring case; every
    /// entry for an empty search. Newest first, at most `limit` (only those are cloned).
    pub fn search(&self, text: &str, limit: usize) -> GgsResult<Vec<QueryHistoryEntry>> {
        let needle = text.trim().to_lowercase();
        self.with_entries(|entries| {
            Ok(entries
                .list
                .iter()
                .filter(|entry| {
                    needle.is_empty()
                        || entry.sql.to_lowercase().contains(&needle)
                        || entry.connection_name.to_lowercase().contains(&needle)
                        || entry
                            .error
                            .as_deref()
                            .is_some_and(|e| e.to_lowercase().contains(&needle))
                })
                .take(limit)
                .cloned()
                .collect())
        })
    }

    fn with_entries<R>(&self, f: impl FnOnce(&mut Entries) -> GgsResult<R>) -> GgsResult<R> {
        let mut cache = self.cache.lock();
        let entries = match cache.as_mut() {
            Some(entries) => entries,
            None => cache.insert(Entries::new(self.read_file()?)),
        };
        f(entries)
    }

    fn read_file(&self) -> GgsResult<VecDeque<QueryHistoryEntry>> {
        Ok(self.file.try_load()?.unwrap_or_default())
    }

    /// Streams the entries into the file: no JSON tree and no copy of the list in memory.
    fn write_file(&self, entries: &VecDeque<QueryHistoryEntry>) -> GgsResult<()> {
        self.file.save(entries)
    }
}

impl Drop for QueryHistoryStore {
    fn drop(&mut self) {
        if let Err(error) = self.flush() {
            tracing::error!(target: "gogosql_persistence", "The query history could not be saved: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_core::AppPaths;

    fn entry(sql: &str) -> QueryHistoryEntry {
        QueryHistoryEntry {
            connection_name: "shop".into(),
            sql: sql.into(),
            duration_ms: 12,
            row_count: Some(3),
            ..Default::default()
        }
    }

    #[test]
    fn a_huge_statement_is_kept_cut_and_the_file_has_no_nulls() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path());
        let store = QueryHistoryStore::new(&paths);
        let huge = format!(
            "INSERT INTO t VALUES ('{}é')",
            "x".repeat(MAX_ENTRY_SQL_BYTES)
        );
        store
            .add(QueryHistoryEntry {
                sql: huge,
                ..Default::default()
            })
            .unwrap();
        store.flush().unwrap();
        let kept = &QueryHistoryStore::new(&paths).load().unwrap()[0];
        assert!(kept.sql.len() <= MAX_ENTRY_SQL_BYTES);
        assert!(kept.sql.ends_with(TRUNCATED_MARK));
        let file = std::fs::read_to_string(dir.path().join(QueryHistoryStore::FILE_NAME)).unwrap();
        assert!(!file.contains("null"), "{}", &file[..200]);
    }

    #[test]
    fn the_total_text_is_capped() {
        let mut entries = Entries::default();
        for _ in 0..(MAX_TOTAL_BYTES / MAX_ENTRY_SQL_BYTES + 10) {
            let e = QueryHistoryEntry {
                sql: "x".repeat(MAX_ENTRY_SQL_BYTES),
                ..Default::default()
            };
            entries.bytes += text_bytes(&e);
            entries.list.push_front(e);
            entries.trim(QueryHistoryStore::CAPACITY);
        }
        assert!(entries.bytes <= MAX_TOTAL_BYTES);
        assert_eq!(
            entries.bytes,
            entries.list.iter().map(text_bytes).sum::<usize>()
        );
    }

    #[test]
    fn runs_come_back_newest_first_and_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path());
        let store = QueryHistoryStore::new(&paths);
        store.add(entry("SELECT 1")).unwrap();
        store.add(entry("SELECT 1")).unwrap();
        store.add(entry("SELECT 2")).unwrap();
        store.flush().unwrap();
        let reread = QueryHistoryStore::new(&paths).load().unwrap();
        let sql: Vec<_> = reread.iter().map(|e| e.sql.as_str()).collect();
        assert_eq!(
            sql,
            ["SELECT 2", "SELECT 1", "SELECT 1"],
            "every run is kept, none merged"
        );
        assert_eq!(reread[0].row_count, Some(3));
    }

    #[test]
    fn the_history_is_capped() {
        let dir = tempfile::tempdir().unwrap();
        let store = QueryHistoryStore::with_capacity(&AppPaths::with_user_data_dir(dir.path()), 3);
        for index in 0..5 {
            store.add(entry(&format!("SELECT {index}"))).unwrap();
        }
        let sql: Vec<_> = store.load().unwrap().into_iter().map(|e| e.sql).collect();
        assert_eq!(sql, ["SELECT 4", "SELECT 3", "SELECT 2"]);
    }

    #[test]
    fn search_delete_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let store = QueryHistoryStore::new(&AppPaths::with_user_data_dir(dir.path()));
        let failed = QueryHistoryEntry {
            succeeded: false,
            error: Some("relation \"nope\" does not exist".into()),
            ..entry("select * from nope")
        };
        store.add(entry("SELECT * FROM orders")).unwrap();
        store.add(failed.clone()).unwrap();
        assert_eq!(store.search("ORDERS", 10).unwrap().len(), 1);
        assert_eq!(store.search("does not exist", 10).unwrap()[0].id, failed.id);
        assert_eq!(store.search("shop", 10).unwrap().len(), 2);
        assert_eq!(store.search("  ", 10).unwrap().len(), 2);
        assert_eq!(store.search("", 1).unwrap().len(), 1);
        store.delete(failed.id).unwrap();
        assert_eq!(store.load().unwrap().len(), 1);
        store.clear().unwrap();
        assert!(store.load().unwrap().is_empty());
    }

    #[test]
    fn passwords_are_masked() {
        assert_eq!(
            mask_secrets("ALTER USER bob WITH PASSWORD 'hunter2'"),
            "ALTER USER bob WITH PASSWORD '***'"
        );
        assert_eq!(
            mask_secrets("CREATE USER u IDENTIFIED BY s3cret;"),
            "CREATE USER u IDENTIFIED BY '***';"
        );
        assert_eq!(
            mask_secrets("ALTER LOGIN x WITH PASSWORD = 'a''b'"),
            "ALTER LOGIN x WITH PASSWORD = '***'"
        );
        assert_eq!(
            mask_secrets("CREATE USER 'u'@'%' IDENTIFIED WITH mysql_native_password BY 'pw'"),
            "CREATE USER 'u'@'%' IDENTIFIED WITH mysql_native_password BY '***'"
        );
        assert_eq!(
            mask_secrets("ALTER ROLE r PASSWORD NULL"),
            "ALTER ROLE r PASSWORD NULL"
        );
        assert_eq!(mask_secrets("SELECT 1"), "SELECT 1");
        assert_eq!(
            mask_secrets("CREATE MASTER KEY ENCRYPTION BY PASSWORD = N'S3cret!'"),
            "CREATE MASTER KEY ENCRYPTION BY PASSWORD = '***'"
        );
        assert_eq!(
            mask_secrets(
                "CREATE DATABASE SCOPED CREDENTIAL c WITH IDENTITY = 'u', SECRET = N'S3cret!'"
            ),
            "CREATE DATABASE SCOPED CREDENTIAL c WITH IDENTITY = 'u', SECRET = '***'"
        );
        assert_eq!(
            mask_secrets("ALTER ROLE r PASSWORD E'pw'"),
            "ALTER ROLE r PASSWORD '***'"
        );
        assert_eq!(
            mask_secrets("SET PASSWORD = _utf8mb4'pw'"),
            "SET PASSWORD = '***'"
        );
        let masked = mask_secrets(
            "SELECT * FROM OPENROWSET('SQLNCLI', 'Server=s;Uid=u;Pwd=secret;', 'SELECT 1')",
        );
        assert!(!masked.contains("secret"), "{masked}");
        let masked = mask_secrets("SELECT * FROM OPENDATASOURCE('x', 'Password={a;b};')");
        assert!(!masked.contains("a;b"), "{masked}");
        assert_eq!(keep_statement("ALTER USER a PASSWORD 'x'", true), None);
        assert!(keep_statement("ALTER USER a PASSWORD 'x'", false).is_some());
        assert_eq!(keep_statement("SELECT 1", true), Some("SELECT 1"));
        assert!(carries_secret(
            "CREATE MASTER KEY ENCRYPTION BY PASSWORD = N'S3cret!'"
        ));
        assert_eq!(
            mask_secrets("SELECT pwd AS p, password FROM t"),
            "SELECT pwd AS p, password FROM t"
        );
    }

    /// Audit cycle 17: the literal state is tracked across matches, and a long script with many
    /// matches is masked in linear time.
    #[test]
    fn masking_tracks_literals_across_matches_and_stays_linear() {
        let masked = mask_secrets(
            "SELECT password FROM t; EXEC x 'Server=s;Pwd=one;'; SELECT pwd FROM u; EXEC y 'Pwd=two;'",
        );
        assert!(
            !masked.contains("one") && !masked.contains("two"),
            "{masked}"
        );
        assert!(masked.contains("SELECT password FROM t") && masked.contains("SELECT pwd FROM u"));
        let script = "SELECT password FROM t WHERE x = 'a';\n".repeat(200_000);
        let started = Instant::now();
        assert_eq!(mask_secrets(&script), script);
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn writes_are_batched_and_flushed_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path());
        {
            let store = QueryHistoryStore::new(&paths);
            store.add(entry("SELECT 1")).unwrap();
            store.add(entry("SELECT 2")).unwrap();
            assert_eq!(
                QueryHistoryStore::new(&paths).load().unwrap().len(),
                1,
                "the second run waits for the batch"
            );
        }
        assert_eq!(QueryHistoryStore::new(&paths).load().unwrap().len(), 2);
    }

    #[test]
    fn a_failed_write_leaves_the_cache_as_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path());
        let store = QueryHistoryStore::new(&paths);
        store.add(entry("SELECT 1")).unwrap();
        // A directory where the file goes makes every write fail.
        std::fs::remove_file(dir.path().join(QueryHistoryStore::FILE_NAME)).unwrap();
        std::fs::create_dir(dir.path().join(QueryHistoryStore::FILE_NAME)).unwrap();
        assert!(store.clear().is_err());
        assert_eq!(store.load().unwrap().len(), 1);
    }
}
