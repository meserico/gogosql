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
}

static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();

pub fn get() -> parking_lot::MutexGuard<'static, Shared> {
    SHARED.get_or_init(|| Mutex::new(Shared::default())).lock()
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

/// Reads every saved query's keyword again.
pub fn reload_keywords(user_data_dir: &std::path::Path) {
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
            if path.is_dir() {
                walk(&path, found, depth + 1);
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
                && let Ok(text) = std::fs::read_to_string(&path)
                && let Some(keyword) = keyword_of(&text)
            {
                let body = text
                    .lines()
                    .filter(|l| keyword_of(l).is_none())
                    .collect::<Vec<_>>()
                    .join("\n");
                found.push(SavedKeyword {
                    keyword,
                    path,
                    body,
                });
            }
        }
    }
    walk(&saved_queries_dir(user_data_dir), &mut found, 0);
    let mut s = get();
    s.saved_keywords = found;
    s.saved_keywords_loaded = true;
}

/// The saved query a keyword expands to.
pub fn saved_query_for(user_data_dir: &std::path::Path, keyword: &str) -> Option<String> {
    if !get().saved_keywords_loaded {
        reload_keywords(user_data_dir);
    }
    // The keyword line is how the query is found, not part of it (left out of the body).
    get()
        .saved_keywords
        .iter()
        .find(|k| k.keyword.eq_ignore_ascii_case(keyword))
        .map(|k| k.body.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_keyword_line() {
        assert_eq!(
            keyword_of("-- keyword: top10\nselect 1").as_deref(),
            Some("top10")
        );
        assert_eq!(keyword_of("select 1"), None);
    }
}
