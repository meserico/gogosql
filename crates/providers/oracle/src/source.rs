//! Where the columns of a query come from, for the grid editor.
//!
//! OCI describes a select list by name and type only: unlike PostgreSQL's row description or SQL
//! Server's browse metadata it never says which table a column was read from. So a SELECT from a
//! single table is read back with the SQL tokenizer, the table is resolved through the data
//! dictionary, and every select-list item the reading is sure of is matched against the names OCI
//! reported. Anything the reading is not sure of (joins, sub-queries in FROM, set operators,
//! grouping, DISTINCT, a view, a database link) leaves the result undescribed, which keeps it
//! read-only, exactly as before.
//!
//! An edited row is found by the table's primary key, as on every other engine (a query that
//! leaves part of it out is not editable). A table with no primary key is found by ROWID, which
//! is appended to the select list unless the query selects it already.

use gogosql_data::{ColumnOrigin, DriverColumn};
use gogosql_sql::tokenizer::{TokenKind, tokenize};

/// The pseudo-column naming a row's physical address.
pub const ROWID: &str = "ROWID";

/// One item of the select list, as far as it could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// `*` or `q.*`: every visible column of the table, in order.
    Star,
    /// A plain column reference: its (folded) name and the name the result gives it.
    Column { column: String, output: String },
    /// Anything else: written by nobody.
    Expression,
}

/// A single-table SELECT, read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleTableSelect {
    /// The owner as written (folded), when the table is qualified.
    pub owner: Option<String>,
    /// The table (or synonym) name as written (folded).
    pub table: String,
    /// The text that qualifies a column of this table in the query: its alias, or its name.
    pub qualifier: String,
    pub items: Vec<Item>,
    /// Byte range of an unqualified `*`, which must be qualified before anything is appended.
    pub bare_star: Option<(usize, usize)>,
    /// Byte offset just past the last token of the select list, before any comment or space
    /// that precedes FROM: where an appended column goes.
    pub list_end: usize,
}

/// What the dictionary says about the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableInfo {
    pub owner: String,
    pub table: String,
    /// Visible columns in column order: name, primary-key member, virtual (computed).
    pub columns: Vec<(String, bool, bool)>,
}

impl TableInfo {
    fn column(&self, name: &str) -> Option<&(String, bool, bool)> {
        self.columns.iter().find(|c| c.0 == name)
    }

    fn primary_key(&self) -> impl Iterator<Item = &str> {
        self.columns.iter().filter(|c| c.1).map(|c| c.0.as_str())
    }
}

/// Words that end the table reference or make the query something other than a plain read of
/// one table.
const FORBIDDEN: &[&str] = &[
    "UNION",
    "INTERSECT",
    "MINUS",
    "EXCEPT",
    "GROUP",
    "HAVING",
    "CONNECT",
    "START",
    "MODEL",
    "JOIN",
    "PIVOT",
    "UNPIVOT",
    "MATCH_RECOGNIZE",
    "SAMPLE",
    "PARTITION",
    "AS",
    "NATURAL",
    "CROSS",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "OUTER",
    "APPLY",
    "LATERAL",
];

/// Words that may follow the table reference.
const CLAUSES: &[&str] = &["WHERE", "ORDER", "FETCH", "OFFSET", "FOR"];

#[derive(Debug, Clone, Copy)]
struct Tok<'a> {
    kind: TokenKind,
    text: &'a str,
    start: usize,
}

impl Tok<'_> {
    fn word(&self, w: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(w)
    }
    fn punct(&self, p: &str) -> bool {
        self.kind == TokenKind::Punctuation && self.text == p
    }
    fn is_identifier(&self) -> bool {
        matches!(self.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
    }
}

/// An identifier as the dictionary stores it: unquoted names are upper-cased.
fn fold(tok: &Tok<'_>) -> String {
    if tok.kind == TokenKind::QuotedIdentifier {
        let text = tok.text;
        let inner = text
            .strip_prefix('"')
            .and_then(|t| t.strip_suffix('"'))
            .unwrap_or(text);
        inner.replace("\"\"", "\"")
    } else {
        tok.text.to_uppercase()
    }
}

