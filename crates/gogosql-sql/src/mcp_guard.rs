//! The MCP permission classifier: reads SQL with the shared tokenizer and splitter and works
//! out, per engine, which powers ([`McpPowers`]) running it needs, whether it runs a stored
//! procedure or dynamic SQL, and which user functions it calls.
//!
//! It reads the words of every statement, not just the first one, so a SQL Server batch without
//! semicolons, a data-modifying CTE or `SELECT … INTO` are caught; string literals, comments and
//! quoted identifiers are never read as keywords. Anything it does not recognise is refused
//! (fail closed). Each statement keyword is handled by its own rule: a Chain of Responsibility
//! keyed on the leading word, re-entered for every statement keyword met inside a statement.
//!
//! Function calls are read by their unquoted, schema-aware name ([`crate::callee`]), so a quoted
//! or qualified name is classified like the bare one; the query of `CREATE TABLE … AS`, a view
//! or a materialized view and the expressions of an index are read like any query. The guard
//! never panics: malformed input is classified as needing every power.

use crate::functions::Effect;
use crate::splitter::split;
use crate::tokenizer::{Token, TokenKind, tokenize, tokenize_checked};
use gogosql_abstractions::{McpPower as P, McpPowers, SplitterOptions};

/// The engine whose rules apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpEngine {
    PostgreSql,
    SqlServer,
    MySql,
    Oracle,
    Sqlite,
    DuckDb,
    Odbc,
    Other,
}

impl McpEngine {
    /// The engine of a provider id (`postgresql`, `sqlserver`…).
    pub fn from_provider(id: &str) -> Self {
        match id.to_ascii_lowercase().as_str() {
            "postgresql" | "postgres" => Self::PostgreSql,
            "sqlserver" | "mssql" => Self::SqlServer,
            "mysql" | "mariadb" => Self::MySql,
            "oracle" => Self::Oracle,
            "sqlite" => Self::Sqlite,
            "duckdb" => Self::DuckDb,
            "odbc" => Self::Odbc,
            _ => Self::Other,
        }
    }
}

/// What a piece of SQL needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Requirement {
    pub powers: McpPowers,
    /// Runs a stored procedure or an anonymous block: refused unless procedures are allowed.
    pub procedure: bool,
    /// Runs SQL built from a string (EXECUTE IMMEDIATE, sp_executesql, PREPARE…).
    pub dynamic: bool,
    /// The first statement whose leading word is not recognised.
    pub unrecognised: Option<String>,
    /// User functions called (as written, schema-qualified where they were; upper case), for engine checks such as Oracle's
    /// autonomous transactions.
    pub functions: Vec<String>,
    /// Takes row locks without changing data (`SELECT … FOR UPDATE`, `FOR SHARE`, `LOCK IN SHARE
    /// MODE`, T-SQL `UPDLOCK`/`XLOCK` hints): needs the row-locking power, never UPDATE.
    pub row_lock: bool,
    /// SQL Server: names met alone at the start of a batch. T-SQL runs a procedure written that
    /// way, but an unrecognised statement looks the same; [`Requirement::resolve_bare_calls`]
    /// tells them apart with the catalog. Until then each counts as a procedure call.
    pub bare_calls: Vec<String>,
    /// Oracle: every name the statements mention outside a call's brackets. Oracle runs a
    /// function without parameters written bare (`SELECT pkg.f FROM dual`), so each is checked
    /// like a call for autonomous transactions (a name that is no routine matches nothing).
    pub names: Vec<String>,
    /// Something a read-only connection refuses although it needs no writing power: a session
    /// setting outside the harmless list, a transaction statement that may lift the read-only
    /// mode (`READ WRITE`), locks, `RESET`.
    pub outside_read_only: bool,
}

/// Why a requirement is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Unrecognised(String),
    Procedure,
    Missing(Vec<P>),
}

impl Requirement {
    fn need(&mut self, powers: &[P]) {
        for p in powers {
            self.powers = self.powers.with(*p);
        }
    }

    /// Checks the requirement against the powers granted.
    pub fn check(
        &self,
        granted: McpPowers,
        allow_procedures: bool,
        engine: McpEngine,
    ) -> Result<(), Refusal> {
        if let Some(word) = &self.unrecognised
            && !(engine == McpEngine::Odbc && granted.has(P::OdbcGeneric))
        {
            return Err(Refusal::Unrecognised(word.clone()));
        }
        if (self.procedure || self.dynamic) && !allow_procedures {
            return Err(Refusal::Procedure);
        }
        let missing: Vec<P> = self.powers.missing(granted).collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(Refusal::Missing(missing))
        }
    }

    /// Whether anything may change: a power that writes, a procedure or dynamic SQL.
    pub fn writes(&self) -> bool {
        self.procedure || self.dynamic || self.powers.can_write()
    }

    /// Whether the statements can run inside a read-only transaction (they write nothing and
    /// take no row locks, which a read-only transaction refuses on several engines).
    pub fn is_read(&self) -> bool {
        !self.writes() && !self.row_lock
    }

    /// SQL Server: decides each name met alone at the start of a batch with `kind`, which
    /// answers from the catalog whether the name is a procedure (`Some(true)`), something else
    /// or nothing (`Some(false)`), or cannot be looked up (`None`). Anything but a procedure is
    /// an unrecognised statement and is refused; so is a name that cannot be looked up (fail
    /// closed).
    pub fn resolve_bare_calls(&mut self, mut kind: impl FnMut(&str) -> Option<bool>) {
        for name in std::mem::take(&mut self.bare_calls) {
            if kind(&name) != Some(true) {
                self.unrecognised.get_or_insert(name);
            }
        }
    }
}

/// Classifies `sql` (any number of statements) for `engine`.
pub fn classify(sql: &str, engine: McpEngine, options: &SplitterOptions) -> Requirement {
    // Fail safe: a bug on hostile input must refuse, never take the process down.
    std::panic::catch_unwind(|| classify_unguarded(sql, engine, options)).unwrap_or_else(|_| {
        Requirement {
            powers: McpPowers::ALL,
            procedure: true,
            dynamic: true,
            unrecognised: Some(sql.chars().take(40).collect()),
            ..Requirement::default()
        }
    })
}

