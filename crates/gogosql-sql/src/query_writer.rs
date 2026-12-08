//! SELECT writer for the visual query builder.
//!
//! The builder edits a [`SelectQuery`]; this turns it into text through the dialect, so quoting,
//! the row limit and the LIKE escape live in exactly one place per engine.

use crate::Dialect;
use crate::dialect::{append_leading_limit, append_trailing_limit};
use gogosql_abstractions::{
    AggregateFunction, FilterOperator, JoinKind, QueryFilter, QueryHaving, QueryProjection,
    QuerySource, QueryValueKind, RowLimitPlacement, SelectQuery,
};
use std::collections::HashSet;

/// Why a query cannot be written. Callers decide what to show; there is no English text here,
/// since every visible string is localized by the interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    /// The query refers to an alias that is none of its sources.
    UnknownAlias(String),
    /// A HAVING condition applies an aggregate other than COUNT to `*`; it is refused rather
    /// than rewritten into a COUNT(*) the user did not ask for.
    StarAggregate(AggregateFunction),
}

/// Writes the query; empty when it has no source yet, or when it names an alias that is none of
/// its sources (see [`try_write`] for the reason).
pub fn write(dialect: &dyn Dialect, query: &SelectQuery) -> String {
    try_write(dialect, query).unwrap_or_default()
}

/// Writes the query. An alias that names no source would produce a statement the engine rejects
/// with a message pointing nowhere useful, so it is refused where it can still be explained.
pub fn try_write(dialect: &dyn Dialect, query: &SelectQuery) -> Result<String, WriteError> {
    let Some(from) = &query.from else {
        return Ok(String::new());
    };
    let writer = Writer {
        dialect,
        aliases: collect_aliases(query, from),
    };
    let mut sql = String::from("SELECT ");

    if query.is_distinct {
        sql.push_str("DISTINCT ");
    }
    // A TOP engine limits one SELECT, not a compound statement: a compound query is written
    // whole and wrapped, so the limit means the same rows as LIMIT or FETCH FIRST elsewhere.
    let placement = dialect.row_limit_placement();
    let wrapped_top = query
        .row_limit
        .filter(|_| placement == RowLimitPlacement::LeadingTop && !query.unions.is_empty());
    if let Some(limit) = query.row_limit.filter(|_| wrapped_top.is_none()) {
        append_leading_limit(&mut sql, placement, limit);
    }
    writer.append_body(&mut sql, from, query)?;

    for union in &query.unions {
        let Some(union_from) = &union.query.from else {
            continue;
        };
        let inner = Writer {
            dialect,
            aliases: collect_aliases(&union.query, union_from),
        };
        sql.push('\n');
        sql.push_str(union.operator.keyword());
        sql.push_str("\nSELECT ");
        if union.query.is_distinct {
            sql.push_str("DISTINCT ");
        }
        inner.append_body(&mut sql, union_from, &union.query)?;
    }

    if let Some(limit) = wrapped_top {
        sql = format!("SELECT TOP ({limit}) *\nFROM (\n{sql}\n) AS q");
    }

    if query.unions.is_empty() {
        writer.append_sorts(&mut sql, query)?;
    } else {
        // The sorts of a compound statement can only name the result's columns.
        writer.append_compound_sorts(&mut sql, query);
    }

    if let Some(limit) = query.row_limit {
        append_trailing_limit(&mut sql, placement, limit);
    }
    sql.push_str(dialect.statement_terminator());
    Ok(sql)
}

fn collect_aliases<'q>(query: &'q SelectQuery, from: &'q QuerySource) -> HashSet<&'q str> {
    std::iter::once(from.alias.as_str())
        .chain(query.joins.iter().map(|j| j.source.alias.as_str()))
        .collect()
}

fn join_keyword(kind: JoinKind) -> &'static str {
    match kind {
        JoinKind::Inner => "INNER JOIN",
        JoinKind::Left => "LEFT JOIN",
        JoinKind::Right => "RIGHT JOIN",
        JoinKind::Full => "FULL JOIN",
        JoinKind::Cross => "CROSS JOIN",
        // Never written as a join: these become EXISTS conditions in WHERE.
        JoinKind::Exists | JoinKind::NotExists => "",
    }
}

struct Writer<'a> {
    dialect: &'a dyn Dialect,
    aliases: HashSet<&'a str>,
}

