//! The tables and qualified columns a statement names, with their byte ranges, for flagging
//! names the catalogue does not know while the user types.
//!
//! The reader is deliberately conservative: anything it cannot place for certain (derived
//! tables, function calls, table variables, temporary tables, names in other databases, CTEs,
//! objects the same script creates, the engines' own dictionary views) is left out, so a name is
//! only ever flagged when it really is missing.

use crate::lex::unquote_identifier as unquote;
use crate::tokenizer::{Token, TokenKind, tokenize};
use gogosql_abstractions::SplitterOptions;

/// A table (or view) the statement reads or writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableReference {
    /// Byte range of the whole (possibly qualified) name in the text given.
    pub start: usize,
    pub end: usize,
    pub schema: Option<String>,
    pub name: String,
    /// The alias, when the statement gives one.
    pub alias: Option<String>,
}

/// A `qualifier.column` outside the FROM clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnReference {
    /// Byte range of the column part.
    pub start: usize,
    pub end: usize,
    pub qualifier: String,
    pub column: String,
}

/// What one statement names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatementReferences {
    pub tables: Vec<TableReference>,
    pub columns: Vec<ColumnReference>,
}

impl StatementReferences {
    /// The table a column qualifier stands for: an alias first, then a table's own name.
    pub fn resolve(&self, qualifier: &str) -> Option<&TableReference> {
        self.tables
            .iter()
            .find(|t| {
                t.alias
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(qualifier))
            })
            .or_else(|| {
                self.tables
                    .iter()
                    .find(|t| t.alias.is_none() && t.name.eq_ignore_ascii_case(qualifier))
            })
    }
}

/// Statements whose names are checked: queries and data changes. DDL and procedural code name
/// things that do not exist yet, or exist only inside the block.
const CHECKED_STATEMENTS: &[&str] = &["SELECT", "WITH", "INSERT", "UPDATE", "DELETE"];

/// Words that may follow FROM/JOIN without being a table.
const NOT_TABLES: &[&str] = &[
    "ONLY", "LATERAL", "DUAL", "UNNEST", "TABLE", "SELECT", "VALUES", "WITH",
];

/// Schemas holding the engines' own dictionaries, which the catalogue tree does not list.
const SYSTEM_SCHEMAS: &[&str] = &[
    "sys",
    "information_schema",
    "pg_catalog",
    "pg_toast",
    "mysql",
    "performance_schema",
    "sysibm",
    "syscat",
    "temp",
];

/// Name prefixes of dictionary views reachable without a schema (Oracle, SQLite, PostgreSQL).
const SYSTEM_PREFIXES: &[&str] = &[
    "all_", "user_", "dba_", "v$", "gv$", "cdb_", "sqlite_", "pg_", "duckdb_",
];

const CLAUSE_WORDS: &[&str] = &[
    "WHERE",
    "GROUP",
    "ORDER",
    "HAVING",
    "LIMIT",
    "SET",
    "VALUES",
    "ON",
    "SELECT",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "RETURNING",
    "USING",
    "WHEN",
    "AND",
    "OR",
    "OFFSET",
    "FETCH",
    "WINDOW",
    "LEFT",
    "RIGHT",
    "INNER",
    "FULL",
    "CROSS",
    "OUTER",
    "JOIN",
    "NATURAL",
    "OUTPUT",
    "OPTION",
    "FOR",
    "PIVOT",
    "UNPIVOT",
    "TABLESAMPLE",
    "QUALIFY",
    "WITH",
    "DEFAULT",
    "PARTITION",
    "CONNECT",
    "START",
    "MODEL",
    "AS",
];

/// The significant tokens, with dotted words (`hr.people`) split into name, `.`, name.
fn significant<'a>(text: &'a str, options: Option<&SplitterOptions>) -> Vec<Token<'a>> {
    let mut out = Vec::new();
    for t in tokenize(text, options)
        .into_iter()
        .filter(Token::is_significant)
    {
        if t.kind != TokenKind::Word || !t.text.contains('.') || t.text.starts_with('.') {
            out.push(t);
            continue;
        }
        let mut offset = 0usize;
        for (i, part) in t.text.split('.').enumerate() {
            if i > 0 {
                out.push(Token {
                    kind: TokenKind::Punctuation,
                    text: &t.text[offset - 1..offset],
                    start: t.start + offset - 1,
                });
            }
            if !part.is_empty() {
                out.push(Token {
                    kind: TokenKind::Word,
                    text: part,
                    start: t.start + offset,
                });
            }
            offset += part.len() + 1;
        }
    }
    out
}

fn is(word: &Token<'_>, keyword: &str) -> bool {
    word.kind == TokenKind::Word && word.text.eq_ignore_ascii_case(keyword)
}