pub(crate) fn classify_unguarded(
    sql: &str,
    engine: McpEngine,
    options: &SplitterOptions,
) -> Requirement {
    let mut req = Requirement::default();
    // Fail closed on the lexing itself: every reading the server could make (a session setting
    // can switch backslash escapes or `"` strings) is classified and the needs are added up, and
    // a text with an unterminated string, comment or quote is refused outright, since the server
    // may end it elsewhere.
    for reading in crate::lexer::readings(options) {
        if !tokenize_checked(sql, Some(&reading)).1 {
            req.unrecognised
                .get_or_insert_with(|| sql.chars().take(40).collect());
            return req;
        }
        classify_reading(sql, engine, &reading, &mut req);
    }
    req
}

fn classify_reading(
    sql: &str,
    engine: McpEngine,
    options: &SplitterOptions,
    req: &mut Requirement,
) {
    for statement in split(sql, options) {
        let tokens: Vec<Token> = tokenize(&statement.text, Some(options))
            .into_iter()
            .filter(Token::is_significant)
            .collect();
        if tokens.is_empty() {
            continue;
        }
        let words: Vec<String> = tokens
            .iter()
            .map(|t| {
                if t.kind == TokenKind::Word {
                    t.text.to_ascii_uppercase()
                } else {
                    String::new()
                }
            })
            .collect();
        Statement {
            engine,
            tokens: &tokens,
            words: &words,
            req,
        }
        .run();
    }
}

struct Statement<'a, 'r> {
    engine: McpEngine,
    tokens: &'a [Token<'a>],
    words: &'a [String],
    req: &'r mut Requirement,
}

/// Words that start a statement inside another one (a T-SQL batch, a CTE, EXPLAIN ANALYZE).
const NESTED_LEADS: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "TRUNCATE",
    "CREATE",
    "ALTER",
    "DROP",
    "GRANT",
    "REVOKE",
    "DENY",
    "EXEC",
    "EXECUTE",
    "CALL",
    "BACKUP",
    "RESTORE",
    "KILL",
    "SHUTDOWN",
    "DBCC",
    "RECONFIGURE",
    "BULK",
    "USE",
];

