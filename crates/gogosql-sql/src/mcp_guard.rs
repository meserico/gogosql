//! The MCP permission classifier: reads SQL with the shared tokenizer and splitter and works
//! out, per engine, which powers ([`McpPowers`]) running it needs, whether it runs a stored
//! procedure or dynamic SQL, and which user functions it calls.
//!
//! The requirement of a text is the union of two readings, neither of which ever stops early:
//!
//! - the rule of every statement keyword met, wherever a statement can start: at the start of a
//!   statement, inside a CTE or EXPLAIN ANALYZE, and anywhere in a T-SQL batch (which needs no
//!   separator). Each keyword is handled by its own rule, a Chain of Responsibility keyed on the
//!   leading word; a rule never ends the reading of the rest of the text;
//! - a scan of every token for function calls (DEFAULT, CHECK, USING and generated expressions,
//!   view bodies and `CREATE TABLE … SELECT` included), `SELECT … INTO`, locking clauses and file
//!   scans.
//!
//! Words that belong to a statement's own grammar (`ON DELETE SET NULL` in a foreign key,
//! `WITH GRANT OPTION`, `FOR UPDATE`, a column's type) are recognised by the clause's whole shape,
//! never by a pair of words; in doubt a word is read as a statement keyword or a call. String
//! literals, comments and quoted identifiers are never read as keywords. Anything not recognised
//! is refused (fail closed). ODBC drivers naming SQL Server get the T-SQL rules; an unknown
//! backend gets the union of every engine's rules.
//!
//! Function calls are read by their schema-aware name ([`crate::callee`]); a name is a built-in
//! only when unqualified (or in the engine's own schema) and written the way the server folds
//! it. The guard never panics: malformed input is classified as needing every power.

use crate::functions::Effect;
use crate::splitter::split;
use crate::tokenizer::{Token, TokenKind, tokenize_checked};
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
    /// User functions called, schema-qualified where they were, each part in the engine's
    /// dictionary form (Oracle: unquoted parts upper case, quoted parts as written), for engine
    /// checks such as Oracle's autonomous transactions.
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
    let rules = Rules::of(engine, options);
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
        classify_reading(sql, rules, &reading, &mut req);
    }
    req
}

/// The statement rules a text is read with: the engine's own, SQL Server's batch rules for an
/// ODBC driver that names SQL Server (the same `SQL_DBMS_NAME` detection the lexer uses), and
/// the union of every engine's rules for a backend that is not known.
#[derive(Debug, Clone, Copy)]
struct Rules {
    engine: McpEngine,
    /// SQL Server's own rules (procedures, options, impersonation) apply.
    mssql: bool,
    /// The backend is not known: every engine's rules apply at once (fail closed).
    any: bool,
}

impl Rules {
    fn of(engine: McpEngine, options: &SplitterOptions) -> Self {
        let generic = matches!(engine, McpEngine::Odbc | McpEngine::Other);
        Self {
            engine,
            mssql: engine == McpEngine::SqlServer
                || (generic
                    && options
                        .batch_separator_word
                        .is_some_and(|w| w.eq_ignore_ascii_case("GO"))),
            any: generic && options.any_backend,
        }
    }

    /// T-SQL's batch rules: a statement needs no separator, so a statement keyword anywhere in
    /// the text may start a new one.
    fn tsql(self) -> bool {
        self.mssql || self.any
    }

    /// Whether `engine`'s rules apply: its own engine, or any engine for an unknown backend.
    fn on(self, engine: McpEngine) -> bool {
        self.engine == engine || self.any || (engine == McpEngine::SqlServer && self.mssql)
    }
}

fn classify_reading(sql: &str, rules: Rules, options: &SplitterOptions, req: &mut Requirement) {
    for statement in split(sql, options) {
        let tokens: Vec<Token> =
            crate::tokenizer::significant_for_checks(&statement.text, Some(options));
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
        // The bracket depth before each token.
        let mut depth = Vec::with_capacity(tokens.len());
        let mut d = 0usize;
        for t in &tokens {
            if t.kind == TokenKind::Punctuation && t.text == ")" {
                d = d.saturating_sub(1);
            }
            depth.push(d);
            if t.kind == TokenKind::Punctuation && t.text == "(" {
                d += 1;
            }
        }
        let n = tokens.len();
        Statement {
            rules,
            tokens: &tokens,
            words: &words,
            depth: &depth,
            not_lead: vec![false; n],
            not_call: vec![false; n],
            block: false,
            req,
        }
        .run();
    }
}

/// One statement of the splitter (on SQL Server, a whole batch): read by a whole-text scan that
/// sees every token and never stops early. The requirement is the union of the rule of every
/// statement keyword met (a **Chain of Responsibility** keyed on the leading word, re-entered at
/// every word that can start a statement) and of every function call met anywhere.
struct Statement<'a, 'r> {
    rules: Rules,
    tokens: &'a [Token<'a>],
    words: &'a [String],
    depth: &'a [usize],
    /// Words a statement's own grammar claims (`GRANT … WITH GRANT OPTION`, a foreign key's
    /// `ON DELETE SET NULL`, `ALTER TABLE t SET (…)`): never the start of another statement.
    not_lead: Vec<bool>,
    /// Names a statement's grammar claims (a PRAGMA's name, the names of a GRANT): never calls.
    not_call: Vec<bool>,
    /// An anonymous block was met: its `;` separate the block's own statements.
    block: bool,
    req: &'r mut Requirement,
}

/// How the words after a statement keyword are read, up to the next statement keyword.
#[derive(Debug, Clone, Copy, Default)]
struct Ctx<'a> {
    /// The leading keyword.
    word: &'a str,
    /// CREATE / ALTER / DROP: the object keyword (`TABLE`, `INDEX`…).
    object: &'a str,
    /// A definition (CREATE, ALTER, DROP): column types and structural words before a bracket
    /// are not calls, and on engines that separate statements a nested DROP/ALTER/CREATE belongs
    /// to it. Every other call (DEFAULT, CHECK, USING, generated expressions) is classified.
    def: bool,
    /// Where the definition's query starts (`CREATE TABLE … AS`, a view): read as a query.
    query_from: Option<usize>,
    /// CREATE TABLE: the bracket of the column list.
    columns: Option<usize>,
    /// UPDATE: the next top-level SET assigns columns (only the first one).
    assigns: bool,
    /// DuckDB: inside a FROM list, where a string literal is a file scan.
    from_list: bool,
    /// A routine body: stored, not run now, up to `body_until`. On SQL Server and Oracle it runs
    /// to the end of the batch or unit (the servers' own rule); elsewhere to where the server
    /// ends it ([`Statement::body_end`]).
    body: bool,
    body_until: usize,
    /// A body the server runs by itself (a trigger, an event, a rule) starts here: it is read
    /// as statements run now, from a fresh statement.
    run_from: Option<usize>,
}

/// What kind of routine an object keyword creates, and so how its body is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Routine {
    /// Stored, run only by an explicit call, which is classified where it is made.
    Called,
    /// Run by the server itself, with no call to gate it (a trigger, a scheduled event, a
    /// rewrite rule): its body counts as run now.
    ServerRun,
}

/// The one table of routine kinds, for CREATE and ALTER alike. Under T-SQL batch rules `EVENT`
/// is an event session and `RULE` a bound constraint: neither has a body.
fn routine_kind(object: &str, tsql: bool) -> Option<Routine> {
    match object {
        "PROCEDURE" | "PROC" | "FUNCTION" => Some(Routine::Called),
        "TRIGGER" => Some(Routine::ServerRun),
        "PACKAGE" | "TYPE" | "LIBRARY" | "JAVA" | "MACRO" if !tsql => Some(Routine::Called),
        "EVENT" | "RULE" if !tsql => Some(Routine::ServerRun),
        _ => None,
    }
}

