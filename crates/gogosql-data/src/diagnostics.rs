//! Turning driver failures into user-facing details.
//!
//! Chain of Responsibility: every [`ExceptionTranslator`] either answers or passes; a
//! [`TranslatorChain`] asks them in ascending [`ExceptionTranslator::order`] and the first answer
//! wins. Engines add their own links (through `DatabaseProvider::exception_translators`) in front
//! of the generic [`DbExceptionTranslator`], which answers for any [`GgsError::Database`].

use gogosql_abstractions::{
    CorrelationId, ErrorDetail, ErrorSeverity, ExceptionTranslator, GgsError,
};
use std::sync::Arc;

/// Chooses remediation keys from what the engine reported: `(sql_state, engine_code)`.
pub type RemediationRule = fn(Option<&str>, Option<&str>) -> Vec<&'static str>;

/// Translates [`GgsError::Database`] into `Error_DatabaseFailure`, keeping the SQLSTATE and the
/// engine's own error code so a support conversation can start from a code rather than a
/// screenshot.
///
/// The generic instance (order 100, code `GGS-DB-0001`) is what every session falls back to; an
/// engine builds its own instance with [`DbExceptionTranslator::engine`] to stamp its code
/// (`GGS-PG-0001`, `GGS-MSSQL-0001`, ...) and its remediation hints, ordered before the generic one.
#[derive(Clone)]
pub struct DbExceptionTranslator {
    order: i32,
    code: &'static str,
    remediation: Option<RemediationRule>,
}

impl Default for DbExceptionTranslator {
    fn default() -> Self {
        Self {
            order: 100,
            code: "GGS-DB-0001",
            remediation: None,
        }
    }
}

impl DbExceptionTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    /// An engine-specific link: answers before the generic one (order 10) and stamps its own code.
    pub fn engine(code: &'static str, remediation: RemediationRule) -> Self {
        Self {
            order: 10,
            code,
            remediation: Some(remediation),
        }
    }

    pub fn with_order(mut self, order: i32) -> Self {
        self.order = order;
        self
    }
}

impl ExceptionTranslator for DbExceptionTranslator {
    fn order(&self) -> i32 {
        self.order
    }

    fn try_translate(&self, error: &GgsError, correlation: CorrelationId) -> Option<ErrorDetail> {
        let GgsError::Database {
            message,
            sql_state,
            engine_code,
            position,
        } = error
        else {
            return None;
        };
        let sql_state = sql_state.as_deref().filter(|s| !s.is_empty());
        // Some drivers report "0" for "no code".
        let engine_code = engine_code
            .as_deref()
            .filter(|c| !c.is_empty() && *c != "0");
        let mut detail = ErrorDetail::new("Error_DatabaseFailure")
            .arg(message)
            .code(self.code)
            .severity(ErrorSeverity::Error)
            .technical(message.clone());
        detail.correlation_id = correlation;
        detail.sql_state = sql_state.map(str::to_string);
        detail.engine_error_code = engine_code.map(str::to_string);
        // Drivers report a zero-based offset inside the statement; the executor makes it absolute.
        detail.statement_offset = *position;
        if let Some(rule) = self.remediation {
            detail.remediation_keys = rule(sql_state, engine_code)
                .into_iter()
                .map(str::to_string)
                .collect();
        }
        Some(detail)
    }
}

/// Passes an already described failure through unchanged, stamping the correlation id. First in
/// every chain: a detail someone wrote deliberately must not be rewritten as a generic failure.
pub struct DetailedErrorTranslator;

impl ExceptionTranslator for DetailedErrorTranslator {
    fn order(&self) -> i32 {
        i32::MIN
    }

    fn try_translate(&self, error: &GgsError, correlation: CorrelationId) -> Option<ErrorDetail> {
        match error {
            GgsError::Detailed(detail) => {
                let mut detail = (**detail).clone();
                if detail.correlation_id.is_empty() {
                    detail.correlation_id = correlation;
                }
                Some(detail)
            }
            _ => None,
        }
    }
}

/// The code of a failure no link of the chain described (an I/O or driver error).
pub const STATEMENT_FAILED_CODE: &str = "GGS-DB-0002";

/// Chain of Responsibility over translators, consulted in ascending order.
#[derive(Clone, Default)]
pub struct TranslatorChain {
    links: Vec<Arc<dyn ExceptionTranslator>>,
}

impl TranslatorChain {
    pub fn new(mut links: Vec<Arc<dyn ExceptionTranslator>>) -> Self {
        links.sort_by_key(|l| l.order());
        Self { links }
    }

