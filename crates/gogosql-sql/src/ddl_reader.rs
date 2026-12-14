//! Reads CREATE TABLE / CREATE INDEX statements from a DDL script into table definitions, so a
//! schema kept as a file can be compared with a live database. Only the structure the compare
//! model has is read (columns, primary key, foreign keys, unique constraints and indexes);
//! anything else in the script is ignored and counted.

use crate::lex::unquote_identifier as unquote;
use crate::tokenizer::{TokenKind, tokenize};
use gogosql_abstractions::{
    ColumnDefinition, ColumnIdentity, ForeignKeyAction, ForeignKeyDefinition, IndexColumn,
    IndexDefinition, SplitterOptions, TableConstraintDefinition, TableDefinition,
};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadDdl {
    pub tables: Vec<TableDefinition>,
    /// Statements that are not CREATE TABLE / CREATE INDEX (views, inserts, grants...).
    pub skipped_statements: usize,
}

#[derive(Debug, Clone)]
struct Tok {
    text: String,
    kind: TokenKind,
    /// A string literal's value, decoded with the dialect's escapes.
    literal: Option<String>,
    /// Whether whitespace or a comment stood before it in the source.
    gap_before: bool,
}

/// The significant tokens of `text`, each knowing whether a gap preceded it; literals decoded
/// when `options` are given. The one reader every entry point of this module goes through.
fn toks(text: &str, options: Option<&SplitterOptions>) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut gap = false;
    for t in tokenize(text, options) {
        if !t.is_significant() {
            gap = true;
            continue;
        }
        out.push(Tok {
            literal: (t.kind == TokenKind::Literal)
                .then(|| options.and_then(|o| crate::lex::decode_literal(t.text, o)))
                .flatten(),
            text: t.text.to_string(),
            kind: t.kind,
            gap_before: gap,
        });
        gap = false;
    }
    out
}

impl Tok {
    fn is(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(word)
    }
    fn punct(&self, p: &str) -> bool {
        self.kind == TokenKind::Punctuation && self.text == p
    }
}

fn text_of(tokens: &[Tok]) -> String {
    let mut out = String::new();
    for (i, t) in tokens.iter().enumerate() {
        // Spaced only where the source had a gap, so `-1` and `'s'::regclass` stay as written;
        // never around brackets and commas, so `VARCHAR (10)` reads as `VARCHAR(10)`.
        if i > 0
            && t.gap_before
            && !(t.punct(",") || t.punct(")") || t.punct("(") || tokens[i - 1].punct("("))
        {
            out.push(' ');
        }
        out.push_str(&t.text);
    }
    out
}

/// Splits on depth-0 separators.
fn split_top(tokens: &[Tok], sep: impl Fn(&Tok) -> bool) -> Vec<Vec<Tok>> {
    let mut parts = vec![Vec::new()];
    let mut depth = 0i32;
    for t in tokens {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        }
        if depth == 0 && sep(t) {
            parts.push(Vec::new());
        } else {
            parts.last_mut().expect("never empty").push(t.clone());
        }
    }
    parts.retain(|p| !p.is_empty());
    parts
}

/// A possibly qualified name; returns (schema, name, tokens used).
fn read_name(tokens: &[Tok]) -> Option<(Option<String>, String, usize)> {
    let mut parts = Vec::new();
    let mut i = 0;
    loop {
        let t = tokens.get(i)?;
        match t.kind {
            TokenKind::Word => {
                let mut pieces: Vec<&str> = t.text.split('.').collect();
                if t.text.ends_with('.') {
                    pieces.pop();
                    parts.extend(pieces.into_iter().map(str::to_string));
                    i += 1;
                    continue;
                }
                parts.extend(pieces.into_iter().map(str::to_string));
            }
            TokenKind::QuotedIdentifier => parts.push(unquote(&t.text).into_owned()),
            _ => return None,
        }
        i += 1;
        if tokens.get(i).is_some_and(|n| n.punct(".")) {
            i += 1;
            continue;
        }
        break;
    }
    let name = parts.pop()?;
    let schema = parts.pop();
    Some((schema, name, i))
}

/// The names inside `( a, b DESC, ... )` starting at `tokens[0] == "("`; and tokens used.
fn name_list(tokens: &[Tok]) -> Option<(Vec<IndexColumn>, usize)> {
    if !tokens.first()?.punct("(") {
        return None;
    }
    let close = matching(tokens, 0)?;
    let mut columns = Vec::new();
    for item in split_top(&tokens[1..close], |t| t.punct(",")) {
        let (_, name, used) = read_name(&item)?;
        let descending = item.get(used).is_some_and(|t| t.is("DESC"));
        columns.push(IndexColumn {
            name,
            is_descending: descending,
            ..Default::default()
        });
    }
    Some((columns, close + 1))
}

