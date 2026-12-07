//! Scope-aware name resolution over the token stream: finds where a schema name is used as the
//! qualifier of an object (`s.t`, `s.f(…)`, `x::s.t`, `s.seq.NEXTVAL`), as opposed to a
//! correlation name (an alias, a CTE or a table referenced by its bare name) that happens to be
//! spelled like the schema.
//!
//! One pass per statement walks the significant tokens with a stack of parenthesis frames. A
//! frame opened by a subquery (`(SELECT`, `(WITH`, `(VALUES`) starts a new scope whose parent is
//! the enclosing one, so correlated subqueries see the outer names while siblings do not. Each
//! frame tracks whether it is reading table sources (after FROM/JOIN/UPDATE/INTO/USING/MERGE, a
//! comma in a FROM list, the ON of a trigger, an index or a grant), the tail of a source (where
//! an alias may follow, with or without AS) or an expression. Table sources, aliases and CTE
//! names are declared in their scope; dotted names are recorded as candidates and resolved when
//! the statement ends, once every name it declares is known (`UPDATE s SET … FROM x.t s`).
//!
//! A candidate is either *strong* (an object position: a table source, after an object kind,
//! REFERENCES, EXEC/CALL, `::`, AS, `%TYPE`), always a schema, or *weak* (a call, a three-part
//! name, a type after a parameter or column name), a schema unless its head is a correlation
//! name visible from its scope. Literals and comments are never looked at; dollar-quoted routine
//! bodies are resolved on their own.

use crate::tokenizer::{TokenKind, tokenize};
use gogosql_abstractions::SplitterOptions;
use std::ops::Range;

/// The byte ranges, in order, of every token in `sql` that qualifies an object with `schema`
/// (compared without case, quotes included in the range).
pub fn schema_references(
    sql: &str,
    options: Option<&SplitterOptions>,
    schema: &str,
) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if !schema.is_empty() {
        collect(sql, 0, options, schema, &mut out);
        out.sort_unstable_by_key(|r| r.start);
    }
    out
}

/// Words that are never an alias, and that end a list of table sources.
const RESERVED: &[&str] = &[
    "ALL",
    "AND",
    "ANY",
    "APPLY",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CALL",
    "CASE",
    "CHECK",
    "CLOSE",
    "CONNECT",
    "CONSTRAINT",
    "CONTINUE",
    "COST",
    "CROSS",
    "CURSOR",
    "DECLARE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DO",
    "ELSE",
    "ELSIF",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXEC",
    "EXECUTE",
    "EXISTS",
    "EXIT",
    "FALSE",
    "FETCH",
    "FIRST",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GO",
    "GROUP",
    "HAVING",
    "IF",
    "ILIKE",
    "IMMUTABLE",
    "IN",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTERVAL",
    "INTO",
    "IS",
    "JOIN",
    "LANGUAGE",
    "LAST",
    "LATERAL",
    "LEFT",
    "LIKE",
    "LIMIT",
    "LOOP",
    "MATCHED",
    "MERGE",
    "MINUS",
    "NATURAL",
    "NOT",
    "NULL",
    "NULLS",
    "OFFSET",
    "ON",
    "ONLY",
    "OPEN",
    "OPTION",
    "OR",
    "ORDER",
    "OUTER",
    "OUTPUT",
    "OVER",
    "PARTITION",
    "PERFORM",
    "PIVOT",
    "PRIMARY",
    "PRINT",
    "QUALIFY",
    "RAISE",
    "RETURN",
    "RETURNING",
    "RIGHT",
    "ROWS",
    "SECURITY",
    "SELECT",
    "SET",
    "SOME",
    "STABLE",
    "START",
    "STRICT",
    "TABLE",
    "TABLESAMPLE",
    "THEN",
    "TOP",
    "TRUE",
    "UNION",
    "UNIQUE",
    "UNPIVOT",
    "UPDATE",
    "USING",
    "VALUES",
    "VIEW",
    "VOLATILE",
    "WHEN",
    "WHERE",
    "WHILE",
    "WINDOW",
    "WITH",
];

/// Words after which a dotted name is an object.
const OBJECT_KINDS: &[&str] = &[
    "BODY",
    "CALL",
    "DOMAIN",
    "EXEC",
    "EXECUTE",
    "EXISTS",
    "FUNCTION",
    "INDEX",
    "PACKAGE",
    "PROC",
    "PROCEDURE",
    "REFERENCES",
    "RETURNS",
    "SEQUENCE",
    "SETOF",
    "SYNONYM",
    "TABLE",
    "TRIGGER",
    "TRUNCATE",
    "TYPE",
    "VIEW",
];

/// Words that start a list of table sources.
const SOURCE_STARTS: &[&str] = &[
    "APPLY", "FROM", "INTO", "JOIN", "TRUNCATE", "UPDATE", "USING",
];

