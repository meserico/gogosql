//! Directives written in comments of a script, and the outline of a script.
//!
//! - `-- title: Monthly totals` names the result tab of the statement below it.
//! - `-- chart: bar x=month y=total,count stacked` draws the result as a chart.
//! - `/*csv*/`, `/*json*/`, `/*insert*/`, `/*html*/`, `/*xml*/`, `/*text*/` right after SELECT or
//!   before the statement show the result as text in that format.
//!
//! All of them are read from comments only: a directive never changes what the engine runs.

use crate::tokenizer::{TokenKind, tokenize};
use gogosql_abstractions::{SplitterOptions, StatementInfo};

/// The comment lines just above `start` (a byte offset into `buffer`) and the comments at the
/// start of the statement itself, nearest last.
fn leading_comments<'a>(buffer: &'a str, start: usize, statement: &'a str) -> Vec<&'a str> {
    let mut lines: Vec<&str> = Vec::new();
    let before = &buffer[..start.min(buffer.len())];
    for line in before.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if lines.is_empty() {
                continue;
            }
            break;
        }
        if trimmed.starts_with("--") {
            lines.push(trimmed);
        } else {
            break;
        }
    }
    lines.reverse();
    for line in statement.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("--") {
            lines.push(trimmed);
        } else if !trimmed.is_empty() {
            break;
        }
    }
    lines
}

/// The value of `-- name: value` in the comments leading to a statement.
pub fn directive(buffer: &str, start: usize, statement: &str, name: &str) -> Option<String> {
    leading_comments(buffer, start, statement)
        .into_iter()
        .rev()
        .find_map(|line| {
            let body = line.trim_start_matches('-').trim_start();
            let (key, value) = body.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
                .filter(|v| !v.is_empty())
        })
}

/// The `-- title:` of a statement.
pub fn title(buffer: &str, statement: &StatementInfo) -> Option<String> {
    directive(buffer, statement.start_offset, &statement.text, "title")
}

/// The kinds of chart a directive can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ChartKind {
    Line,
    #[default]
    Bar,
    Area,
    Pie,
    Scatter,
}

impl ChartKind {
    pub const ALL: [ChartKind; 5] = [
        ChartKind::Bar,
        ChartKind::Line,
        ChartKind::Area,
        ChartKind::Pie,
        ChartKind::Scatter,
    ];
    pub fn parse(word: &str) -> Option<Self> {
        match word.to_ascii_lowercase().as_str() {
            "line" | "lines" => Some(Self::Line),
            "bar" | "bars" | "column" => Some(Self::Bar),
            "area" => Some(Self::Area),
            "pie" | "donut" => Some(Self::Pie),
            "scatter" | "points" => Some(Self::Scatter),
            _ => None,
        }
    }
    pub fn word(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Bar => "bar",
            Self::Area => "area",
            Self::Pie => "pie",
            Self::Scatter => "scatter",
        }
    }
}

/// A chart asked for in a comment.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChartDirective {
    pub kind: ChartKind,
    pub x: Option<String>,
    pub y: Vec<String>,
    pub stacked: bool,
}

impl ChartDirective {
    /// Parses `bar x=month y=total,count stacked`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut words = text.split_whitespace();
        let kind = ChartKind::parse(words.next()?)?;
        let mut chart = ChartDirective {
            kind,
            ..Default::default()
        };
        for word in words {
            if let Some(x) = word.strip_prefix("x=") {
                chart.x = Some(x.to_string()).filter(|s| !s.is_empty());
            } else if let Some(y) = word.strip_prefix("y=") {
                chart.y = y
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            } else if word.eq_ignore_ascii_case("stacked") {
                chart.stacked = true;
            }
        }
        Some(chart)
    }

    /// Writes the directive back as a comment line.
    pub fn to_comment(&self) -> String {
        let mut s = format!("-- chart: {}", self.kind.word());
        if let Some(x) = &self.x {
            s.push_str(&format!(" x={x}"));
        }
        if !self.y.is_empty() {
            s.push_str(&format!(" y={}", self.y.join(",")));
        }
        if self.stacked {
            s.push_str(" stacked");
        }
        s
    }
}