fn matching(tokens: &[Tok], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (i, t) in tokens.iter().enumerate().skip(open) {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

fn action(tokens: &[Tok], at: usize) -> (ForeignKeyAction, usize) {
    let word = |i: usize| {
        tokens
            .get(i)
            .map(|t| t.text.to_ascii_uppercase())
            .unwrap_or_default()
    };
    match (word(at).as_str(), word(at + 1).as_str()) {
        ("CASCADE", _) => (ForeignKeyAction::Cascade, 1),
        ("RESTRICT", _) => (ForeignKeyAction::Restrict, 1),
        ("SET", "NULL") => (ForeignKeyAction::SetNull, 2),
        ("SET", "DEFAULT") => (ForeignKeyAction::SetDefault, 2),
        ("NO", "ACTION") => (ForeignKeyAction::NoAction, 2),
        _ => (ForeignKeyAction::NoAction, 0),
    }
}

/// Where a `REFERENCES t [(cols)] [MATCH x] [ON DELETE x] [ON UPDATE y] [[NOT] DEFERRABLE]
/// [INITIALLY x]` clause starting at REFERENCES ends: the one rule of how far a reference goes,
/// so the column clauses written after it (`NOT NULL`, `DEFAULT`) are read as the column's.
fn reference_clause_end(tokens: &[Tok]) -> Option<usize> {
    let (_, _, used) = read_name(tokens.get(1..)?)?;
    let mut i = 1 + used;
    if let Some((_, used)) = name_list(&tokens[i..]) {
        i += used;
    }
    while let Some(t) = tokens.get(i) {
        let next = tokens.get(i + 1);
        if t.is("ON") && next.is_some_and(|n| n.is("DELETE") || n.is("UPDATE")) {
            i += 2 + action(tokens, i + 2).1;
        } else if ((t.is("MATCH") || t.is("INITIALLY")) && next.is_some())
            || (t.is("NOT") && next.is_some_and(|n| n.is("DEFERRABLE")))
        {
            i += 2;
        } else if t.is("DEFERRABLE") {
            i += 1;
        } else {
            break;
        }
    }
    Some(i)
}

/// `REFERENCES t (cols) [ON DELETE x] [ON UPDATE y]` starting at REFERENCES, and the tokens it
/// used.
fn references(
    tokens: &[Tok],
    columns: Vec<String>,
    name: String,
) -> Option<(ForeignKeyDefinition, usize)> {
    let end = reference_clause_end(tokens)?;
    let tokens = &tokens[..end];
    let (schema, table, used) = read_name(&tokens[1..])?;
    let mut i = 1 + used;
    let referenced_columns = match name_list(&tokens[i..]) {
        Some((cols, used)) => {
            i += used;
            cols.into_iter().map(|c| c.name).collect()
        }
        None => Vec::new(),
    };
    let mut fk = ForeignKeyDefinition {
        name,
        original_name: None,
        columns,
        referenced_schema: schema,
        referenced_table: table,
        referenced_columns,
        on_delete: ForeignKeyAction::NoAction,
        on_update: ForeignKeyAction::NoAction,
        ..Default::default()
    };
    // MATCH and deferral, read by the one rule statement-only engines use.
    let mut stored = Vec::new();
    push_stored_key(&mut stored, tokens, Vec::new());
    if let Some(key) = stored.pop() {
        fk.deferral = key.deferral;
        fk.match_kind = key.match_kind;
    }
    while i + 1 < tokens.len() {
        if tokens[i].is("ON") && tokens[i + 1].is("DELETE") {
            let (a, used) = action(tokens, i + 2);
            fk.on_delete = a;
            i += 2 + used;
        } else if tokens[i].is("ON") && tokens[i + 1].is("UPDATE") {
            let (a, used) = action(tokens, i + 2);
            fk.on_update = a;
            i += 2 + used;
        } else {
            i += 1;
        }
    }
    Some((fk, end))
}

const COLUMN_STOPWORDS: &[&str] = &[
    "NOT",
    "NULL",
    "DEFAULT",
    "PRIMARY",
    "REFERENCES",
    "UNIQUE",
    "CHECK",
    "CONSTRAINT",
    "COLLATE",
    "IDENTITY",
    "AUTO_INCREMENT",
    "AUTOINCREMENT",
    "GENERATED",
    "COMMENT",
    "AS",
    "ON",
    "CHARSET",
];

/// Whether the token at `i` starts a column clause: a stopword, or `CHARACTER SET` (a bare
/// `CHARACTER` is a type: `character varying(100)`, `CHARACTER(3)`).
fn is_column_clause(item: &[Tok], i: usize) -> bool {
    let t = &item[i];
    COLUMN_STOPWORDS.iter().any(|w| t.is(w))
        || (t.is("CHARACTER") && item.get(i + 1).is_some_and(|n| n.is("SET")))
}

fn read_column(item: &[Tok], table: &mut TableDefinition, constraint_counter: &mut usize) {
    let Some(first) = item.first() else { return };
    let name = unquote(&first.text).into_owned();
    // The type runs to the first column keyword at depth 0.
    let mut i = 1;
    let mut depth = 0;
    while i < item.len() {
        let t = &item[i];
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        } else if depth == 0 && is_column_clause(item, i) {
            break;
        }
        i += 1;
    }
    let type_name = text_of(&item[1..i]);
    let mut column = ColumnDefinition::new(name.clone(), type_name);
    // `CONSTRAINT name` before a column's REFERENCES or UNIQUE names that key.
    let mut constraint_name: Option<String> = None;
    while i < item.len() {
        let t = &item[i];
        if t.is("CONSTRAINT") {
            constraint_name = item.get(i + 1).map(|n| unquote(&n.text).into_owned());
            i += 2;
            continue;
        }
        let named = constraint_name.take();
        if t.is("NOT") && item.get(i + 1).is_some_and(|n| n.is("NULL")) {
            column.is_nullable = false;
            i += 2;
        } else if t.is("NULL") {
            column.is_nullable = true;
            i += 1;
        } else if t.is("PRIMARY") {
            column.is_primary_key = true;
            column.is_nullable = false;
            column.key_ordinal = Some(1);
            i += 2;
        } else if t.is("DEFAULT") {
            let start = i + 1;
            let mut end = start;
            let mut depth = 0;
            while end < item.len() {
                let t = &item[end];
                if t.punct("(") {
                    depth += 1;
                } else if t.punct(")") {
                    depth -= 1;
                } else if depth == 0 && end > start && is_column_clause(item, end) {
                    break;
                }
                end += 1;
            }
            column.default_expression = Some(text_of(&item[start..end]));
            i = end;
        } else if t.is("IDENTITY") || t.is("AUTO_INCREMENT") || t.is("AUTOINCREMENT") {
            column.identity = Some(ColumnIdentity {
                always: false,
                seed: None,
                increment: None,
            });
            i += 1;
            if item.get(i).is_some_and(|t| t.punct("("))
                && let Some(close) = matching(item, i)
            {
                i = close + 1;
            }
        } else if t.is("GENERATED") {
            let always = item.get(i + 1).is_some_and(|t| t.is("ALWAYS"));
            if let Some(p) = item[i..].iter().position(|t| t.is("IDENTITY")) {
                column.identity = Some(ColumnIdentity {
                    always,
                    seed: None,
                    increment: None,
                });
                i += p + 1;
                if item.get(i).is_some_and(|t| t.punct("("))
                    && let Some(close) = matching(item, i)
                {
                    i = close + 1;
                }
            } else if let Some(p) = item[i..].iter().position(|t| t.punct("(")) {
                let open = i + p;
                if let Some(close) = matching(item, open) {
                    column.computed_expression = Some(text_of(&item[open + 1..close]));
                    column.is_computed_stored = item.get(close + 1).is_some_and(|t| t.is("STORED"));
                    i = close + 1;
                } else {
                    i = item.len();
                }
            } else {
                i += 1;
            }
        } else if t.is("REFERENCES") {
            *constraint_counter += 1;
            match references(
                &item[i..],
                vec![name.clone()],
                named.unwrap_or_else(|| format!("fk_{}_{}", table.name, constraint_counter)),
            ) {
                // The clauses after the reference (NOT NULL, DEFAULT…) are still the column's.
                Some((fk, used)) => {
                    table.foreign_keys.push(fk);
                    i += used;
                }
                None => i = item.len(),
            }
        } else if t.is("UNIQUE") {
            table.indexes.push(IndexDefinition {
                included_columns: Vec::new(),
                owner: Default::default(),
                name: named.unwrap_or_else(|| format!("uq_{}_{}", table.name, name)),
                original_name: None,
                is_unique: true,
                columns: vec![IndexColumn {
                    name: name.clone(),
                    is_descending: false,
                    ..Default::default()
                }],
                ..Default::default()
            });
            i += 1;
        } else if t.is("COMMENT") {
            if let Some(c) = item.get(i + 1).filter(|c| c.kind == TokenKind::Literal) {
                column.comment = c.literal.clone();
            }
            i += 2;
        } else if t.is("CHECK") {
            i += 1;
            if item.get(i).is_some_and(|t| t.punct("("))
                && let Some(close) = matching(item, i)
            {
                i = close + 1;
            }
        } else {
            i += 1;
        }
    }
    table.columns.push(column);
}

fn read_create_table(tokens: &[Tok]) -> Option<TableDefinition> {
    // CREATE [OR REPLACE] [GLOBAL|LOCAL] [TEMP|TEMPORARY] [UNLOGGED] TABLE [IF NOT EXISTS] name (
    let table_at = tokens.iter().position(|t| t.is("TABLE"))?;
    let mut i = table_at + 1;
    if tokens.get(i).is_some_and(|t| t.is("IF")) {
        i += 3;
    }
    let (schema, name, used) = read_name(tokens.get(i..)?)?;
    i += used;
    if !tokens.get(i)?.punct("(") {
        return None; // CREATE TABLE ... AS SELECT
    }
    let close = matching(tokens, i)?;
    let mut table = TableDefinition {
        name,
        schema_name: schema,
        ..Default::default()
    };
    let mut counter = 0usize;
    for item in split_top(&tokens[i + 1..close], |t| t.punct(",")) {
        let mut body: &[Tok] = &item;
        let mut constraint_name = None;
        if body.first().is_some_and(|t| t.is("CONSTRAINT")) {
            constraint_name = body.get(1).map(|t| unquote(&t.text).into_owned());
            body = &body[2.min(body.len())..];
        }
        let Some(first) = body.first() else { continue };
        if first.is("PRIMARY") && body.get(1).is_some_and(|t| t.is("KEY")) {
            let at = body.iter().position(|t| t.punct("("));
            if let Some((cols, _)) = at.and_then(|at| name_list(&body[at..])) {
                for (ordinal, c) in cols.iter().enumerate() {
                    if let Some(col) = table
                        .columns
                        .iter_mut()
                        .find(|x| x.name.eq_ignore_ascii_case(&c.name))
                    {
                        col.is_primary_key = true;
                        col.is_nullable = false;
                        col.key_ordinal = Some(ordinal as u32 + 1);
                    }
                }
            }
        } else if first.is("FOREIGN") && body.get(1).is_some_and(|t| t.is("KEY")) {
            let Some((cols, used)) = name_list(&body[2..]) else {
                continue;
            };
            let refs = 2 + used;
            if body.get(refs).is_some_and(|t| t.is("REFERENCES")) {
                counter += 1;
                let name = constraint_name
                    .clone()
                    .unwrap_or_else(|| format!("fk_{}_{}", table.name, counter));
                if let Some(fk) = references(
                    &body[refs..],
                    cols.into_iter().map(|c| c.name).collect(),
                    name,
                ) {
                    table.foreign_keys.push(fk.0);
                }
            }
        } else if first.is("UNIQUE") || (first.is("KEY") || first.is("INDEX")) {
            let unique = first.is("UNIQUE");
            let at = body.iter().position(|t| t.punct("("));
            if let Some((cols, _)) = at.and_then(|at| name_list(&body[at..])) {
                // MySQL: UNIQUE KEY name (cols) / KEY name (cols).
                // The name stands right after the keyword: `UNIQUE [KEY|INDEX] name (`,
                // `KEY|INDEX name (`; any other token before the bracket (`NULLS NOT DISTINCT`)
                // is no name.
                let keyword_end =
                    if unique && body.get(1).is_some_and(|t| t.is("KEY") || t.is("INDEX")) {
                        2
                    } else {
                        1
                    };
                let inline_name = at
                    .filter(|at| *at == keyword_end + 1)
                    .map(|at| unquote(&body[at - 1].text).into_owned());
                let name = constraint_name.clone().or(inline_name).unwrap_or_else(|| {
                    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
                    format!(
                        "{}_{}_{}",
                        if unique { "uq" } else { "ix" },
                        table.name,
                        names.join("_")
                    )
                });
                table.indexes.push(IndexDefinition {
                    included_columns: Vec::new(),
                    owner: Default::default(),
                    name,
                    original_name: None,
                    is_unique: unique,
                    columns: cols,
                    ..Default::default()
                });
            }
        } else if first.is("CHECK")
            || first.is("EXCLUDE")
            || first.is("FULLTEXT")
            || first.is("SPATIAL")
        {
            // Not part of the compare model.
        } else {
            read_column(body, &mut table, &mut counter);
        }
    }
    Some(table)
}

/// `CREATE [UNIQUE] INDEX name ON table (cols)`: added to the table already read.
fn read_create_index(tokens: &[Tok], tables: &mut [TableDefinition]) -> bool {
    let unique = tokens.get(1).is_some_and(|t| t.is("UNIQUE"));
    let Some(index_at) = tokens.iter().position(|t| t.is("INDEX")) else {
        return false;
    };
    let Some(on) = tokens.iter().position(|t| t.is("ON")) else {
        return false;
    };
    let mut name_at = index_at + 1;
    if tokens.get(name_at).is_some_and(|t| t.is("CONCURRENTLY")) {
        name_at += 1;
    }
    if tokens.get(name_at).is_some_and(|t| t.is("IF")) {
        name_at += 3;
    }
    let name = read_name(tokens.get(name_at..on).unwrap_or(&[]))
        .map(|(_, n, _)| n)
        .unwrap_or_default();
    let Some((schema, table, used)) = tokens.get(on + 1..).and_then(read_name) else {
        return false;
    };
    let mut at = on + 1 + used;
    if tokens.get(at).is_some_and(|t| t.is("USING")) {
        at += 2;
    }
    let Some((cols, _)) = tokens.get(at..).and_then(name_list) else {
        return false;
    };
    let Some(target) = tables.iter_mut().find(|t| {
        t.name.eq_ignore_ascii_case(&table)
            && (schema.is_none()
                || t.schema_name.as_deref().map(str::to_lowercase)
                    == schema.as_deref().map(str::to_lowercase))
    }) else {
        return false;
    };
    target.indexes.push(IndexDefinition {
        included_columns: Vec::new(),
        owner: Default::default(),
        name,
        original_name: None,
        is_unique: unique,
        columns: cols,
        ..Default::default()
    });
    true
}

/// Reads every CREATE TABLE and CREATE INDEX of `script`, written for the engine whose lexical
/// rules are `options` (a MySQL dump's `'it\'s'` and `#` comments, SQL Server's `GO`).
pub fn read(script: &str, options: &SplitterOptions) -> ReadDdl {
    let statements: Vec<Vec<Tok>> = crate::splitter::split(script, options)
        .iter()
        .map(|statement| toks(&statement.text, Some(options)))
        .collect();
    let mut out = ReadDdl::default();
    for statement in statements.into_iter().filter(|s| !s.is_empty()) {
        let is_create = statement[0].is("CREATE");
        let has_table = statement
            .iter()
            .take(8)
            .position(|t| t.is("TABLE"))
            .is_some();
        let has_index = statement.iter().take(4).any(|t| t.is("INDEX"));
        if is_create && has_table && !has_index {
            match read_create_table(&statement) {
                Some(table) => out.tables.push(table),
                None => out.skipped_statements += 1,
            }
        } else if is_create && has_index {
            if !read_create_index(&statement, &mut out.tables) {
                out.skipped_statements += 1;
            }
        } else {
            out.skipped_statements += 1;
        }
    }
    out
}

/// The CHECK and UNIQUE constraints a CREATE TABLE declares, at table level or on a column
/// (for engines that keep only the statement, like SQLite). A constraint without a name gets
/// `{table}_ck{n}` / `{table}_uq{n}`, so the designer can tell them apart.
pub fn read_table_constraints(create_sql: &str) -> Vec<TableConstraintDefinition> {
    let tokens = toks(create_sql, None);
    let Some(table_at) = tokens.iter().position(|t| t.is("TABLE")) else {
        return Vec::new();
    };
    let mut i = table_at + 1;
    if tokens.get(i).is_some_and(|t| t.is("IF")) {
        i += 3;
    }
    let Some((_, table, used)) = tokens.get(i..).and_then(read_name) else {
        return Vec::new();
    };
    i += used;
    if !tokens.get(i).is_some_and(|t| t.punct("(")) {
        return Vec::new();
    }
    let Some(close) = matching(&tokens, i) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let (mut checks, mut uniques) = (0usize, 0usize);
    for item in split_top(&tokens[i + 1..close], |t| t.punct(",")) {
        let first = &item[0];
        let table_level = first.is("CONSTRAINT")
            || first.is("CHECK")
            || first.is("UNIQUE")
            || first.is("PRIMARY")
            || first.is("FOREIGN");
        // A column's name is its first token: its constraints are on the same column.
        let column = (!table_level).then(|| unquote(&first.text).into_owned());
        let mut name: Option<String> = None;
        let mut j = usize::from(!table_level);
        while j < item.len() {
            let t = &item[j];
            if t.is("CONSTRAINT") {
                name = item.get(j + 1).map(|n| unquote(&n.text).into_owned());
                j += 2;
                continue;
            }
            if t.is("CHECK") && item.get(j + 1).is_some_and(|t| t.punct("(")) {
                let Some(end) = matching(&item, j + 1) else {
                    break;
                };
                checks += 1;
                let n = name.take().unwrap_or_else(|| format!("{table}_ck{checks}"));
                out.push(TableConstraintDefinition::check(
                    n,
                    text_of(&item[j + 2..end]),
                ));
                j = end + 1;
                continue;
            }
            if t.is("UNIQUE") {
                uniques += 1;
                let n = name
                    .take()
                    .unwrap_or_else(|| format!("{table}_uq{uniques}"));
                match &column {
                    Some(c) => {
                        out.push(TableConstraintDefinition::unique(n, vec![c.clone()]));
                        j += 1;
                    }
                    None => {
                        let at = item[j..].iter().position(|t| t.punct("(")).map(|p| p + j);
                        if let Some((cols, used)) = at.and_then(|at| name_list(&item[at..])) {
                            out.push(TableConstraintDefinition::unique(
                                n,
                                cols.into_iter().map(|c| c.name).collect(),
                            ));
                            j = at.unwrap_or(j) + used;
                        } else {
                            j += 1;
                        }
                    }
                }
                continue;
            }
            // Any other constraint keyword ends what a CONSTRAINT name applied to: the name
            // never carries over to a later CHECK or UNIQUE.
            if [
                "PRIMARY",
                "REFERENCES",
                "FOREIGN",
                "NOT",
                "NULL",
                "DEFAULT",
                "COLLATE",
                "GENERATED",
                "AS",
            ]
            .iter()
            .any(|w| t.is(w))
            {
                name = None;
            }
            if t.punct("(")
                && let Some(end) = matching(&item, j)
            {
                j = end + 1;
                continue;
            }
            j += 1;
        }
    }
    out
}

/// A column clause the catalogue of a statement-only engine (SQLite) does not report.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredColumn {
    pub name: String,
    /// `COLLATE name`, the name as written.
    pub collation: Option<String>,
    /// The generation expression and whether the value is stored (`STORED`) rather than
    /// computed on read (`VIRTUAL`, the default).
    pub generated: Option<(String, bool)>,
}

