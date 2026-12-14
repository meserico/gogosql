//! What the editors and the workbench panels share: the outline of the editor in front, a
//! "go to" request from the Outline panel, the saved queries' keywords, and the notifications a
//! PostgreSQL LISTEN produced.
//!
//! **Observer**-style mailbox: a writer drops the newest state here, readers look at it on their
//! next frame. Nothing here owns a document or a session.

use crate::documents::DocumentId;
use gogosql_sql::directives::OutlineItem;
use parking_lot::Mutex;
use std::sync::OnceLock;

/// The outline the editor in front published.
#[derive(Debug, Clone, Default)]
pub struct PublishedOutline {
    pub document: Option<DocumentId>,
    pub title: String,
    pub items: Vec<OutlineItem>,
    /// The caret's byte offset, so the panel highlights the entry under it.
    pub caret: usize,
}

/// A saved query reachable by keyword from the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedKeyword {
    pub keyword: String,
    pub path: std::path::PathBuf,
    /// The query without its `-- keyword:` line, read once with the keyword so the editor
    /// does not read files while it draws.
    pub body: String,
}

#[derive(Default)]
pub struct Shared {
    pub outline: PublishedOutline,
    /// (document, start byte, end byte) the Outline panel asked to select.
    pub goto: Option<(DocumentId, usize, usize)>,
    pub saved_keywords: Vec<SavedKeyword>,
    pub saved_keywords_loaded: bool,
    /// Bumped whenever `saved_keywords` is replaced, so the editors rebuild their triggers.
    pub saved_keywords_generation: u64,
    /// A background scan of the saved queries is under way.
    saved_keywords_loading: bool,
    /// A reload was asked for while a scan ran (a query saved meanwhile): the scan runs again
    /// once it ends, so the new keyword is not missed.
    saved_keywords_dirty: bool,
}

/// A saved query whose body is larger than this is not offered as a keyword expansion: its
/// text would be held in memory for the editor.
const KEYWORD_BODY_LIMIT: u64 = 256 * 1024;

static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();

/// The one instance the application uses (**Singleton**); the functions below that take a
/// `&Mutex<Shared>` work on any instance, so tests can use their own.
fn shared() -> &'static Mutex<Shared> {
    SHARED.get_or_init(|| Mutex::new(Shared::default()))
}

pub fn get() -> parking_lot::MutexGuard<'static, Shared> {
    shared().lock()
}

/// The folder saved queries live in.
pub fn saved_queries_dir(user_data_dir: &std::path::Path) -> std::path::PathBuf {
    user_data_dir.join("queries")
}

/// The `-- keyword: x` line of a saved query.
pub fn keyword_of(text: &str) -> Option<String> {
    text.lines().take(5).find_map(|line| {
        let body = line.trim().strip_prefix("--")?.trim();
        let (key, value) = body.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case("keyword")
            .then(|| value.trim().to_string())
            .filter(|v| !v.is_empty() && !v.contains(char::is_whitespace))
    })
}

/// Reads every saved query's keyword again, on a background thread: the editor never waits for
/// the folder walk. The list is swapped in when the scan ends (and the editor repaints then).
/// Only the first lines of each file are read; a body is read only for a file with a keyword.
pub fn reload_keywords(user_data_dir: &std::path::Path) {
    reload_keywords_in(shared(), user_data_dir);
}

