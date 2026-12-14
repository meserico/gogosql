//! The one rule for `SET`: what each assignment of a `SET` statement changes. The MCP guard turns
//! the answer into powers and the read-only check refuses anything but a known harmless session
//! setting, so both read setting names the same way: scope prefixes (`GLOBAL`, `@@SESSION.`)
//! stripped, quotes removed and `U&"…"` escapes decoded by the tokenizer and
//! [`crate::lex::unquote_identifier`].
//!
//! MySQL accepts several assignments in one `SET`, each with its own scope
//! (`SET @a = 1, GLOBAL general_log = 1`): every one is read. SQL Server takes a list of options
//! (`SET ANSI_NULLS, QUOTED_IDENTIFIER ON`) and runs on without a terminator, so only that list
//! is read; the statements after it are the guard's.

use crate::mcp_guard::McpEngine;
use crate::tokenizer::{Token, TokenKind};

/// What one assignment of a `SET` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetEffect {
    /// A harmless session setting known to the allow-list (time zone, timeouts,
    /// output formats, user variables): allowed on a read-only connection.
    Harmless,
    /// Another session setting: a read for the MCP guard, refused on a read-only connection.
    Session,
    /// The transaction mode, isolation, autocommit or read-only switch.
    Transactions,
    /// Roles, passwords, session authorization.
    Security,
    /// Server-wide scope (`GLOBAL`, `PERSIST`), how the server reads text (client character set,
    /// `standard_conforming_strings`), replication roles, or a name that cannot be read.
    ServerConfig,
    /// SQL Server `IDENTITY_INSERT`.
    IdentityInsert,
    /// The schemas unqualified names resolve in (PostgreSQL `search_path`, `SET SCHEMA`): writes
    /// nothing, but a user function can then answer to a built-in's name (`lower`), so it needs
    /// the power that runs user functions. Allowed on a read-only connection.
    SearchPath,
}

/// Session settings that change nothing but how this session reads, formats or times out.
/// Sorted for binary search.
const HARMLESS: &[&str] = &[
    "ANSI_NULLS",
    "ANSI_NULL_DFLT_OFF",
    "ANSI_NULL_DFLT_ON",
    "ANSI_PADDING",
    "ANSI_WARNINGS",
    "APPLICATION_NAME",
    "ARITHABORT",
    "ARITHIGNORE",
    "BYTEA_OUTPUT",
    "CONCAT_NULL_YIELDS_NULL",
    "CTE_MAX_RECURSION_DEPTH",
    "DATEFIRST",
    "DATEFORMAT",
    "DATESTYLE",
    "DEADLOCK_PRIORITY",
    "DIV_PRECISION_INCREMENT",
    "EXTRA_FLOAT_DIGITS",
    "FMTONLY",
    "FORCEPLAN",
    "GROUP_CONCAT_MAX_LEN",
    "IDLE_IN_TRANSACTION_SESSION_TIMEOUT",
    "INTERVALSTYLE",
    "LANGUAGE",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_TIME_NAMES",
    "LOCK_TIMEOUT",
    "MAX_EXECUTION_TIME",
    "MAX_JOIN_SIZE",
    "NET_READ_TIMEOUT",
    "NET_WRITE_TIMEOUT",
    "NOCOUNT",
    "NOEXEC",
    "NUMERIC_ROUNDABORT",
    "PARSEONLY",
    "PROFILING",
    "QUERY_GOVERNOR_COST_LIMIT",
    "QUOTED_IDENTIFIER",
    "ROWCOUNT",
    "SHOWPLAN_ALL",
    "SHOWPLAN_TEXT",
    "SHOWPLAN_XML",
    "SQL_BIG_SELECTS",
    "SQL_SELECT_LIMIT",
    "STATEMENT_TIMEOUT",
    "STATISTICS",
    "TEXTSIZE",
    "TIME",
    "TIMEZONE",
    "TIME_ZONE",
    "WAIT_TIMEOUT",
    "WORK_MEM",
];

const TRANSACTION_SETTINGS: &[&str] = &[
    "TRANSACTION",
    "CHARACTERISTICS",
    "CONSTRAINTS",
    "READ_ONLY",
    "TRANSACTION_READ_ONLY",
    "DEFAULT_TRANSACTION_READ_ONLY",
    "TX_READ_ONLY",
    "TRANSACTION_ISOLATION",
    "TX_ISOLATION",
    "DEFAULT_TRANSACTION_ISOLATION",
    "TRANSACTION_DEFERRABLE",
    "DEFAULT_TRANSACTION_DEFERRABLE",
    "AUTOCOMMIT",
    "COMPLETION_TYPE",
    "IMPLICIT_TRANSACTIONS",
    "ANSI_DEFAULTS",
    "XACT_ABORT",
    "QUERY_ONLY",
    "REMOTE_PROC_TRANSACTIONS",
];