/// The deferral and MATCH a CREATE TABLE gives the key with these columns and referenced table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredForeignKey {
    pub columns: Vec<String>,
    /// The schema written before the referenced table; `None` when the statement names none.
    pub referenced_schema: Option<String>,
    pub referenced_table: String,
    pub deferral: gogosql_abstractions::ForeignKeyDeferral,
    pub match_kind: gogosql_abstractions::ForeignKeyMatch,
}

/// What a CREATE TABLE says beyond what the catalogue of a statement-only engine reports: each
/// column's collation and generation, the table's storage and the foreign keys' deferral.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredTable {
    pub columns: Vec<StoredColumn>,
    pub storage: gogosql_abstractions::TableStorage,
    pub foreign_keys: Vec<StoredForeignKey>,
}

impl StoredTable {
    /// The clauses of the column with this name, if the statement declares it.
    pub fn column(&self, name: &str) -> Option<&StoredColumn> {
        self.columns
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// What the statement says of the key with these columns and referenced table. The schema
    /// is compared when both sides name one, so keys pointing at same-named tables in different
    /// attached databases are told apart.
    pub fn foreign_key(&self, key: &ForeignKeyDefinition) -> Option<&StoredForeignKey> {
        self.foreign_keys.iter().find(|k| {
            k.referenced_table
                .eq_ignore_ascii_case(&key.referenced_table)
                && match (&k.referenced_schema, &key.referenced_schema) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => true,
                }
                && k.columns.len() == key.columns.len()
                && k.columns
                    .iter()
                    .zip(&key.columns)
                    .all(|(a, b)| a.eq_ignore_ascii_case(b))
        })
    }
}

