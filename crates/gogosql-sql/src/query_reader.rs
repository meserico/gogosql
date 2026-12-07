//! Reads a simple SELECT back into a [`SelectQuery`], so existing SQL can be opened in the visual
//! query builder. It is the inverse of [`crate::query_writer`] for what the builder can express:
//! anything else is reported as a fragment that was not loaded, never guessed at.

use crate::Dialect;
use crate::lex::unquote_identifier as unquote;
use crate::query_writer::normalize_number;
use crate::tokenizer::{TokenKind, tokenize};
use gogosql_abstractions::{
    AggregateFunction, FilterOperator, JoinKind, QueryFilter, QueryHaving, QueryJoin,
    QueryJoinCondition, QueryProjection, QuerySort, QuerySource, QueryUnion, QueryValueKind,
    SelectQuery, SetOperator, SplitterOptions,
};

/// What could be read, and the pieces of the statement that could not.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadQuery {
    pub query: SelectQuery,
    /// The text of every part that is not in `query` (expressions, sub-queries, CTEs...).
    pub unsupported: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Tok {
    text: String,
    kind: TokenKind,
    /// A literal's value, decoded with the dialect's rules; `None` for anything else and for a
    /// literal the builder cannot hold as text (`X'FF'`, `q'[…]'`, an octal escape…).
    value: Option<String>,
}

impl Tok {
    fn is(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(word)
    }
    fn punct(&self, p: &str) -> bool {
        self.kind == TokenKind::Punctuation && self.text == p
    }
}

fn join_text(tokens: &[Tok]) -> String {
    let mut out = String::new();
    for (i, t) in tokens.iter().enumerate() {
        let glue = i > 0
            && !(t.punct(",")
                || t.punct(")")
                || t.punct(".")
                || tokens[i - 1].punct("(")
                || tokens[i - 1].punct("."));
        if glue {
            out.push(' ');
        }
        out.push_str(&t.text);
    }
    out
}

/// The value of a string literal under the dialect's rules: doubled quotes, backslash escapes
/// where the dialect (or PostgreSQL's `E'…'`) has them, MySQL's `"…"` strings. `None` for a
/// literal that is not plain text.
fn decode_literal(text: &str, options: &SplitterOptions) -> Option<String> {
    let start = text.find(['\'', '"'])?;
    let prefix = &text[..start];
    let escape_prefix = options.supports_escape_string_prefix && prefix.eq_ignore_ascii_case("E");
    if !(prefix.is_empty() || prefix.eq_ignore_ascii_case("N") || escape_prefix) {
        return None;
    }
    let quote = text[start..].chars().next()?;
    let body = &text[start..];
    if body.len() < 2 || !body.ends_with(quote) {
        return None;
    }
    let body = &body[1..body.len() - 1];
    let backslashes = options.supports_backslash_escapes || escape_prefix;
    let mut value = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c == quote {
            // A doubled quote stands for one.
            chars.next();
            value.push(quote);
        } else if c == '\\' && backslashes {
            match chars.next()? {
                'n' => value.push('\n'),
                'r' => value.push('\r'),
                't' => value.push('\t'),
                'b' => value.push('\u{8}'),
                // MySQL keeps the backslash before a LIKE wildcard: `\%` is `\%` in the value.
                e @ ('%' | '_') if options.supports_backslash_escapes => {
                    value.push('\\');
                    value.push(e);
                }
                // Numeric and Unicode escapes are not read back: the text says what it is.
                '0'..='9' | 'x' | 'u' | 'U' | 'Z' | 'f' => return None,
                other => value.push(other),
            }
        } else {
            value.push(c);
        }
    }
    Some(value)
}

/// Splits `tokens` at depth-0 occurrences of a predicate.
fn split_top(tokens: &[Tok], is_sep: impl Fn(&Tok) -> bool) -> Vec<Vec<Tok>> {
    let mut parts = vec![Vec::new()];
    let mut depth = 0i32;
    for t in tokens {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        }
        if depth == 0 && is_sep(t) {
            parts.push(Vec::new());
        } else {
            parts.last_mut().expect("never empty").push(t.clone());
        }
    }
    parts
}

/// A dotted name made of words and quoted identifiers: returns its parts and how many tokens it
/// used, or `None` when the tokens do not start with a name.
fn read_name(tokens: &[Tok]) -> Option<(Vec<String>, usize)> {
    let mut parts = Vec::new();
    let mut index = 0;
    loop {
        let t = tokens.get(index)?;
        match t.kind {
            TokenKind::Word => {
                for piece in t.text.split('.') {
                    parts.push(piece.to_string());
                }
            }
            TokenKind::QuotedIdentifier => parts.push(unquote(&t.text).into_owned()),
            TokenKind::Punctuation if t.text == "*" => parts.push("*".to_string()),
            _ => return None,
        }
        index += 1;
        // A word ending with '.' already glued the dot ("a." then "\"b\"").
        let glued = t.kind == TokenKind::Word && t.text.ends_with('.');
        if glued {
            parts.pop();
            continue;
        }
        if tokens.get(index).is_some_and(|n| n.punct(".")) {
            index += 1;
            continue;
        }
        // A word glued to a following quoted name: `a."b"` tokenizes as `a.` + `"b"`.
        return Some((parts, index));
    }
}

const CLAUSES: &[&str] = &[
    "FROM", "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "FETCH", "OFFSET",
];