impl Writer<'_> {
    /// Everything after `SELECT [DISTINCT] [TOP]` up to (not including) ORDER BY.
    fn append_body(
        &self,
        sql: &mut String,
        from: &QuerySource,
        query: &SelectQuery,
    ) -> Result<(), WriteError> {
        self.append_projections(sql, query)?;
        self.append_from(sql, from, query)?;
        self.append_filters(sql, query)?;
        self.append_grouping(sql, query)?;
        self.append_having(sql, query)
    }

    fn append_compound_sorts(&self, sql: &mut String, query: &SelectQuery) {
        if query.sorts.is_empty() {
            return;
        }
        let sorts: Vec<String> = query
            .sorts
            .iter()
            .map(|s| {
                // A renamed projection is sorted by its new name.
                let name = query
                    .projections
                    .iter()
                    .find(|p| p.alias == s.alias && p.column == s.column)
                    .and_then(|p| p.output_alias.clone())
                    .filter(|a| !a.trim().is_empty())
                    .unwrap_or_else(|| s.column.clone());
                self.dialect.quote_identifier(name.trim())
                    + if s.descending { " DESC" } else { " ASC" }
            })
            .collect();
        sql.push_str("\nORDER BY ");
        sql.push_str(&sorts.join(", "));
    }

    fn semi_join(&self, join: &gogosql_abstractions::QueryJoin) -> Result<String, WriteError> {
        let mut text = String::new();
        if join.kind == JoinKind::NotExists {
            text.push_str("NOT ");
        }
        text.push_str("EXISTS (SELECT 1 FROM ");
        text.push_str(&self.source(&join.source));
        text.push_str(&format!(
            " WHERE {} = {}",
            self.column(&join.source.alias, &join.right_column)?,
            self.column(&join.left_alias, &join.left_column)?
        ));
        for condition in &join.more_conditions {
            text.push_str(&format!(
                " AND {} = {}",
                self.column(&join.source.alias, &condition.right_column)?,
                self.column(&condition.left_alias, &condition.left_column)?
            ));
        }
        text.push(')');
        Ok(text)
    }

    fn append_having(&self, sql: &mut String, query: &SelectQuery) -> Result<(), WriteError> {
        if query.having.is_empty() {
            return Ok(());
        }
        sql.push_str("\nHAVING ");
        for (index, having) in query.having.iter().enumerate() {
            if index > 0 {
                sql.push_str(if having.filter.is_or {
                    "\n    OR "
                } else {
                    "\n   AND "
                });
            }
            sql.push_str(&self.having_condition(having)?);
        }
        Ok(())
    }

    fn having_condition(&self, having: &QueryHaving) -> Result<String, WriteError> {
        let filter = &having.filter;
        let expression = if filter.column.trim().is_empty() || filter.column == "*" {
            if having.aggregate != AggregateFunction::Count {
                return Err(WriteError::StarAggregate(having.aggregate));
            }
            "COUNT(*)".to_string()
        } else {
            self.aggregated(&QueryProjection {
                alias: filter.alias.clone(),
                column: filter.column.clone(),
                aggregate: having.aggregate,
                output_alias: None,
            })?
        };
        Ok(self.condition_on(&expression, filter))
    }

    fn append_projections(&self, sql: &mut String, query: &SelectQuery) -> Result<(), WriteError> {
        if query.projections.is_empty() {
            sql.push('*');
            return Ok(());
        }
        for (index, projection) in query.projections.iter().enumerate() {
            if index > 0 {
                sql.push_str(",\n       ");
            }
            sql.push_str(&self.aggregated(projection)?);
            if let Some(alias) = projection
                .output_alias
                .as_deref()
                .filter(|a| !a.trim().is_empty())
            {
                sql.push_str(" AS ");
                sql.push_str(&self.dialect.quote_identifier(alias.trim()));
            }
        }
        Ok(())
    }

    fn append_from(
        &self,
        sql: &mut String,
        from: &QuerySource,
        query: &SelectQuery,
    ) -> Result<(), WriteError> {
        sql.push_str("\nFROM ");
        sql.push_str(&self.source(from));
        for join in query.joins.iter().filter(|j| !j.kind.is_semi()) {
            sql.push('\n');
            sql.push_str(join_keyword(join.kind));
            sql.push(' ');
            sql.push_str(&self.source(&join.source));

            // A cross join has no condition; every other kind is meaningless without one.
            if join.kind != JoinKind::Cross {
                sql.push_str(&format!(
                    " ON {} = {}",
                    self.column(&join.left_alias, &join.left_column)?,
                    self.column(&join.source.alias, &join.right_column)?
                ));
                for condition in &join.more_conditions {
                    sql.push_str(&format!(
                        " AND {} = {}",
                        self.column(&condition.left_alias, &condition.left_column)?,
                        self.column(&join.source.alias, &condition.right_column)?
                    ));
                }
            }
        }
        Ok(())
    }

    fn append_filters(&self, sql: &mut String, query: &SelectQuery) -> Result<(), WriteError> {
        let semis = query
            .joins
            .iter()
            .filter(|j| j.kind.is_semi())
            .map(|j| self.semi_join(j))
            .collect::<Result<Vec<_>, _>>()?;
        if query.filters.is_empty() && semis.is_empty() {
            return Ok(());
        }
        sql.push_str("\nWHERE ");
        let mut conditions = String::new();
        for (index, filter) in query.filters.iter().enumerate() {
            if index > 0 {
                // The first condition can carry no connector, whatever it was built with.
                conditions.push_str(if filter.is_or { "\n   OR " } else { "\n  AND " });
            }
            conditions.push_str(&self.condition(filter)?);
        }
        let has_or = query.filters.iter().skip(1).any(|f| f.is_or);
        if !semis.is_empty() && has_or {
            // The EXISTS conditions apply to every row, so the user's ORs are kept together.
            conditions = format!("({conditions})");
        }
        for (index, semi) in semis.iter().enumerate() {
            if index > 0 || !conditions.is_empty() {
                conditions.push_str("\n  AND ");
            }
            conditions.push_str(semi);
        }
        sql.push_str(&conditions);
        Ok(())
    }

    fn append_grouping(&self, sql: &mut String, query: &SelectQuery) -> Result<(), WriteError> {
        if !query
            .projections
            .iter()
            .any(|p| p.aggregate != AggregateFunction::None)
            && query.having.is_empty()
        {
            return Ok(());
        }
        // Once one column is aggregated, every column that is not has to be grouped by, or the
        // engine rejects the statement. Working that out is exactly what a builder is for.
        let grouped = query
            .projections
            .iter()
            .filter(|p| p.aggregate == AggregateFunction::None)
            .map(|p| self.column(&p.alias, &p.column))
            .collect::<Result<Vec<_>, _>>()?;
        if !grouped.is_empty() {
            sql.push_str("\nGROUP BY ");
            sql.push_str(&grouped.join(", "));
        }
        Ok(())
    }

    fn append_sorts(&self, sql: &mut String, query: &SelectQuery) -> Result<(), WriteError> {
        if query.sorts.is_empty() {
            return Ok(());
        }
        let sorts = query
            .sorts
            .iter()
            .map(|s| {
                self.column(&s.alias, &s.column)
                    .map(|c| c + if s.descending { " DESC" } else { " ASC" })
            })
            .collect::<Result<Vec<_>, _>>()?;
        sql.push_str("\nORDER BY ");
        sql.push_str(&sorts.join(", "));
        Ok(())
    }

    fn source(&self, source: &QuerySource) -> String {
        fn present(p: &Option<String>) -> Option<&str> {
            p.as_deref().filter(|s| !s.trim().is_empty())
        }
        let qualified = self.dialect.qualified_name_in(
            present(&source.catalog_name),
            present(&source.schema_name),
            &source.name,
        );
        // Oracle rejects AS in front of a table alias, so the keyword is the dialect's to decide.
        let keyword = if self.dialect.supports_as_for_table_alias() {
            " AS "
        } else {
            " "
        };
        format!(
            "{qualified}{keyword}{}",
            self.dialect.quote_identifier(&source.alias)
        )
    }

    fn column(&self, alias: &str, column: &str) -> Result<String, WriteError> {
        if !self.aliases.contains(alias) {
            return Err(WriteError::UnknownAlias(alias.to_string()));
        }
        Ok(format!(
            "{}.{}",
            self.dialect.quote_identifier(alias),
            self.dialect.quote_identifier(column)
        ))
    }

    fn aggregated(&self, projection: &QueryProjection) -> Result<String, WriteError> {
        if projection.aggregate == AggregateFunction::Count
            && (projection.column.is_empty() || projection.column == "*")
        {
            return Ok("COUNT(*)".to_string());
        }
        let column = self.column(&projection.alias, &projection.column)?;
        Ok(match projection.aggregate {
            AggregateFunction::None => column,
            AggregateFunction::Count => format!("COUNT({column})"),
            AggregateFunction::CountDistinct => format!("COUNT(DISTINCT {column})"),
            AggregateFunction::Sum => format!("SUM({column})"),
            AggregateFunction::Average => format!("AVG({column})"),
            AggregateFunction::Minimum => format!("MIN({column})"),
            AggregateFunction::Maximum => format!("MAX({column})"),
        })
    }

    fn condition(&self, filter: &QueryFilter) -> Result<String, WriteError> {
        let column = self.column(&filter.alias, &filter.column)?;
        Ok(self.condition_on(&column, filter))
    }

    fn condition_on(&self, column: &str, filter: &QueryFilter) -> String {
        let raw = filter.value.as_deref().unwrap_or("");
        let value = || self.value(raw, filter.value_kind);
        match filter.operator {
            FilterOperator::IsNull => format!("{column} IS NULL"),
            FilterOperator::IsNotNull => format!("{column} IS NOT NULL"),
            FilterOperator::Equals => format!("{column} = {}", value()),
            FilterOperator::NotEquals => format!("{column} <> {}", value()),
            FilterOperator::LessThan => format!("{column} < {}", value()),
            FilterOperator::LessOrEqual => format!("{column} <= {}", value()),
            FilterOperator::GreaterThan => format!("{column} > {}", value()),
            FilterOperator::GreaterOrEqual => format!("{column} >= {}", value()),
            // The pattern is built here rather than asked of the user, so a value containing a
            // percent sign is matched literally instead of quietly becoming a wildcard.
            FilterOperator::Contains => format!("{column} LIKE {}", self.pattern(raw, true, true)),
            FilterOperator::StartsWith => {
                format!("{column} LIKE {}", self.pattern(raw, false, true))
            }
            FilterOperator::EndsWith => format!("{column} LIKE {}", self.pattern(raw, true, false)),
            FilterOperator::In => format!("{column} IN ({})", self.in_list(raw, filter.value_kind)),
        }
    }

    fn in_list(&self, raw: &str, kind: QueryValueKind) -> String {
        // Only a blank between commas is dropped: a quoted `''` is the empty string, a value.
        let values: Vec<String> = split_list(raw)
            .iter()
            .filter(|(v, quoted)| *quoted || !v.is_empty())
            .map(|(v, _)| self.value(v, kind))
            .collect();
        // An empty list is not valid SQL anywhere, and NULL is the value that matches nothing,
        // which is what an empty list means.
        if values.is_empty() {
            "NULL".to_string()
        } else {
            values.join(", ")
        }
    }

    fn pattern(&self, raw: &str, prefix: bool, suffix: bool) -> String {
        // The escape character is stated explicitly: engines default to different ones, and a
        // value holding an underscore is common enough that guessing would silently widen the
        // match. Only the characters that are wildcards on this engine are escaped: Oracle
        // rejects an escape character in front of anything else, and SQL Server also reads [ as
        // a wildcard.
        let wildcards = self.dialect.like_wildcards();
        let mut pattern = String::with_capacity(raw.len() + 2);
        if prefix {
            pattern.push('%');
        }
        for c in raw.chars() {
            if c == '\\' || wildcards.contains(c) {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        if suffix {
            pattern.push('%');
        }
        // The escape character is a literal like any other, spelled by the dialect: written as
        // '\' by hand it is an unterminated string on MySQL, where a backslash escapes the quote.
        format!(
            "{} ESCAPE {}",
            self.dialect.escape_literal(&pattern),
            self.dialect.escape_literal("\\")
        )
    }

    fn value(&self, raw: &str, kind: QueryValueKind) -> String {
        match kind {
            // What the user marked as their own SQL is written as they typed it. It is the one
            // place a builder cannot check anything, which is why it has to be an explicit choice.
            QueryValueKind::Expression => raw.to_string(),
            // A number that does not read as one is written as text rather than pasted in
            // unchecked: the engine then says the types do not match, instead of running
            // something else entirely.
            QueryValueKind::Number => {
                normalize_number(raw).unwrap_or_else(|| self.dialect.escape_literal(raw))
            }
            QueryValueKind::Text => self.dialect.escape_literal(raw),
        }
    }
}

/// Splits an IN list on commas, except commas inside a quoted value: `'a,b', c` is two values,
/// `a,b` and `c`. A value wrapped in single or double quotes is unwrapped (a doubled quote inside
/// stands for one); anything else is trimmed and kept as written.
/// Splits a comma-separated list of values: each item, and whether it was quoted.
pub(crate) fn split_list(raw: &str) -> Vec<(String, bool)> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut quote = None::<char>;
    let mut chars = raw.chars().peekable();
    let push = |items: &mut Vec<(String, bool)>, current: &mut String, quoted: &mut bool| {
        let item = if *quoted {
            std::mem::take(current)
        } else {
            std::mem::take(current).trim().to_string()
        };
        items.push((item, *quoted));
        *quoted = false;
    };
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => {
                if chars.peek() == Some(&q) {
                    chars.next();
                    current.push(q);
                } else {
                    quote = None;
                }
            }
            Some(_) => current.push(c),
            None if (c == '\'' || c == '"') && current.trim().is_empty() => {
                current.clear();
                quote = Some(c);
                quoted = true;
            }
            None if c == ',' => push(&mut items, &mut current, &mut quoted),
            None if quoted && c.is_whitespace() => {}
            None => current.push(c),
        }
    }
    push(&mut items, &mut current, &mut quoted);
    items
}