impl<'a> Statement<'a, '_> {
    fn w(&self, i: usize) -> &'a str {
        self.words.get(i).map_or("", String::as_str)
    }
    fn punct(&self, i: usize, p: &str) -> bool {
        self.tokens
            .get(i)
            .is_some_and(|t| t.kind == TokenKind::Punctuation && t.text == p)
    }
    /// The word `back` places before `i` (empty before the start).
    fn wb(&self, i: usize, back: usize) -> &'a str {
        i.checked_sub(back).map_or("", |k| self.w(k))
    }
    /// The words from `from` on (empty past the end).
    fn words_from(&self, from: usize) -> &'a [String] {
        self.words.get(from..).unwrap_or(&[])
    }
    fn has_word(&self, from: usize, w: &str) -> bool {
        self.words_from(from).iter().any(|x| x == w)
    }
    fn mssql(&self) -> bool {
        self.engine == McpEngine::SqlServer
    }

    fn run(mut self) {
        let mut lead = 0;
        while self.punct(lead, "(") || self.punct(lead, "{") {
            lead += 1;
        }
        if self.w(lead).is_empty() {
            let text = self.tokens.get(lead).map_or("(", |t| t.text);
            self.req
                .unrecognised
                .get_or_insert_with(|| text.to_string());
            return;
        }
        let Some(scan) = self.lead(lead) else {
            return;
        };
        self.scan(lead, scan);
    }

    /// The rule of a statement keyword at `i`. Returns whether the rest is to be scanned (and
    /// how), `None` when the statement is done (a routine body, an unknown word).
    fn lead(&mut self, i: usize) -> Option<Scan> {
        let e = self.engine;
        let next = self.w(i + 1).to_string();
        let word = self.w(i).to_string();
        let has_into = self.has_word(i, "INTO");
        let read_write = self.has_word(i, "WRITE");
        let r = &mut *self.req;
        match word.as_str() {
            "SELECT" | "WITH" | "VALUES" | "TABLE" | "FROM" | "SUMMARIZE" | "EXPLAIN" => {
                r.need(&[P::ReadData]);
            }
            "SHOW" | "DESCRIBE" | "DESC" | "HELP" => r.need(&[P::ReadMetadata]),
            "PRAGMA" => {
                self.pragma(i);
                return None;
            }
            "INSERT" => r.need(&[P::Insert]),
            "UPDATE" if next == "STATISTICS" => r.need(&[P::Maintenance]),
            "UPDATE" => r.need(&[P::Update]),
            "DELETE" => r.need(&[P::Delete]),
            "MERGE" | "UPSERT" => r.need(&[P::Merge]),
            "REPLACE" => r.need(&[P::Insert, P::Delete]),
            "TRUNCATE" => r.need(&[P::Truncate]),
            "CREATE" => return self.create(i),
            "ALTER" => return self.alter(i),
            "DROP" => self.drop(i),
            "RENAME" if next == "USER" => r.need(&[P::Security]),
            "RENAME" | "COMMENT" => r.need(&[P::Alter]),
            "GRANT" | "REVOKE" | "DENY" => {
                r.need(&[P::Security]);
                return None;
            }
            "BEGIN" | "DECLARE" if e == McpEngine::Oracle => {
                self.block();
                return None;
            }
            "BEGIN" if e == McpEngine::SqlServer => match next.as_str() {
                "TRAN" | "TRANSACTION" | "DISTRIBUTED" => r.need(&[P::Transactions]),
                "DIALOG" | "CONVERSATION" => r.need(&[P::Insert]),
                _ => {}
            },
            "END" if e == McpEngine::SqlServer && next == "CONVERSATION" => r.need(&[P::Delete]),
            // START REPLICA, START SLAVE, START GROUP_REPLICATION.
            "START" if next != "TRANSACTION" => {
                r.need(&[P::ServerConfig]);
                if e == McpEngine::MySql {
                    r.need(&[P::MySetGlobal]);
                }
            }
            "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "END"
            | "ABORT" | "SAVE" => {
                r.need(&[P::Transactions]);
                // `BEGIN READ WRITE`, `START TRANSACTION READ WRITE` lift a read-only session.
                if read_write {
                    r.outside_read_only = true;
                }
            }
            "LOCK" | "UNLOCK" => {
                r.need(&[P::Transactions]);
                r.outside_read_only = true;
            }
            // PostgreSQL resets session settings; MySQL's RESET MASTER / REPLICA / BINARY LOGS
            // deletes logs and replication state, DuckDB's resets instance settings.
            "RESET" if e == McpEngine::PostgreSql => {
                r.need(&[P::Transactions]);
                r.outside_read_only = true;
            }
            "RESET" => r.need(&[P::ServerConfig]),
            "DECLARE" => r.need(&[P::ReadData]),
            "SET" => self.set(i),
            "USE" | "DEALLOCATE" | "DISCARD" | "LISTEN" | "UNLISTEN" => r.need(&[P::ReadData]),
            "NOTIFY" => r.need(&[P::Update]),
            "EXEC" | "EXECUTE" => {
                self.exec(i);
                return None;
            }
            "CALL" => {
                self.procedure();
                return None;
            }
            "DO" if e == McpEngine::PostgreSql => {
                self.block();
                return None;
            }
            "PREPARE" => {
                self.dynamic();
                return None;
            }
            "COPY" => self.copy(i),
            "LOAD" => match e {
                McpEngine::MySql => r.need(&[P::MyLoadData, P::Files, P::Insert]),
                McpEngine::DuckDb => r.need(&[P::DuckExtensions]),
                _ => r.need(&[P::ServerConfig]),
            },
            "INSTALL" if e == McpEngine::DuckDb => r.need(&[P::DuckExtensions]),
            "FORCE" if next == "INSTALL" && e == McpEngine::DuckDb => r.need(&[P::DuckExtensions]),
            // MySQL INSTALL PLUGIN … SONAME loads native code into the server.
            "INSTALL" | "UNINSTALL" => r.need(&[P::ServerConfig]),
            "FORCE" | "CHECKPOINT" | "ANALYZE" | "ANALYSE" | "REINDEX" | "CLUSTER" | "OPTIMIZE"
            | "REPAIR" | "CHECKSUM" | "CHECK" | "REFRESH" => r.need(&[P::Maintenance]),
            "VACUUM" => {
                if e == McpEngine::Sqlite && has_into {
                    r.need(&[P::LiteVacuumInto, P::Files]);
                    return None;
                }
                r.need(&[P::Maintenance]);
            }
            "ATTACH" | "DETACH" => match e {
                McpEngine::Sqlite => r.need(&[P::LiteAttach]),
                McpEngine::DuckDb => r.need(&[P::DuckAttach]),
                _ => r.need(&[P::ServerConfig]),
            },
            "BACKUP" | "RESTORE" => {
                r.need(&[P::BackupRestore]);
                if e == McpEngine::SqlServer {
                    r.need(&[P::MsBackupRestore]);
                }
                return None;
            }
            "KILL" => {
                r.need(&[P::Sessions]);
                if e == McpEngine::MySql {
                    r.need(&[P::MyKill]);
                }
            }
            "SHUTDOWN" | "STARTUP" => {
                r.need(&[P::ServerConfig]);
                match e {
                    McpEngine::SqlServer => r.need(&[P::MsShutdown]),
                    McpEngine::Oracle => r.need(&[P::OraShutdown]),
                    _ => {}
                }
            }
            "DBCC" => {
                r.need(&[P::Maintenance]);
                if !DBCC_READS.contains(&next.as_str()) {
                    r.need(&[P::MsDbccWrite]);
                }
            }
            "RECONFIGURE" => r.need(&[P::ServerConfig, P::MsSpConfigure]),
            "FLUSH" => r.need(&[P::Maintenance, P::MyFlush]),
            "PURGE" => r.need(&[P::Drop, P::OraPurge]),
            "FLASHBACK" => r.need(&[P::Alter, P::OraFlashback]),
            "EXPORT" => r.need(&[P::Files, P::DuckFileWrite]),
            "IMPORT" => r.need(&[P::Files, P::Create, P::Insert]),
            "BULK" => r.need(&[P::Insert, P::Files]),
            "OPEN" | "CLOSE"
                if e == McpEngine::SqlServer
                    && matches!(next.as_str(), "MASTER" | "SYMMETRIC" | "ALL") =>
            {
                r.need(&[P::Security]);
            }
            "PRINT" | "RAISERROR" | "THROW" | "IF" | "ELSE" | "WHILE" | "WAITFOR" | "RETURN"
            | "BREAK" | "CONTINUE" | "GOTO" | "OPEN" | "FETCH" | "CLOSE" | "READTEXT"
            | "REVERT"
                if e == McpEngine::SqlServer =>
            {
                r.need(&[P::ReadData]);
            }
            "WRITETEXT" | "UPDATETEXT" | "MOVE" | "GET" if e == McpEngine::SqlServer => {
                r.need(&[P::Update]);
            }
            "SEND" if e == McpEngine::SqlServer => r.need(&[P::Insert]),
            "RECEIVE" if e == McpEngine::SqlServer => r.need(&[P::Delete]),
            "SETUSER" if e == McpEngine::SqlServer => r.need(&[P::Security]),
            "ENABLE" | "DISABLE" if e == McpEngine::SqlServer => r.need(&[P::Alter]),
            // T-SQL: a procedure name alone at the start of a batch runs it; the catalog says
            // later whether it is one (`resolve_bare_calls`).
            _ if e == McpEngine::SqlServer && i == 0 => {
                if self.exec_name(i) {
                    let name = self.tokens[i].text.to_string();
                    self.req.bare_calls.push(name);
                }
                return None;
            }
            other => {
                r.unrecognised.get_or_insert_with(|| other.to_string());
                return None;
            }
        }
        Some(Scan::Full)
    }

    /// Reads the words after a leading keyword for nested statements, `SELECT … INTO`, locking
    /// clauses and function calls.
    fn scan(&mut self, lead: usize, scan: Scan) {
        let lead_word = self.w(lead).to_string();
        let (mut ddl, query_at) = match scan {
            Scan::Full => (false, None),
            Scan::Ddl { query_at } => (true, query_at),
        };
        let duck = self.engine == McpEngine::DuckDb;
        let oracle = self.engine == McpEngine::Oracle;
        // DuckDB: inside a FROM list, where a string literal is a file scan.
        let mut from_list = matches!(lead_word.as_str(), "FROM" | "DESCRIBE" | "SUMMARIZE");
        // SQL Server: a SET after an UPDATE (or MERGE) assigns columns; anywhere else it starts
        // a statement of its own.
        let mut assigns = matches!(lead_word.as_str(), "UPDATE" | "MERGE");
        let mut i = lead + 1;
        while i < self.tokens.len() {
            if query_at == Some(i) {
                ddl = false;
            }
            let word = self.w(i);
            let prev = self.wb(i, 1);
            if oracle && !ddl {
                self.bare_name(i);
            }
            if matches!(word, "UPDATE" | "MERGE") {
                assigns = true;
            }
            if duck {
                if matches!(word, "FROM" | "JOIN") {
                    from_list = true;
                } else if FROM_LIST_ENDS.contains(&word) {
                    from_list = false;
                } else if from_list && self.file_literal(i) {
                    self.req.need(&[P::Files]);
                }
            }
            match word {
                "" => {
                    if !ddl && self.punct(i + 1, "(") {
                        self.function(i);
                    }
                }
                // `ON DELETE CASCADE`, `ON UPDATE SET NULL` in a foreign key.
                "UPDATE" | "DELETE"
                    if prev == "ON"
                        && matches!(self.w(i + 1), "CASCADE" | "SET" | "RESTRICT" | "NO") => {}
                "CREATE" if prev == "SHOW" => {}
                // Locking reads: FOR UPDATE, FOR NO KEY UPDATE, FOR SHARE, FOR KEY SHARE,
                // LOCK IN SHARE MODE, T-SQL lock hints.
                "UPDATE" if prev == "FOR" => self.row_lock(),
                "UPDATE" if prev == "KEY" && self.wb(i, 2) == "NO" && self.wb(i, 3) == "FOR" => {
                    self.row_lock()
                }
                "SHARE"
                    if prev == "FOR"
                        || (prev == "KEY" && self.wb(i, 2) == "FOR")
                        || (prev == "IN" && self.wb(i, 2) == "LOCK") =>
                {
                    self.row_lock()
                }
                "UPDLOCK" | "XLOCK" | "TABLOCKX" if self.mssql() => self.row_lock(),
                "UPDATE" if prev == "DO" || prev == "KEY" => self.req.need(&[P::Merge]),
                "INTO" => self.into(i, &lead_word, prev),
                "IMMEDIATE" if prev == "EXECUTE" => {
                    self.dynamic();
                    return;
                }
                w if (NESTED_LEADS.contains(&w)
                    && !(ddl && matches!(w, "DROP" | "ALTER" | "CREATE")))
                    || (self.mssql() && !ddl && self.sql_server_lead(i, assigns)) =>
                {
                    // `GRANT … WITH GRANT OPTION`, `ALTER TABLE … ALTER COLUMN` are the same
                    // statement; anything else starts a new one.
                    // A statement that runs its query switches function checks back on; one
                    // never switches them off.
                    match self.lead(i) {
                        Some(Scan::Full) => ddl = false,
                        Some(Scan::Ddl { .. }) => {}
                        None => return,
                    }
                }
                _ if !ddl && self.punct(i + 1, "(") => self.function(i),
                _ => {}
            }
            i += 1;
        }
    }

    /// SQL Server: whether the word at `i` starts a statement of its own inside a batch (T-SQL
    /// needs no separator). Statement keywords that never appear inside another statement, and
    /// the non-reserved ones only with the word that makes them a statement.
    fn sql_server_lead(&self, i: usize, assigns: bool) -> bool {
        let next = self.w(i + 1);
        match self.w(i) {
            "SET" => !assigns,
            "CHECKPOINT" | "WRITETEXT" | "UPDATETEXT" | "READTEXT" | "SETUSER" | "RECEIVE"
            | "REVERT" | "SAVE" | "COMMIT" | "ROLLBACK" | "OPEN" | "CLOSE" | "DEALLOCATE"
            | "PRINT" | "RAISERROR" | "THROW" | "WAITFOR" | "DECLARE" | "GOTO" => true,
            "SEND" => next == "ON",
            "MOVE" | "GET" => next == "CONVERSATION",
            "ENABLE" | "DISABLE" => next == "TRIGGER",
            "BEGIN" => matches!(
                next,
                "TRAN" | "TRANSACTION" | "DISTRIBUTED" | "DIALOG" | "CONVERSATION"
            ),
            "END" => next == "CONVERSATION",
            _ => false,
        }
    }

    /// Oracle: records the dotted name at `i` (when it starts one and is not a call, whose
    /// brackets the function rule reads) as a possible call of a parameterless function.
    fn bare_name(&mut self, i: usize) {
        let Some(t) = self.tokens.get(i) else {
            return;
        };
        if !matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
            || t.text
                .starts_with(|c: char| c.is_ascii_digit() || c == ':' || c == '@')
            || crate::callee::name_start(self.tokens, i) != i
            || (t.kind == TokenKind::Word && ORACLE_KEYWORDS.binary_search(&self.w(i)).is_ok())
        {
            return;
        }
        let (parts, after) = crate::callee::name_at(self.tokens, i);
        if parts.is_empty() || self.punct(after, "(") {
            return;
        }
        let name = parts.join(".");
        if !self.req.names.contains(&name) {
            self.req.names.push(name);
        }
    }

    fn row_lock(&mut self) {
        self.req.row_lock = true;
        self.req.need(&[P::RowLocking]);
    }

    fn into(&mut self, i: usize, lead: &str, prev: &str) {
        if matches!(prev, "INSERT" | "MERGE" | "REPLACE" | "UPSERT") {
            return;
        }
        if !matches!(
            lead,
            "SELECT" | "WITH" | "FROM" | "VALUES" | "TABLE" | "DECLARE" | "IF" | "WHILE"
        ) && !self.mssql()
        {
            return;
        }
        let next = self.w(i + 1);
        if matches!(next, "OUTFILE" | "DUMPFILE") {
            self.req.need(&[P::Files]);
        } else if next.starts_with('@') || next.starts_with(':') {
            // A variable (MySQL, T-SQL cursors).
        } else {
            self.req.need(&[P::Create, P::Insert]);
        }
    }

    /// DuckDB: a string literal at `i` that names a file to scan, or a quoted name that looks
    /// like a path: DuckDB's replacement scans read `FROM "data.csv"` as a file.
    fn file_literal(&self, i: usize) -> bool {
        let Some(t) = self.tokens.get(i) else {
            return false;
        };
        let file = match t.kind {
            TokenKind::Literal => !t.text.starts_with(|c: char| c.is_ascii_digit() || c == '.'),
            TokenKind::QuotedIdentifier => {
                looks_like_a_file(&crate::lex::unquote_identifier(t.text))
            }
            _ => false,
        };
        file && (matches!(self.wb(i, 1), "FROM" | "JOIN" | "DESCRIBE" | "SUMMARIZE")
            || i.checked_sub(1).is_some_and(|k| self.punct(k, ",")))
    }

    fn function(&mut self, i: usize) {
        let Some(call) = crate::callee::call_at(self.tokens, i) else {
            return;
        };
        let prev = self.wb(call.start, 1);
        if matches!(
            prev,
            "INTO" | "TABLE" | "AS" | "REFERENCES" | "INDEX" | "KEY" | "VIEW" | "USING"
        ) || call
            .start
            .checked_sub(1)
            .is_some_and(|k| self.punct(k, "::"))
        {
            return;
        }
        let name = call.full();
        let bare = call.bare();
        // A CTE header `x(a, b) AS (` in a WITH list. Elsewhere `f(…) AS (x int)` is a call of a
        // function returning records with a column definition list (PostgreSQL), so it runs.
        if self.in_with_list(call.start)
            && let Some(close) = self.matching(i + 1)
            && self.w(close + 1) == "AS"
            && (self.punct(close + 2, "(") || matches!(self.w(close + 2), "MATERIALIZED" | "NOT"))
        {
            return;
        }
        if let Some(effect) = crate::functions::special(self.engine, &call.parts) {
            match effect {
                Effect::Dynamic => self.dynamic(),
                Effect::Needs(p) => self.req.need(p),
            }
            if effect.writes() || matches!(effect, Effect::Needs(p) if p.contains(&P::Transactions))
            {
                self.req.outside_read_only = true;
            }
            return;
        }
        // A built-in only when unqualified or qualified by the engine's own schema: `app.upper`
        // is a user function that happens to share the name.
        let system = match call.parts.len() {
            1 => true,
            2 => SYSTEM_SCHEMAS.contains(&call.parts[0].as_str()),
            _ => false,
        };
        if system && BUILTINS.binary_search(&bare).is_ok() {
            return;
        }
        self.req.need(&[P::ExecuteFunctions]);
        if !self.req.functions.contains(&name) {
            self.req.functions.push(name);
        }
    }

    /// Whether the name starting at `start` heads a common table expression: it follows `WITH`
    /// or `RECURSIVE`, or a comma right after the body of another CTE of the list.
    fn in_with_list(&self, start: usize) -> bool {
        let Some(prev) = start.checked_sub(1) else {
            return false;
        };
        if matches!(self.w(prev), "WITH" | "RECURSIVE") {
            return true;
        }
        if !self.punct(prev, ",") {
            return false;
        }
        // `… AS [NOT] [MATERIALIZED] ( body ) ,`
        let Some(close) = prev.checked_sub(1).filter(|&k| self.punct(k, ")")) else {
            return false;
        };
        let Some(open) = self.matching_back(close) else {
            return false;
        };
        let mut k = open;
        while k > 0 && matches!(self.w(k - 1), "MATERIALIZED" | "NOT") {
            k -= 1;
        }
        if k == 0 || self.w(k - 1) != "AS" {
            return false;
        }
        // The CTE name, with its optional column list.
        let mut name_end = k - 1;
        if name_end > 0 && self.punct(name_end - 1, ")") {
            match self.matching_back(name_end - 1) {
                Some(o) => name_end = o,
                None => return false,
            }
        }
        let Some(name) = name_end.checked_sub(1) else {
            return false;
        };
        self.in_with_list(crate::callee::name_start(self.tokens, name))
    }

    /// The `(` matching the `)` at `close`.
    fn matching_back(&self, close: usize) -> Option<usize> {
        let mut depth = 0usize;
        for j in (0..=close).rev() {
            if self.punct(j, ")") {
                depth += 1;
            } else if self.punct(j, "(") {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(j);
                }
            }
        }
        None
    }

    fn matching(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for (j, t) in self.tokens.iter().enumerate().skip(open) {
            if t.kind == TokenKind::Punctuation {
                match t.text {
                    "(" => depth += 1,
                    ")" => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Some(j);
                        }
                    }
                    _ => {}
                }
            }
        }
        None
    }

    fn pragma(&mut self, i: usize) {
        if crate::pragma::is_read(self.tokens, i) {
            self.req.need(&[P::ReadMetadata]);
        } else if self.engine == McpEngine::Sqlite {
            self.req.need(&[P::LitePragmaWrite]);
        } else {
            self.req.need(&[P::ServerConfig]);
        }
    }

    /// The object after CREATE/ALTER/DROP, past modifiers.
    fn object(&self, i: usize) -> (usize, bool) {
        let mut j = i + 1;
        let mut replace = false;
        loop {
            match self.w(j) {
                "OR" => {
                    replace = true;
                    j = (j + 2).min(self.tokens.len());
                }
                "TEMP" | "TEMPORARY" | "GLOBAL" | "LOCAL" | "UNIQUE" | "CLUSTERED"
                | "NONCLUSTERED" | "EDITIONABLE" | "NONEDITIONABLE" | "FORCE" | "NOFORCE"
                | "MATERIALIZED" | "RECURSIVE" | "UNLOGGED" | "PUBLIC" | "VIRTUAL"
                | "ALGORITHM" | "SQL" | "SECURITY" | "DEFINER" | "INVOKER" | "UNDEFINED"
                | "MERGE" | "TEMPTABLE" | "CONSTRAINT" | "AGGREGATE" | "SECURE" | "TRUSTED"
                | "PROCEDURAL" => j += 1,
                w if w.starts_with('`') || w.starts_with('@') => j += 1,
                "" if self.punct(j, "=") || self.punct(j, "@") => j += 1,
                "" if self
                    .tokens
                    .get(j)
                    .is_some_and(|t| t.kind == TokenKind::QuotedIdentifier) =>
                {
                    j += 1
                }
                _ => return (j, replace),
            }
        }
    }

    fn create(&mut self, i: usize) -> Option<Scan> {
        let (j, replace) = self.object(i);
        let obj = self.w(j);
        let r = &mut *self.req;
        r.need(&[P::Create]);
        if replace {
            r.need(&[P::Alter]);
        }
        match obj {
            "PROCEDURE" | "PROC" | "FUNCTION" | "TRIGGER" | "PACKAGE" | "TYPE" | "EVENT"
            | "RULE" | "LIBRARY" | "JAVA" | "MACRO" => None,
            "USER" | "ROLE" | "LOGIN" | "GROUP" | "SERVER" | "SECRET" | "CREDENTIAL"
            | "CERTIFICATE" | "PROFILE" => {
                r.need(&[P::Security]);
                None
            }
            "FOREIGN" => {
                r.need(&[P::Security]);
                None
            }
            "EXTENSION" | "LANGUAGE" | "ASSEMBLY" | "TABLESPACE" | "DIRECTORY" => {
                r.need(&[P::ServerConfig]);
                None
            }
            "TABLE" | "VIEW" => Some(Scan::Ddl {
                query_at: self.query_after(j),
            }),
            "INDEX" => Some(Scan::Ddl {
                query_at: self.index_expressions(j),
            }),
            _ => Some(Scan::Ddl { query_at: None }),
        }
    }

    /// The token where the query of `CREATE TABLE … AS`, a view or a materialized view starts:
    /// the first top-level `AS` followed by a query. That query runs (now, or whenever the
    /// view is read), so it is scanned like one.
    fn query_after(&self, from: usize) -> Option<usize> {
        let mut depth = 0usize;
        for k in from..self.tokens.len() {
            if self.punct(k, "(") {
                depth += 1;
            } else if self.punct(k, ")") {
                depth = depth.saturating_sub(1);
            } else if depth == 0
                && self.w(k) == "AS"
                && (self.punct(k + 1, "(")
                    || matches!(
                        self.w(k + 1),
                        "SELECT" | "WITH" | "VALUES" | "TABLE" | "FROM"
                    ))
            {
                return Some(k + 1);
            }
        }
        None
    }

    /// The token where an index's key expressions start (after `ON table`): an expression
    /// index runs its functions when it is built.
    fn index_expressions(&self, from: usize) -> Option<usize> {
        let on = (from..self.tokens.len()).find(|&k| self.w(k) == "ON")?;
        let (_, after) = crate::callee::name_at(self.tokens, on + 1);
        Some(after)
    }

    fn alter(&mut self, i: usize) -> Option<Scan> {
        let (j, _) = self.object(i);
        let obj = self.w(j);
        let kill = self
            .words_from(j)
            .iter()
            .any(|w| w == "KILL" || w == "DISCONNECT");
        let r = &mut *self.req;
        match obj {
            "SYSTEM" => {
                r.need(&[P::ServerConfig]);
                match self.engine {
                    McpEngine::PostgreSql => r.need(&[P::PgAlterSystem]),
                    McpEngine::Oracle => {
                        r.need(&[P::OraAlterSystem]);
                        if kill {
                            r.need(&[P::Sessions]);
                        }
                    }
                    _ => {}
                }
                None
            }
            "USER" | "ROLE" | "LOGIN" | "GROUP" | "PROFILE" => {
                r.need(&[P::Security]);
                None
            }
            "PROCEDURE" | "PROC" | "FUNCTION" | "TRIGGER" | "PACKAGE" | "TYPE" | "EVENT" => {
                r.need(&[P::Alter]);
                None
            }
            "DATABASE" | "SERVER" | "INSTANCE" => {
                r.need(&[P::Alter, P::ServerConfig]);
                None
            }
            _ => {
                r.need(&[P::Alter]);
                // `ALTER TABLE … DROP COLUMN/CONSTRAINT/INDEX/PARTITION…` removes something and
                // also needs DROP; `ALTER COLUMN … DROP DEFAULT/NOT NULL/IDENTITY` does not.
                let drops = self.words_from(j).iter().enumerate().any(|(k, w)| {
                    w == "DROP"
                        && !matches!(
                            self.words.get(j + k + 1).map(String::as_str),
                            Some("DEFAULT" | "NOT" | "IDENTITY" | "EXPRESSION" | "NULL")
                        )
                });
                if drops {
                    self.req.need(&[P::Drop]);
                }
                Some(Scan::Ddl { query_at: None })
            }
        }
    }

    fn drop(&mut self, i: usize) {
        let (j, _) = self.object(i);
        let e = self.engine;
        let cascade = self.has_word(j, "CASCADE");
        let obj = self.w(j);
        let r = &mut *self.req;
        r.need(&[P::Drop]);
        match obj {
            "DATABASE" => match e {
                McpEngine::PostgreSql => r.need(&[P::PgDropDatabase]),
                McpEngine::SqlServer => r.need(&[P::MsDropDatabase]),
                McpEngine::MySql => r.need(&[P::MyDropDatabase]),
                McpEngine::Oracle => r.need(&[P::OraShutdown, P::ServerConfig]),
                _ => {}
            },
            "SCHEMA" if e == McpEngine::MySql => r.need(&[P::MyDropDatabase]),
            "USER" | "ROLE" | "LOGIN" | "GROUP" => {
                r.need(&[P::Security]);
                if e == McpEngine::Oracle && cascade {
                    r.need(&[P::OraDropUserCascade]);
                }
            }
            "EXTENSION" | "LANGUAGE" | "ASSEMBLY" | "TABLESPACE" => r.need(&[P::ServerConfig]),
            "SECRET" | "CREDENTIAL" | "SERVER" | "PROFILE" => r.need(&[P::Security]),
            _ => {}
        }
    }

    /// Every assignment of a `SET`, through the rule shared with the read-only check.
    fn set(&mut self, i: usize) {
        use crate::settings::SetEffect;
        let engine = self.engine;
        let r = &mut *self.req;
        for effect in crate::settings::set_effects(self.tokens, i, engine) {
            match effect {
                SetEffect::Harmless => r.need(&[P::ReadData]),
                SetEffect::Session => {
                    r.need(&[P::ReadData]);
                    r.outside_read_only = true;
                }
                SetEffect::Transactions => {
                    r.need(&[P::Transactions]);
                    r.outside_read_only = true;
                }
                SetEffect::Security => r.need(&[P::Security]),
                SetEffect::IdentityInsert => r.need(&[P::Insert]),
                SetEffect::ServerConfig => {
                    r.need(&[P::ServerConfig]);
                    if engine == McpEngine::MySql {
                        r.need(&[P::MySetGlobal]);
                    }
                }
            }
        }
    }

    fn copy(&mut self, i: usize) {
        let from = self.has_word(i, "FROM");
        let to = self.has_word(i, "TO");
        let program = self.has_word(i, "PROGRAM");
        let std = self.has_word(i, "STDIN") || self.has_word(i, "STDOUT");
        let r = &mut *self.req;
        match self.engine {
            McpEngine::PostgreSql => {
                if program {
                    r.need(&[P::PgCopyProgram, P::Files]);
                }
                if !std {
                    r.need(&[P::Files]);
                }
                r.need(if from { &[P::Insert] } else { &[P::ReadData] });
            }
            McpEngine::DuckDb => {
                if to {
                    r.need(&[P::DuckCopyTo, P::Files, P::ReadData]);
                } else {
                    r.need(&[P::Insert, P::Files]);
                }
            }
            _ => r.need(&[P::Files, P::Insert]),
        }
    }

    fn exec(&mut self, i: usize) {
        let j = i + 1;
        // EXECUTE AS LOGIN / USER: impersonation.
        if self.w(j) == "AS" {
            self.req.need(&[P::Security]);
            return;
        }
        if self.punct(j, "(")
            || self
                .tokens
                .get(j)
                .is_some_and(|t| t.kind == TokenKind::Literal)
            || self.w(j) == "IMMEDIATE"
            || self.engine == McpEngine::PostgreSql
        {
            // A string run as SQL, or (PostgreSQL) a prepared statement.
            self.dynamic();
            return;
        }
        self.exec_name(j);
    }

    /// Classifies the routine named at `j`; returns whether it counts as a procedure call.
    fn exec_name(&mut self, mut j: usize) -> bool {
        // `EXEC @rc = proc`.
        if self.w(j).starts_with('@') && self.punct(j + 1, "=") {
            j += 2;
        }
        let (parts, _) = crate::callee::name_at(self.tokens, j);
        let bare = parts
            .last()
            .map_or(String::new(), |p| p.to_ascii_lowercase());
        if self.engine == McpEngine::SqlServer {
            if bare == "sp_executesql" {
                self.dynamic();
                return false;
            }
            if SP_READS.contains(&bare.as_str()) {
                self.req.need(&[P::ReadMetadata]);
                return false;
            }
            if bare == "sp_configure"
                && self
                    .tokens
                    .get(j..)
                    .unwrap_or(&[])
                    .iter()
                    .any(|t| t.text == ",")
            {
                self.req.need(&[P::ServerConfig, P::MsSpConfigure]);
            } else if bare == "sp_configure" {
                self.req.need(&[P::ReadMetadata]);
                return false;
            } else if bare == "xp_cmdshell" {
                self.req.need(&[P::MsXpCmdshell, P::ServerConfig, P::Files]);
            } else if matches!(bare.as_str(), "sp_who" | "sp_lock") {
                self.req.need(&[P::ReadMetadata]);
                return false;
            } else if bare.starts_with("sp_add")
                || bare.starts_with("sp_drop")
                || bare.contains("login")
                || bare.contains("role")
                || bare.contains("user")
            {
                self.req.need(&[P::Security]);
            }
        }
        self.procedure();
        true
    }

    fn procedure(&mut self) {
        self.req.procedure = true;
        self.req
            .need(&[P::ExecuteFunctions, P::Insert, P::Update, P::Delete]);
    }

    /// An anonymous block (PL/SQL BEGIN/DECLARE, PostgreSQL DO): any statement may run.
    fn block(&mut self) {
        self.req.procedure = true;
        self.dynamic();
    }

    /// SQL built from a string may do anything, engine-specific powers included.
    fn dynamic(&mut self) {
        self.req.dynamic = true;
        self.req.powers = self.req.powers.union(McpPowers::ALL);
    }
}