/// Reads [`StoredTable`] from a CREATE TABLE written with the lexical rules `options`; an
/// empty one when the text is not a CREATE TABLE with a column list.
pub fn read_stored_table(create_sql: &str, options: Option<&SplitterOptions>) -> StoredTable {
    let tokens = toks(create_sql, options);
    let mut out = StoredTable::default();
    let Some(table_at) = tokens.iter().position(|t| t.is("TABLE")) else {
        return out;
    };
    let mut i = table_at + 1;
    if tokens.get(i).is_some_and(|t| t.is("IF")) {
        i += 3;
    }
    let Some((_, _, used)) = tokens.get(i..).and_then(read_name) else {
        return out;
    };
    i += used;
    if !tokens.get(i).is_some_and(|t| t.punct("(")) {
        return out;
    }
    let Some(close) = matching(&tokens, i) else {
        return out;
    };
    // Only the comma-separated option list right after `)`: anything else ends it.
    let mut at = close + 1;
    loop {
        match tokens.get(at) {
            Some(t) if t.is("STRICT") => {
                out.storage.strict = true;
                at += 1;
            }
            Some(t) if t.is("WITHOUT") && tokens.get(at + 1).is_some_and(|n| n.is("ROWID")) => {
                out.storage.without_rowid = true;
                at += 2;
            }
            _ => break,
        }
        if !tokens.get(at).is_some_and(|t| t.punct(",")) {
            break;
        }
        at += 1;
    }
    for item in split_top(&tokens[i + 1..close], |t| t.punct(",")) {
        let mut body: &[Tok] = &item;
        if body.first().is_some_and(|t| t.is("CONSTRAINT")) {
            body = &body[2.min(body.len())..];
        }
        let Some(first) = body.first() else { continue };
        if first.is("FOREIGN") && body.get(1).is_some_and(|t| t.is("KEY")) {
            if let Some((columns, used)) = body.get(2..).and_then(name_list) {
                let columns = columns.into_iter().map(|c| c.name).collect();
                push_stored_key(&mut out.foreign_keys, &body[2 + used..], columns);
            }
            continue;
        }
        if ["PRIMARY", "UNIQUE", "CHECK"].iter().any(|w| first.is(w)) {
            continue;
        }
        let name = unquote(&first.text).into_owned();
        let mut column = StoredColumn {
            name: name.clone(),
            ..Default::default()
        };
        let mut j = 1;
        while j < body.len() {
            let t = &body[j];
            if t.is("COLLATE") {
                column.collation = body.get(j + 1).map(|n| n.text.clone());
                j += 2;
            } else if t.is("AS") && body.get(j + 1).is_some_and(|t| t.punct("(")) {
                // `GENERATED ALWAYS AS (expr)` or the short `AS (expr)`.
                let Some(end) = matching(body, j + 1) else {
                    break;
                };
                let stored = body.get(end + 1).is_some_and(|t| t.is("STORED"));
                column.generated = Some((text_of(&body[j + 2..end]), stored));
                j = end + 1;
            } else if t.is("REFERENCES") {
                push_stored_key(&mut out.foreign_keys, &body[j..], vec![name.clone()]);
                j += 1;
            } else if t.punct("(") {
                j = matching(body, j).map_or(body.len(), |end| end + 1);
            } else {
                j += 1;
            }
        }
        out.columns.push(column);
    }
    out
}