struct Reader {
    unsupported: Vec<String>,
    /// The characters that are wildcards inside LIKE on this engine (`[` too on SQL Server).
    like_wildcards: &'static str,
}

/// Reads `sql` (a single SELECT, possibly with UNION / INTERSECT / EXCEPT) with `dialect`'s
/// lexical rules (its quotes, escapes and LIKE wildcards). Returns `None` when it is not a SELECT
/// at all.
pub fn read(sql: &str, dialect: &dyn Dialect) -> Option<ReadQuery> {
    let options = dialect.splitter_options();
    let tokens: Vec<Tok> = tokenize(sql, Some(options))
        .into_iter()
        .filter(|t| t.is_significant())
        .map(|t| Tok {
            text: t.text.to_string(),
            kind: t.kind,
            value: (t.kind == TokenKind::Literal)
                .then(|| decode_literal(t.text, options))
                .flatten(),
        })
        .filter(|t| !t.punct(";"))
        .collect();
    let mut reader = Reader {
        unsupported: Vec::new(),
        like_wildcards: dialect.like_wildcards(),
    };
    // The writer limits a compound query on a TOP engine by wrapping it whole: read the
    // compound with the outer limit and order.
    if let Some((limit, inner)) = unwrap_compound_top(&tokens) {
        let mut read = reader.read_tokens(&inner)?;
        read.query.row_limit = Some(limit);
        return Some(read);
    }
    reader.read_tokens(&tokens)
}

/// `SELECT TOP (n) * FROM (<compound>) [AS] q [ORDER BY …]`: the limit, and the compound with
/// the outer ORDER BY moved onto it.
fn unwrap_compound_top(tokens: &[Tok]) -> Option<(u32, Vec<Tok>)> {
    let [select, top, open, n, close, star, from, paren, rest @ ..] = tokens else {
        return None;
    };
    if !(select.is("SELECT")
        && top.is("TOP")
        && open.punct("(")
        && close.punct(")")
        && star.punct("*")
        && from.is("FROM")
        && paren.punct("("))
    {
        return None;
    }
    let limit = n.text.parse::<u32>().ok()?;
    let mut depth = 1i32;
    let end = rest.iter().position(|t| {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        }
        depth == 0
    })?;
    let inner = &rest[..end];
    let mut after = &rest[end + 1..];
    if after.first().is_some_and(|t| t.is("AS")) {
        after = &after[1..];
    }
    let [_alias, order @ ..] = after else {
        return None;
    };
    if !(order.is_empty() || order.first().is_some_and(|t| t.is("ORDER"))) {
        return None;
    }
    // Only a compound query is written this way.
    let mut depth = 0i32;
    let compound = inner.iter().any(|t| {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        }
        depth == 0 && (t.is("UNION") || t.is("INTERSECT") || t.is("EXCEPT"))
    });
    if !compound {
        return None;
    }
    let mut all = inner.to_vec();
    all.extend_from_slice(order);
    Some((limit, all))
}

impl Reader {
    fn read_tokens(&mut self, tokens: &[Tok]) -> Option<ReadQuery> {
        let first = tokens.first()?;
        if first.is("WITH") {
            self.unsupported.push("WITH ...".to_string());
            return Some(ReadQuery {
                query: SelectQuery::default(),
                unsupported: std::mem::take(&mut self.unsupported),
            });
        }
        if !first.is("SELECT") {
            return None;
        }

        // Split on set operators at depth 0.
        let mut parts: Vec<(Option<SetOperator>, Vec<Tok>)> = vec![(None, Vec::new())];
        let mut depth = 0i32;
        let mut i = 0;
        while i < tokens.len() {
            let t = &tokens[i];
            if t.punct("(") {
                depth += 1;
            } else if t.punct(")") {
                depth -= 1;
            }
            if depth == 0 && (t.is("UNION") || t.is("INTERSECT") || t.is("EXCEPT") || t.is("MINUS"))
            {
                let op = if t.is("UNION") {
                    if tokens.get(i + 1).is_some_and(|n| n.is("ALL")) {
                        i += 1;
                        SetOperator::UnionAll
                    } else {
                        SetOperator::Union
                    }
                } else if t.is("INTERSECT") {
                    SetOperator::Intersect
                } else {
                    SetOperator::Except
                };
                parts.push((Some(op), Vec::new()));
            } else {
                parts.last_mut().expect("never empty").1.push(t.clone());
            }
            i += 1;
        }

        let last = parts.len() - 1;
        let mut query = SelectQuery::default();
        for (index, (op, part)) in parts.into_iter().enumerate() {
            // Only the last SELECT of a compound statement carries the ORDER BY and the limit.
            let mut single = self.read_select(&part, index == last);
            match op {
                None => {
                    // A TOP in the first branch of a compound limits that branch only, which the
                    // builder cannot express (its limit covers the whole result).
                    if last > 0
                        && let Some(n) = single.row_limit.take()
                    {
                        self.unsupported.push(format!("TOP ({n})"));
                    }
                    query = single;
                }
                Some(operator) => {
                    if index == last {
                        query.sorts = std::mem::take(&mut single.sorts);
                        query.row_limit = single.row_limit.take();
                    }
                    query.unions.push(QueryUnion {
                        operator,
                        query: single,
                    });
                }
            }
        }
        Some(ReadQuery {
            query,
            unsupported: std::mem::take(&mut self.unsupported),
        })
    }
}

impl Reader {
    fn skip(&mut self, tokens: &[Tok]) {
        if !tokens.is_empty() {
            self.unsupported.push(join_text(tokens));
        }
    }