/// Reads `sql` as a SELECT from exactly one table; `None` when it is anything else.
pub fn read(sql: &str) -> Option<SingleTableSelect> {
    // The tokenizer keeps `owner.table` and `t@link` in one word; the dots are taken apart here.
    let mut toks: Vec<Tok<'_>> = Vec::new();
    for t in tokenize(sql, None)
        .into_iter()
        .filter(|t| t.is_significant())
    {
        let splittable = t.kind == TokenKind::Word
            && t.text.contains('.')
            && !t.text.starts_with(|c: char| c.is_ascii_digit() || c == '.');
        if !splittable {
            toks.push(Tok {
                kind: t.kind,
                text: t.text,
                start: t.start,
            });
            continue;
        }
        let mut offset = 0;
        for (n, part) in t.text.split('.').enumerate() {
            if n > 0 {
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
    }
    // A database link is never read: its dictionary is somewhere else.
    if toks
        .iter()
        .any(|t| t.kind == TokenKind::Word && t.text.contains('@'))
    {
        return None;
    }
    while toks.last().is_some_and(|t| t.punct(";")) {
        toks.pop();
    }
    if !toks.first()?.word("SELECT") {
        return None;
    }
    let mut i = 1;
    if toks.get(i)?.word("ALL") {
        i += 1;
    }
    if toks.get(i)?.word("DISTINCT") || toks.get(i)?.word("UNIQUE") {
        return None;
    }

    // The select list runs to the FROM at depth zero.
    let list_start = i;
    let mut depth = 0i32;
    let mut from = None;
    while let Some(t) = toks.get(i) {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        } else if depth == 0 && t.word("FROM") {
            from = Some(i);
            break;
        } else if depth == 0 && (t.word("INTO") || t.word("BULK")) {
            return None;
        }
        i += 1;
    }
    let from = from?;
    let list = &toks[list_start..from];
    if list.is_empty() {
        return None;
    }

    // The table reference: [owner.]name [alias].
    let mut j = from + 1;
    let first = toks.get(j)?;
    if !first.is_identifier() {
        return None;
    }
    let (owner, table, ref_end) = if toks.get(j + 1).is_some_and(|t| t.punct(".")) {
        let second = toks.get(j + 2)?;
        if !second.is_identifier() {
            return None;
        }
        (Some(fold(first)), fold(second), j + 3)
    } else {
        (None, fold(first), j + 1)
    };
    let ref_text = &sql[first.start..toks[ref_end - 1].start + toks[ref_end - 1].text.len()];
    if toks.get(ref_end).is_some_and(|t| t.punct("@")) {
        return None;
    }
    j = ref_end;
    let mut alias: Option<(String, &str)> = None;
    if let Some(t) = toks.get(j)
        && t.is_identifier()
        && !CLAUSES.iter().any(|c| t.word(c))
        && !FORBIDDEN.iter().any(|c| t.word(c))
    {
        alias = Some((fold(t), t.text));
        j += 1;
    }
    match toks.get(j) {
        None => {}
        Some(t) if CLAUSES.iter().any(|c| t.word(c)) => {}
        Some(_) => return None,
    }
    // Nothing past the table may turn the read into something else.
    let mut depth = 0i32;
    for t in &toks[j..] {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        } else if depth == 0 && (t.punct(",") || FORBIDDEN.iter().any(|w| t.word(w))) {
            return None;
        }
    }

    // How a column of this table may be qualified in the select list.
    let qualifies = |q: &[Tok<'_>]| -> bool {
        let folded: Vec<String> = q.iter().filter(|t| !t.punct(".")).map(fold).collect();
        match (&alias, folded.as_slice()) {
            (Some((a, _)), [x]) => x == a,
            (Some(_), _) => false,
            (None, [x]) => *x == table,
            (None, [o, x]) => *x == table && owner.as_ref().is_some_and(|w| w == o),
            _ => false,
        }
    };

    let mut items = Vec::new();
    let mut bare_star = None;
    let mut depth = 0i32;
    let mut item_start = 0;
    for (k, t) in list.iter().enumerate() {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        }
        let last = k + 1 == list.len();
        if (depth == 0 && t.punct(",")) || last {
            let end = if last && !t.punct(",") { k + 1 } else { k };
            let item = &list[item_start..end];
            if item.is_empty() {
                return None;
            }
            if item.len() == 1 && item[0].punct("*") {
                bare_star = Some((item[0].start, item[0].start + 1));
            }
            items.push(read_item(item, &qualifies));
            item_start = k + 1;
        }
    }
    // An unqualified star is only valid alone.
    if bare_star.is_some() && items.len() != 1 {
        return None;
    }

    Some(SingleTableSelect {
        owner,
        table,
        qualifier: alias.map_or_else(|| ref_text.to_string(), |(_, text)| text.to_string()),
        items,
        bare_star,
        list_end: toks[from - 1].start + toks[from - 1].text.len(),
    })
}