/// The `-- chart:` of a statement.
pub fn chart(buffer: &str, statement: &StatementInfo) -> Option<ChartDirective> {
    directive(buffer, statement.start_offset, &statement.text, "chart")
        .and_then(|t| ChartDirective::parse(&t))
}

/// A result shown as text in a format, asked for by a `/*format*/` hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FormatHint {
    Csv,
    Json,
    Insert,
    Html,
    Xml,
    Text,
    Delimited,
}

impl FormatHint {
    fn parse(word: &str) -> Option<Self> {
        match word.trim().to_ascii_lowercase().as_str() {
            "csv" => Some(Self::Csv),
            "json" => Some(Self::Json),
            "insert" => Some(Self::Insert),
            "html" => Some(Self::Html),
            "xml" => Some(Self::Xml),
            "text" | "fixed" => Some(Self::Text),
            "delimited" | "tsv" => Some(Self::Delimited),
            _ => None,
        }
    }
}

/// The format hint of a statement: a `/*word*/` comment among its first tokens (before the
/// first word or right after the leading SELECT).
pub fn format_hint(statement: &str, options: Option<&SplitterOptions>) -> Option<FormatHint> {
    let mut significant = 0;
    for token in tokenize(statement, options) {
        match token.kind {
            TokenKind::Whitespace => {}
            TokenKind::Comment => {
                if let Some(body) = token
                    .text
                    .strip_prefix("/*")
                    .and_then(|b| b.strip_suffix("*/"))
                    && let Some(hint) = FormatHint::parse(body)
                {
                    return Some(hint);
                }
            }
            _ => {
                significant += 1;
                if significant > 1 {
                    return None;
                }
            }
        }
    }
    None
}

/// What an outline entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutlineKind {
    Statement,
    Cte,
}

/// One entry of a script's outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineItem {
    pub kind: OutlineKind,
    pub label: String,
    /// Byte offsets of the entry in the buffer.
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub children: Vec<OutlineItem>,
}

/// The outline of a script: one entry per statement (its verb and the object it targets) with
/// its CTEs below it.
pub fn outline(
    statements: &[StatementInfo],
    options: Option<&SplitterOptions>,
) -> Vec<OutlineItem> {
    statements
        .iter()
        .map(|statement| {
            let tokens: Vec<_> = tokenize(&statement.text, options)
                .into_iter()
                .filter(|t| t.is_significant())
                .collect();
            let words: Vec<String> = tokens.iter().take(6).map(|t| t.text.to_string()).collect();
            let mut children = Vec::new();
            // CTEs: WITH name AS ( … ), name AS ( … )
            if words
                .first()
                .is_some_and(|w| w.eq_ignore_ascii_case("WITH"))
            {
                let mut depth = 0i32;
                let mut i = 1;
                while i < tokens.len() {
                    let t = &tokens[i];
                    match t.text {
                        "(" => depth += 1,
                        ")" => depth -= 1,
                        _ => {}
                    }
                    if depth == 0
                        && matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
                        && !t.text.eq_ignore_ascii_case("RECURSIVE")
                        && tokens
                            .get(i + 1)
                            .is_some_and(|n| n.text.eq_ignore_ascii_case("AS") || n.text == "(")
                        && (i == 1
                            || tokens[i - 1].text == ","
                            || tokens[i - 1].text.eq_ignore_ascii_case("RECURSIVE"))
                    {
                        let start = statement.start_offset + t.start;
                        children.push(OutlineItem {
                            kind: OutlineKind::Cte,
                            label: t.text.to_string(),
                            start,
                            end: start + t.text.len(),
                            line: statement.start_line
                                + statement.text[..t.start].matches('\n').count(),
                            children: Vec::new(),
                        });
                    }
                    if depth == 0
                        && t.kind == TokenKind::Word
                        && i > 1
                        && matches!(
                            t.text.to_ascii_uppercase().as_str(),
                            "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "MERGE"
                        )
                        && tokens[i - 1].text == ")"
                    {
                        break;
                    }
                    i += 1;
                }
            }
            OutlineItem {
                kind: OutlineKind::Statement,
                label: summary(&tokens.iter().map(|t| t.text).collect::<Vec<_>>()),
                start: statement.start_offset,
                end: statement.start_offset + statement.length,
                line: statement.start_line,
                children,
            }
        })
        .collect()
}