    fn read_select(&mut self, tokens: &[Tok], allow_tail: bool) -> SelectQuery {
        let mut query = SelectQuery::default();
        let mut index = 1; // past SELECT
        if tokens.get(index).is_some_and(|t| t.is("DISTINCT")) {
            query.is_distinct = true;
            index += 1;
        } else if tokens.get(index).is_some_and(|t| t.is("ALL")) {
            index += 1;
        }
        if tokens.get(index).is_some_and(|t| t.is("TOP")) {
            let top_at = index;
            let mut j = index + 1;
            let paren = tokens.get(j).is_some_and(|t| t.punct("("));
            if paren {
                j += 1;
            }
            if let Some(n) = tokens.get(j).and_then(|t| t.text.parse::<u32>().ok()) {
                index = j + 1 + usize::from(paren);
                // TOP n PERCENT and TOP n WITH TIES are not a row count: reported, not read.
                let percent = tokens.get(index).is_some_and(|t| t.is("PERCENT"));
                let ties = |at: usize| {
                    tokens.get(at).is_some_and(|t| t.is("WITH"))
                        && tokens.get(at + 1).is_some_and(|t| t.is("TIES"))
                };
                let extra = usize::from(percent);
                if percent || ties(index) {
                    let end = index + extra + if ties(index + extra) { 2 } else { 0 };
                    self.skip(&tokens[top_at..end]);
                    index = end;
                } else {
                    query.row_limit = Some(n);
                }
            }
        }

        // Cut into clauses at depth 0.
        let mut clauses: Vec<(String, Vec<Tok>)> = vec![("SELECT".to_string(), Vec::new())];
        let mut depth = 0i32;
        let mut k = index;
        while k < tokens.len() {
            let t = &tokens[k];
            if t.punct("(") {
                depth += 1;
            } else if t.punct(")") {
                depth -= 1;
            }
            let keyword = CLAUSES.iter().find(|c| t.is(c));
            if depth == 0
                && let Some(keyword) = keyword
            {
                clauses.push((keyword.to_string(), Vec::new()));
                // GROUP BY / ORDER BY: drop the BY.
                if matches!(*keyword, "GROUP" | "ORDER")
                    && tokens.get(k + 1).is_some_and(|n| n.is("BY"))
                {
                    k += 1;
                }
            } else {
                clauses.last_mut().expect("never empty").1.push(t.clone());
            }
            k += 1;
        }

        let mut select_list = Vec::new();
        let mut group_by = Vec::new();
        let mut having = Vec::new();
        let mut order_by = Vec::new();
        for (name, body) in clauses {
            match name.as_str() {
                "SELECT" => select_list = body,
                "FROM" => self.read_from(&body, &mut query),
                "WHERE" => self.read_where(&body, &mut query),
                "GROUP" => group_by = body,
                "HAVING" => having = body,
                "ORDER" => order_by = body,
                "LIMIT" | "FETCH" if allow_tail => {
                    match body
                        .iter()
                        .find_map(|t| t.text.parse::<u32>().ok())
                        .filter(|_| !body.iter().any(|t| t.punct(",")))
                    {
                        Some(n) => query.row_limit = Some(n),
                        None => self.skip(&body),
                    }
                }
                other => {
                    let mut all = vec![Tok {
                        text: other.to_string(),
                        kind: TokenKind::Word,
                        value: None,
                    }];
                    all.extend(body);
                    self.skip(&all);
                }
            }
        }
        let default_alias = query
            .from
            .as_ref()
            .map(|f| f.alias.clone())
            .unwrap_or_default();
        self.read_projections(&select_list, &default_alias, &mut query);
        if !group_by.is_empty() {
            // GROUP BY is regenerated from the non-aggregated projections; anything else in it
            // cannot be expressed.
            for item in split_top(&group_by, |t| t.punct(",")) {
                let Some(((alias, column), used)) = self.column_ref(&item, &default_alias) else {
                    self.skip(&item);
                    continue;
                };
                let projected = query.projections.iter().any(|p| {
                    p.aggregate == AggregateFunction::None && p.alias == alias && p.column == column
                });
                if used != item.len() || !projected {
                    self.skip(&item);
                }
            }
        }
        if !having.is_empty() {
            self.read_having(&having, &default_alias, &mut query);
        }
        if !order_by.is_empty() {
            self.read_order(&order_by, &default_alias, &mut query);
        }
        query
    }

    fn read_source(&mut self, tokens: &[Tok]) -> Option<(QuerySource, usize)> {
        let (parts, mut used) = read_name(tokens)?;
        if parts.iter().any(|p| p == "*") || parts.is_empty() || parts.len() > 3 {
            return None;
        }
        let name = parts.last()?.clone();
        let schema_name = (parts.len() >= 2).then(|| parts[parts.len() - 2].clone());
        let mut alias = name.clone();
        if tokens.get(used).is_some_and(|t| t.is("AS")) {
            used += 1;
        }
        if let Some(t) = tokens.get(used)
            && (t.kind == TokenKind::QuotedIdentifier
                || (t.kind == TokenKind::Word && !is_reserved(&t.text)))
        {
            alias = unquote(&t.text).into_owned();
            used += 1;
        }
        Some((
            QuerySource {
                name,
                schema_name,
                alias,
            },
            used,
        ))
    }