/// Where a server-run body starts, as far as it can be read for certain.
enum RunBody {
    /// The statement has no body (`ALTER TRIGGER t DISABLE`, `DO NOTHING`).
    Absent,
    /// Plain statements from this token on.
    At(usize),
    /// A compound `BEGIN … END` opened at this token (a SQLite trigger, a MySQL trigger or
    /// event): the statements inside, up to the matching END.
    Compound(usize),
    /// A procedural body (PL/SQL, a compound `BEGIN … END`) or one the header does not show:
    /// read as an anonymous block.
    Opaque,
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

/// The object keywords of a T-SQL DROP or ALTER statement: after one of these a nested DROP or
/// ALTER starts a statement of its own; after anything else (`DROP COLUMN`, `DROP MEMBER`,
/// `ALTER COLUMN`) it continues the ALTER it stands in.
const OBJECT_KEYWORDS: &[&str] = &[
    "AGGREGATE",
    "APPLICATION",
    "ASSEMBLY",
    "ASYMMETRIC",
    "AUDIT",
    "AUTHORIZATION",
    "AVAILABILITY",
    "BROKER",
    "CERTIFICATE",
    "CLUSTERED",
    "COLUMNSTORE",
    "CONTRACT",
    "COUNTERSIGNATURE",
    "CREDENTIAL",
    "CRYPTOGRAPHIC",
    "DATABASE",
    "DEFAULT",
    "DIAGNOSTICS",
    "ENDPOINT",
    "EVENT",
    "EXTERNAL",
    "FEDERATION",
    "FULLTEXT",
    "FUNCTION",
    "INDEX",
    "JSON",
    "LOGIN",
    "MASTER",
    "MATERIALIZED",
    "MESSAGE",
    "NONCLUSTERED",
    "OR",
    "PARTITION",
    "POLICY",
    "PRIMARY",
    "PROC",
    "PROCEDURE",
    "QUEUE",
    "REMOTE",
    "RESOURCE",
    "ROLE",
    "ROUTE",
    "RULE",
    "SCHEMA",
    "SEARCH",
    "SECURITY",
    "SELECTIVE",
    "SENSITIVITY",
    "SEQUENCE",
    "SERVER",
    "SERVICE",
    "SIGNATURE",
    "SPATIAL",
    "STATISTICS",
    "SYMMETRIC",
    "SYNONYM",
    "TABLE",
    "TRIGGER",
    "TYPE",
    "UNIQUE",
    "USER",
    "VECTOR",
    "VIEW",
    "WORKLOAD",
    "XML",
];

/// Objects whose creation or change is a matter of security: principals, keys, policies.
const SECURITY_OBJECTS: &[&str] = &[
    "USER",
    "ROLE",
    "LOGIN",
    "GROUP",
    "SECRET",
    "CREDENTIAL",
    "CERTIFICATE",
    "PROFILE",
    "FOREIGN",
    "APPLICATION",
    "MASTER",
    "SYMMETRIC",
    "ASYMMETRIC",
    "POLICY",
    "AUDIT",
    "AUTHORIZATION",
    "SIGNATURE",
    "COUNTERSIGNATURE",
];

/// Objects that change the server itself: extensions, native code, storage, endpoints.
const SERVER_OBJECTS: &[&str] = &[
    "EXTENSION",
    "LANGUAGE",
    "ASSEMBLY",
    "TABLESPACE",
    "DIRECTORY",
    "ENDPOINT",
    "EXTERNAL",
    "CRYPTOGRAPHIC",
    "AVAILABILITY",
    "RESOURCE",
    "WORKLOAD",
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
    fn depth(&self, i: usize) -> usize {
        self.depth.get(i).copied().unwrap_or(0)
    }
    fn tsql(&self) -> bool {
        self.rules.tsql()
    }
    fn on(&self, engine: McpEngine) -> bool {
        self.rules.on(engine)
    }
    /// A token that can be a name: a word that is no variable or number, or a quoted name.
    fn is_name(&self, i: usize) -> bool {
        self.tokens.get(i).is_some_and(|t| match t.kind {
            TokenKind::QuotedIdentifier => true,
            TokenKind::Word => !t
                .text
                .starts_with(|c: char| c.is_ascii_digit() || c == '@' || c == ':'),
            _ => false,
        })
    }
    fn claim(&mut self, range: std::ops::Range<usize>, lead: bool, call: bool) {
        let end = range.end.min(self.tokens.len());
        for k in range.start.min(end)..end {
            if lead {
                self.not_lead[k] = true;
            }
            if call {
                self.not_call[k] = true;
            }
        }
    }

    fn run(mut self) {
        let mut lead = 0;
        while self.punct(lead, "(") || self.punct(lead, "{") {
            lead += 1;
        }
        let mut ctx = if self.w(lead).is_empty() {
            let text = self.tokens.get(lead).map_or("(", |t| t.text);
            self.req
                .unrecognised
                .get_or_insert_with(|| text.to_string());
            Ctx::default()
        } else {
            self.lead(lead)
        };
        // The whole-text scan: every token after the first statement keyword is either the
        // start of another statement or read within the current one; nothing is skipped.
        for k in lead + 1..self.tokens.len() {
            if ctx.body && k >= ctx.body_until {
                ctx = Ctx::default();
            }
            if ctx.run_from == Some(k) || self.starts_statement(k, &ctx) {
                ctx = self.lead(k);
            } else {
                self.token(k, &mut ctx);
            }
        }
    }

    /// Whether the word at `k` starts a statement of its own inside the current one.
    fn starts_statement(&self, k: usize, ctx: &Ctx<'a>) -> bool {
        let word = self.w(k);
        if ctx.body || word.is_empty() || self.not_lead[k] {
            return false;
        }
        // A semicolon the splitter kept inside a statement (a routine's body as it reads it):
        // whatever follows the routine's real end is a statement of its own to the server.
        if !self.block && k > 0 && self.punct(k - 1, ";") && self.depth(k) == 0 {
            return true;
        }
        match word {
            "CREATE" if self.wb(k, 1) == "SHOW" => false,
            "UPDATE" if self.lock_clause(k) => false,
            // An upsert's UPDATE belongs to its INSERT; on T-SQL batch rules no such clause
            // exists, so the word is read as the statement it would be there.
            "UPDATE" if self.upsert_update(k) => self.tsql(),
            // `ALTER DATABASE … WITH ROLLBACK IMMEDIATE` is no ROLLBACK statement.
            "ROLLBACK"
                if self.wb(k, 1) == "WITH" && matches!(self.w(k + 1), "IMMEDIATE" | "AFTER") =>
            {
                false
            }
            "DROP" | "ALTER" | "CREATE" if ctx.def && self.def_at(k, ctx) => {
                if !self.tsql() {
                    // Statements are separated: `ALTER TABLE … DROP COLUMN`, `ADD CONSTRAINT`.
                    false
                } else if word == "CREATE" || ctx.word == "CREATE" {
                    // Nothing in a T-SQL CREATE takes a nested DROP, ALTER or CREATE.
                    true
                } else {
                    OBJECT_KEYWORDS.contains(&self.w(k + 1))
                }
            }
            _ if NESTED_LEADS.contains(&word) => true,
            _ => self.tsql() && self.sql_server_lead(k, ctx.assigns),
        }
    }

    /// SQL Server: whether the word at `i` starts a statement of its own inside a batch (T-SQL
    /// needs no separator). Statement keywords that never appear inside another statement, and
    /// the non-reserved ones only with the word that makes them a statement.
    fn sql_server_lead(&self, i: usize, assigns: bool) -> bool {
        let next = self.w(i + 1);
        match self.w(i) {
            // A SET inside brackets is an option (`event_file(SET filename = …)`).
            "SET" => !assigns && self.depth(i) == 0,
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
            "ADD" => matches!(next, "SIGNATURE" | "COUNTERSIGNATURE"),
            "COPY" => next == "INTO",
            "RENAME" => matches!(next, "OBJECT" | "DATABASE"),
            _ => false,
        }
    }

    /// Whether the word at `i` can start a statement, whatever statement it stands in.
    fn statement_word(&self, i: usize) -> bool {
        let w = self.w(i);
        NESTED_LEADS.contains(&w)
            || matches!(
                w,
                "SELECT" | "WITH" | "SET" | "IF" | "WHILE" | "BEGIN" | "END"
            )
            || (self.tsql() && self.sql_server_lead(i, false))
    }

    /// A locking clause: `FOR UPDATE`, `FOR NO KEY UPDATE`, followed by what may follow one
    /// (`OF`, `NOWAIT`, `SKIP LOCKED`, the end, or another statement). `FOR UPDATE t SET …` is
    /// not one.
    fn lock_clause(&self, k: usize) -> bool {
        let chain = self.wb(k, 1) == "FOR"
            || (self.wb(k, 1) == "KEY" && self.wb(k, 2) == "NO" && self.wb(k, 3) == "FOR");
        if !chain {
            return false;
        }
        match self.tokens.get(k + 1) {
            None => true,
            Some(t) if t.kind == TokenKind::Punctuation => matches!(t.text, ")" | ";"),
            Some(_) => {
                matches!(
                    self.w(k + 1),
                    "OF" | "NOWAIT" | "SKIP" | "WAIT" | "FOR" | "LIMIT" | "OFFSET" | "FETCH"
                ) || self.statement_word(k + 1)
            }
        }
    }

    /// An upsert's UPDATE: MySQL's `ON DUPLICATE KEY UPDATE`, or `ON CONFLICT … DO UPDATE`.
    fn upsert_update(&self, k: usize) -> bool {
        (self.wb(k, 1) == "KEY"
            && self.wb(k, 2) == "DUPLICATE"
            && self.wb(k, 3) == "ON"
            && self.on(McpEngine::MySql))
            || (self.wb(k, 1) == "DO"
                && !self.rules.mssql
                && self.words[..k].iter().any(|w| w == "CONFLICT"))
    }

    /// Whether `k` is in the definition part of a definition statement (before its query).
    fn def_at(&self, k: usize, ctx: &Ctx<'a>) -> bool {
        ctx.def && ctx.query_from.is_none_or(|q| k < q)
    }

    /// The rule of the statement keyword at `i`; returns how the words after it are read.
    fn lead(&mut self, i: usize) -> Ctx<'a> {
        let e = self.rules.engine;
        let tsql = self.tsql();
        let any = self.rules.any;
        let next = self.w(i + 1);
        let word = self.w(i);
        let mut ctx = Ctx {
            word,
            from_list: self.on(McpEngine::DuckDb)
                && matches!(
                    word,
                    "FROM" | "DESCRIBE" | "SUMMARIZE" | "SHOW" | "PIVOT" | "UNPIVOT"
                ),
            ..Ctx::default()
        };
        let has_into = self.has_word(i, "INTO");
        let read_write = self.has_word(i, "WRITE");
        match word {
            "SELECT" | "WITH" | "VALUES" | "TABLE" | "FROM" | "SUMMARIZE" | "EXPLAIN" => {
                self.req.need(&[P::ReadData]);
            }
            // DuckDB's `PIVOT t ON …` / `UNPIVOT t ON …` statements are queries.
            "PIVOT" | "UNPIVOT" if self.on(McpEngine::DuckDb) => self.req.need(&[P::ReadData]),
            "SHOW" | "DESCRIBE" | "DESC" | "HELP" => self.req.need(&[P::ReadMetadata]),
            "PRAGMA" => self.pragma(i),
            "INSERT" => self.req.need(&[P::Insert]),
            "UPDATE" if next == "STATISTICS" => self.req.need(&[P::Maintenance]),
            "UPDATE" => {
                self.req.need(&[P::Update]);
                if self.upsert_update(i) {
                    self.req.need(&[P::Merge]);
                }
                ctx.assigns = true;
            }
            "DELETE" => self.req.need(&[P::Delete]),
            "MERGE" | "UPSERT" => self.req.need(&[P::Merge]),
            "REPLACE" => self.req.need(&[P::Insert, P::Delete]),
            "TRUNCATE" => self.req.need(&[P::Truncate]),
            "CREATE" => self.create(i, &mut ctx),
            "ALTER" => self.alter(i, &mut ctx),
            "DROP" => self.drop(i, &mut ctx),
            "RENAME" if next == "USER" => self.req.need(&[P::Security]),
            "RENAME" | "COMMENT" => self.req.need(&[P::Alter]),
            "GRANT" | "REVOKE" | "DENY" => {
                self.req.need(&[P::Security]);
                self.grant(i);
            }
            "ADD" if tsql && matches!(next, "SIGNATURE" | "COUNTERSIGNATURE") => {
                self.req.need(&[P::Security]);
            }
            "BEGIN" | "DECLARE" if e == McpEngine::Oracle => self.block(),
            "BEGIN" if tsql && matches!(next, "TRAN" | "TRANSACTION" | "DISTRIBUTED") => {
                self.req.need(&[P::Transactions]);
            }
            "BEGIN" if tsql && matches!(next, "DIALOG" | "CONVERSATION") => {
                self.req.need(&[P::Insert]);
            }
            // An unknown backend may read BEGIN / DECLARE as an anonymous block.
            "BEGIN"
                if any
                    && !matches!(
                        next,
                        "" | "WORK" | "DEFERRED" | "IMMEDIATE" | "EXCLUSIVE" | "ISOLATION" | "READ"
                    ) =>
            {
                self.block();
            }
            "DECLARE" if any && !next.starts_with('@') => self.block(),
            // A T-SQL BEGIN … END block: its statements are read one by one.
            "BEGIN" if self.rules.mssql => {}
            "END" if tsql && next == "CONVERSATION" => self.req.need(&[P::Delete]),
            // START REPLICA, START SLAVE, START GROUP_REPLICATION.
            "START" if next != "TRANSACTION" => {
                self.req.need(&[P::ServerConfig]);
                if self.on(McpEngine::MySql) {
                    self.req.need(&[P::MySetGlobal]);
                }
            }
            "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "END"
            | "ABORT" | "SAVE" => {
                self.req.need(&[P::Transactions]);
                // `BEGIN READ WRITE`, `START TRANSACTION READ WRITE` lift a read-only session.
                if read_write {
                    self.req.outside_read_only = true;
                }
            }
            "LOCK" | "UNLOCK" => {
                self.req.need(&[P::Transactions]);
                self.req.outside_read_only = true;
            }
            // PostgreSQL resets session settings (DISCARD ALL also runs RESET ALL and resets
            // the session authorization); MySQL's RESET MASTER / REPLICA / BINARY LOGS deletes
            // logs and replication state, DuckDB's resets instance settings.
            "RESET" | "DISCARD" if self.on(McpEngine::PostgreSql) || word == "DISCARD" => {
                self.req.need(&[P::Transactions]);
                self.req.outside_read_only = true;
                if any && word == "RESET" {
                    self.req.need(&[P::ServerConfig]);
                }
            }
            "RESET" => self.req.need(&[P::ServerConfig]),
            "DECLARE" => self.req.need(&[P::ReadData]),
            "SET" => self.set(i),
            "USE" | "DEALLOCATE" | "LISTEN" | "UNLISTEN" => self.req.need(&[P::ReadData]),
            "NOTIFY" => self.req.need(&[P::Update]),
            "EXEC" | "EXECUTE" => self.exec(i),
            "CALL" => self.procedure(),
            "DO" if self.on(McpEngine::PostgreSql) => self.block(),
            "PREPARE" => self.dynamic(),
            "COPY" => self.copy(i),
            "LOAD" => {
                if self.on(McpEngine::MySql) {
                    self.req.need(&[P::MyLoadData, P::Files, P::Insert]);
                }
                if self.on(McpEngine::DuckDb) {
                    self.req.need(&[P::DuckExtensions]);
                }
                if !matches!(e, McpEngine::MySql | McpEngine::DuckDb) {
                    self.req.need(&[P::ServerConfig]);
                }
            }
            "INSTALL" if self.on(McpEngine::DuckDb) => {
                self.req.need(&[P::DuckExtensions]);
                if any {
                    self.req.need(&[P::ServerConfig]);
                }
            }
            "FORCE" if next == "INSTALL" && self.on(McpEngine::DuckDb) => {
                self.req.need(&[P::DuckExtensions]);
            }
            // MySQL INSTALL PLUGIN … SONAME loads native code into the server.
            "INSTALL" | "UNINSTALL" => self.req.need(&[P::ServerConfig]),
            "FORCE" | "CHECKPOINT" | "ANALYZE" | "ANALYSE" | "REINDEX" | "CLUSTER" | "OPTIMIZE"
            | "REPAIR" | "CHECKSUM" | "CHECK" | "REFRESH" => self.req.need(&[P::Maintenance]),
            "VACUUM" => {
                self.req.need(&[P::Maintenance]);
                if self.on(McpEngine::Sqlite) && has_into {
                    self.req.need(&[P::LiteVacuumInto, P::Files]);
                }
            }
            "ATTACH" | "DETACH" => {
                if self.on(McpEngine::Sqlite) {
                    self.req.need(&[P::LiteAttach]);
                }
                if self.on(McpEngine::DuckDb) {
                    self.req.need(&[P::DuckAttach]);
                }
                if !matches!(e, McpEngine::Sqlite | McpEngine::DuckDb) {
                    self.req.need(&[P::ServerConfig]);
                }
            }
            "BACKUP" | "RESTORE" => {
                self.req.need(&[P::BackupRestore]);
                if tsql {
                    self.req.need(&[P::MsBackupRestore]);
                }
            }
            "KILL" => {
                self.req.need(&[P::Sessions]);
                if self.on(McpEngine::MySql) {
                    self.req.need(&[P::MyKill]);
                }
            }
            "SHUTDOWN" | "STARTUP" => {
                self.req.need(&[P::ServerConfig]);
                if tsql {
                    self.req.need(&[P::MsShutdown]);
                }
                if self.on(McpEngine::Oracle) {
                    self.req.need(&[P::OraShutdown]);
                }
            }
            "DBCC" => {
                self.req.need(&[P::Maintenance]);
                if !DBCC_READS.contains(&next) {
                    self.req.need(&[P::MsDbccWrite]);
                }
            }
            "RECONFIGURE" => self.req.need(&[P::ServerConfig, P::MsSpConfigure]),
            "FLUSH" => self.req.need(&[P::Maintenance, P::MyFlush]),
            "PURGE" => self.req.need(&[P::Drop, P::OraPurge]),
            "FLASHBACK" => self.req.need(&[P::Alter, P::OraFlashback]),
            "EXPORT" => self.req.need(&[P::Files, P::DuckFileWrite]),
            "IMPORT" => self.req.need(&[P::Files, P::Create, P::Insert]),
            "BULK" => self.req.need(&[P::Insert, P::Files]),
            "OPEN" | "CLOSE" if tsql && matches!(next, "MASTER" | "SYMMETRIC" | "ALL") => {
                self.req.need(&[P::Security]);
            }
            "PRINT" | "RAISERROR" | "THROW" | "IF" | "ELSE" | "WHILE" | "WAITFOR" | "RETURN"
            | "BREAK" | "CONTINUE" | "GOTO" | "OPEN" | "FETCH" | "CLOSE" | "READTEXT"
            | "REVERT"
                if tsql =>
            {
                self.req.need(&[P::ReadData]);
            }
            "WRITETEXT" | "UPDATETEXT" | "MOVE" | "GET" if tsql => {
                self.req.need(&[P::Update]);
            }
            "SEND" if tsql => self.req.need(&[P::Insert]),
            "RECEIVE" if tsql => self.req.need(&[P::Delete]),
            "SETUSER" if tsql => self.req.need(&[P::Security]),
            "ENABLE" | "DISABLE" if tsql => self.req.need(&[P::Alter]),
            // T-SQL: a procedure name alone at the start of a batch runs it; the catalog says
            // later whether it is one (`resolve_bare_calls`).
            _ if e == McpEngine::SqlServer && i == 0 => {
                if self.exec_name(i) {
                    let name = self.tokens[i].text.to_string();
                    self.req.bare_calls.push(name);
                }
            }
            // Unknown leading words fail closed; the rest of the text is still read.
            other => {
                self.req
                    .unrecognised
                    .get_or_insert_with(|| other.to_string());
            }
        }
        ctx
    }