/// Settings that change how the server reads the text of later statements (so the lexer would
/// read it differently) or bypass integrity rules.
const SERVER_SETTINGS: &[&str] = &[
    "NAMES",
    "CHARACTER",
    "CHARSET",
    "CHARACTER_SET_CLIENT",
    "CHARACTER_SET_CONNECTION",
    "CHARACTER_SET_RESULTS",
    "COLLATION_CONNECTION",
    "CLIENT_ENCODING",
    "STANDARD_CONFORMING_STRINGS",
    "BACKSLASH_QUOTE",
    "ESCAPE_STRING_WARNING",
    "SESSION_REPLICATION_ROLE",
    "SQL_LOG_BIN",
    "SQL_LOG_OFF",
    "FOREIGN_KEY_CHECKS",
    "UNIQUE_CHECKS",
    "GTID_NEXT",
    "PSEUDO_SLAVE_MODE",
    "PSEUDO_REPLICA_MODE",
    "RESOURCE",
];

const SECURITY_SETTINGS: &[&str] = &["ROLE", "PASSWORD", "AUTHORIZATION", "SESSION_AUTHORIZATION"];

/// What every assignment of the `SET` at `set_at` changes.
pub(crate) fn set_effects(
    tokens: &[Token<'_>],
    set_at: usize,
    engine: McpEngine,
) -> Vec<SetEffect> {
    let start = set_at + 1;
    let items: Vec<&[Token<'_>]> = match engine {
        // MySQL (and engines that are not known) take several assignments.
        McpEngine::MySql | McpEngine::Odbc | McpEngine::Other => {
            split_top_level(tokens.get(start..).unwrap_or(&[]))
        }
        McpEngine::SqlServer => sql_server_options(tokens.get(start..).unwrap_or(&[])),
        _ => vec![tokens.get(start..).unwrap_or(&[])],
    };
    let mut effects: Vec<SetEffect> = items.iter().map(|item| item_effect(item)).collect();
    if effects.is_empty() {
        effects.push(SetEffect::ServerConfig);
    }
    if engine == McpEngine::DuckDb {
        // Every DuckDB setting is the database instance's (file access, extensions).
        for e in &mut effects {
            if matches!(
                e,
                SetEffect::Harmless | SetEffect::Session | SetEffect::SearchPath
            ) {
                *e = SetEffect::ServerConfig;
            }
        }
    }
    effects
}

/// Assignments separated by commas outside brackets.
fn split_top_level<'t, 'a>(tokens: &'t [Token<'a>]) -> Vec<&'t [Token<'a>]> {
    let mut items = Vec::new();
    let mut depth = 0usize;
    let mut from = 0;
    for (k, t) in tokens.iter().enumerate() {
        if t.kind != TokenKind::Punctuation {
            continue;
        }
        match t.text {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            "," if depth == 0 => {
                items.push(&tokens[from..k]);
                from = k + 1;
            }
            _ => {}
        }
    }
    items.push(&tokens[from..]);
    items
}

/// SQL Server: `SET a, b ON` names a list of options; `SET @v = …` and `SET option value` one.
fn sql_server_options<'t, 'a>(tokens: &'t [Token<'a>]) -> Vec<&'t [Token<'a>]> {
    let mut items = vec![tokens];
    let mut k = 1;
    while tokens
        .get(k)
        .is_some_and(|t| t.kind == TokenKind::Punctuation && t.text == ",")
        && tokens.get(k + 1).is_some_and(|t| t.kind == TokenKind::Word)
    {
        items.push(&tokens[k + 1..]);
        k += 2;
    }
    items
}

/// The setting a token names, upper case and unquoted.
fn name(t: &Token<'_>) -> Option<String> {
    match t.kind {
        TokenKind::Word => Some(t.text.to_ascii_uppercase()),
        TokenKind::QuotedIdentifier => {
            Some(crate::lex::unquote_identifier(t.text).to_ascii_uppercase())
        }
        _ => None,
    }
}