fn is_name(t: &Token<'_>) -> bool {
    matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
}

/// Whether a name may belong to the engine itself rather than to the user's catalogue.
pub fn is_system_name(schema: Option<&str>, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    schema.is_some_and(|s| SYSTEM_SCHEMAS.iter().any(|x| x.eq_ignore_ascii_case(s)))
        || SYSTEM_PREFIXES.iter().any(|p| lower.starts_with(p))
        || lower == "dual"
}

/// The tables and views the script creates (`CREATE [TEMP…] TABLE|VIEW name`), and the names of
/// its common table expressions: references to them are never flagged.
pub fn declared_names(text: &str, options: Option<&SplitterOptions>) -> Vec<String> {
    let words = significant(text, options);
    let mut out = Vec::new();
    for (i, w) in words.iter().enumerate() {
        if is(w, "CREATE") {
            // CREATE [OR REPLACE] [GLOBAL|LOCAL] [TEMP|TEMPORARY|UNLOGGED…] TABLE|VIEW [IF NOT EXISTS] name
            let mut j = i + 1;
            while j < words.len()
                && words[j].kind == TokenKind::Word
                && !is(&words[j], "TABLE")
                && !is(&words[j], "VIEW")
                && j < i + 6
            {
                j += 1;
            }
            if j < words.len() && (is(&words[j], "TABLE") || is(&words[j], "VIEW")) {
                j += 1;
                if j + 2 < words.len()
                    && is(&words[j], "IF")
                    && is(&words[j + 1], "NOT")
                    && is(&words[j + 2], "EXISTS")
                {
                    j += 3;
                }
                // The last part of a qualified name.
                let mut last = None;
                while j < words.len() && is_name(&words[j]) {
                    last = Some(unquote(words[j].text).to_string());
                    if words.get(j + 1).is_some_and(|t| t.text == ".") {
                        j += 2;
                    } else {
                        break;
                    }
                }
                out.extend(last);
            }
        }
        // name AS (   or   name (cols) AS (
        if is_name(w) && i > 0 {
            let next = words.get(i + 1);
            let cte = if next.is_some_and(|t| is(t, "AS")) {
                words.get(i + 2).is_some_and(|t| t.text == "(")
                    && (is(&words[i - 1], "WITH")
                        || is(&words[i - 1], "RECURSIVE")
                        || words[i - 1].text == ",")
            } else if next.is_some_and(|t| t.text == "(")
                && (is(&words[i - 1], "WITH")
                    || is(&words[i - 1], "RECURSIVE")
                    || words[i - 1].text == ",")
            {
                // A column list, then AS (.
                let close = words[i + 1..].iter().position(|t| t.text == ")");
                close.is_some_and(|c| {
                    let k = i + 1 + c;
                    words.get(k + 1).is_some_and(|t| is(t, "AS"))
                        && words.get(k + 2).is_some_and(|t| t.text == "(")
                })
            } else {
                false
            };
            if cte {
                out.push(unquote(w.text).to_string());
            }
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Paren {
    Query,
    Call,
    Group,
}

/// The references of one statement. `base` is added to every offset (the statement's start in
/// the buffer). Statements that are not queries or data changes give nothing.
pub fn statement_references(
    statement: &str,
    base: usize,
    options: Option<&SplitterOptions>,
) -> StatementReferences {
    let words = significant(statement, options);
    let mut out = StatementReferences::default();
    let Some(first) = words.first() else {
        return out;
    };
    if !CHECKED_STATEMENTS.iter().any(|k| is(first, k)) {
        return out;
    }
    let mut stack: Vec<Paren> = Vec::new();
    let mut index = 0usize;
    let mut table_parts: Vec<(usize, usize)> = Vec::new();
    while index < words.len() {
        let w = &words[index];
        match w.text {
            "(" => {
                let next_query = words
                    .get(index + 1)
                    .is_some_and(|t| is(t, "SELECT") || is(t, "WITH"));
                let after_name = index > 0
                    && is_name(&words[index - 1])
                    && !CLAUSE_WORDS.iter().any(|k| is(&words[index - 1], k))
                    && !["IN", "EXISTS", "FROM", "JOIN", "ANY", "ALL", "SOME"]
                        .iter()
                        .any(|k| is(&words[index - 1], k));
                stack.push(if next_query {
                    Paren::Query
                } else if after_name {
                    Paren::Call
                } else {
                    Paren::Group
                });
                index += 1;
                continue;
            }
            ")" => {
                stack.pop();
                index += 1;
                continue;
            }
            _ => {}
        }
        let in_call = stack
            .iter()
            .rev()
            .find(|p| **p != Paren::Group)
            .is_some_and(|p| *p == Paren::Call);
        let introducer = is(w, "FROM")
            || is(w, "JOIN")
            || (is(w, "UPDATE") && index == 0)
            || (is(w, "INTO") && index > 0 && is(&words[index - 1], "INSERT"));
        // IS [NOT] DISTINCT FROM compares; EXTRACT(x FROM y) and friends are calls.
        let distinct = is(w, "FROM") && index > 0 && is(&words[index - 1], "DISTINCT");
        if introducer && !in_call && !distinct {
            index += 1;
            loop {
                let into = is(w, "INTO");
                let Some(source) = read_table(&words, &mut index, base, into) else {
                    break;
                };
                if let Some((s, e)) = source.1 {
                    table_parts.push((s, e));
                }
                if let Some(t) = source.0 {
                    out.tables.push(t);
                }
                if words.get(index).is_some_and(|t| t.text == ",") && !is(w, "JOIN") {
                    index += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        // qualifier . column (two parts exactly, not a call, not inside FROM names).
        if is_name(w)
            && words.get(index + 1).is_some_and(|t| t.text == ".")
            && words.get(index + 2).is_some_and(is_name)
            && !(index > 0 && words[index - 1].text == ".")
            && !words
                .get(index + 3)
                .is_some_and(|t| t.text == "." || t.text == "(")
            && !table_parts
                .iter()
                .any(|(s, e)| base + w.start >= *s && base + w.start < *e)
        {
            let column = &words[index + 2];
            if column.kind == TokenKind::Word || column.kind == TokenKind::QuotedIdentifier {
                out.columns.push(ColumnReference {
                    start: base + column.start,
                    end: base + column.start + column.text.len(),
                    qualifier: unquote(w.text).to_string(),
                    column: unquote(column.text).to_string(),
                });
            }
            index += 3;
            continue;
        }
        index += 1;
    }
    out
}

/// Reads one source after FROM/JOIN/UPDATE/INTO. The first part of the result is the table
/// (`None` when it cannot be checked), the second the byte range the name covers.
#[allow(clippy::type_complexity)]
fn read_table(
    words: &[Token<'_>],
    index: &mut usize,
    base: usize,
    into: bool,
) -> Option<(Option<TableReference>, Option<(usize, usize)>)> {
    let first = words.get(*index)?;
    if first.text == "(" {
        // A derived table: its alias is not a catalogue name.
        return None;
    }
    if !is_name(first) || CLAUSE_WORDS.iter().any(|k| is(first, k)) {
        return None;
    }
    if NOT_TABLES.iter().any(|k| is(first, k)) {
        *index += 1;
        return Some((None, None));
    }
    let mut parts: Vec<&Token<'_>> = vec![first];
    *index += 1;
    while words.get(*index).is_some_and(|t| t.text == ".")
        && words.get(*index + 1).is_some_and(is_name)
    {
        parts.push(&words[*index + 1]);
        *index += 2;
    }
    let last = parts[parts.len() - 1];
    let range = (base + first.start, base + last.start + last.text.len());
    // A call (table-valued function, OPENJSON(…), generate_series(…)).
    // INSERT INTO t (columns) is not a call.
    let call = !into && words.get(*index).is_some_and(|t| t.text == "(");
    if into {
        return Some((
            (!(first.text.starts_with('#') || first.text.starts_with('@')) && parts.len() <= 2)
                .then(|| reference(&parts, range, None))
                .flatten(),
            Some(range),
        ));
    }
    // The alias: [AS] name, unless the next word starts a clause.
    let mut alias = None;
    if words.get(*index).is_some_and(|t| is(t, "AS")) {
        *index += 1;
    }
    if let Some(t) = words.get(*index)
        && is_name(t)
        && !CLAUSE_WORDS.iter().any(|k| is(t, k))
    {
        alias = Some(unquote(t.text).to_string());
        *index += 1;
    }
    let raw = first.text;
    let unusual = raw.starts_with('#')
        || raw.starts_with('@')
        || raw.starts_with(':')
        || raw.starts_with('$')
        || raw.contains('{');
    if call || unusual || parts.len() > 2 {
        return Some((None, Some(range)));
    }
    Some((reference(&parts, range, alias), Some(range)))
}

/// A table reference from the parts of its name, unless it belongs to the engine.
fn reference(
    parts: &[&Token<'_>],
    range: (usize, usize),
    alias: Option<String>,
) -> Option<TableReference> {
    let (schema, name) = if parts.len() == 2 {
        (
            Some(unquote(parts[0].text).to_string()),
            unquote(parts[1].text).to_string(),
        )
    } else {
        (None, unquote(parts[0].text).to_string())
    };
    if is_system_name(schema.as_deref(), &name) {
        return None;
    }
    Some(TableReference {
        start: range.0,
        end: range.1,
        schema,
        name,
        alias,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(sql: &str) -> Vec<(Option<String>, String, Option<String>)> {
        statement_references(sql, 0, None)
            .tables
            .into_iter()
            .map(|t| (t.schema, t.name, t.alias))
            .collect()
    }

    #[test]
    fn reads_tables_aliases_and_ranges() {
        let sql = "SELECT * FROM hr.people p JOIN orders AS o ON o.pid = p.id";
        let r = statement_references(sql, 100, None);
        assert_eq!(r.tables.len(), 2);
        assert_eq!(r.tables[0].schema.as_deref(), Some("hr"));
        assert_eq!(r.tables[0].name, "people");
        assert_eq!(r.tables[0].alias.as_deref(), Some("p"));
        assert_eq!(
            &sql[r.tables[0].start - 100..r.tables[0].end - 100],
            "hr.people"
        );
        assert_eq!(r.tables[1].alias.as_deref(), Some("o"));
        let cols: Vec<_> = r
            .columns
            .iter()
            .map(|c| (c.qualifier.as_str(), c.column.as_str()))
            .collect();
        assert_eq!(cols, vec![("o", "pid"), ("p", "id")]);
        assert_eq!(r.resolve("o").unwrap().name, "orders");
        assert_eq!(r.resolve("people").map(|t| t.name.as_str()), None);
    }

    #[test]
    fn comma_lists_updates_and_inserts() {
        assert_eq!(tables("SELECT 1 FROM a, b x").len(), 2);
        assert_eq!(tables("UPDATE t SET a = 1")[0].1, "t");
        assert_eq!(tables("INSERT INTO t (a) VALUES (1)")[0].1, "t");
        assert_eq!(tables("DELETE FROM t WHERE a = 1")[0].1, "t");
    }

    #[test]
    fn leaves_out_what_cannot_be_checked() {
        // Calls with FROM inside, derived tables, functions, temp tables, variables, 3 parts.
        assert!(tables("SELECT EXTRACT(YEAR FROM d) FROM t")[0].1 == "t");
        assert_eq!(tables("SELECT EXTRACT(YEAR FROM d) FROM t").len(), 1);
        assert_eq!(tables("SELECT * FROM (SELECT 1) d").len(), 0);
        assert_eq!(tables("SELECT * FROM generate_series(1, 3)").len(), 0);
        assert_eq!(tables("SELECT * FROM #tmp").len(), 0);
        assert_eq!(tables("SELECT * FROM @t").len(), 0);
        assert_eq!(tables("SELECT * FROM db.dbo.t").len(), 0);
        assert_eq!(tables("SELECT * FROM sys.objects").len(), 0);
        assert_eq!(tables("SELECT * FROM user_tables").len(), 0);
        assert_eq!(tables("SELECT 1 FROM dual").len(), 0);
        assert_eq!(tables("SELECT a IS DISTINCT FROM b FROM t").len(), 1);
        assert_eq!(tables("CREATE TABLE x (a int)").len(), 0);
        // SELECT … INTO creates a table on some engines: not a reference.
        assert_eq!(tables("SELECT a INTO newt FROM t").len(), 1);
        // A subquery inside IN still reads its tables.
        assert_eq!(
            tables("SELECT 1 FROM a WHERE x IN (SELECT y FROM b)").len(),
            2
        );
    }

    #[test]
    fn three_part_columns_and_calls_are_not_columns() {
        let r = statement_references("SELECT s.t.c, x.f(1), p.name FROM people p", 0, None);
        let cols: Vec<_> = r.columns.iter().map(|c| c.column.as_str()).collect();
        assert_eq!(cols, vec!["name"]);
    }

    #[test]
    fn unterminated_multibyte_quoted_names_do_not_panic() {
        let r = statement_references("SELECT * FROM \"città", 0, None);
        assert!(r.tables.iter().any(|t| t.name == "città"));
        statement_references("SELECT * FROM [perché", 0, None);
    }

    #[test]
    fn declared_names_cover_ctes_and_created_tables() {
        let text = "CREATE TEMP TABLE scratch (a int);\nCREATE VIEW IF NOT EXISTS s.v AS SELECT 1;\n\
                    WITH a AS (SELECT 1), b (x) AS (SELECT 2) SELECT * FROM a, b";
        let names = declared_names(text, None);
        for n in ["scratch", "v", "a", "b"] {
            assert!(names.iter().any(|x| x == n), "{n} missing from {names:?}");
        }
        assert!(!names.iter().any(|x| x == "SELECT"));
    }
}