fn read_item(item: &[Tok<'_>], qualifies: &dyn Fn(&[Tok<'_>]) -> bool) -> Item {
    if item.len() == 1 && item[0].punct("*") {
        return Item::Star;
    }
    if item.last().is_some_and(|t| t.punct("*"))
        && item.len() >= 3
        && item[item.len() - 2].punct(".")
    {
        return if qualifies(&item[..item.len() - 2]) {
            Item::Star
        } else {
            Item::Expression
        };
    }
    // [q.[q.]]column [[AS] alias]
    let mut n = 1;
    while n + 1 < item.len() && item[n].punct(".") {
        n += 2;
    }
    let path = &item[..n.min(item.len())];
    if path.iter().step_by(2).any(|t| !t.is_identifier())
        || path.iter().skip(1).step_by(2).any(|t| !t.punct("."))
    {
        return Item::Expression;
    }
    if path.len() > 1 && !qualifies(&path[..path.len() - 2]) {
        return Item::Expression;
    }
    let column_tok = path[path.len() - 1];
    let column = fold(&column_tok);
    let rest = &item[path.len()..];
    let output = match rest {
        [] => column.clone(),
        [a] if a.is_identifier() => fold(a),
        [as_, a] if as_.word("AS") && a.is_identifier() => fold(a),
        _ => return Item::Expression,
    };
    Item::Column { column, output }
}

/// Whether the whole primary key is in the select list (a part of it identifies nothing).
fn key_selected(select: &SingleTableSelect, info: &TableInfo) -> bool {
    let has_star = select.items.contains(&Item::Star);
    info.primary_key().next().is_some()
        && info.primary_key().all(|name| {
            has_star
                || select
                    .items
                    .iter()
                    .any(|i| matches!(i, Item::Column { column, .. } if column == name))
        })
}

/// Whether the query needs ROWID appended: the table has no primary key and the query does not
/// select ROWID already.
pub fn needs_rowid(select: &SingleTableSelect, info: &TableInfo) -> bool {
    info.primary_key().next().is_none()
        && !select
            .items
            .iter()
            .any(|i| matches!(i, Item::Column { column, .. } if column == ROWID))
}

/// A query rewritten with ROWID appended, and the edits that made it, so a position the server
/// reports in the rewritten text can be told in the user's.
pub struct RowidQuery {
    pub text: String,
    /// (start in the original, length there, length in the rewrite), in text order.
    edits: Vec<(usize, usize, usize)>,
}

impl RowidQuery {
    /// The position in the user's text of `offset`, a position in the rewritten one. A position
    /// inside an inserted piece is the start of what it replaced (the list's end for ROWID).
    pub fn original_offset(&self, offset: usize) -> usize {
        let mut shift: isize = 0;
        for &(start, old_len, new_len) in &self.edits {
            let new_start = start.saturating_add_signed(shift);
            if offset < new_start {
                break;
            }
            if offset < new_start + new_len {
                return start;
            }
            shift += new_len as isize - old_len as isize;
        }
        offset.saturating_add_signed(-shift)
    }
}