#[derive(Clone, Copy)]
enum Scan {
    Full,
    /// DDL: nested DROP/ALTER/CREATE belong to the statement and function calls in column
    /// definitions are not run, up to `query_at`, where a query (or index expressions) starts
    /// and is scanned in full.
    Ddl {
        query_at: Option<usize>,
    },
}

/// Schemas whose functions are the engine's own: a built-in name qualified by one stays a
/// built-in.
const SYSTEM_SCHEMAS: &[&str] = &["PG_CATALOG", "SYS", "MAIN", "SYSIBM"];

/// DuckDB: whether a quoted name is a path a replacement scan reads as a file.
fn looks_like_a_file(name: &str) -> bool {
    const EXTENSIONS: &[&str] = &[
        ".csv", ".tsv", ".txt", ".parquet", ".json", ".jsonl", ".ndjson", ".gz", ".zst", ".xlsx",
        ".arrow", ".avro", ".db", ".sqlite", ".duckdb", ".bz2", ".xz",
    ];
    let lower = name.to_ascii_lowercase();
    lower.contains('/')
        || lower.contains('\\')
        || lower.contains("://")
        || EXTENSIONS.iter().any(|e| lower.ends_with(e))
}

/// Oracle: reserved words and clause keywords, never a function name. Sorted for binary search.
const ORACLE_KEYWORDS: &[&str] = &[
    "ALL",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "BETWEEN",
    "BY",
    "CASE",
    "CONNECT",
    "CROSS",
    "CURRENT",
    "DESC",
    "DISTINCT",
    "DUAL",
    "ELSE",
    "END",
    "ESCAPE",
    "EXISTS",
    "FETCH",
    "FIRST",
    "FOR",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IN",
    "INNER",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "LEFT",
    "LIKE",
    "MINUS",
    "NEXT",
    "NOCYCLE",
    "NOT",
    "NULL",
    "NULLS",
    "OF",
    "OFFSET",
    "ON",
    "ONLY",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PRIOR",
    "RIGHT",
    "ROW",
    "ROWNUM",
    "ROWS",
    "SELECT",
    "SET",
    "START",
    "SYSDATE",
    "SYSTIMESTAMP",
    "THEN",
    "TIES",
    "UNION",
    "UPDATE",
    "USING",
    "VALUES",
    "WHEN",
    "WHERE",
    "WITH",
];