/// [`reload_keywords`] on `state`.
fn reload_keywords_in(state: &'static Mutex<Shared>, user_data_dir: &std::path::Path) {
    {
        let mut s = state.lock();
        if s.saved_keywords_loading {
            s.saved_keywords_dirty = true;
            return;
        }
        s.saved_keywords_loading = true;
    }
    let dir = saved_queries_dir(user_data_dir);
    let spawned = std::thread::Builder::new()
        .name("gogosql-saved-keywords".into())
        .spawn(move || {
            // Clears the flag however the scan ends, a panic included, so a later reload runs.
            struct Loading(&'static Mutex<Shared>);
            impl Drop for Loading {
                fn drop(&mut self) {
                    self.0.lock().saved_keywords_loading = false;
                }
            }
            let _loading = Loading(state);
            scan_until_clean(state, &dir);
        });
    if spawned.is_err() {
        state.lock().saved_keywords_loading = false;
    }
}

/// Scans `dir` into `state`, again as long as a reload was asked for during the scan.
fn scan_until_clean(state: &Mutex<Shared>, dir: &std::path::Path) {
    loop {
        let found = scan_keywords(dir);
        let mut s = state.lock();
        s.saved_keywords = found;
        s.saved_keywords_generation += 1;
        s.saved_keywords_loaded = true;
        if !std::mem::take(&mut s.saved_keywords_dirty) {
            break;
        }
    }
}

/// The query without its `-- keyword:` line: only that header line goes (it is among the
/// first five), a comment of the same shape further down stays part of the body.
fn without_keyword_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut dropped = false;
    for (i, line) in text.lines().enumerate() {
        if !dropped && i < 5 && keyword_of(line).is_some() {
            dropped = true;
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

/// The first lines of a file, where a `-- keyword:` line may be.
fn head_lines(path: &std::path::Path) -> Option<String> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).ok()?;
    let mut head = String::new();
    for line in std::io::BufReader::new(file).lines().take(5) {
        head.push_str(&line.ok()?);
        head.push('\n');
    }
    Some(head)
}

/// Walks the saved-queries folder (eight levels at most) for queries with a keyword.
fn scan_keywords(root: &std::path::Path) -> Vec<SavedKeyword> {
    let mut found = Vec::new();
    fn walk(dir: &std::path::Path, found: &mut Vec<SavedKeyword>, depth: usize) {
        if depth > 8 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // The entry's own type, links not followed: no extra stat, and a link to a parent
            // folder cannot send the walk round in circles.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&path, found, depth + 1);
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
                && entry
                    .metadata()
                    .is_ok_and(|m| m.len() <= KEYWORD_BODY_LIMIT)
                && let Some(keyword) = head_lines(&path).and_then(|h| keyword_of(&h))
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                let body = without_keyword_line(&text);
                found.push(SavedKeyword {
                    keyword,
                    path,
                    body,
                });
            }
        }
    }
    walk(root, &mut found, 0);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reload asked for while a scan runs is not lost: the scan runs once more when it ends.
    #[test]
    fn a_reload_during_a_scan_scans_again() {
        let state: &'static Mutex<Shared> = Box::leak(Box::new(Mutex::new(Shared::default())));
        let data = tempfile::tempdir().unwrap();
        let dir = saved_queries_dir(data.path());
        std::fs::create_dir_all(&dir).unwrap();
        // A scan is running: the reload is remembered instead of starting a second one.
        state.lock().saved_keywords_loading = true;
        reload_keywords_in(state, data.path());
        assert!(state.lock().saved_keywords_dirty);
        assert_eq!(state.lock().saved_keywords_generation, 0);
        // The query saved meanwhile is found by the scan that follows.
        std::fs::write(dir.join("q.sql"), "-- keyword: hello\nselect 1").unwrap();
        scan_until_clean(state, &dir);
        let s = state.lock();
        assert_eq!(s.saved_keywords_generation, 2, "scanned twice");
        assert!(!s.saved_keywords_dirty);
        assert!(s.saved_keywords.iter().any(|k| k.keyword == "hello"));
    }

    #[test]
    fn reads_the_keyword_line() {
        assert_eq!(
            keyword_of("-- keyword: top10\nselect 1").as_deref(),
            Some("top10")
        );
        assert_eq!(keyword_of("select 1"), None);
    }

    #[test]
    fn only_the_header_keyword_line_is_dropped() {
        let text = "-- keyword: top\nselect 1\n\n\n\n-- keyword: kept\nselect 2";
        assert_eq!(
            without_keyword_line(text),
            "select 1\n\n\n\n-- keyword: kept\nselect 2"
        );
    }
}