/// "SELECT … FROM orders", "INSERT INTO orders", "CREATE TABLE t".
fn summary(words: &[&str]) -> String {
    let upper: Vec<String> = words.iter().map(|w| w.to_ascii_uppercase()).collect();
    let first = upper.first().cloned().unwrap_or_default();
    let after = |keyword: &str| {
        upper
            .iter()
            .position(|w| w == keyword)
            .and_then(|i| words.get(i + 1))
            .map(|s| s.to_string())
    };
    let object = |from: usize| -> String {
        let mut name = String::new();
        let mut i = from;
        while let Some(w) = words.get(i) {
            if name.is_empty() || *w == "." || name.ends_with('.') {
                name.push_str(w);
                i += 1;
            } else {
                break;
            }
        }
        name
    };
    match first.as_str() {
        "SELECT" | "WITH" => match after("FROM") {
            Some(_) => {
                let i = upper.iter().position(|w| w == "FROM").unwrap_or(0) + 1;
                format!("{first} … FROM {}", object(i))
            }
            None => first,
        },
        "INSERT" => format!("INSERT INTO {}", object(2)),
        "UPDATE" => format!("UPDATE {}", object(1)),
        "DELETE" => {
            let i = upper
                .iter()
                .position(|w| w == "FROM")
                .map(|i| i + 1)
                .unwrap_or(1);
            format!("DELETE FROM {}", object(i))
        }
        "CREATE" | "ALTER" | "DROP" => {
            let mut i = 1;
            while upper.get(i).is_some_and(|w| {
                matches!(
                    w.as_str(),
                    "OR" | "REPLACE"
                        | "TEMP"
                        | "TEMPORARY"
                        | "UNIQUE"
                        | "MATERIALIZED"
                        | "IF"
                        | "NOT"
                        | "EXISTS"
                )
            }) {
                i += 1;
            }
            let kind = upper.get(i).cloned().unwrap_or_default();
            i += 1;
            while upper
                .get(i)
                .is_some_and(|w| matches!(w.as_str(), "IF" | "NOT" | "EXISTS"))
            {
                i += 1;
            }
            format!("{first} {kind} {}", object(i))
        }
        _ => words.iter().take(3).copied().collect::<Vec<_>>().join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(text: &str, start: usize) -> StatementInfo {
        StatementInfo {
            index: 0,
            text: text.into(),
            start_offset: start,
            length: text.len(),
            start_line: 1,
            kind: Default::default(),
        }
    }

    #[test]
    fn reads_the_title_above_a_statement() {
        let buffer = "-- title: Totals\nselect 1";
        assert_eq!(
            title(buffer, &st("select 1", 17)).as_deref(),
            Some("Totals")
        );
        assert_eq!(title("select 1", &st("select 1", 0)), None);
    }

    #[test]
    fn parses_a_chart_directive() {
        let c = ChartDirective::parse("bar x=month y=a,b stacked").unwrap();
        assert_eq!(c.kind, ChartKind::Bar);
        assert_eq!(c.x.as_deref(), Some("month"));
        assert_eq!(c.y, vec!["a", "b"]);
        assert!(c.stacked);
        assert_eq!(c.to_comment(), "-- chart: bar x=month y=a,b stacked");
    }

    #[test]
    fn finds_a_format_hint() {
        assert_eq!(
            format_hint("select /*csv*/ * from t", None),
            Some(FormatHint::Csv)
        );
        assert_eq!(
            format_hint("/*json*/ select 1", None),
            Some(FormatHint::Json)
        );
        assert_eq!(format_hint("select a /*csv*/ from t", None), None);
    }

    #[test]
    fn outlines_statements_and_ctes() {
        let sql = "with a as (select 1), b as (select 2) select * from a";
        let items = outline(&[st(sql, 0)], None);
        assert_eq!(items[0].label, "WITH … FROM a");
        let ctes: Vec<_> = items[0].children.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(ctes, vec!["a", "b"]);
        let items = outline(&[st("insert into s.t values (1)", 0)], None);
        assert_eq!(items[0].label, "INSERT INTO s.t");
    }
}