/// Whether `word` (unquoted, any case) is in the sorted upper-case `list`, without allocating.
fn in_list(word: &str, list: &[&str]) -> bool {
    let mut buf = [0u8; 16];
    if word.len() > buf.len() {
        return false;
    }
    let buf = &mut buf[..word.len()];
    buf.copy_from_slice(word.as_bytes());
    buf.make_ascii_uppercase();
    std::str::from_utf8(buf).is_ok_and(|w| list.binary_search(&w).is_ok())
}

#[derive(Clone, Copy)]
struct Tok<'a> {
    kind: TokenKind,
    text: &'a str,
    start: usize,
}

impl<'a> Tok<'a> {
    /// The name a word or quoted identifier stands for, without its quotes.
    fn name(&self) -> Option<&'a str> {
        match self.kind {
            TokenKind::Word => Some(self.text),
            TokenKind::QuotedIdentifier => Some(crate::lex::identifier_body(self.text)),
            _ => None,
        }
    }

    /// Whether the token is an unquoted word of `list`.
    fn is(&self, list: &[&str]) -> bool {
        self.kind == TokenKind::Word && in_list(self.text, list)
    }

    fn is_word(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(word)
    }
}

/// Tokenizes `sql` (found at `base` in the whole text), resolves its dollar-quoted bodies on
/// their own and its statements in one pass.
fn collect(
    sql: &str,
    base: usize,
    options: Option<&SplitterOptions>,
    schema: &str,
    out: &mut Vec<Range<usize>>,
) {
    let tokens = tokenize(sql, options);
    let mut toks: Vec<Tok> = Vec::with_capacity(tokens.len());
    for t in &tokens {
        match t.kind {
            TokenKind::Whitespace | TokenKind::Comment => continue,
            TokenKind::Literal => {
                if t.text.starts_with('$')
                    && let Some(tag) = t.text[1..].find('$').map(|i| i + 2)
                    && t.text.len() >= 2 * tag
                    && t.text.ends_with(&t.text[..tag])
                {
                    let body = &t.text[tag..t.text.len() - tag];
                    collect(body, base + t.start + tag, options, schema, out);
                }
            }
            // The tokenizer keeps `a.b.c` as one word: its parts and dots are taken apart here.
            TokenKind::Word if t.text.contains('.') => {
                let mut offset = 0;
                for (i, part) in t.text.split('.').enumerate() {
                    if i > 0 {
                        toks.push(Tok {
                            kind: TokenKind::Punctuation,
                            text: ".",
                            start: t.start + offset - 1,
                        });
                    }
                    if !part.is_empty() {
                        toks.push(Tok {
                            kind: TokenKind::Word,
                            text: part,
                            start: t.start + offset,
                        });
                    }
                    offset += part.len() + 1;
                }
                continue;
            }
            _ => {}
        }
        toks.push(Tok {
            kind: t.kind,
            text: t.text,
            start: t.start,
        });
    }
    Resolver::new(&toks, schema, base).run(out);
}

/// What a frame is reading.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// An expression or a clause that is not a list of table sources.
    Expression,
    /// A table source is expected.
    Source,
    /// A table source has been read; an alias may follow while `alias_open`.
    Tail { alias_open: bool },
}

/// One level of parentheses.
struct Frame<'a> {
    scope: usize,
    mode: Mode,
    /// Whether an alias may follow the closing parenthesis (a derived table, a table function).
    alias_after: bool,
    /// Whether the frame is reading the CTE list of a WITH.
    with_list: bool,
    /// The bare name of the last table source read, visible unless an alias replaces it.
    implicit: Option<&'a str>,
}

/// A dotted name whose head is spelled like the schema.
struct Candidate {
    token: usize,
    scope: usize,
    strong: bool,
}

const NO_SCOPE: usize = usize::MAX;

struct Resolver<'t, 'a> {
    toks: &'t [Tok<'a>],
    schema: &'t str,
    base: usize,
    /// The parent of each scope of the current statement.
    scopes: Vec<usize>,
    /// The correlation names declared in the current statement, with their scope.
    names: Vec<(usize, &'a str)>,
    frames: Vec<Frame<'a>>,
    candidates: Vec<Candidate>,
}

