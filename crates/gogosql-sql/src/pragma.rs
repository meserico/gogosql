//! The one PRAGMA rule (SQLite, DuckDB), shared by the MCP guard and the read-only check so the
//! two never disagree: a PRAGMA reads only when its name is on a known read-only list and it is
//! written in a form that reads. Everything else (an assignment, a call form that sets the value,
//! a pragma that acts such as `optimize`, `wal_checkpoint` or `force_checkpoint`, or a name not
//! known at all) is a write: fail closed.

use crate::tokenizer::{Token, TokenKind};

/// Pragmas whose argument names what to read (`PRAGMA table_info(t)`), or which read without
/// one. Upper case, sorted for binary search.
const READ_WITH_ARGUMENT: &[&str] = &[
    "COLLATION_LIST",
    "DATABASE_LIST",
    "FOREIGN_KEY_CHECK",
    "FOREIGN_KEY_LIST",
    "FUNCTION_LIST",
    "INDEX_INFO",
    "INDEX_LIST",
    "INDEX_XINFO",
    "INTEGRITY_CHECK",
    "MODULE_LIST",
    "PRAGMA_LIST",
    "QUICK_CHECK",
    "SHOW",
    "SHOW_TABLES",
    "SHOW_TABLES_EXPANDED",
    "STORAGE_INFO",
    "TABLE_INFO",
    "TABLE_LIST",
    "TABLE_XINFO",
];

/// Pragmas that, written bare (`PRAGMA user_version`), only report their current value. Written
/// with `= value` or `(value)` they set it. Upper case, sorted for binary search.
const READ_BARE: &[&str] = &[
    "APPLICATION_ID",
    "AUTOMATIC_INDEX",
    "AUTO_VACUUM",
    "BUSY_TIMEOUT",
    "CACHE_SIZE",
    "CACHE_SPILL",
    "CELL_SIZE_CHECK",
    "CHECKPOINT_FULLFSYNC",
    "COMPILE_OPTIONS",
    "DATABASE_SIZE",
    "DATA_VERSION",
    "DEFER_FOREIGN_KEYS",
    "ENCODING",
    "FOREIGN_KEYS",
    "FREELIST_COUNT",
    "FULLFSYNC",
    "FUNCTIONS",
    "IGNORE_CHECK_CONSTRAINTS",
    "JOURNAL_MODE",
    "JOURNAL_SIZE_LIMIT",
    "LEGACY_ALTER_TABLE",
    "LOCKING_MODE",
    "MAX_PAGE_COUNT",
    "MMAP_SIZE",
    "PAGE_COUNT",
    "PAGE_SIZE",
    "PLATFORM",
    "QUERY_ONLY",
    "READ_UNCOMMITTED",
    "RECURSIVE_TRIGGERS",
    "REVERSE_UNORDERED_SELECTS",
    "SCHEMA_VERSION",
    "SECURE_DELETE",
    "SYNCHRONOUS",
    "TEMP_STORE",
    "THREADS",
    "TRUSTED_SCHEMA",
    "USER_AGENT",
    "USER_VERSION",
    "VERSION",
    "WAL_AUTOCHECKPOINT",
];

/// Whether the PRAGMA whose keyword is `tokens[at]` (significant tokens only) only reads.
pub(crate) fn is_read(tokens: &[Token<'_>], at: usize) -> bool {
    let Some(name) = tokens
        .get(at + 1)
        .filter(|t| t.kind == TokenKind::Word)
        .map(|t| t.text.rsplit('.').next().unwrap_or("").to_ascii_uppercase())
    else {
        return false;
    };
    let punct = |p: &str| {
        tokens
            .get(at + 2)
            .is_some_and(|t| t.kind == TokenKind::Punctuation && t.text == p)
    };
    if punct("=") {
        return false;
    }
    if READ_WITH_ARGUMENT.binary_search(&name.as_str()).is_ok() {
        return true;
    }
    // Bare: nothing after the name (a trailing `;` aside).
    let bare = tokens
        .get(at + 2)
        .is_none_or(|t| t.kind == TokenKind::Punctuation && t.text == ";");
    bare && READ_BARE.binary_search(&name.as_str()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenizer::tokenize;

    fn read(sql: &str) -> bool {
        let tokens: Vec<Token> = tokenize(sql, None)
            .into_iter()
            .filter(Token::is_significant)
            .collect();
        is_read(&tokens, 0)
    }

    #[test]
    fn lists_are_sorted() {
        assert!(READ_WITH_ARGUMENT.is_sorted());
        assert!(READ_BARE.is_sorted());
    }

    #[test]
    fn only_known_reads_are_reads() {
        assert!(read("PRAGMA table_info(t)"));
        assert!(read("PRAGMA main.table_info(t)"));
        assert!(read("PRAGMA user_version"));
        assert!(read("PRAGMA foreign_keys"));
        assert!(read("PRAGMA database_size"));
        assert!(!read("PRAGMA foreign_keys = 0"));
        assert!(!read("PRAGMA foreign_keys(0)"));
        assert!(!read("PRAGMA writable_schema(1)"));
        assert!(!read("PRAGMA journal_mode(DELETE)"));
        assert!(!read("PRAGMA optimize"));
        assert!(!read("PRAGMA incremental_vacuum"));
        assert!(!read("PRAGMA wal_checkpoint"));
        assert!(!read("PRAGMA shrink_memory"));
        assert!(!read("PRAGMA force_checkpoint"));
        assert!(!read("PRAGMA enable_profiling"));
        assert!(!read("PRAGMA disable_optimizer"));
        assert!(!read("PRAGMA enable_checkpoint_on_shutdown"));
        assert!(!read("PRAGMA"));
    }
}