    /// Reads a word inside the current statement: `SELECT … INTO`, locking clauses, upserts,
    /// foreign-key actions, DuckDB file scans, Oracle bare names and function calls.
    fn token(&mut self, k: usize, ctx: &mut Ctx<'a>) {
        if ctx.body {
            return;
        }
        let word = self.w(k);
        let prev = self.wb(k, 1);
        if self.rules.engine == McpEngine::Oracle && !self.def_at(k, ctx) {
            self.bare_name(k);
        }
        if self.on(McpEngine::DuckDb) {
            if matches!(word, "FROM" | "JOIN") {
                ctx.from_list = true;
            } else if FROM_LIST_ENDS.contains(&word) {
                ctx.from_list = false;
            } else if ctx.from_list && self.file_literal(k) {
                self.req.need(&[P::Files]);
            }
        }
        match word {
            // Locking reads: FOR UPDATE, FOR NO KEY UPDATE, FOR SHARE, FOR KEY SHARE,
            // LOCK IN SHARE MODE, T-SQL lock hints.
            "UPDATE" if self.lock_clause(k) => self.row_lock(),
            "UPDATE" if self.upsert_update(k) => {
                self.req.need(&[P::Merge]);
                ctx.assigns = true;
            }
            "SHARE"
                if prev == "FOR"
                    || (prev == "KEY" && self.wb(k, 2) == "FOR")
                    || (prev == "IN" && self.wb(k, 2) == "LOCK") =>
            {
                self.row_lock()
            }
            "UPDLOCK" | "XLOCK" | "TABLOCKX" if self.tsql() => self.row_lock(),
            "INTO" => self.into(k, ctx.word, prev),
            "IMMEDIATE" if prev == "EXECUTE" => self.dynamic(),
            "REFERENCES" => self.references(k),
            // The first top-level SET after UPDATE assigns its columns.
            "SET" if ctx.assigns && self.depth(k) == 0 => ctx.assigns = false,
            _ => {}
        }
        if !self.not_call[k] && self.punct(k + 1, "(") && self.is_name(k) {
            self.function(k, ctx);
        }
    }