/// DuckDB: words that end a FROM list (a string literal after them is not a file scan).
const FROM_LIST_ENDS: &[&str] = &[
    "WHERE",
    "GROUP",
    "HAVING",
    "ORDER",
    "LIMIT",
    "OFFSET",
    "QUALIFY",
    "WINDOW",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "SELECT",
    "ON",
    "USING",
    "RETURNING",
    "SET",
    "VALUES",
];

const DBCC_READS: &[&str] = &[
    "CHECKDB",
    "CHECKTABLE",
    "CHECKALLOC",
    "CHECKCATALOG",
    "CHECKCONSTRAINTS",
    "CHECKFILEGROUP",
    "SHOW_STATISTICS",
    "SQLPERF",
    "OPENTRAN",
    "INPUTBUFFER",
    "OUTPUTBUFFER",
    "USEROPTIONS",
    "TRACESTATUS",
    "SHOWCONTIG",
    "PROCCACHE",
    "HELP",
];

const SP_READS: &[&str] = &[
    "sp_help",
    "sp_helptext",
    "sp_helpindex",
    "sp_helpconstraint",
    "sp_helpdb",
    "sp_helpuser",
    "sp_helprole",
    "sp_helprolemember",
    "sp_helplogins",
    "sp_helpfile",
    "sp_helpstats",
    "sp_helptrigger",
    "sp_helpserver",
    "sp_who",
    "sp_who2",
    "sp_lock",
    "sp_columns",
    "sp_tables",
    "sp_stored_procedures",
    "sp_databases",
    "sp_spaceused",
    "sp_server_info",
    "sp_pkeys",
    "sp_fkeys",
    "sp_statistics",
    "sp_describe_first_result_set",
    "sp_depends",
    "sp_monitor",
    "sp_sproc_columns",
    "sp_special_columns",
    "sp_table_privileges",
    "sp_column_privileges",
    "sp_datatype_info",
];