impl<'t, 'a> Resolver<'t, 'a> {
    fn new(toks: &'t [Tok<'a>], schema: &'t str, base: usize) -> Self {
        let mut r = Self {
            toks,
            schema,
            base,
            scopes: Vec::with_capacity(8),
            names: Vec::with_capacity(16),
            frames: Vec::with_capacity(8),
            candidates: Vec::new(),
        };
        r.reset();
        r
    }

    fn reset(&mut self) {
        self.scopes.clear();
        self.scopes.push(NO_SCOPE);
        self.names.clear();
        self.frames.clear();
        self.frames.push(Frame {
            scope: 0,
            mode: Mode::Expression,
            alias_after: false,
            with_list: false,
            implicit: None,
        });
        self.candidates.clear();
    }

    fn tok(&self, k: usize) -> Option<&Tok<'a>> {
        self.toks.get(k)
    }

    fn text(&self, k: usize) -> &'a str {
        self.toks.get(k).map_or("", |t| t.text)
    }

    fn top(&mut self) -> &mut Frame<'a> {
        self.frames
            .last_mut()
            .expect("the root frame is never popped")
    }

    fn declare(&mut self, name: &'a str) {
        let scope = self.top().scope;
        self.names.push((scope, name));
    }

    /// Declares the pending bare table name, if no alias replaced it.
    fn flush(&mut self) {
        if let Some(name) = self.top().implicit.take() {
            self.declare(name);
        }
    }

    /// Whether `name` is a correlation name visible from `scope`.
    fn visible(&self, scope: usize, name: &str) -> bool {
        self.names.iter().any(|&(declared, n)| {
            n.eq_ignore_ascii_case(name) && {
                let mut s = scope;
                while s != NO_SCOPE && s != declared {
                    s = self.scopes[s];
                }
                s == declared
            }
        })
    }

    /// Resolves the candidates of the statement that just ended.
    fn finish(&mut self, out: &mut Vec<Range<usize>>) {
        for c in &self.candidates {
            let t = &self.toks[c.token];
            let resolved = c.strong || !t.name().is_some_and(|n| self.visible(c.scope, n));
            if resolved {
                out.push(self.base + t.start..self.base + t.start + t.text.len());
            }
        }
        self.reset();
    }

    fn run(mut self, out: &mut Vec<Range<usize>>) {
        let mut k = 0;
        while k < self.toks.len() {
            let t = self.toks[k];
            match t.text {
                ";" if t.kind == TokenKind::Punctuation => self.finish(out),
                "(" if t.kind == TokenKind::Punctuation => self.open(k),
                ")" if t.kind == TokenKind::Punctuation => self.close(),
                "," if t.kind == TokenKind::Punctuation => {
                    if matches!(self.top().mode, Mode::Tail { .. }) {
                        self.flush();
                        self.top().mode = Mode::Source;
                    }
                }
                _ => {
                    if t.name().is_some() {
                        if self.text(k + 1) == "."
                            && self.tok(k + 2).and_then(Tok::name).is_some()
                            && (k == 0 || self.text(k - 1) != ".")
                        {
                            k = self.chain(k);
                            continue;
                        }
                        self.word(k);
                    }
                }
            }
            k += 1;
        }
        self.finish(out);
    }

    fn open(&mut self, k: usize) {
        let subquery = self
            .tok(k + 1)
            .is_some_and(|t| t.is_word("SELECT") || t.is_word("WITH") || t.is_word("VALUES"));
        let parent = self.top();
        let parent_scope = parent.scope;
        let parent_mode = parent.mode;
        let scope = if subquery {
            self.scopes.push(parent_scope);
            self.scopes.len() - 1
        } else {
            parent_scope
        };
        self.frames.push(Frame {
            scope,
            // A parenthesised join keeps reading sources.
            mode: if parent_mode == Mode::Source && !subquery {
                Mode::Source
            } else {
                Mode::Expression
            },
            alias_after: parent_mode != Mode::Expression,
            with_list: false,
            implicit: None,
        });
    }

    fn close(&mut self) {
        if self.frames.len() > 1 {
            let frame = self.frames.pop().expect("checked");
            if let Some(name) = frame.implicit {
                self.names.push((frame.scope, name));
            }
            if frame.alias_after {
                self.top().mode = Mode::Tail { alias_open: true };
            }
        }
    }

    /// A single word (or quoted identifier) at `k`.
    fn word(&mut self, k: usize) {
        let t = self.toks[k];
        let name = t.name().unwrap_or_default();
        let reserved = t.kind == TokenKind::Word && in_list(t.text, RESERVED);
        // A CTE: `name AS (` or `name (columns) AS (` in the list after WITH.
        let cte_next = self.text(k + 1) == "(" || self.tok(k + 1).is_some_and(|n| n.is_word("AS"));
        let frame = self.top();
        if t.is_word("WITH") && frame.mode == Mode::Expression {
            frame.with_list = true;
            return;
        }
        if t.is(&["DELETE", "INSERT", "MERGE", "SELECT", "UPDATE"]) {
            frame.with_list = false;
        }
        if frame.with_list && !reserved && cte_next {
            self.declare(name);
            return;
        }
        let next_dotted = matches!(self.text(k + 1), "." | "(");
        match self.top().mode {
            Mode::Source if !reserved => {
                self.top().implicit = Some(name);
                self.top().mode = Mode::Tail { alias_open: true };
                return;
            }
            Mode::Source if t.is(&["LATERAL", "ONLY", "TABLE"]) => return,
            Mode::Tail { .. } if t.is_word("AS") => return,
            Mode::Tail { alias_open: true } if !reserved && !next_dotted => {
                let frame = self.top();
                frame.implicit = None;
                frame.mode = Mode::Tail { alias_open: false };
                self.declare(name);
                return;
            }
            _ => {}
        }
        if !reserved {
            return;
        }
        if t.is_word("ON") {
            let join = self.top().mode != Mode::Expression;
            self.flush();
            // A join's ON starts its condition; a trigger's, an index's or a grant's names a table.
            self.top().mode = if join { Mode::Expression } else { Mode::Source };
        } else if t.is(SOURCE_STARTS) {
            self.flush();
            self.top().mode = Mode::Source;
        } else if t.is_word("BEGIN") && self.frames.len() == 1 {
            // A routine body: its statements declare their own names.
            self.names.clear();
        } else if !t.is(&[
            "CROSS", "FULL", "INNER", "LEFT", "NATURAL", "OUTER", "RIGHT",
        ]) {
            self.flush();
            self.top().mode = Mode::Expression;
        }
    }

    /// The dotted name starting at `k`; returns the index after it.
    fn chain(&mut self, k: usize) -> usize {
        let mut last = k;
        let mut parts = 1;
        while self.text(last + 1) == "." && self.tok(last + 2).and_then(Tok::name).is_some() {
            last += 2;
            parts += 1;
        }
        let head = self.toks[k];
        let target = head
            .name()
            .is_some_and(|n| n.eq_ignore_ascii_case(self.schema));
        let scope = self.top().scope;
        let mode = self.top().mode;
        let strong = match mode {
            Mode::Source => {
                let implicit = self.toks[last].name();
                let frame = self.top();
                frame.implicit = implicit;
                frame.mode = Mode::Tail { alias_open: true };
                Some(true)
            }
            _ => {
                if mode != Mode::Expression {
                    self.flush();
                    self.top().mode = Mode::Expression;
                }
                let prev = if k == 0 { None } else { self.tok(k - 1) };
                let next = self.text(last + 1);
                let object = prev
                    .is_some_and(|p| p.is(OBJECT_KINDS) || p.text == "::" || p.is_word("AS"))
                    || next == "%";
                let after_name = prev.is_some_and(|p| {
                    p.name().is_some()
                        && !(p.kind == TokenKind::Word
                            && (in_list(p.text, RESERVED)
                                || p.text.starts_with(|c: char| c.is_ascii_digit())))
                });
                let weak = parts >= 3
                    || next == "("
                    || after_name
                    || prev.is_some_and(|p| p.is_word("FOR"));
                if object {
                    Some(true)
                } else if weak {
                    Some(false)
                } else {
                    None
                }
            }
        };
        if target && let Some(strong) = strong {
            self.candidates.push(Candidate {
                token: k,
                scope,
                strong,
            });
        }
        last + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heads<'a>(sql: &'a str, schema: &str) -> Vec<&'a str> {
        schema_references(sql, None, schema)
            .into_iter()
            .map(|r| &sql[r])
            .collect()
    }

    #[test]
    fn keyword_lists_are_sorted() {
        for list in [RESERVED, OBJECT_KINDS, SOURCE_STARTS] {
            assert!(list.windows(2).all(|w| w[0] < w[1]), "{list:?}");
        }
    }

    #[test]
    fn unterminated_quotes_and_dollar_bodies_do_not_panic() {
        assert!(schema_references("SELECT * FROM a.\"città", None, "a").len() == 1);
        assert!(schema_references("SELECT $$èa", None, "a").is_empty());
        assert!(schema_references("SELECT $x$a.t", None, "a").is_empty());
    }

    #[test]
    fn resolves_aliases_per_scope() {
        let sql = "SELECT a.f(t.x) FROM a.t t WHERE EXISTS (SELECT 1 FROM x.u a WHERE a.g(1) > 0)";
        let found = schema_references(sql, None, "a");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].start, 7);
        assert_eq!(found[1].start, sql.find("a.t").unwrap());
    }

    #[test]
    fn quoted_identifiers_in_any_style() {
        assert_eq!(
            heads("SELECT `a`.f(1), [a].g(2), \"a\".h(3) FROM x.t q", "a"),
            ["`a`", "[a]", "\"a\""]
        );
        assert!(heads("SELECT \"a\".x FROM s.t \"a\" WHERE \"a\".f(1)", "a").is_empty());
    }

    #[test]
    fn literals_and_comments_are_ignored() {
        assert!(heads("SELECT 'a.f(1)' /* a.t */ -- a.u\n", "a").is_empty());
    }
}