    fn read_from(&mut self, tokens: &[Tok], query: &mut SelectQuery) {
        // Comma joins are not expressible; only the first source is kept.
        let pieces = split_top(tokens, |t| t.punct(","));
        for extra in pieces.iter().skip(1) {
            self.skip(extra);
        }
        let tokens = &pieces[0];
        let Some((from, mut index)) = self.read_source(tokens) else {
            self.skip(tokens);
            return;
        };
        query.from = Some(from);
        while index < tokens.len() {
            let mut kind = JoinKind::Inner;
            let start = index;
            while let Some(t) = tokens.get(index) {
                if t.is("INNER") {
                    kind = JoinKind::Inner;
                } else if t.is("LEFT") {
                    kind = JoinKind::Left;
                } else if t.is("RIGHT") {
                    kind = JoinKind::Right;
                } else if t.is("FULL") {
                    kind = JoinKind::Full;
                } else if t.is("CROSS") {
                    kind = JoinKind::Cross;
                } else if t.is("OUTER") {
                } else {
                    break;
                }
                index += 1;
            }
            if !tokens.get(index).is_some_and(|t| t.is("JOIN")) {
                self.skip(&tokens[start..]);
                return;
            }
            index += 1;
            // The extent of this join: up to the next join keyword at depth 0.
            let mut end = index;
            let mut depth = 0i32;
            while end < tokens.len() {
                let t = &tokens[end];
                if t.punct("(") {
                    depth += 1;
                } else if t.punct(")") {
                    depth -= 1;
                }
                if depth == 0
                    && ["JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS"]
                        .iter()
                        .any(|k| t.is(k))
                {
                    break;
                }
                end += 1;
            }
            let segment = &tokens[index..end];
            let whole = &tokens[start..end];
            index = end;
            let Some((source, used)) = self.read_source(segment) else {
                self.skip(whole);
                continue;
            };
            let mut join = QueryJoin {
                kind,
                source,
                left_alias: String::new(),
                left_column: String::new(),
                right_column: String::new(),
                more_conditions: Vec::new(),
            };
            if kind == JoinKind::Cross {
                if used != segment.len() {
                    self.skip(whole);
                    continue;
                }
                query.joins.push(join);
                continue;
            }
            if !segment.get(used).is_some_and(|t| t.is("ON")) {
                self.skip(whole);
                continue;
            }
            if self.join_conditions(&segment[used + 1..], &mut join) {
                query.joins.push(join);
            } else {
                self.skip(whole);
            }
        }
    }

    /// Reads `x.a = y.b AND ...` where one side is the joined source. False when anything else.
    fn join_conditions(&mut self, tokens: &[Tok], join: &mut QueryJoin) -> bool {
        let own = join.source.alias.clone();
        let mut pairs = Vec::new();
        for cond in split_top(tokens, |t| t.is("AND")) {
            let Some(eq) = cond.iter().position(|t| t.punct("=")) else {
                return false;
            };
            let (Some(((la, lc), lu)), Some(((ra, rc), ru))) = (
                self.column_ref(&cond[..eq], ""),
                self.column_ref(&cond[eq + 1..], ""),
            ) else {
                return false;
            };
            if lu != eq || ru != cond.len() - eq - 1 {
                return false;
            }
            if ra == own && la != own {
                pairs.push((la, lc, rc));
            } else if la == own && ra != own {
                pairs.push((ra, rc, lc));
            } else {
                return false;
            }
        }
        let mut pairs = pairs.into_iter();
        let Some((alias, left, right)) = pairs.next() else {
            return false;
        };
        join.left_alias = alias;
        join.left_column = left;
        join.right_column = right;
        join.more_conditions = pairs
            .map(
                |(left_alias, left_column, right_column)| QueryJoinCondition {
                    left_alias,
                    left_column,
                    right_column,
                },
            )
            .collect();
        true
    }

    /// `alias.column` or a bare `column` (given `default_alias`).
    fn column_ref(&self, tokens: &[Tok], default_alias: &str) -> Option<((String, String), usize)> {
        let (parts, used) = read_name(tokens)?;
        match parts.as_slice() {
            [column] if column != "*" => Some(((default_alias.to_string(), column.clone()), used)),
            [.., alias, column] if column != "*" => Some(((alias.clone(), column.clone()), used)),
            _ => None,
        }
    }

    fn read_projections(&mut self, tokens: &[Tok], default_alias: &str, query: &mut SelectQuery) {
        for item in split_top(tokens, |t| t.punct(",")) {
            if item.is_empty() {
                continue;
            }
            if item.len() == 1 && item[0].punct("*") {
                continue;
            }
            // `alias.*`: every column of one source, which the builder cannot pick on its own.
            if item
                .last()
                .is_some_and(|t| t.punct("*") || t.text.ends_with(".*"))
                && item.len() <= 3
            {
                self.skip(&item);
                continue;
            }
            let (expr, output_alias) = split_output_alias(&item);
            match self.aggregate_or_column(expr, default_alias) {
                Some((aggregate, alias, column)) if !column.is_empty() => {
                    query.projections.push(QueryProjection {
                        alias,
                        column,
                        aggregate,
                        output_alias,
                    });
                }
                _ => self.skip(&item),
            }
        }
    }