/// Built-in functions, keywords followed by a bracket and type names: calling these never needs
/// the "execute functions" power. Sorted for binary search.
const BUILTINS: &[&str] = &[
    "ABS",
    "ACOS",
    "ADD_MONTHS",
    "AGE",
    "ALL",
    "AND",
    "ANY",
    "ANY_VALUE",
    "ARRAY",
    "ARRAY_AGG",
    "ARRAY_LENGTH",
    "ARRAY_TO_STRING",
    "AS",
    "ASCII",
    "ASIN",
    "ATAN",
    "ATAN2",
    "AVG",
    "BETWEEN",
    "BIGINT",
    "BINARY",
    "BIT_LENGTH",
    "BOOL_AND",
    "BOOL_OR",
    "BTRIM",
    "BY",
    "CASE",
    "CAST",
    "CBRT",
    "CEIL",
    "CEILING",
    "CHAR",
    "CHARACTER",
    "CHARINDEX",
    "CHAR_LENGTH",
    "CHECK",
    "CHR",
    "COALESCE",
    "COLLATE",
    "CONCAT",
    "CONCAT_WS",
    "CONVERT",
    "CORR",
    "COS",
    "COUNT",
    "COUNT_BIG",
    "COVAR_POP",
    "COVAR_SAMP",
    "CUBE",
    "CUME_DIST",
    "CURRENT_DATE",
    "CURRENT_SETTING",
    "CURRENT_TIMESTAMP",
    "DATALENGTH",
    "DATE",
    "DATEADD",
    "DATEDIFF",
    "DATEFROMPARTS",
    "DATENAME",
    "DATEPART",
    "DATETIME",
    "DATETIME2",
    "DATE_ADD",
    "DATE_FORMAT",
    "DATE_PART",
    "DATE_SUB",
    "DATE_TRUNC",
    "DAY",
    "DECIMAL",
    "DECODE",
    "DEFAULT",
    "DEGREES",
    "DENSE_RANK",
    "DISTINCT",
    "DOUBLE",
    "ELSE",
    "EOMONTH",
    "EXISTS",
    "EXP",
    "EXTRACT",
    "FILTER",
    "FIRST_VALUE",
    "FLOAT",
    "FLOOR",
    "FORMAT",
    "FROM",
    "FROM_UNIXTIME",
    "GENERATE_SERIES",
    "GETDATE",
    "GETUTCDATE",
    "GREATEST",
    "GROUP",
    "GROUPING",
    "GROUPS",
    "GROUP_CONCAT",
    "HASHBYTES",
    "HAVING",
    "HOUR",
    "IF",
    "IFNULL",
    "IIF",
    "IN",
    "INITCAP",
    "INSTR",
    "INT",
    "INTEGER",
    "INTERVAL",
    "ISDATE",
    "ISNULL",
    "ISNUMERIC",
    "JOIN",
    "JSONB_AGG",
    "JSONB_BUILD_OBJECT",
    "JSON_AGG",
    "JSON_ARRAYAGG",
    "JSON_BUILD_OBJECT",
    "JSON_EXTRACT",
    "JSON_OBJECT",
    "JSON_OBJECTAGG",
    "JSON_QUERY",
    "JSON_VALUE",
    "LAG",
    "LAST_DAY",
    "LAST_VALUE",
    "LATERAL",
    "LEAD",
    "LEAST",
    "LEFT",
    "LEN",
    "LENGTH",
    "LIKE",
    "LIMIT",
    "LIST",
    "LISTAGG",
    "LN",
    "LOCALTIMESTAMP",
    "LOG",
    "LOG10",
    "LOWER",
    "LPAD",
    "LTRIM",
    "MAX",
    "MD5",
    "MEDIAN",
    "MIN",
    "MINUTE",
    "MOD",
    "MONTH",
    "MONTHS_BETWEEN",
    "NCHAR",
    "NEWID",
    "NOT",
    "NOW",
    "NTH_VALUE",
    "NTILE",
    "NULLIF",
    "NUMBER",
    "NUMERIC",
    "NVARCHAR",
    "NVL",
    "NVL2",
    "OBJECT_ID",
    "OBJECT_NAME",
    "OCTET_LENGTH",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OVER",
    "OVERLAY",
    "PARTITION",
    "PATINDEX",
    "PERCENTILE_CONT",
    "PERCENTILE_DISC",
    "PERCENT_RANK",
    "PI",
    "POSITION",
    "POW",
    "POWER",
    "QUOTENAME",
    "RADIANS",
    "RAND",
    "RANDOM",
    "RANGE",
    "RANK",
    "RAW",
    "REAL",
    "REGEXP_LIKE",
    "REGEXP_MATCHES",
    "REGEXP_REPLACE",
    "REGEXP_SUBSTR",
    "REPEAT",
    "REPLACE",
    "REPLICATE",
    "RETURNING",
    "REVERSE",
    "RIGHT",
    "ROLLUP",
    "ROUND",
    "ROW",
    "ROWS",
    "ROW_NUMBER",
    "RPAD",
    "RTRIM",
    "SECOND",
    "SELECT",
    "SET",
    "SETS",
    "SIGN",
    "SIN",
    "SMALLINT",
    "SOME",
    "SPACE",
    "SPLIT_PART",
    "SQRT",
    "STDDEV",
    "STDDEV_POP",
    "STDDEV_SAMP",
    "STRFTIME",
    "STRING_AGG",
    "STRING_SPLIT",
    "STRPOS",
    "STR_TO_DATE",
    "STUFF",
    "SUBSTR",
    "SUBSTRING",
    "SUM",
    "SYSDATE",
    "SYSDATETIME",
    "TAN",
    "THEN",
    "TIME",
    "TIMESTAMP",
    "TO_CHAR",
    "TO_DATE",
    "TO_NUMBER",
    "TO_TIMESTAMP",
    "TRANSLATE",
    "TRIM",
    "TRUNC",
    "TRY_CAST",
    "TRY_CONVERT",
    "TYPEOF",
    "UNION",
    "UNNEST",
    "UPPER",
    "USING",
    "UUID",
    "VALUES",
    "VARBINARY",
    "VARCHAR",
    "VARCHAR2",
    "VARIANCE",
    "VAR_POP",
    "VAR_SAMP",
    "WHEN",
    "WHERE",
    "WITH",
    "WITHIN",
    "XMLAGG",
    "YEAR",
];

#[cfg(test)]
mod tests;