    /// The chain a session uses: the passthrough for described errors, the engine's own links,
    /// then the generic database translator.
    pub fn for_engine(engine_links: Vec<Arc<dyn ExceptionTranslator>>) -> Self {
        let mut links: Vec<Arc<dyn ExceptionTranslator>> = vec![
            Arc::new(DetailedErrorTranslator),
            Arc::new(DbExceptionTranslator::new()),
        ];
        links.extend(engine_links);
        Self::new(links)
    }

    pub fn push(&mut self, link: Arc<dyn ExceptionTranslator>) {
        self.links.push(link);
        self.links.sort_by_key(|l| l.order());
    }

    /// The first link's answer, if any link answers.
    pub fn try_translate(
        &self,
        error: &GgsError,
        correlation: CorrelationId,
    ) -> Option<ErrorDetail> {
        self.links
            .iter()
            .find_map(|l| l.try_translate(error, correlation))
    }

    /// The first answer, or `Error_StatementFailed` carrying the raw message when nobody answers.
    pub fn translate_statement_failure(&self, error: &GgsError) -> ErrorDetail {
        let correlation = CorrelationId::new();
        self.try_translate(error, correlation).unwrap_or_else(|| {
            let mut detail = ErrorDetail::new("Error_StatementFailed")
                .arg(error.to_string())
                .code(STATEMENT_FAILED_CODE)
                .severity(ErrorSeverity::Error)
                .technical(error.to_string());
            detail.correlation_id = correlation;
            detail
        })
    }
}

impl ExceptionTranslator for TranslatorChain {
    fn order(&self) -> i32 {
        self.links.first().map_or(i32::MAX, |l| l.order())
    }

    fn try_translate(&self, error: &GgsError, correlation: CorrelationId) -> Option<ErrorDetail> {
        TranslatorChain::try_translate(self, error, correlation)
    }
}

// ---- error positions ---------------------------------------------------------------------------

/// The first quoted name in an engine message (`near 'x'`, `name 'x'`, `"x"`), used to find the
/// exact place of an error on engines that report only a line.
pub fn quoted_in_message(message: &str) -> Option<&str> {
    for quote in ['\'', '"'] {
        let mut parts = message.split(quote);
        parts.next()?;
        if let Some(inner) = parts.next()
            && parts.next().is_some()
            && !inner.trim().is_empty()
        {
            return Some(inner);
        }
    }
    None
}