/// The query with ROWID appended to its select list.
pub fn with_rowid(sql: &str, select: &SingleTableSelect) -> RowidQuery {
    // Inserted right after the list's last token: a line comment between it and FROM must not
    // swallow the appended column.
    let (head, tail) = sql.split_at(select.list_end);
    let mut edits = Vec::with_capacity(2);
    let head = match select.bare_star {
        Some((s, e)) => {
            edits.push((s, e - s, select.qualifier.len() + 2));
            format!("{}{}.*{}", &head[..s], select.qualifier, &head[e..])
        }
        None => head.to_string(),
    };
    let rowid = format!(", {}.ROWID", select.qualifier);
    edits.push((select.list_end, 0, rowid.len()));
    RowidQuery {
        text: format!("{head}{rowid}{tail}"),
        edits,
    }
}

/// The origin of every result column, matched against the names OCI reported; `None` when the
/// result does not line up with the reading, which leaves it undescribed.
pub fn origins(
    select: &SingleTableSelect,
    info: &TableInfo,
    columns: &[DriverColumn],
    rowid_appended: bool,
) -> Option<Vec<Option<ColumnOrigin>>> {
    let key_complete = key_selected(select, info);
    let origin = |column: &str| -> Option<ColumnOrigin> {
        if column == ROWID {
            return Some(ColumnOrigin {
                schema: Some(info.owner.clone()),
                table: info.table.clone(),
                column: ROWID.into(),
                is_key: true,
                is_read_only: true,
                ..Default::default()
            });
        }
        let (name, pk, virtual_) = info.column(column)?;
        Some(ColumnOrigin {
            schema: Some(info.owner.clone()),
            table: info.table.clone(),
            column: name.clone(),
            is_key: *pk && key_complete,
            is_read_only: *virtual_,
            ..Default::default()
        })
    };

    let mut expected: Vec<(Option<String>, Option<ColumnOrigin>)> = Vec::new();
    for item in &select.items {
        match item {
            Item::Star => {
                for (name, ..) in &info.columns {
                    expected.push((Some(name.clone()), origin(name)));
                }
            }
            Item::Column { column, output } => match origin(column) {
                Some(o) => expected.push((Some(output.clone()), Some(o))),
                // Not a column of the table (ROWNUM, SYSDATE, a sequence...): computed.
                None => expected.push((None, None)),
            },
            Item::Expression => expected.push((None, None)),
        }
    }
    if rowid_appended {
        expected.push((Some(ROWID.into()), origin(ROWID)));
    }
    if expected.len() != columns.len() {
        return None;
    }
    let mut out = Vec::with_capacity(columns.len());
    for ((name, origin), column) in expected.into_iter().zip(columns) {
        if let Some(name) = name
            && name != column.name
        {
            return None;
        }
        out.push(origin);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ValueKind;

    fn info(pk: bool) -> TableInfo {
        TableInfo {
            owner: "IT".into(),
            table: "T".into(),
            columns: vec![
                ("ID".into(), pk, false),
                ("NAME".into(), false, false),
                ("TOTAL".into(), false, true),
            ],
        }
    }

    fn cols(names: &[&str]) -> Vec<DriverColumn> {
        names
            .iter()
            .map(|n| DriverColumn::new(*n, "VARCHAR2", ValueKind::Text))
            .collect()
    }

    #[test]
    fn reads_a_plain_select() {
        let s = read("SELECT id, name AS n, x.total FROM it.t x WHERE id > 1 ORDER BY 1;").unwrap();
        assert_eq!(s.owner.as_deref(), Some("IT"));
        assert_eq!(s.table, "T");
        assert_eq!(s.qualifier, "x");
        assert_eq!(
            s.items,
            vec![
                Item::Column {
                    column: "ID".into(),
                    output: "ID".into()
                },
                Item::Column {
                    column: "NAME".into(),
                    output: "N".into()
                },
                Item::Column {
                    column: "TOTAL".into(),
                    output: "TOTAL".into()
                },
            ]
        );
    }

    #[test]
    fn refuses_what_is_not_one_table() {
        for sql in [
            "SELECT * FROM a, b",
            "SELECT * FROM a JOIN b ON a.id = b.id",
            "SELECT DISTINCT id FROM a",
            "SELECT id FROM a GROUP BY id",
            "SELECT id FROM a UNION SELECT id FROM b",
            "SELECT * FROM (SELECT * FROM a)",
            "SELECT * FROM a@remote",
            "WITH x AS (SELECT 1 FROM dual) SELECT * FROM x",
            "SELECT *, id FROM a",
        ] {
            assert!(read(sql).is_none(), "{sql}");
        }
        assert!(
            read("SELECT * FROM a WHERE id IN (SELECT id FROM b UNION SELECT 1 FROM dual)")
                .is_some()
        );
    }

    #[test]
    fn a_complete_key_is_used() {
        let s = read("SELECT * FROM t").unwrap();
        assert!(!needs_rowid(&s, &info(true)));
        let o = origins(&s, &info(true), &cols(&["ID", "NAME", "TOTAL"]), false).unwrap();
        assert!(o[0].as_ref().unwrap().is_key);
        assert!(o[2].as_ref().unwrap().is_read_only);
    }

    #[test]
    fn without_a_key_rowid_is_appended() {
        let s = read("select * from t where id = 1").unwrap();
        assert!(needs_rowid(&s, &info(false)));
        assert_eq!(
            with_rowid("select * from t where id = 1", &s).text,
            "select t.*, t.ROWID from t where id = 1"
        );
        let o = origins(
            &s,
            &info(false),
            &cols(&["ID", "NAME", "TOTAL", "ROWID"]),
            true,
        )
        .unwrap();
        assert!(!o[0].as_ref().unwrap().is_key);
        assert!(o[3].as_ref().unwrap().is_key);

        let s = read("SELECT name FROM t").unwrap();
        assert!(!needs_rowid(&s, &info(true)));
        assert_eq!(
            with_rowid("SELECT name FROM t", &s).text,
            "SELECT name, t.ROWID FROM t"
        );
        let commented = "SELECT id, name -- columns\nFROM t";
        let c = read(commented).unwrap();
        assert_eq!(
            with_rowid(commented, &c).text,
            "SELECT id, name, t.ROWID -- columns\nFROM t"
        );
        // A key left out is no key: nothing is marked, so the result is not editable.
        let o = origins(&s, &info(true), &cols(&["NAME"]), false).unwrap();
        assert!(!o[0].as_ref().unwrap().is_key);
    }

    #[test]
    fn a_server_position_in_the_rewrite_maps_back_to_the_users_text() {
        let sql = "SELECT * FROM t WHERE bad_col = 1";
        let s = read(sql).unwrap();
        let q = with_rowid(sql, &s);
        assert_eq!(q.text, "SELECT t.*, t.ROWID FROM t WHERE bad_col = 1");
        let bad = |text: &str| text.find("bad_col").unwrap();
        assert_eq!(q.original_offset(bad(&q.text)), bad(sql));
        // Before every edit: unchanged.
        assert_eq!(q.original_offset(3), 3);
        // Inside the inserted ROWID: the end of the select list.
        let inside = q.text.find("ROWID").unwrap();
        assert_eq!(q.original_offset(inside), s.list_end);
        // Inside the expanded star: the star.
        assert_eq!(q.original_offset(7), 7);

        let sql = "SELECT name FROM t WHERE x = 1";
        let s = read(sql).unwrap();
        let q = with_rowid(sql, &s);
        assert_eq!(
            q.original_offset(q.text.find("x =").unwrap()),
            sql.find("x =").unwrap()
        );
    }

    #[test]
    fn a_selected_rowid_is_the_key() {
        let s = read("SELECT rowid, name FROM t").unwrap();
        assert!(!needs_rowid(&s, &info(false)));
        let o = origins(&s, &info(false), &cols(&["ROWID", "NAME"]), false).unwrap();
        assert!(o[0].as_ref().unwrap().is_key);
    }

    #[test]
    fn expressions_and_mismatches() {
        let s = read("SELECT id, name || 'x', sysdate FROM t").unwrap();
        let o = origins(
            &s,
            &info(true),
            &cols(&["ID", "NAME||'X'", "SYSDATE"]),
            false,
        )
        .unwrap();
        assert!(o[1].is_none() && o[2].is_none());
        assert!(origins(&s, &info(true), &cols(&["ID", "X"]), false).is_none());
        assert!(origins(&s, &info(true), &cols(&["OTHER", "X", "Y"]), false).is_none());
    }
}