/// Reads `raw` as an invariant decimal number and writes it back invariantly: optional surrounding whitespace and sign, digits with one decimal
/// point, an optional exponent. The exponent is applied, so `1e3` becomes `1000`; trailing zeros
/// written after the point are kept (`1.50`), as a decimal keeps its scale.
pub(crate) fn normalize_number(raw: &str) -> Option<String> {
    let text = raw.trim();
    let (negative, unsigned) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(i) => {
            let exp = &unsigned[i + 1..];
            let digits = exp.strip_prefix(['+', '-']).unwrap_or(exp);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (&unsigned[..i], exp.parse::<i64>().ok()?)
        }
        None => (unsigned, 0),
    };
    let (integer, fraction) = match mantissa.find('.') {
        Some(i) => (&mantissa[..i], &mantissa[i + 1..]),
        None => (mantissa, ""),
    };
    if (integer.is_empty() && fraction.is_empty())
        || !integer.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }

    // All digits, and how many of them stand after the point once the exponent is applied.
    let digits: String = format!("{integer}{fraction}");
    // A decimal spans about 1e-28..1e29: a wider exponent is not a number this writes, and
    // applying it would allocate without bound ("1e9999999999") or overflow.
    if exponent.unsigned_abs() > 400 {
        return None;
    }
    let scale = i64::try_from(fraction.len()).ok()?.checked_sub(exponent)?;
    let (digits, scale) = if scale < 0 {
        (format!("{digits}{}", "0".repeat((-scale) as usize)), 0usize)
    } else {
        (digits, scale as usize)
    };
    let digits = if digits.len() <= scale {
        format!("{}{digits}", "0".repeat(scale - digits.len() + 1))
    } else {
        digits
    };
    let (int_part, frac_part) = digits.split_at(digits.len() - scale);
    let int_part = int_part.trim_start_matches('0');
    let int_part = if int_part.is_empty() { "0" } else { int_part };

    // A decimal holds 28-29 significant digits; anything wider overflows and is not a number.
    if int_part.len() > 29 {
        return None;
    }
    let is_zero = int_part == "0" && frac_part.bytes().all(|b| b == b'0');
    let mut out = String::new();
    if negative && !is_zero {
        out.push('-');
    }
    out.push_str(int_part);
    if !frac_part.is_empty() {
        out.push('.');
        out.push_str(frac_part);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDialect;
    use gogosql_abstractions::{QueryJoin, QueryJoinCondition, QuerySort, SplitterOptions};

    fn source(name: &str, schema: Option<&str>, alias: &str) -> QuerySource {
        QuerySource {
            name: name.into(),
            schema_name: schema.map(Into::into),
            catalog_name: None,
            alias: alias.into(),
        }
    }

    fn base() -> SelectQuery {
        SelectQuery {
            from: Some(source("people", None, "t1")),
            ..SelectQuery::default()
        }
    }

    fn projection(
        alias: &str,
        column: &str,
        aggregate: AggregateFunction,
        output: Option<&str>,
    ) -> QueryProjection {
        QueryProjection {
            alias: alias.into(),
            column: column.into(),
            aggregate,
            output_alias: output.map(Into::into),
        }
    }

    fn filter(
        column: &str,
        operator: FilterOperator,
        value: Option<&str>,
        kind: QueryValueKind,
        is_or: bool,
    ) -> QueryFilter {
        QueryFilter {
            alias: "t1".into(),
            column: column.into(),
            operator,
            value: value.map(Into::into),
            value_kind: kind,
            is_or,
        }
    }

    fn text_filter(column: &str, operator: FilterOperator, value: &str) -> QueryFilter {
        filter(column, operator, Some(value), QueryValueKind::Text, false)
    }

    fn sort(column: &str, descending: bool) -> QuerySort {
        QuerySort {
            alias: "t1".into(),
            column: column.into(),
            descending,
        }
    }

    fn join(kind: JoinKind, more: Vec<QueryJoinCondition>) -> QueryJoin {
        QueryJoin {
            kind,
            source: source("pets", None, "t2"),
            left_alias: "t1".into(),
            left_column: "id".into(),
            right_column: "owner_id".into(),
            more_conditions: more,
        }
    }

    fn sql(query: &SelectQuery) -> String {
        write(&TestDialect::ansi(), query)
    }

    #[test]
    fn having_on_star_is_count_only() {
        let star = |aggregate| SelectQuery {
            having: vec![QueryHaving {
                aggregate,
                filter: QueryFilter {
                    alias: String::new(),
                    column: String::new(),
                    ..filter(
                        "",
                        FilterOperator::GreaterThan,
                        Some("1000"),
                        QueryValueKind::Number,
                        false,
                    )
                },
            }],
            ..base()
        };
        let counted = try_write(&TestDialect::ansi(), &star(AggregateFunction::Count)).unwrap();
        assert!(counted.contains("COUNT(*) > 1000"), "{counted}");
        assert_eq!(
            try_write(&TestDialect::ansi(), &star(AggregateFunction::Sum)),
            Err(WriteError::StarAggregate(AggregateFunction::Sum))
        );
    }

    #[test]
    fn huge_exponents_are_not_numbers() {
        assert_eq!(normalize_number("1e9999999999"), None);
        assert_eq!(normalize_number("1e-9223372036854775808"), None);
        assert_eq!(normalize_number("1e3").as_deref(), Some("1000"));
    }

    #[test]
    fn in_lists_keep_commas_inside_quotes() {
        let values =
            |raw: &str| -> Vec<String> { split_list(raw).into_iter().map(|(v, _)| v).collect() };
        assert_eq!(values("'a,b', c ,\"d\"\"e\""), vec!["a,b", "c", "d\"e"]);
        assert_eq!(values("x, y"), vec!["x", "y"]);
        assert_eq!(
            split_list("'', x,"),
            vec![
                (String::new(), true),
                ("x".to_string(), false),
                (String::new(), false)
            ]
        );
    }

    #[test]
    fn a_query_with_no_source_writes_nothing() {
        assert_eq!(sql(&SelectQuery::default()), "");
    }

    #[test]
    fn a_query_with_no_projection_selects_every_column() {
        assert_eq!(sql(&base()), "SELECT *\nFROM \"people\" AS \"t1\";");
    }

    #[test]
    fn every_name_is_quoted_by_the_dialect() {
        let query = SelectQuery {
            from: Some(source("order", Some("public"), "t1")),
            projections: vec![projection("t1", "select", AggregateFunction::None, None)],
            ..base()
        };
        let text = sql(&query);
        assert!(text.contains("\"public\".\"order\" AS \"t1\""));
        assert!(text.contains("\"t1\".\"select\""));
    }

    #[test]
    fn a_projection_can_be_renamed() {
        let query = SelectQuery {
            projections: vec![projection(
                "t1",
                "name",
                AggregateFunction::None,
                Some("full_name"),
            )],
            ..base()
        };
        assert!(sql(&query).contains("\"t1\".\"name\" AS \"full_name\""));
    }

    #[test]
    fn a_join_names_both_sides_explicitly() {
        let query = SelectQuery {
            joins: vec![join(JoinKind::Left, vec![])],
            ..base()
        };
        assert!(
            sql(&query)
                .contains("LEFT JOIN \"pets\" AS \"t2\" ON \"t1\".\"id\" = \"t2\".\"owner_id\"")
        );
        let query = SelectQuery {
            joins: vec![join(JoinKind::Cross, vec![])],
            ..base()
        };
        assert!(sql(&query).ends_with("CROSS JOIN \"pets\" AS \"t2\";"));
    }

    #[test]
    fn a_join_can_match_several_pairs_of_columns() {
        let more = vec![QueryJoinCondition {
            left_alias: "t1".into(),
            left_column: "region".into(),
            right_column: "region".into(),
        }];
        let query = SelectQuery {
            joins: vec![join(JoinKind::Inner, more)],
            ..base()
        };
        assert!(sql(&query).contains(
            "ON \"t1\".\"id\" = \"t2\".\"owner_id\" AND \"t1\".\"region\" = \"t2\".\"region\""
        ));
    }

    #[test]
    fn mysql_gets_an_escape_clause_it_can_parse() {
        let query = SelectQuery {
            filters: vec![text_filter("name", FilterOperator::Contains, "50%")],
            ..base()
        };
        let text = write(&TestDialect::mysql(), &query);
        assert!(text.contains(r"LIKE '%50\\%%' ESCAPE '\\'"), "{text}");
    }

    #[test]
    fn sql_server_treats_a_bracket_in_a_filter_value_as_text() {
        let query = SelectQuery {
            filters: vec![text_filter("name", FilterOperator::Contains, "[x]")],
            ..base()
        };
        let text = write(&TestDialect::sqlserver(), &query);
        assert!(text.contains(r"N'%\[x]%' ESCAPE N'\'"), "{text}");
    }

    #[test]
    fn a_column_from_a_source_the_query_does_not_have_is_refused() {
        let query = SelectQuery {
            projections: vec![projection("t9", "name", AggregateFunction::None, None)],
            ..base()
        };
        let error = try_write(&TestDialect::ansi(), &query).unwrap_err();
        assert_eq!(error, WriteError::UnknownAlias("t9".into()));
        assert_eq!(sql(&query), "");
    }

    #[test]
    fn a_filter_value_is_escaped_rather_than_pasted_in() {
        let query = SelectQuery {
            filters: vec![text_filter("name", FilterOperator::Equals, "O'Brien")],
            ..base()
        };
        assert!(sql(&query).contains("\"t1\".\"name\" = 'O''Brien'"));
        let query = SelectQuery {
            filters: vec![text_filter(
                "name",
                FilterOperator::Equals,
                "x'; DROP TABLE people;--",
            )],
            ..base()
        };
        let text = sql(&query);
        assert!(!text.contains("DROP TABLE people;--\n"));
        assert!(text.contains("'x''; DROP TABLE people;--'"));
    }

    #[test]
    fn a_number_is_written_as_a_number_and_anything_else_as_text() {
        let number = |value: &str| {
            let query = SelectQuery {
                filters: vec![filter(
                    "id",
                    FilterOperator::GreaterThan,
                    Some(value),
                    QueryValueKind::Number,
                    false,
                )],
                ..base()
            };
            sql(&query)
        };
        assert!(number("41").contains("\"t1\".\"id\" > 41"));
        assert!(number(" +1.50 ").contains("> 1.50;"));
        assert!(number("1e3").contains("> 1000;"));
        assert!(number("-2.5E-2").contains("> -0.025;"));
        assert!(number("1 OR 1=1").contains("'1 OR 1=1'"));
        assert!(number("0x10").contains("'0x10'"));
    }

    #[test]
    fn an_expression_is_passed_through_because_the_user_asked_for_it() {
        let query = SelectQuery {
            filters: vec![filter(
                "created",
                FilterOperator::GreaterOrEqual,
                Some("CURRENT_DATE"),
                QueryValueKind::Expression,
                false,
            )],
            ..base()
        };
        assert!(sql(&query).contains("\"t1\".\"created\" >= CURRENT_DATE"));
    }

    #[test]
    fn wildcards_are_matched_literally_and_anchored() {
        let like = |operator, value: &str| {
            sql(&SelectQuery {
                filters: vec![text_filter("name", operator, value)],
                ..base()
            })
        };
        assert!(like(FilterOperator::Contains, "100%").contains(r"LIKE '%100\%%' ESCAPE '\'"));
        assert!(like(FilterOperator::StartsWith, "A").contains("LIKE 'A%'"));
        assert!(like(FilterOperator::EndsWith, "A").contains("LIKE '%A'"));
    }

    #[test]
    fn null_checks_and_lists() {
        let query = SelectQuery {
            filters: vec![filter(
                "city",
                FilterOperator::IsNull,
                None,
                QueryValueKind::Text,
                false,
            )],
            ..base()
        };
        assert!(sql(&query).contains("\"t1\".\"city\" IS NULL;"));
        let query = SelectQuery {
            filters: vec![text_filter("name", FilterOperator::In, "Ada, Gr'ace")],
            ..base()
        };
        assert!(sql(&query).contains("IN ('Ada', 'Gr''ace')"));
        let query = SelectQuery {
            filters: vec![text_filter("name", FilterOperator::In, "  ")],
            ..base()
        };
        assert!(sql(&query).contains("IN (NULL)"));
    }

    #[test]
    fn conditions_are_joined_with_what_each_one_asks_for() {
        let query = SelectQuery {
            filters: vec![
                filter(
                    "name",
                    FilterOperator::Equals,
                    Some("Ada"),
                    QueryValueKind::Text,
                    true,
                ),
                filter(
                    "city",
                    FilterOperator::Equals,
                    Some("London"),
                    QueryValueKind::Text,
                    true,
                ),
                filter(
                    "id",
                    FilterOperator::GreaterThan,
                    Some("1"),
                    QueryValueKind::Number,
                    false,
                ),
            ],
            ..base()
        };
        let text = sql(&query);
        assert!(text.contains("WHERE \"t1\".\"name\" = 'Ada'"));
        assert!(text.contains("\n   OR \"t1\".\"city\" = 'London'"));
        assert!(text.contains("\n  AND \"t1\".\"id\" > 1"));
    }

    #[test]
    fn an_aggregate_groups_by_every_column_that_is_not_one() {
        let query = SelectQuery {
            projections: vec![
                projection("t1", "city", AggregateFunction::None, None),
                projection("t1", "id", AggregateFunction::Count, Some("people")),
            ],
            ..base()
        };
        let text = sql(&query);
        assert!(text.contains("COUNT(\"t1\".\"id\") AS \"people\""));
        assert!(text.contains("GROUP BY \"t1\".\"city\""));
        let query = SelectQuery {
            projections: vec![projection("t1", "id", AggregateFunction::Count, None)],
            ..base()
        };
        assert!(!sql(&query).contains("GROUP BY"));
    }

    #[test]
    fn sorting_keeps_the_order_it_was_given_in() {
        let query = SelectQuery {
            sorts: vec![sort("city", false), sort("name", true)],
            ..base()
        };
        assert!(sql(&query).contains("ORDER BY \"t1\".\"city\" ASC, \"t1\".\"name\" DESC"));
    }

    #[test]
    fn distinct_and_each_engines_row_limit() {
        let query = SelectQuery {
            is_distinct: true,
            row_limit: Some(100),
            ..base()
        };
        let text = sql(&query);
        assert!(text.starts_with("SELECT DISTINCT"));
        assert!(text.contains("LIMIT 100"));

        let query = SelectQuery {
            row_limit: Some(10),
            ..base()
        };
        assert!(write(&TestDialect::sqlserver(), &query).contains("SELECT TOP (10)"));
        assert!(write(&TestDialect::oracle(), &query).contains("FETCH FIRST 10 ROWS ONLY"));
    }

    #[test]
    fn oracle_names_a_table_alias_without_as_and_takes_no_semicolon() {
        let text = write(&TestDialect::oracle(), &base());
        assert!(text.contains("FROM \"people\" \"t1\""));
        assert!(!text.contains("AS \"t1\""));
        assert!(!text.ends_with(';'));
    }

    #[test]
    fn mysql_quotes_with_its_own_characters() {
        assert!(write(&TestDialect::mysql(), &base()).contains("`people` AS `t1`"));
    }

    #[test]
    fn only_selects_are_ever_produced() {
        let query = SelectQuery {
            projections: vec![projection("t1", "name", AggregateFunction::None, None)],
            filters: vec![filter(
                "id",
                FilterOperator::Equals,
                Some("1"),
                QueryValueKind::Number,
                false,
            )],
            sorts: vec![sort("name", false)],
            row_limit: Some(5),
            ..base()
        };
        let text = sql(&query);
        assert!(text.starts_with("SELECT "));
        assert_eq!(
            crate::splitter::split(&text, &SplitterOptions::ansi()).len(),
            1
        );
    }
}