/// The one-based line an engine reported in its message as `at line N` (MySQL, MariaDB).
pub fn line_in_message(message: &str) -> Option<usize> {
    let lower = message.to_ascii_lowercase();
    let at = lower.rfind("at line ")?;
    let digits: String = lower[at + 8..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok().filter(|n| *n > 0)
}

/// A zero-based byte offset inside `sql` for an error reported on one-based `line`: where
/// `near` first appears on that line (or from it onwards), else the line's first non-blank
/// character. `None` when the statement has no such line.
pub fn offset_from_line(sql: &str, line: usize, near: Option<&str>) -> Option<usize> {
    if line == 0 {
        return None;
    }
    let mut start = 0usize;
    for (index, text) in sql.split_inclusive('\n').enumerate() {
        if index + 1 == line {
            let rest = &sql[start..];
            if let Some(near) = near.map(str::trim).filter(|n| !n.is_empty()) {
                // The quoted text may be the start of a longer fragment (MySQL quotes the rest).
                let probe: String = near.chars().take(40).collect();
                if let Some(found) = rest.find(probe.as_str()) {
                    return Some(start + found);
                }
                let first = probe.split_whitespace().next().unwrap_or_default();
                if !first.is_empty()
                    && let Some(found) = rest.find(first)
                {
                    return Some(start + found);
                }
            }
            let blank = text.len() - text.trim_start().len();
            return Some(start + blank.min(text.trim_end().len()));
        }
        start += text.len();
    }
    None
}

/// The `LINE n: text` / `^` pair some engines append to a message (DuckDB), as a one-based line
/// and a zero-based char column inside that line. The column is dropped when the engine
/// shortened the quoted line (it starts with `...`).
pub fn caret_in_message(message: &str) -> Option<(usize, Option<usize>)> {
    let mut lines = message.lines();
    while let Some(text) = lines.next() {
        let Some(rest) = text.trim_start().strip_prefix("LINE ") else {
            continue;
        };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let line: usize = digits.parse().ok().filter(|n| *n > 0)?;
        let prefix = text.len() - rest.len() + digits.len() + 2;
        let shortened = text.get(prefix..).is_some_and(|t| t.starts_with("..."));
        let column = lines
            .next()
            .and_then(|caret| caret.find('^'))
            .and_then(|c| c.checked_sub(prefix))
            .filter(|_| !shortened);
        return Some((line, column));
    }
    None
}

/// A byte offset in `sql` for a one-based line and zero-based char column.
pub fn offset_from_line_column(sql: &str, line: usize, column: usize) -> Option<usize> {
    let mut start = 0usize;
    for (index, text) in sql.split_inclusive('\n').enumerate() {
        if index + 1 == line {
            let within = text
                .char_indices()
                .nth(column)
                .map_or(text.trim_end().len(), |(b, _)| b);
            return Some(start + within);
        }
        start += text.len();
    }
    None
}

#[cfg(test)]
mod position_tests {
    use super::*;

    #[test]
    fn finds_the_quoted_name_and_the_line() {
        let m = "You have an error in your SQL syntax; check the manual near 'FORM t' at line 2";
        assert_eq!(quoted_in_message(m), Some("FORM t"));
        assert_eq!(line_in_message(m), Some(2));
        assert_eq!(
            quoted_in_message("Invalid object name 'dbo.nope'."),
            Some("dbo.nope")
        );
        assert_eq!(quoted_in_message("no quotes"), None);
        assert_eq!(line_in_message("no line"), None);
    }

    #[test]
    fn reads_the_caret_of_a_message() {
        let m = "Parser Error: syntax error at or near \"FORM\"\n\nLINE 2: FORM t\n        ^";
        assert_eq!(caret_in_message(m), Some((2, Some(0))));
        let short = "Catalog Error: x\nLINE 1: ...very long\n                  ^";
        assert_eq!(caret_in_message(short), Some((1, None)));
        assert_eq!(caret_in_message("plain"), None);
        assert_eq!(offset_from_line_column("SELECT 1\nFORM t", 2, 0), Some(9));
        assert_eq!(offset_from_line_column("SELECT 1", 1, 7), Some(7));
    }

    #[test]
    fn turns_a_line_into_an_offset() {
        let sql = "SELECT a\n  FORM t\nWHERE x";
        assert_eq!(offset_from_line(sql, 2, Some("FORM t")), Some(11));
        assert_eq!(offset_from_line(sql, 2, None), Some(11));
        assert_eq!(offset_from_line(sql, 3, Some("missing")), Some(18));
        assert_eq!(offset_from_line(sql, 9, None), None);
        assert_eq!(offset_from_line(sql, 0, None), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pg_rules(state: Option<&str>, _code: Option<&str>) -> Vec<&'static str> {
        match state {
            Some("42P01") => vec!["Remediation_CheckObjectName"],
            _ => vec![],
        }
    }

    #[test]
    fn a_database_error_keeps_its_codes() {
        let err = GgsError::Database {
            message: "boom".into(),
            sql_state: Some("23505".into()),
            engine_code: Some("0".into()),
            position: Some(4),
        };
        let d = TranslatorChain::for_engine(vec![]).translate_statement_failure(&err);
        assert_eq!(d.message_key, "Error_DatabaseFailure");
        assert_eq!(d.code.as_deref(), Some("GGS-DB-0001"));
        assert_eq!(d.sql_state.as_deref(), Some("23505"));
        assert_eq!(d.engine_error_code, None);
        assert_eq!(d.statement_offset, Some(4));
        assert_eq!(d.message_arguments, vec!["boom".to_string()]);
    }

    #[test]
    fn an_engine_link_answers_before_the_generic_one() {
        let chain = TranslatorChain::for_engine(vec![Arc::new(DbExceptionTranslator::engine(
            "GGS-PG-0001",
            pg_rules,
        ))]);
        let err = GgsError::Database {
            message: "no table".into(),
            sql_state: Some("42P01".into()),
            engine_code: None,
            position: None,
        };
        let d = chain.translate_statement_failure(&err);
        assert_eq!(d.code.as_deref(), Some("GGS-PG-0001"));
        assert_eq!(
            d.remediation_keys,
            vec!["Remediation_CheckObjectName".to_string()]
        );
    }

    #[test]
    fn anything_else_falls_back_to_statement_failed() {
        let d = TranslatorChain::for_engine(vec![])
            .translate_statement_failure(&GgsError::other("odd"));
        assert_eq!(d.message_key, "Error_StatementFailed");
        assert_eq!(d.message_arguments, vec!["odd".to_string()]);
        assert_eq!(d.code.as_deref(), Some(STATEMENT_FAILED_CODE));
    }

    #[test]
    fn a_described_error_passes_through() {
        let d = TranslatorChain::for_engine(vec![]).translate_statement_failure(
            &GgsError::detailed(ErrorDetail::new("Error_X").code("GGS-X-0001")),
        );
        assert_eq!(d.message_key, "Error_X");
        assert!(!d.correlation_id.is_empty());
    }
}