    /// `AGG(alias.col)`, `COUNT(DISTINCT x)`, `COUNT(*)` (empty column) or a column.
    fn aggregate_or_column(
        &self,
        tokens: &[Tok],
        default_alias: &str,
    ) -> Option<(AggregateFunction, String, String)> {
        if tokens.len() >= 4 && tokens[1].punct("(") && tokens.last()?.punct(")") {
            let name = tokens[0].text.to_ascii_uppercase();
            let inner = &tokens[2..tokens.len() - 1];
            let (distinct, inner) = match inner.first() {
                Some(t) if t.is("DISTINCT") => (true, &inner[1..]),
                _ => (false, inner),
            };
            let aggregate = match (name.as_str(), distinct) {
                ("COUNT", false) => AggregateFunction::Count,
                ("COUNT", true) => AggregateFunction::CountDistinct,
                ("SUM", false) => AggregateFunction::Sum,
                ("AVG", false) => AggregateFunction::Average,
                ("MIN", false) => AggregateFunction::Minimum,
                ("MAX", false) => AggregateFunction::Maximum,
                _ => return None,
            };
            if aggregate == AggregateFunction::Count && inner.len() == 1 && inner[0].punct("*") {
                return Some((aggregate, String::new(), String::new()));
            }
            let ((alias, column), used) = self.column_ref(inner, default_alias)?;
            return (used == inner.len()).then_some((aggregate, alias, column));
        }
        let ((alias, column), used) = self.column_ref(tokens, default_alias)?;
        (used == tokens.len()).then_some((AggregateFunction::None, alias, column))
    }

    fn read_where(&mut self, tokens: &[Tok], query: &mut SelectQuery) {
        let default_alias = query
            .from
            .as_ref()
            .map(|f| f.alias.clone())
            .unwrap_or_default();
        let mut is_or = false;
        let mut depth = 0i32;
        let mut current: Vec<Tok> = Vec::new();
        let mut conditions: Vec<(bool, Vec<Tok>)> = Vec::new();
        // BETWEEN x AND y keeps its AND.
        let mut between = false;
        for t in tokens {
            if t.punct("(") {
                depth += 1;
            } else if t.punct(")") {
                depth -= 1;
            }
            if depth == 0 && t.is("BETWEEN") {
                between = true;
            }
            if depth == 0 && (t.is("AND") || t.is("OR")) {
                if t.is("AND") && between {
                    between = false;
                    current.push(t.clone());
                    continue;
                }
                conditions.push((is_or, std::mem::take(&mut current)));
                is_or = t.is("OR");
                continue;
            }
            current.push(t.clone());
        }
        conditions.push((is_or, current));
        // Semi-joins are written ANDed after the filters, so EXISTS becomes one only when every
        // top-level connector is AND; next to an OR it stays unsupported rather than change
        // the meaning.
        let all_and = conditions.iter().all(|(is_or, _)| !is_or);
        for (is_or, cond) in conditions {
            if cond.is_empty() {
                continue;
            }
            if all_and && self.semi_join(&cond, &default_alias, query) {
                continue;
            }
            match self.condition(&cond, &default_alias) {
                Some(mut filter) => {
                    filter.is_or = is_or;
                    query.filters.push(filter);
                }
                None => self.skip(&cond),
            }
        }
    }

    /// `[NOT] EXISTS (SELECT ... FROM t a WHERE a.x = b.y [AND ...])` as a pseudo-join.
    fn semi_join(&mut self, tokens: &[Tok], default_alias: &str, query: &mut SelectQuery) -> bool {
        let (kind, rest) = match tokens {
            [not, exists, rest @ ..] if not.is("NOT") && exists.is("EXISTS") => {
                (JoinKind::NotExists, rest)
            }
            [exists, rest @ ..] if exists.is("EXISTS") => (JoinKind::Exists, rest),
            _ => return false,
        };
        if rest.len() < 2 || !rest[0].punct("(") || !rest.last().is_some_and(|t| t.punct(")")) {
            return false;
        }
        let inner = &rest[1..rest.len() - 1];
        if !inner.first().is_some_and(|t| t.is("SELECT")) {
            return false;
        }
        let Some(from) = inner.iter().position(|t| t.is("FROM")) else {
            return false;
        };
        let Some(where_at) = inner.iter().position(|t| t.is("WHERE")) else {
            return false;
        };
        let Some((source, used)) = self.read_source(&inner[from + 1..where_at]) else {
            return false;
        };
        if used != where_at - from - 1 {
            return false;
        }
        let mut join = QueryJoin {
            kind,
            source,
            left_alias: default_alias.to_string(),
            left_column: String::new(),
            right_column: String::new(),
            more_conditions: Vec::new(),
        };
        if !self.join_conditions(&inner[where_at + 1..], &mut join) {
            return false;
        }
        query.joins.push(join);
        true
    }