/// The `MATCH` and deferral of the key whose `REFERENCES` opens `tokens`.
fn push_stored_key(keys: &mut Vec<StoredForeignKey>, tokens: &[Tok], columns: Vec<String>) {
    use gogosql_abstractions::{ForeignKeyDeferral, ForeignKeyMatch};
    if !tokens.first().is_some_and(|t| t.is("REFERENCES")) {
        return;
    }
    let Some((referenced_schema, referenced_table, _)) = read_name(&tokens[1..]) else {
        return;
    };
    let mut key = StoredForeignKey {
        columns,
        referenced_schema,
        referenced_table,
        ..Default::default()
    };
    // Only the reference clause itself: a later `NOT` belongs to the column.
    let tokens = &tokens[..reference_clause_end(tokens).unwrap_or(tokens.len())];
    let mut j = 1;
    while j < tokens.len() {
        let t = &tokens[j];
        if t.is("MATCH") {
            if let Some(kind) = tokens.get(j + 1) {
                key.match_kind = ForeignKeyMatch::parse(&kind.text);
            }
            j += 2;
        } else if t.is("NOT") && tokens.get(j + 1).is_some_and(|n| n.is("DEFERRABLE")) {
            key.deferral = ForeignKeyDeferral::NotDeferrable;
            j += 2;
        } else if t.is("DEFERRABLE") {
            // Deferrable with no INITIALLY starts immediate.
            let deferred = tokens.get(j + 1).is_some_and(|w| w.is("INITIALLY"))
                && tokens.get(j + 2).is_some_and(|w| w.is("DEFERRED"));
            key.deferral = ForeignKeyDeferral::from_flags(true, deferred);
            j += 1;
        } else if t.punct("(") {
            j = matching(tokens, j).map_or(tokens.len(), |end| end + 1);
        } else {
            j += 1;
        }
    }
    keys.push(key);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit cycle 32: expressions keep their spelling, and a column's named key keeps its name.
    #[test]
    fn defaults_keep_their_spelling_and_column_keys_their_names() {
        let read = read(
            "CREATE TABLE t (a INT DEFAULT -1, b TEXT DEFAULT 'x'::text, \
             c INT CONSTRAINT fk_c REFERENCES u (id), d INT CONSTRAINT uq_d UNIQUE, e VARCHAR (10));",
            &SplitterOptions::postgresql(),
        );
        let t = &read.tables[0];
        assert_eq!(t.columns[0].default_expression.as_deref(), Some("-1"));
        assert_eq!(
            t.columns[1].default_expression.as_deref(),
            Some("'x'::text")
        );
        assert_eq!(t.foreign_keys[0].name, "fk_c");
        assert_eq!(t.indexes[0].name, "uq_d");
        assert_eq!(t.columns[4].type_name, "VARCHAR(10)");
    }

    #[test]
    fn character_types_keep_their_name() {
        let read = read(
            "CREATE TABLE t (a character varying(100) NOT NULL, b CHARACTER(3), \
             c VARCHAR(10) CHARACTER SET utf8mb4, UNIQUE NULLS NOT DISTINCT (a));",
            &SplitterOptions::default(),
        );
        let t = &read.tables[0];
        assert_eq!(t.columns[0].type_name, "character varying(100)");
        assert!(!t.columns[0].is_nullable);
        assert_eq!(t.columns[1].type_name, "CHARACTER(3)");
        assert_eq!(t.columns[2].type_name, "VARCHAR(10)");
        assert_eq!(t.indexes[0].name, "uq_t_a");
    }

    #[test]
    fn clauses_after_an_inline_reference_stay_the_columns() {
        let read = read(
            "CREATE TABLE c (id INT, p INT REFERENCES parent (id) ON DELETE CASCADE NOT NULL DEFAULT 7 UNIQUE);",
            &SplitterOptions::default(),
        );
        let table = &read.tables[0];
        let p = table.columns.iter().find(|c| c.name == "p").unwrap();
        assert!(!p.is_nullable);
        assert_eq!(p.default_expression.as_deref(), Some("7"));
        assert_eq!(table.foreign_keys.len(), 1);
        assert_eq!(table.foreign_keys[0].on_delete, ForeignKeyAction::Cascade);
        assert!(table.indexes.iter().any(|i| i.is_unique));
    }

    #[test]
    fn a_constraint_name_stays_with_its_own_constraint() {
        let constraints =
            read_table_constraints("CREATE TABLE t (a INT CONSTRAINT nn NOT NULL CHECK (a > 0))");
        assert_eq!(constraints.len(), 1);
        assert_ne!(constraints[0].name, "nn");
        let constraints =
            read_table_constraints("CREATE TABLE t (a INT CONSTRAINT ck CHECK (a > 0))");
        assert_eq!(constraints[0].name, "ck");
    }

    /// What SQLite keeps only in the statement: collations, generated columns, the table
    /// options and the foreign keys' deferral and MATCH.
    #[test]
    fn the_stored_clauses_of_a_create_table_are_read() {
        let stored = read_stored_table(
            "CREATE TABLE \"t\" (id INTEGER PRIMARY KEY, email TEXT COLLATE NOCASE UNIQUE, \
             b INT, g INT GENERATED ALWAYS AS (b * 2) STORED, v INT AS (b + 1), \
             p INT REFERENCES parent (id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED NOT NULL, \
             q INT, r INT, \
             CONSTRAINT fk FOREIGN KEY (q, r) REFERENCES other (a, b) MATCH FULL NOT DEFERRABLE) \
             WITHOUT ROWID, STRICT;",
            None,
        );
        assert!(stored.storage.without_rowid && stored.storage.strict);
        assert_eq!(
            stored.column("email").unwrap().collation.as_deref(),
            Some("NOCASE")
        );
        assert_eq!(
            stored.column("g").unwrap().generated,
            Some(("b * 2".to_string(), true))
        );
        assert_eq!(
            stored.column("v").unwrap().generated,
            Some(("b + 1".to_string(), false))
        );
        assert_eq!(stored.column("b").unwrap().generated, None);
        use gogosql_abstractions::{ForeignKeyDeferral, ForeignKeyMatch};
        let keys: Vec<(&str, ForeignKeyDeferral, ForeignKeyMatch)> = stored
            .foreign_keys
            .iter()
            .map(|k| (k.referenced_table.as_str(), k.deferral, k.match_kind))
            .collect();
        assert_eq!(
            keys,
            vec![
                (
                    "parent",
                    ForeignKeyDeferral::InitiallyDeferred,
                    ForeignKeyMatch::Simple
                ),
                (
                    "other",
                    ForeignKeyDeferral::NotDeferrable,
                    ForeignKeyMatch::Full
                ),
            ]
        );
        assert_eq!(stored.foreign_keys[1].columns, vec!["q", "r"]);
    }

    /// Text after the option list never sets an option, and the referenced schema is kept.
    #[test]
    fn the_option_list_stops_at_the_first_other_token_and_keys_keep_their_schema() {
        let stored = read_stored_table(
            "CREATE TABLE t (a INT REFERENCES aux.parent (id)) ; STRICT WITHOUT ROWID",
            None,
        );
        assert!(!stored.storage.strict && !stored.storage.without_rowid);
        let stored = read_stored_table("CREATE TABLE t (a INT) junk STRICT", None);
        assert!(!stored.storage.strict);
        let stored = read_stored_table(
            "CREATE TABLE t (a INT REFERENCES aux.parent (id) MATCH FULL) STRICT, WITHOUT ROWID",
            None,
        );
        assert!(stored.storage.strict && stored.storage.without_rowid);
        assert_eq!(
            stored.foreign_keys[0].referenced_schema.as_deref(),
            Some("aux")
        );
        let key = |schema: &str| ForeignKeyDefinition {
            columns: vec!["a".into()],
            referenced_schema: Some(schema.into()),
            referenced_table: "parent".into(),
            ..Default::default()
        };
        assert!(stored.foreign_key(&key("AUX")).is_some());
        assert!(stored.foreign_key(&key("main")).is_none());
    }

    /// Every prefix of a script, and random sequences of its words, read without panicking:
    /// the schema compare loads half-written files.
    #[test]
    fn truncated_and_random_statements_never_panic() {
        let script = "CREATE TABLE IF NOT EXISTS s.t (id int PRIMARY KEY, a varchar(10) DEFAULT 'x' \
            REFERENCES p(id) ON DELETE SET NULL, b int GENERATED ALWAYS AS (id * 2) STORED, \
            c int IDENTITY(1, 1), CONSTRAINT u UNIQUE (a), FOREIGN KEY (b) REFERENCES q (x), \
            KEY k (c), CHECK (id > 0));\n\
            CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS ix ON s.t USING btree (a DESC, b);\n\
            ALTER TABLE s.t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES p (id);";
        for (end, _) in script.char_indices() {
            let _ = read(&script[..end], &SplitterOptions::postgresql());
        }
        for short in [
            "CREATE TABLE IF;",
            "CREATE INDEX IF ON t(a);",
            "CREATE INDEX i ON t USING",
            "CREATE INDEX i ON",
        ] {
            let _ = read(short, &SplitterOptions::sqlserver());
        }
        let words: Vec<&str> = script.split_whitespace().collect();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..3000 {
            let mut sql = String::new();
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            for k in 0..(seed % 14) {
                sql.push_str(words[(seed.rotate_left(k as u32 * 7) as usize) % words.len()]);
                sql.push(' ');
            }
            let _ = read(&sql, &SplitterOptions::mysql(true));
        }
    }

    #[test]
    fn reads_with_the_dialect_rules_and_decodes_comments() {
        let ddl = read(
            "# a dump\nCREATE TABLE t (a int COMMENT 'it\\'s; here', b int);\nCREATE TABLE u (c int);",
            &SplitterOptions::mysql(true),
        );
        assert_eq!(ddl.tables.len(), 2);
        assert_eq!(
            ddl.tables[0].columns[0].comment.as_deref(),
            Some("it's; here")
        );
        let ddl = read(
            "CREATE TABLE t (a int COMMENT N'x''y')\nGO\nCREATE TABLE go (b int)",
            &SplitterOptions::sqlserver(),
        );
        assert_eq!(ddl.tables.len(), 2);
        assert_eq!(ddl.tables[0].columns[0].comment.as_deref(), Some("x'y"));
    }

    #[test]
    fn reads_tables_keys_and_indexes() {
        let ddl = read(
            "CREATE TABLE IF NOT EXISTS public.customer (\n  id integer NOT NULL,\n  name varchar(100) DEFAULT 'x',\n  CONSTRAINT pk PRIMARY KEY (id)\n);\n\
             CREATE TABLE \"order\" (id int PRIMARY KEY, customer_id int REFERENCES public.customer(id) ON DELETE CASCADE, total numeric(10, 2));\n\
             CREATE UNIQUE INDEX ix_name ON public.customer (name);",
            &SplitterOptions::postgresql(),
        );
        assert_eq!(ddl.tables.len(), 2);
        let c = &ddl.tables[0];
        assert_eq!(c.schema_name.as_deref(), Some("public"));
        assert!(c.columns[0].is_primary_key);
        assert_eq!(c.columns[1].type_name, "varchar(100)");
        assert_eq!(c.indexes.len(), 1);
        let o = &ddl.tables[1];
        assert_eq!(o.foreign_keys[0].on_delete, ForeignKeyAction::Cascade);
        assert_eq!(o.columns[2].type_name, "numeric(10, 2)");
    }

    #[test]
    fn reads_check_and_unique_constraints_from_create_table() {
        let found = read_table_constraints(
            "CREATE TABLE t (\n  id INTEGER PRIMARY KEY,\n  code TEXT UNIQUE CHECK (length(code) > 2),\n  \
             qty INT CONSTRAINT ck_qty CHECK (qty >= 0),\n  a INT, b INT,\n  \
             CONSTRAINT uq_ab UNIQUE (a, b),\n  CHECK (a <> b),\n  FOREIGN KEY (a) REFERENCES p (id)\n)",
        );
        let names: Vec<&str> = found.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["t_uq1", "t_ck1", "ck_qty", "uq_ab", "t_ck3"]);
        assert_eq!(found[0].columns, ["code"]);
        assert_eq!(found[1].expression, "length(code) > 2");
        assert_eq!(found[2].expression, "qty >= 0");
        assert_eq!(found[3].columns, ["a", "b"]);
        assert_eq!(found[4].expression, "a <> b");
    }
}