    /// A foreign key's `REFERENCES t [(cols)] [MATCH …] ON DELETE|UPDATE action…`: the words of
    /// its actions are the clause's own, never statements. Matched by the clause's whole shape:
    /// anything else after `ON` is read as it stands.
    fn references(&mut self, k: usize) {
        let (_, mut j) = crate::callee::name_at(self.tokens, k + 1);
        if self.punct(j, "(") {
            match self.matching(j) {
                Some(close) => j = close + 1,
                None => return,
            }
        }
        if self.w(j) == "MATCH" {
            j += 2;
        }
        while self.w(j) == "ON" && matches!(self.w(j + 1), "DELETE" | "UPDATE") {
            let action = j + 2;
            let mut end = match (self.w(action), self.w(action + 1)) {
                ("CASCADE" | "RESTRICT", _) => action + 1,
                ("SET", "NULL" | "DEFAULT") => action + 2,
                ("NO", "ACTION") => action + 2,
                _ => return,
            };
            // PostgreSQL: `ON DELETE SET NULL (col)`.
            if self.w(action) == "SET"
                && self.punct(end, "(")
                && let Some(close) = self.matching(end)
            {
                end = close + 1;
            }
            self.claim(j..end, true, true);
            j = end;
        }
    }

    /// Oracle: records the dotted name at `i` (when it starts one and is not a call, whose
    /// brackets the function rule reads) as a possible call of a parameterless function, in
    /// the form the data dictionary stores it.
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
        let (parts, after) = crate::callee::parts_at(self.tokens, i);
        if parts.is_empty() || self.punct(after, "(") {
            return;
        }
        let name = crate::callee::dictionary_name(self.tokens, i);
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
            "SELECT"
                | "WITH"
                | "FROM"
                | "VALUES"
                | "TABLE"
                | "DECLARE"
                | "IF"
                | "WHILE"
                | "EXPLAIN"
        ) && !self.tsql()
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
    /// like a path: DuckDB's replacement scans read `FROM "data.csv"` as a file, and `SHOW` is
    /// `DESCRIBE`.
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
        file && (matches!(
            self.wb(i, 1),
            "FROM" | "JOIN" | "DESCRIBE" | "SUMMARIZE" | "SHOW" | "PIVOT" | "UNPIVOT"
        ) || i.checked_sub(1).is_some_and(|k| self.punct(k, ",")))
    }

    /// Whether a column definition starts right after token `q`: the column list's bracket of
    /// CREATE TABLE or a comma directly in it, or ALTER TABLE's `ADD`, `MODIFY`, `[ALTER] COLUMN`,
    /// `ADD (` and a top-level comma.
    fn column_slot(&self, q: usize, ctx: &Ctx<'a>) -> bool {
        if let Some(open) = ctx.columns {
            let close = self.matching(open).unwrap_or(self.tokens.len());
            if q == open
                || (self.punct(q, ",")
                    && q > open
                    && q < close
                    && self.depth(q) == self.depth(open) + 1)
            {
                return true;
            }
        }
        if ctx.word != "ALTER" {
            return false;
        }
        matches!(self.w(q), "ADD" | "MODIFY" | "COLUMN")
            || (self.punct(q, "(") && matches!(self.wb(q, 1), "ADD" | "MODIFY"))
            || (self.punct(q, ",") && self.depth(q) == 0)
    }

    /// Definitions: whether the call-like name starting at `start` (name token `i`) is a column
    /// type (`n numeric(10, 2)`, `TYPE varchar(20)`) or a structural word before a bracket
    /// (`PRIMARY KEY (`, `INCLUDE (`, `USING gin (`, `ON t (` of an index). Matched by shape
    /// only: anywhere else the name is a call.
    fn not_a_call(&self, start: usize, i: usize, ctx: &Ctx<'a>) -> bool {
        let prev = self.wb(start, 1);
        let before = start.checked_sub(1);
        // A column type: right after the column's name, where a column definition starts.
        if prev == "TYPE" {
            return true;
        }
        if let Some(p) = before
            && self.is_name(p)
            && let Some(q) = crate::callee::name_start(self.tokens, p).checked_sub(1)
            && self.column_slot(q, ctx)
        {
            return true;
        }
        let close_before = before.is_some_and(|k| self.punct(k, ")"));
        let structural = start == i
            && match self.w(i) {
                "KEY" => {
                    matches!(prev, "PRIMARY" | "FOREIGN" | "UNIQUE")
                        || (prev == "BY" && self.wb(start, 2) == "PARTITION")
                }
                "UNIQUE" => {
                    before.is_some_and(|k| self.punct(k, ",") || self.punct(k, "("))
                        || prev == "ADD"
                        || self.wb(start, 2) == "CONSTRAINT"
                }
                "CLUSTERED" | "NONCLUSTERED" => {
                    matches!(prev, "KEY" | "UNIQUE") || self.wb(start, 2) == "INDEX"
                }
                "HASH" => matches!(prev, "CLUSTERED" | "NONCLUSTERED" | "BY"),
                "COLUMNS" => matches!(prev, "RANGE" | "LIST"),
                "INCLUDE" | "INHERITS" | "TO" => close_before,
                "PARTITIONS" => prev == "ON",
                "SYSTEM_TIME" => prev == "FOR" && self.wb(start, 2) == "PERIOD",
                "OPTIONS" => close_before || before.is_some_and(|k| self.is_name(k)),
                _ => false,
            };
        if structural {
            return true;
        }
        // `… ) ON partition_scheme(col)`, and the table of an index or statistics.
        if prev == "ON" && start >= 2 && self.punct(start - 2, ")") {
            return true;
        }
        let index = matches!(
            ctx.object,
            "INDEX" | "STATISTICS" | "COLUMNSTORE" | "FULLTEXT" | "SPATIAL" | "XML" | "PRIMARY"
        );
        if index && (prev == "ON" || (prev == "ONLY" && self.wb(start, 2) == "ON")) {
            return true;
        }
        // An index method: `ON t USING gin (`, `INDEX i USING BTREE (`, `EXCLUDE USING gist (`.
        if prev == "USING" && start >= 2 {
            if self.w(start - 2) == "EXCLUDE" {
                return true;
            }
            let name = crate::callee::name_start(self.tokens, start - 2);
            if self.is_name(start - 2)
                && matches!(self.wb(name, 1), "ON" | "ONLY" | "INDEX" | "KEY")
            {
                return true;
            }
        }
        false
    }

    fn function(&mut self, i: usize, ctx: &Ctx<'a>) {
        let Some(call) = crate::callee::call_at(self.tokens, i) else {
            return;
        };
        let prev = self.wb(call.start, 1);
        if matches!(
            prev,
            "INTO" | "TABLE" | "REFERENCES" | "INDEX" | "KEY" | "VIEW"
        ) || call
            .start
            .checked_sub(1)
            .is_some_and(|k| self.punct(k, "::"))
        {
            return;
        }
        // T-SQL `FOR XML PATH('row'), ROOT('rows')`, `FOR JSON PATH`: clause words, not calls.
        if self.tsql() && call.start == i && self.for_xml_option(i) {
            return;
        }
        let def = self.def_at(i, ctx);
        // `CAST(x AS numeric(10, 2))`, `f() AS t(a, b)`: a type or an alias. A computed column
        // (`c AS f(x)`) is a call, run for every row.
        if prev == "AS" {
            let computed = def
                && call.start >= 2
                && self.is_name(call.start - 2)
                && crate::callee::name_start(self.tokens, call.start - 2)
                    .checked_sub(1)
                    .is_some_and(|q| self.column_slot(q, ctx));
            if !computed {
                return;
            }
        }
        if def && self.not_a_call(call.start, i, ctx) {
            return;
        }
        // A CTE header `x(a, b) AS (` in a WITH list. Elsewhere `f(…) AS (x int)` is a call of a
        // function returning records with a column definition list (PostgreSQL), so it runs.
        if self.in_with_list(call.start)
            && let Some(close) = self.matching(i + 1)
            && self.w(close + 1) == "AS"
            && (self.punct(close + 2, "(") || matches!(self.w(close + 2), "MATERIALIZED" | "NOT"))
        {
            return;
        }
        let oracle = self.rules.engine == McpEngine::Oracle;
        let name = if oracle {
            crate::callee::dictionary_name(self.tokens, call.start)
        } else {
            call.full()
        };
        if let Some(effect) = crate::functions::special(self.rules.engine, &call.parts) {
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
        // A built-in only when unqualified or qualified by the engine's own schema, and written
        // the way the server folds its names: `app.upper` and PostgreSQL's `"Lower"` are user
        // functions that happen to share the name.
        let system = match call.parts.len() {
            1 => true,
            2 => SYSTEM_SCHEMAS.contains(&call.parts[0].as_str()),
            _ => false,
        };
        let folded = call.written.iter().all(|p| self.folds_as_written(p));
        if system && folded && BUILTINS.binary_search(&call.bare()).is_ok() {
            // Oracle: a quoted call is handed to the autonomous-transaction check all the same.
            if oracle
                && call.written.iter().any(|p| p.quoted)
                && !self.req.functions.contains(&name)
            {
                self.req.functions.push(name);
            }
            return;
        }
        self.req.need(&[P::ExecuteFunctions]);
        if !self.req.functions.contains(&name) {
            self.req.functions.push(name);
        }
    }

    /// T-SQL: `PATH` right after `FOR XML` / `FOR JSON`, or `ROOT` after a comma of such a clause.
    fn for_xml_option(&self, i: usize) -> bool {
        let prev = self.wb(i, 1);
        let for_xml = |k: usize| matches!(self.w(k), "XML" | "JSON") && self.wb(k, 1) == "FOR";
        match self.w(i) {
            "PATH" => i >= 1 && for_xml(i - 1),
            "ROOT" => {
                prev.is_empty()
                    && i >= 1
                    && self.punct(i - 1, ",")
                    && (0..i).rev().take(12).any(for_xml)
            }
            _ => false,
        }
    }

    /// Whether a name part reaches the same object as its unquoted, folded form: always for an
    /// unquoted part; for a quoted one only when written in the case the server folds to (lower
    /// on PostgreSQL, upper on Oracle). Elsewhere a quoted name is never taken for a built-in.
    fn folds_as_written(&self, part: &crate::callee::Part) -> bool {
        if !part.quoted {
            return true;
        }
        match self.rules.engine {
            McpEngine::PostgreSql => part.text == part.text.to_ascii_lowercase(),
            McpEngine::Oracle => part.text == part.text.to_ascii_uppercase(),
            _ => false,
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
        } else if self.rules.engine == McpEngine::Sqlite {
            self.req.need(&[P::LitePragmaWrite]);
        } else {
            self.req.need(&[P::ServerConfig]);
        }
        // The pragma's own name is no call (`PRAGMA table_info(t)`); its argument is read.
        let (_, after) = crate::callee::name_at(self.tokens, i + 1);
        self.claim(i + 1..after, false, true);
    }

    /// GRANT / REVOKE / DENY: the privileges, objects and principals are the statement's own
    /// words. Where statements are separated that is the rest of the statement; under T-SQL
    /// batch rules it ends after the principal list and its options, where anything else is a
    /// statement of its own.
    fn grant(&mut self, i: usize) {
        let n = self.tokens.len();
        if !self.tsql() {
            self.claim(i + 1..n, true, true);
            return;
        }
        let revoke = self.w(i) == "REVOKE";
        let Some(to) = (i + 1..n).find(|&k| {
            self.depth(k) == 0 && (self.w(k) == "TO" || (revoke && self.w(k) == "FROM"))
        }) else {
            // Not a shape the grammar knows: nothing is claimed, every word is read (fail
            // closed).
            return;
        };
        let mut k = to + 1;
        let mut expect_name = true;
        while k < n {
            if expect_name {
                let t = &self.tokens[k];
                let principal = match t.kind {
                    TokenKind::QuotedIdentifier | TokenKind::Literal => true,
                    TokenKind::Word => !self.statement_word(k),
                    _ => false,
                };
                if !principal {
                    break;
                }
                k = if t.kind == TokenKind::Literal {
                    k + 1
                } else {
                    crate::callee::name_at(self.tokens, k).1.max(k + 1)
                };
                expect_name = false;
                continue;
            }
            match self.w(k) {
                "" if self.punct(k, ",") => {
                    k += 1;
                    expect_name = true;
                }
                "WITH"
                    if matches!(self.w(k + 1), "GRANT" | "ADMIN" | "INHERIT" | "SET")
                        && self.w(k + 2) == "OPTION" =>
                {
                    k += 3
                }
                "AS" => {
                    k += 1;
                    expect_name = true;
                }
                "GRANTED" if self.w(k + 1) == "BY" => {
                    k += 2;
                    expect_name = true;
                }
                "CASCADE" | "RESTRICT" => k += 1,
                _ => break,
            }
        }
        self.claim(i + 1..k, true, true);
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

    fn create(&mut self, i: usize, ctx: &mut Ctx<'a>) {
        let (j, replace) = self.object(i);
        let obj = self.w(j);
        let tsql = self.tsql();
        ctx.object = obj;
        ctx.def = true;
        self.req.need(&[P::Create]);
        if replace {
            self.req.need(&[P::Alter]);
        }
        match obj {
            // Routine bodies: stored, run later by whoever calls them. On T-SQL they run to the
            // end of the batch (the server's own rule).
            o if routine_kind(o, tsql).is_some() => self.routine(j, false, ctx),
            // SQL Server event sessions write their targets to server files.
            "EVENT" => self.req.need(&[P::ServerConfig, P::Files]),
            "DATABASE" if self.w(j + 1) == "SCOPED" => self.req.need(&[P::Security]),
            o if SECURITY_OBJECTS.contains(&o) || o == "SERVER" => {
                self.req.need(&[P::Security]);
                // A certificate or key loaded from a server file.
                if matches!(o, "CERTIFICATE" | "ASYMMETRIC")
                    && (self.has_word(j, "FILE") || self.has_word(j, "EXECUTABLE"))
                {
                    self.req.need(&[P::Files]);
                }
            }
            o if SERVER_OBJECTS.contains(&o) => self.req.need(&[P::ServerConfig]),
            "TABLE" | "VIEW" => {
                ctx.query_from = self.query_after(j);
                if obj == "TABLE" {
                    let mut k = j + 1;
                    if self.w(k) == "IF" {
                        k += 3;
                    }
                    let (_, after) = crate::callee::name_at(self.tokens, k);
                    if self.punct(after, "(") && ctx.query_from != Some(after) {
                        ctx.columns = Some(after);
                    }
                    // Oracle external tables read server files.
                    if self
                        .words_from(j)
                        .windows(2)
                        .any(|w| w[0] == "ORGANIZATION" && w[1] == "EXTERNAL")
                    {
                        self.req.need(&[P::Files]);
                    }
                }
            }
            _ => {}
        }
        // A policy's `FOR SELECT|INSERT|UPDATE|DELETE` names the commands it applies to.
        if obj == "POLICY"
            && let Some(f) = (j..self.tokens.len()).find(|&k| self.w(k) == "FOR")
        {
            self.claim(f + 1..f + 2, true, false);
        }
    }

    /// A routine's body (object keyword at `j`), by the table of routine kinds: a called one is
    /// stored; a server-run one is read as statements run now, or as an anonymous block when it
    /// cannot be read for certain.
    fn routine(&mut self, j: usize, alter: bool, ctx: &mut Ctx<'a>) {
        if routine_kind(self.w(j), self.tsql()) == Some(Routine::Called) {
            return self.body(j, ctx);
        }
        match self.run_body(j, alter) {
            RunBody::Absent => {}
            RunBody::At(k) => self.run_from(j, k, ctx),
            RunBody::Compound(b) => {
                // The closing `END [label]` ends the body, it is no statement.
                let end = self.body_end(j);
                if let Some(e) = (b + 1..end).rev().take(2).find(|&e| self.w(e) == "END") {
                    self.claim(e..end, true, false);
                }
                self.run_from(j, b + 1, ctx);
            }
            RunBody::Opaque => {
                self.block();
                self.body(j, ctx);
            }
        }
    }

    /// The body of the routine at `j` runs from `k`: the header between them (`AFTER INSERT`,
    /// `ON INSERT TO t`) names events and starts no statement of its own.
    fn run_from(&mut self, j: usize, k: usize, ctx: &mut Ctx<'a>) {
        self.claim(j + 1..k, true, false);
        ctx.run_from = Some(k);
    }

    /// Where the server-run body of the routine at `j` starts, by each engine's grammar.
    fn run_body(&mut self, j: usize, alter: bool) -> RunBody {
        let n = self.tokens.len();
        let top = |s: &Self, w: &str| (j..n).find(|&k| s.w(k) == w && s.depth(k) == 0);
        // A missing marker: ALTER without a body changes only the object's state.
        let missing = if alter {
            RunBody::Absent
        } else {
            RunBody::Opaque
        };
        let plain = |s: &Self, k: usize| {
            let compound = s.w(k) == "BEGIN" || (s.is_name(k) && s.punct(k + 1, ":"));
            if s.w(k).is_empty() || compound {
                RunBody::Opaque
            } else {
                RunBody::At(k)
            }
        };
        if self.rules.any {
            return RunBody::Opaque;
        }
        if self.rules.mssql {
            // `CREATE TRIGGER t ON x AFTER INSERT AS <batch>`: read with the batch rules, which
            // read a `BEGIN … END` block statement by statement.
            let as_ = (j..n)
                .find(|&k| self.w(k) == "AS" && self.depth(k) == 0 && self.wb(k, 1) != "EXECUTE");
            return as_.map_or(missing, |k| {
                if self.w(k + 1).is_empty() {
                    RunBody::Opaque
                } else {
                    RunBody::At(k + 1)
                }
            });
        }
        match self.rules.engine {
            McpEngine::PostgreSql if self.w(j) == "RULE" => {
                let Some(d) = top(self, "DO") else {
                    return missing;
                };
                let k = if matches!(self.w(d + 1), "ALSO" | "INSTEAD") {
                    d + 2
                } else {
                    d + 1
                };
                if self.w(k) == "NOTHING" {
                    RunBody::Absent
                } else {
                    plain(self, k)
                }
            }
            // A trigger or event trigger runs a function, as a call of it would.
            McpEngine::PostgreSql => {
                let Some(e) = top(self, "EXECUTE")
                    .filter(|&e| matches!(self.w(e + 1), "FUNCTION" | "PROCEDURE"))
                else {
                    return missing;
                };
                let name = crate::callee::name_at(self.tokens, e + 2).0.join(".");
                self.req.need(&[P::ExecuteFunctions]);
                if !self.req.functions.contains(&name) {
                    self.req.functions.push(name);
                }
                self.claim(e..e + 1, true, false);
                RunBody::Absent
            }
            // A single statement, or `[label:] BEGIN stmt; stmt; END`: flow control inside a
            // compound body (IF, WHILE, CASE, LOOP) is an unrecognised statement, refused.
            McpEngine::MySql | McpEngine::Sqlite => match self.compound_body_start(j) {
                Some(b) if self.w(b + 1).is_empty() => RunBody::Opaque,
                Some(b) => RunBody::Compound(b),
                None => self.mysql_body_start(j).map_or(missing, |k| plain(self, k)),
            },
            McpEngine::Oracle if alter => RunBody::Absent,
            _ => RunBody::Opaque,
        }
    }

    /// Marks the rest of a routine statement (object keyword at `j`) as its body, up to where the
    /// server ends it.
    fn body(&self, j: usize, ctx: &mut Ctx<'a>) {
        ctx.body = true;
        ctx.body_until = if self.tsql() || self.rules.engine == McpEngine::Oracle {
            self.tokens.len()
        } else {
            self.body_end(j)
        };
    }

    /// Where the server ends a routine's body that the splitter kept in one text with what
    /// follows it (it counts BEGIN … END by words, and a routine named `begin` or a table
    /// aliased `begin` fools it; the drivers then send the whole text as a batch). A compound
    /// body — MySQL's `[label:] BEGIN … END` right after the routine's header, PostgreSQL's
    /// `BEGIN ATOMIC … END`, a SQLite trigger's `BEGIN … END` — ends at its matching END;
    /// any other body ends at the first top-level semicolon. Without such a semicolon the body
    /// is the rest of the statement.
    fn body_end(&self, j: usize) -> usize {
        let n = self.tokens.len();
        let Some(semi) = (j..n).find(|&k| self.punct(k, ";") && self.depth(k) == 0) else {
            return n;
        };
        let opener = self.compound_body_start(j).filter(|&b| b < semi);
        let Some(open) = opener else {
            return semi;
        };
        let mut depth = 0usize;
        let mut k = open;
        while k < n {
            let word = self.w(k);
            if word.is_empty() {
                k += 1;
                continue;
            }
            let next = (k + 1..n)
                .map(|x| self.w(x))
                .find(|w| !w.is_empty())
                .unwrap_or("");
            let (d, step) = crate::splitter::block_step(depth, word, next);
            let closed = depth > 0 && d == 0 && word == "END";
            depth = d;
            if closed {
                // `END label`.
                let after = k + 1;
                return if self.is_name(after) && !self.statement_word(after) {
                    after + 1
                } else {
                    after
                };
            }
            // `block_step` consumes `END IF` and the like as two words.
            k = if step == 2 {
                (k + 1..n)
                    .find(|&x| !self.w(x).is_empty())
                    .map_or(n, |x| x + 1)
            } else {
                k + 1
            };
        }
        semi
    }

    /// The BEGIN that opens a compound body, found by the header's grammar (never by the word
    /// alone): `None` when the body is a single statement or the header is not understood.
    fn compound_body_start(&self, j: usize) -> Option<usize> {
        let n = self.tokens.len();
        let first_begin =
            |from: usize| (from..n).find(|&k| self.w(k) == "BEGIN" && self.depth(k) == 0);
        // PostgreSQL's SQL-standard body.
        if self.on(McpEngine::PostgreSql)
            && let Some(b) = (j..n).find(|&k| self.w(k) == "BEGIN" && self.w(k + 1) == "ATOMIC")
        {
            return Some(b);
        }
        let obj = self.w(j);
        if self.on(McpEngine::Sqlite) && obj == "TRIGGER" {
            // `… ON table [FOR EACH ROW] [WHEN expr] BEGIN`.
            let on = (j..n).find(|&k| self.w(k) == "ON" && self.depth(k) == 0)?;
            return first_begin(on + 1);
        }
        let mut k = self.mysql_body_start(j)?;
        // `[label:] BEGIN`.
        if self.is_name(k) && self.punct(k + 1, ":") {
            k += 2;
        }
        (self.w(k) == "BEGIN").then_some(k)
    }

    /// MySQL: where the body of the routine at `j` starts, past its header and characteristics
    /// (`None` when the header is not understood).
    fn mysql_body_start(&self, j: usize) -> Option<usize> {
        let n = self.tokens.len();
        if !self.on(McpEngine::MySql) {
            return None;
        }
        let mut k = match self.w(j) {
            "PROCEDURE" | "FUNCTION" => {
                let mut k = j + 1;
                if self.w(k) == "IF" {
                    k += 3;
                }
                let (_, after) = crate::callee::name_at(self.tokens, k);
                if !self.punct(after, "(") {
                    return None;
                }
                let mut k = self.matching(after)? + 1;
                if self.w(k) == "RETURNS" {
                    k += 2;
                    if self.punct(k, "(") {
                        k = self.matching(k)? + 1;
                    }
                    loop {
                        match self.w(k) {
                            "UNSIGNED" | "SIGNED" | "ZEROFILL" | "BINARY" => k += 1,
                            "CHARSET" | "COLLATE" => k += 2,
                            "CHARACTER" if self.w(k + 1) == "SET" => k += 3,
                            _ => break,
                        }
                    }
                }
                k
            }
            "TRIGGER" => {
                let each = (j..n).find(|&k| self.w(k) == "EACH" && self.w(k + 1) == "ROW")?;
                let mut k = each + 2;
                if matches!(self.w(k), "FOLLOWS" | "PRECEDES") {
                    k = crate::callee::name_at(self.tokens, k + 1).1;
                }
                k
            }
            "EVENT" => (j..n).find(|&k| self.w(k) == "DO" && self.depth(k) == 0)? + 1,
            _ => return None,
        };
        // Characteristics.
        loop {
            match (self.w(k), self.w(k + 1)) {
                ("COMMENT" | "LANGUAGE", _) => k += 2,
                ("NOT", "DETERMINISTIC") | ("CONTAINS" | "NO", "SQL") => k += 2,
                ("DETERMINISTIC", _) => k += 1,
                ("READS" | "MODIFIES", "SQL") | ("SQL", "SECURITY") => k += 3,
                _ => break,
            }
        }
        Some(k)
    }

    /// The token where the query of `CREATE TABLE … AS`, a view or a materialized view starts:
    /// the first top-level `AS` followed by a query, or (MySQL) a top-level query keyword after
    /// the table's name and column list, `IGNORE` or `REPLACE`. That query runs (now, or whenever
    /// the view is read), so it is scanned like one.
    fn query_after(&self, from: usize) -> Option<usize> {
        for k in from + 1..self.tokens.len() {
            if self.depth(k) != 0 {
                continue;
            }
            let query_word = |k: usize| match self.w(k) {
                "SELECT" | "TABLE" => true,
                "VALUES" => !matches!(self.wb(k, 1), "FOR" | "IN"),
                // A CTE, not `WITH (options)`.
                "WITH" => self.is_name(k + 1) && !self.punct(k + 1, "("),
                _ => false,
            };
            if self.w(k) == "AS"
                && (self.punct(k + 1, "(") || query_word(k + 1) || self.w(k + 1) == "FROM")
            {
                return Some(k + 1);
            }
            if query_word(k) {
                return Some(k);
            }
            if self.punct(k, "(") && matches!(self.w(k + 1), "SELECT" | "WITH") {
                return Some(k);
            }
        }
        None
    }

    fn alter(&mut self, i: usize, ctx: &mut Ctx<'a>) {
        let (j, _) = self.object(i);
        let obj = self.w(j);
        ctx.object = obj;
        ctx.def = true;
        let kill = self
            .words_from(j)
            .iter()
            .any(|w| w == "KILL" || w == "DISCONNECT");
        match obj {
            "SYSTEM" => {
                self.req.need(&[P::ServerConfig]);
                match self.rules.engine {
                    McpEngine::PostgreSql => self.req.need(&[P::PgAlterSystem]),
                    McpEngine::Oracle => {
                        self.req.need(&[P::OraAlterSystem]);
                        if kill {
                            self.req.need(&[P::Sessions]);
                        }
                    }
                    _ => {}
                }
                // `ALTER SYSTEM KILL SESSION`, `SET …`: the statement's own words where
                // statements are separated.
                if !self.tsql() {
                    self.claim(j + 1..self.tokens.len(), true, true);
                }
            }
            o if SECURITY_OBJECTS.contains(&o) => self.req.need(&[P::Security]),
            o if routine_kind(o, self.tsql()).is_some() => {
                self.req.need(&[P::Alter]);
                self.routine(j, true, ctx);
            }
            // SQL Server event sessions write their targets to server files.
            "EVENT" => self.req.need(&[P::Alter, P::ServerConfig, P::Files]),
            "SERVER" => {
                self.req.need(&[P::Alter, P::ServerConfig]);
                if self.w(j + 1) == "ROLE" {
                    self.req.need(&[P::Security]);
                }
            }
            "DATABASE" | "INSTANCE" => {
                self.req.need(&[P::Alter, P::ServerConfig]);
                if self.w(j + 1) == "SCOPED" && self.w(j + 2) == "CREDENTIAL" {
                    self.req.need(&[P::Security]);
                }
            }
            "VIEW" => {
                self.req.need(&[P::Alter]);
                ctx.query_from = self.query_after(j);
            }
            _ => {
                self.req.need(&[P::Alter]);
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
            }
        }
        self.claim_option_set(j);
    }

    /// `ALTER TABLE t SET (…)`, `ALTER DATABASE d SET …`, `ALTER INDEX i ON t SET (…)`,
    /// `ALTER DATABASE SCOPED CONFIGURATION [FOR SECONDARY] SET`, `ALTER SERVER CONFIGURATION
    /// SET`: a SET right after the object's name is the ALTER's own, never a SET statement.
    fn claim_option_set(&mut self, j: usize) {
        let k = if self.w(j + 1) == "SCOPED" && self.w(j + 2) == "CONFIGURATION" {
            if self.w(j + 3) == "FOR" { j + 5 } else { j + 3 }
        } else {
            let (_, mut k) = crate::callee::name_at(self.tokens, j + 1);
            if self.w(k) == "ON" {
                k = crate::callee::name_at(self.tokens, k + 1).1;
            }
            k
        };
        if self.w(k) == "SET" {
            self.claim(k..k + 1, true, false);
        }
    }

    fn drop(&mut self, i: usize, ctx: &mut Ctx<'a>) {
        let (j, _) = self.object(i);
        let cascade = self.has_word(j, "CASCADE");
        let obj = self.w(j);
        ctx.object = obj;
        ctx.def = true;
        self.req.need(&[P::Drop]);
        match obj {
            "DATABASE" => {
                if self.on(McpEngine::PostgreSql) {
                    self.req.need(&[P::PgDropDatabase]);
                }
                if self.on(McpEngine::SqlServer) {
                    self.req.need(&[P::MsDropDatabase]);
                }
                if self.on(McpEngine::MySql) {
                    self.req.need(&[P::MyDropDatabase]);
                }
                if self.on(McpEngine::Oracle) {
                    self.req.need(&[P::OraShutdown, P::ServerConfig]);
                }
            }
            "SCHEMA" if self.on(McpEngine::MySql) => self.req.need(&[P::MyDropDatabase]),
            "USER" | "ROLE" | "LOGIN" | "GROUP" => {
                self.req.need(&[P::Security]);
                if self.on(McpEngine::Oracle) && cascade {
                    self.req.need(&[P::OraDropUserCascade]);
                }
            }
            o if SERVER_OBJECTS.contains(&o) => self.req.need(&[P::ServerConfig]),
            o if SECURITY_OBJECTS.contains(&o) || o == "SERVER" => self.req.need(&[P::Security]),
            _ => {}
        }
        // A DROP names objects only (`DROP FUNCTION f(int)`); where statements are separated
        // nothing after it is a call.
        if !self.tsql() {
            self.claim(j + 1..self.tokens.len(), false, true);
        }
    }

    /// Every assignment of a `SET`, through the rule shared with the read-only check.
    fn set(&mut self, i: usize) {
        use crate::settings::SetEffect;
        let engine = if self.rules.mssql {
            McpEngine::SqlServer
        } else {
            self.rules.engine
        };
        let mysql = self.on(McpEngine::MySql);
        let r = &mut *self.req;
        for effect in crate::settings::set_effects(self.tokens, i, engine) {
            match effect {
                SetEffect::Harmless => r.need(&[P::ReadData]),
                SetEffect::SearchPath => r.need(&[P::ReadData, P::ExecuteFunctions]),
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
                    if mysql {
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
        let any = self.rules.any;
        let from_database = self.w(i + 1) == "FROM" && self.w(i + 2) == "DATABASE";
        let r = &mut *self.req;
        if self.rules.engine == McpEngine::PostgreSql || any {
            if program {
                r.need(&[P::PgCopyProgram, P::Files]);
            }
            if !std {
                r.need(&[P::Files]);
            }
            r.need(if from { &[P::Insert] } else { &[P::ReadData] });
        }
        if self.rules.engine == McpEngine::DuckDb || any {
            if from_database {
                // `COPY FROM DATABASE a TO b` copies every object and row of `a` into the
                // attached database `b`: it creates and fills, and reads no file.
                r.need(&[P::ReadData, P::Create, P::Insert]);
            } else if to {
                r.need(&[P::DuckCopyTo, P::Files, P::ReadData]);
            } else {
                r.need(&[P::Insert, P::Files]);
            }
        }
        if !matches!(self.rules.engine, McpEngine::PostgreSql | McpEngine::DuckDb) {
            r.need(&[P::Files, P::Insert]);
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
        {
            // A string run as SQL.
            self.dynamic();
            return;
        }
        if self.on(McpEngine::PostgreSql) {
            // PostgreSQL runs a prepared statement.
            self.dynamic();
            if self.rules.engine == McpEngine::PostgreSql {
                return;
            }
        }
        self.exec_name(j);
    }

    /// Classifies the routine named at `j`; returns whether it counts as a procedure call.
    fn exec_name(&mut self, mut j: usize) -> bool {
        // `EXEC @rc = proc`.
        if self.w(j).starts_with('@') && self.punct(j + 1, "=") {
            j += 2;
        }
        let (parts, end) = crate::callee::name_at(self.tokens, j);
        let bare = parts
            .last()
            .map_or(String::new(), |p| p.to_ascii_lowercase());
        if self.rules.mssql {
            // A system procedure only when unqualified, in `sys`, or in master's `dbo`/`sys`
            // (`master..sp_who`): `app.sp_help` is the user's own procedure.
            let double_dot = self
                .tokens
                .get(j..end)
                .unwrap_or(&[])
                .iter()
                .any(|t| t.text.contains(".."));
            let system = match parts.as_slice() {
                [_] => true,
                [schema, _] => schema == "SYS" || (schema == "MASTER" && double_dot),
                [db, schema, _] => db == "MASTER" && matches!(schema.as_str(), "DBO" | "SYS"),
                _ => false,
            };
            if bare == "sp_executesql" {
                self.dynamic();
                return false;
            }
            if system && SP_READS.contains(&bare.as_str()) {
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
            } else if bare == "sp_configure" && system {
                self.req.need(&[P::ReadMetadata]);
                return false;
            } else if bare == "xp_cmdshell" {
                self.req.need(&[P::MsXpCmdshell, P::ServerConfig, P::Files]);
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
        self.block = true;
        self.req.procedure = true;
        self.dynamic();
    }

    /// SQL built from a string may do anything, engine-specific powers included.
    fn dynamic(&mut self) {
        self.req.dynamic = true;
        self.req.powers = self.req.powers.union(McpPowers::ALL);
    }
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
    "BIT",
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
    "CLOB",
    "CLOCK_TIMESTAMP",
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
    "CURRENT_TIME",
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
    "DATETIMEOFFSET",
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
    "GEN_RANDOM_UUID",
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
    "IDENTITY",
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
    "LOCALTIME",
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
    "NEWSEQUENTIALID",
    "NOT",
    "NOW",
    "NTH_VALUE",
    "NTILE",
    "NULLIF",
    "NUMBER",
    "NUMERIC",
    "NVARCHAR",
    "NVARCHAR2",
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
    "SMALLDATETIME",
    "SMALLINT",
    "SOME",
    "SPACE",
    "SPLIT_PART",
    "SQRT",
    "STATEMENT_TIMESTAMP",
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
    "SYSDATETIMEOFFSET",
    "SYSTIMESTAMP",
    "SYSUTCDATETIME",
    "TAN",
    "THEN",
    "TIME",
    "TIMESTAMP",
    "TINYINT",
    "TO_CHAR",
    "TO_DATE",
    "TO_NUMBER",
    "TO_TIMESTAMP",
    "TRANSACTION_TIMESTAMP",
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
    "UTC_TIMESTAMP",
    "UUID",
    "VALUES",
    "VARBINARY",
    "VARCHAR",
    "VARCHAR2",
    "VARIANCE",
    "VARYING",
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