    fn condition(&self, tokens: &[Tok], default_alias: &str) -> Option<QueryFilter> {
        let ((alias, column), used) = self.column_ref(tokens, default_alias)?;
        let rest = &tokens[used..];
        let filter = |operator, value: Option<(String, QueryValueKind)>| {
            let (value, value_kind) = match value {
                Some((v, k)) => (Some(v), k),
                None => (None, QueryValueKind::Text),
            };
            QueryFilter {
                alias: alias.clone(),
                column: column.clone(),
                operator,
                value,
                value_kind,
                is_or: false,
            }
        };
        let first = rest.first()?;
        if first.is("IS") {
            return match &rest[1..] {
                [n] if n.is("NULL") => Some(filter(FilterOperator::IsNull, None)),
                [n, m] if n.is("NOT") && m.is("NULL") => {
                    Some(filter(FilterOperator::IsNotNull, None))
                }
                _ => None,
            };
        }
        if first.is("LIKE") {
            let literal = rest.get(1)?;
            let pattern = literal.value.as_deref()?;
            let escape = match &rest[2..] {
                [] => None,
                [e, c] if e.is("ESCAPE") => c.value.as_deref()?.chars().next(),
                _ => return None,
            };
            // Without ESCAPE, engines disagree on whether a backslash escapes (it does on
            // MySQL and PostgreSQL): a pattern holding one is not guessed at.
            if escape.is_none() && pattern.contains('\\') {
                return None;
            }
            // Each character with whether it was escaped; the wildcards at the ends are decided
            // on that, so an escaped trailing `%` is part of the value.
            let mut items: Vec<(char, bool)> = Vec::with_capacity(pattern.len());
            let mut chars = pattern.chars();
            while let Some(c) = chars.next() {
                if Some(c) == escape {
                    items.push((chars.next()?, true));
                } else {
                    items.push((c, false));
                }
            }
            let starts = items.first() == Some(&('%', false));
            let ends = items.len() > usize::from(starts) && items.last() == Some(&('%', false));
            let core = &items[usize::from(starts)..items.len() - usize::from(ends)];
            let mut value = String::with_capacity(core.len());
            for &(c, escaped) in core {
                // An unescaped wildcard of this engine (`%`, `_`, and `[` on SQL Server) is a
                // pattern the builder cannot hold.
                if !escaped && self.like_wildcards.contains(c) {
                    return None;
                }
                value.push(c);
            }
            let operator = match (starts, ends) {
                (true, true) => FilterOperator::Contains,
                (false, true) => FilterOperator::StartsWith,
                (true, false) => FilterOperator::EndsWith,
                (false, false) => FilterOperator::Equals,
            };
            return Some(filter(operator, Some((value, QueryValueKind::Text))));
        }
        if first.is("IN") {
            if rest.len() < 3 || !rest[1].punct("(") || !rest.last()?.punct(")") {
                return None;
            }
            let inner = &rest[2..rest.len() - 1];
            if inner.first().is_some_and(|t| t.is("SELECT")) {
                return None;
            }
            let mut kind = QueryValueKind::Number;
            let mut values = Vec::new();
            for item in split_top(inner, |t| t.punct(",")) {
                let [one] = item.as_slice() else { return None };
                if one.kind == TokenKind::Literal {
                    kind = QueryValueKind::Text;
                    let v = one.value.clone()?;
                    values.push(format!("'{}'", v.replace('\'', "''")));
                } else if normalize_number(&one.text).is_some() {
                    values.push(one.text.clone());
                } else {
                    return None;
                }
            }
            return Some(filter(FilterOperator::In, Some((values.join(", "), kind))));
        }
        let operator = match first.text.as_str() {
            "=" => FilterOperator::Equals,
            "<>" | "!=" => FilterOperator::NotEquals,
            "<" => FilterOperator::LessThan,
            "<=" => FilterOperator::LessOrEqual,
            ">" => FilterOperator::GreaterThan,
            ">=" => FilterOperator::GreaterOrEqual,
            _ => return None,
        };
        if first.kind != TokenKind::Punctuation {
            return None;
        }
        let value = &rest[1..];
        Some(filter(operator, Some(read_value(value)?)))
    }

    fn read_having(&mut self, tokens: &[Tok], default_alias: &str, query: &mut SelectQuery) {
        let mut is_or = false;
        for cond in split_top_keep(tokens) {
            let (or, cond) = cond;
            if or {
                is_or = true;
            }
            let op_at = cond.iter().position(|t| {
                t.kind == TokenKind::Punctuation
                    && matches!(t.text.as_str(), "=" | "<>" | "!=" | "<" | "<=" | ">" | ">=")
            });
            let parsed = op_at.and_then(|at| {
                let (aggregate, alias, column) =
                    self.aggregate_or_column(&cond[..at], default_alias)?;
                if aggregate == AggregateFunction::None {
                    return None;
                }
                let operator = match cond[at].text.as_str() {
                    "=" => FilterOperator::Equals,
                    "<>" | "!=" => FilterOperator::NotEquals,
                    "<" => FilterOperator::LessThan,
                    "<=" => FilterOperator::LessOrEqual,
                    ">" => FilterOperator::GreaterThan,
                    _ => FilterOperator::GreaterOrEqual,
                };
                let (value, value_kind) = read_value(&cond[at + 1..])?;
                Some(QueryHaving {
                    aggregate,
                    filter: QueryFilter {
                        alias,
                        column,
                        operator,
                        value: Some(value),
                        value_kind,
                        is_or,
                    },
                })
            });
            match parsed {
                Some(h) => query.having.push(h),
                None => self.skip(&cond),
            }
            is_or = false;
        }
    }