fn item_effect(item: &[Token<'_>]) -> SetEffect {
    let Some(mut first) = item.first().and_then(name) else {
        return SetEffect::ServerConfig;
    };
    let mut k = 0;
    // A scope word: SESSION and LOCAL stay in the session, GLOBAL and PERSIST do not.
    if matches!(first.as_str(), "GLOBAL" | "PERSIST" | "PERSIST_ONLY") {
        return SetEffect::ServerConfig;
    }
    if matches!(first.as_str(), "SESSION" | "LOCAL") {
        k = 1;
        let Some(next) = item.get(1).and_then(name) else {
            return SetEffect::ServerConfig;
        };
        first = next;
    }
    // MySQL's @@scope.name forms.
    if let Some(rest) = first.strip_prefix("@@") {
        let (scope, bare) = rest.split_once('.').unwrap_or(("SESSION", rest));
        if !matches!(scope, "SESSION" | "LOCAL") {
            return SetEffect::ServerConfig;
        }
        first = bare.to_string();
    } else if first.starts_with('@') {
        // A user variable (MySQL `@a`, T-SQL `@v`): its value is an expression the guard reads.
        return SetEffect::Harmless;
    }
    // `U&"…"` that the tokenizer could not merge, `SET "x".y` and other unreadable forms.
    if first == "U" || first.starts_with("GLOBAL.") || first.starts_with("PERSIST") {
        return SetEffect::ServerConfig;
    }
    let second = item.get(k + 1).and_then(name).unwrap_or_default();
    if SECURITY_SETTINGS.contains(&first.as_str())
        || (first == "DEFAULT" && second == "ROLE")
        || (first == "SESSION" && second == "AUTHORIZATION")
    {
        return SetEffect::Security;
    }
    if TRANSACTION_SETTINGS.contains(&first.as_str()) {
        return SetEffect::Transactions;
    }
    if SERVER_SETTINGS.contains(&first.as_str()) {
        return SetEffect::ServerConfig;
    }
    if first == "IDENTITY_INSERT" {
        return SetEffect::IdentityInsert;
    }
    if matches!(first.as_str(), "SEARCH_PATH" | "SCHEMA") {
        return SetEffect::SearchPath;
    }
    if HARMLESS.binary_search(&first.as_str()).is_ok() {
        // `SET TIME ZONE`, `SET STATISTICS IO ON` and the like.
        return SetEffect::Harmless;
    }
    SetEffect::Session
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenizer::tokenize;
    use gogosql_abstractions::SplitterOptions;

    fn effects(sql: &str, engine: McpEngine, options: &SplitterOptions) -> Vec<SetEffect> {
        let tokens: Vec<_> = tokenize(sql, Some(options))
            .into_iter()
            .filter(Token::is_significant)
            .collect();
        set_effects(&tokens, 0, engine)
    }

    /// Audit cycle 32: PostgreSQL's setting spelling of SET SESSION AUTHORIZATION.
    #[test]
    fn session_authorization_setting_is_security() {
        let pg = SplitterOptions::postgresql();
        for sql in [
            "SET session_authorization = 'x'",
            "SET session_authorization TO x",
            "SET SESSION AUTHORIZATION x",
        ] {
            assert_eq!(
                effects(sql, McpEngine::PostgreSql, &pg),
                vec![SetEffect::Security],
                "{sql}"
            );
        }
    }

    #[test]
    fn harmless_list_is_sorted() {
        assert!(HARMLESS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn every_mysql_assignment_is_read() {
        let my = SplitterOptions::mysql(true);
        use SetEffect::*;
        assert_eq!(
            effects(
                "SET @a = 1, GLOBAL general_log_file = '/x.php', GLOBAL general_log = 1",
                McpEngine::MySql,
                &my
            ),
            vec![Harmless, ServerConfig, ServerConfig]
        );
        assert_eq!(
            effects(
                "SET @@SESSION.sql_mode = '', @@GLOBAL.local_infile = 1",
                McpEngine::MySql,
                &my
            ),
            vec![Session, ServerConfig]
        );
        assert_eq!(
            effects("SET NAMES gbk", McpEngine::MySql, &my),
            vec![ServerConfig]
        );
        assert_eq!(
            effects("SET CHARACTER SET gbk", McpEngine::MySql, &my),
            vec![ServerConfig]
        );
    }

    #[test]
    fn postgres_reads_one_assignment_with_a_list_value() {
        let pg = SplitterOptions::postgresql();
        use SetEffect::*;
        assert_eq!(
            effects("SET search_path = a, b", McpEngine::PostgreSql, &pg),
            vec![SearchPath]
        );
        assert_eq!(
            effects(
                "SET standard_conforming_strings = off",
                McpEngine::PostgreSql,
                &pg
            ),
            vec![ServerConfig]
        );
        assert_eq!(
            effects(
                "SET U&\"default_\\0074ransaction_read\\005fonly\" = off",
                McpEngine::PostgreSql,
                &pg
            ),
            vec![Transactions]
        );
        assert_eq!(
            effects("SET SESSION AUTHORIZATION x", McpEngine::PostgreSql, &pg),
            vec![Security]
        );
    }

    #[test]
    fn sql_server_reads_its_option_list_only() {
        let ms = SplitterOptions::sqlserver();
        use SetEffect::*;
        assert_eq!(
            effects(
                "SET NOCOUNT ON SELECT a, b FROM t",
                McpEngine::SqlServer,
                &ms
            ),
            vec![Harmless]
        );
        assert_eq!(
            effects(
                "SET ANSI_NULLS, IMPLICIT_TRANSACTIONS ON",
                McpEngine::SqlServer,
                &ms
            ),
            vec![Harmless, Transactions]
        );
    }
}