    fn read_order(&mut self, tokens: &[Tok], default_alias: &str, query: &mut SelectQuery) {
        for item in split_top(tokens, |t| t.punct(",")) {
            let (descending, body) = match item.last() {
                Some(t) if t.is("DESC") => (true, &item[..item.len() - 1]),
                Some(t) if t.is("ASC") => (false, &item[..item.len() - 1]),
                _ => (false, &item[..]),
            };
            // A sort by an output alias or by position maps back to its projection.
            let by_projection = if body.len() == 1 {
                let name = unquote(&body[0].text).into_owned();
                body[0]
                    .text
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| query.projections.get(n.wrapping_sub(1)))
                    .or_else(|| {
                        query
                            .projections
                            .iter()
                            .find(|p| p.output_alias.as_deref() == Some(name.as_str()))
                    })
                    .filter(|p| p.aggregate == AggregateFunction::None)
                    .map(|p| (p.alias.clone(), p.column.clone()))
            } else {
                None
            };
            let column = by_projection.or_else(|| {
                self.column_ref(body, default_alias)
                    .filter(|(_, used)| *used == body.len())
                    .map(|(c, _)| c)
            });
            match column {
                Some((alias, column)) => query.sorts.push(QuerySort {
                    alias,
                    column,
                    descending,
                }),
                None => self.skip(&item),
            }
        }
    }
}

/// Splits on depth-0 AND/OR, reporting whether each part was preceded by OR.
fn split_top_keep(tokens: &[Tok]) -> Vec<(bool, Vec<Tok>)> {
    let mut parts = vec![(false, Vec::new())];
    let mut depth = 0i32;
    for t in tokens {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        }
        if depth == 0 && (t.is("AND") || t.is("OR")) {
            parts.push((t.is("OR"), Vec::new()));
        } else {
            parts.last_mut().expect("never empty").1.push(t.clone());
        }
    }
    parts
}

fn read_value(tokens: &[Tok]) -> Option<(String, QueryValueKind)> {
    match tokens {
        [] => None,
        [one] if one.kind == TokenKind::Literal => {
            one.value.clone().map(|v| (v, QueryValueKind::Text))
        }
        [one] if normalize_number(&one.text).is_some() => {
            Some((one.text.clone(), QueryValueKind::Number))
        }
        [minus, one] if minus.punct("-") && normalize_number(&one.text).is_some() => {
            Some((format!("-{}", one.text), QueryValueKind::Number))
        }
        other => Some((join_text(other), QueryValueKind::Expression)),
    }
}

fn split_output_alias(item: &[Tok]) -> (&[Tok], Option<String>) {
    let n = item.len();
    if n >= 3 && item[n - 2].is("AS") {
        return (
            &item[..n - 2],
            Some(unquote(&item[n - 1].text).into_owned()),
        );
    }
    if n >= 2 {
        let last = &item[n - 1];
        let before = &item[n - 2];
        let is_name = last.kind == TokenKind::QuotedIdentifier
            || (last.kind == TokenKind::Word
                && !is_reserved(&last.text)
                && !last.text.contains('.'));
        if is_name && !before.punct(".") && !before.text.ends_with('.') {
            return (&item[..n - 1], Some(unquote(&last.text).into_owned()));
        }
    }
    (item, None)
}

fn is_reserved(word: &str) -> bool {
    const RESERVED: &[&str] = &[
        "ON",
        "JOIN",
        "INNER",
        "LEFT",
        "RIGHT",
        "FULL",
        "CROSS",
        "OUTER",
        "WHERE",
        "GROUP",
        "ORDER",
        "HAVING",
        "LIMIT",
        "FETCH",
        "OFFSET",
        "UNION",
        "INTERSECT",
        "EXCEPT",
        "MINUS",
        "AS",
        "FROM",
        "AND",
        "OR",
        "NOT",
        "USING",
        "NATURAL",
        "WITH",
    ];
    RESERVED.iter().any(|r| word.eq_ignore_ascii_case(r))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query_writer::write;
    use crate::test_support::TestDialect;

    fn ansi() -> TestDialect {
        TestDialect::ansi()
    }

    #[test]
    fn a_compound_limit_means_the_whole_result_everywhere() {
        let read_ansi = read(
            "SELECT a.x FROM t a UNION SELECT b.x FROM u b ORDER BY x LIMIT 5",
            &ansi(),
        )
        .unwrap();
        assert!(
            read_ansi.unsupported.is_empty(),
            "{:?}",
            read_ansi.unsupported
        );
        let mssql = TestDialect::sqlserver();
        let text = write(&mssql, &read_ansi.query);
        assert!(
            text.starts_with("SELECT TOP (5) *\nFROM (\nSELECT "),
            "{text}"
        );
        assert!(text.contains(") AS q\nORDER BY"), "{text}");
        let back = read(&text, &mssql).unwrap();
        assert!(back.unsupported.is_empty(), "{:?}", back.unsupported);
        assert_eq!(back.query.row_limit, Some(5));
        assert_eq!(back.query.sorts.len(), 1);
        assert_eq!(back.query.unions.len(), 1);
        assert!(write(&ansi(), &read_ansi.query).contains("\nLIMIT 5"));
        // A TOP in the first branch limits that branch only: not read as the overall limit.
        let first = read(
            "SELECT TOP (3) a.x FROM t a UNION SELECT b.x FROM u b",
            &mssql,
        )
        .unwrap();
        assert_eq!(first.query.row_limit, None);
        assert_eq!(first.unsupported, ["TOP (3)"]);
    }

    #[test]
    fn literals_are_read_with_the_dialect_rules() {
        let mysql = TestDialect::mysql();
        let r = read(r"SELECT a.x FROM t a WHERE a.path = 'C:\\dir'", &mysql).unwrap();
        assert_eq!(r.query.filters[0].value.as_deref(), Some(r"C:\dir"));
        assert!(write(&mysql, &r.query).contains(r"'C:\\dir'"));
        let r = read(r#"SELECT a.x FROM t a WHERE a.n = "it\"s""#, &mysql).unwrap();
        assert_eq!(r.query.filters[0].value.as_deref(), Some("it\"s"));

        let pg = TestDialect {
            options: SplitterOptions {
                supports_escape_string_prefix: true,
                ..SplitterOptions::ansi()
            },
            ..ansi()
        };
        let r = read(r"SELECT a.x FROM t a WHERE a.n = E'a\'b\\c'", &pg).unwrap();
        assert_eq!(r.query.filters[0].value.as_deref(), Some(r"a'b\c"));
        let r = read(r"SELECT a.x FROM t a WHERE a.n = 'a\b'", &pg).unwrap();
        assert_eq!(r.query.filters[0].value.as_deref(), Some(r"a\b"));
    }

    #[test]
    fn like_wildcards_follow_the_engine() {
        let mssql = TestDialect::sqlserver();
        let r = read("SELECT a.x FROM t a WHERE a.n LIKE 'a[bc]%'", &mssql).unwrap();
        assert!(r.query.filters.is_empty());
        assert_eq!(r.unsupported.len(), 1);
        let r = read(
            r"SELECT a.x FROM t a WHERE a.n LIKE 'a\[bc]%' ESCAPE '\'",
            &mssql,
        )
        .unwrap();
        assert_eq!(r.query.filters[0].operator, FilterOperator::StartsWith);
        assert_eq!(r.query.filters[0].value.as_deref(), Some("a[bc]"));
        // An escaped trailing % belongs to the value.
        let r = read(
            r"SELECT a.x FROM t a WHERE a.n LIKE '%50\%' ESCAPE '\'",
            &ansi(),
        )
        .unwrap();
        assert_eq!(r.query.filters[0].operator, FilterOperator::EndsWith);
        assert_eq!(r.query.filters[0].value.as_deref(), Some("50%"));
    }

    #[test]
    fn top_percent_and_with_ties_are_reported() {
        let mssql = TestDialect::sqlserver();
        for sql in [
            "SELECT TOP (10) PERCENT a.name FROM t a",
            "SELECT TOP (10) WITH TIES a.name FROM t a ORDER BY a.name",
            "SELECT TOP 10 PERCENT WITH TIES a.name FROM t a ORDER BY a.name",
        ] {
            let r = read(sql, &mssql).unwrap();
            assert_eq!(r.query.row_limit, None, "{sql}");
            assert_eq!(r.query.projections.len(), 1, "{sql}");
            assert_eq!(r.query.projections[0].column, "name", "{sql}");
            assert_eq!(r.unsupported.len(), 1, "{sql}: {:?}", r.unsupported);
        }
    }

    #[test]
    fn reads_a_join_a_filter_and_a_sort() {
        let read = read(
            "SELECT o.id, c.name AS customer FROM sales.orders o \
             LEFT JOIN customers c ON c.id = o.customer_id \
             WHERE o.total > 10 AND c.name LIKE 'A%' ORDER BY o.id DESC LIMIT 5",
            &ansi(),
        )
        .unwrap();
        assert!(read.unsupported.is_empty(), "{:?}", read.unsupported);
        let q = read.query;
        assert_eq!(q.from.unwrap().schema_name.as_deref(), Some("sales"));
        assert_eq!(q.joins[0].kind, JoinKind::Left);
        assert_eq!(q.joins[0].right_column, "id");
        assert_eq!(q.filters[1].operator, FilterOperator::StartsWith);
        assert_eq!(q.row_limit, Some(5));
        assert!(q.sorts[0].descending);
    }

    #[test]
    fn reads_exists_having_and_union() {
        let read = read(
            "SELECT a.x, COUNT(a.y) FROM t a WHERE NOT EXISTS (SELECT 1 FROM u b WHERE b.k = a.k) \
             GROUP BY a.x HAVING COUNT(a.y) > 2 UNION ALL SELECT b.x, b.y FROM u b",
            &ansi(),
        )
        .unwrap();
        assert!(read.unsupported.is_empty(), "{:?}", read.unsupported);
        assert_eq!(read.query.joins[0].kind, JoinKind::NotExists);
        assert_eq!(read.query.having.len(), 1);
        assert_eq!(read.query.unions[0].operator, SetOperator::UnionAll);
    }

    #[test]
    fn reports_what_it_cannot_read() {
        let read = read(
            "SELECT upper(a.x) FROM t a WHERE (a.y = 1 OR a.z = 2)",
            &ansi(),
        )
        .unwrap();
        assert_eq!(read.unsupported.len(), 2);
    }

    #[test]
    fn exists_next_to_an_or_is_not_turned_into_a_semi_join() {
        for sql in [
            "SELECT a.x FROM t a WHERE EXISTS (SELECT 1 FROM u b WHERE b.k = a.k) OR a.y = 1",
            "SELECT a.x FROM t a WHERE a.y = 1 OR a.z = 2 AND EXISTS (SELECT 1 FROM u b WHERE b.k = a.k)",
        ] {
            let read = read(sql, &ansi()).unwrap();
            assert!(read.query.joins.is_empty(), "{sql}");
            assert_eq!(read.unsupported.len(), 1, "{sql}: {:?}", read.unsupported);
        }
        let read = read(
            "SELECT a.x FROM t a WHERE a.y = 1 AND EXISTS (SELECT 1 FROM u b WHERE b.k = a.k)",
            &ansi(),
        )
        .unwrap();
        assert_eq!(read.query.joins[0].kind, JoinKind::Exists);
        assert!(read.unsupported.is_empty());
    }
}
