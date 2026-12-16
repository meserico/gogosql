//! Which statement of a batch each of its results came from. The server runs a batch as one unit
//! and never says it; knowing it lets a grid be edited, read further and exported on its own.

use gogosql_abstractions::StatementInfo;
use gogosql_sql::Dialect;
use gogosql_sql::tokenizer::{TokenKind, Tokens};

/// Words after which a statement of the batch may not run, or may run more than once.
const FLOW: &[&str] = &["RETURN", "GOTO", "THROW", "WHILE"];

/// The statement behind each of the `sets` result sets of a batch that ran to its end, when
/// that is certain. Every plain query returns at least one set, so as many sets as plain
/// queries means exactly one each and none from the rest. Control flow (a query may not have
/// run) and local variables (a query means nothing on its own) leave it open.
pub(super) fn owners<'a>(
    parts: &'a [StatementInfo],
    sets: usize,
    dialect: &dyn Dialect,
) -> Option<Vec<&'a StatementInfo>> {
    if parts.iter().any(|p| depends_on_batch(&p.text, dialect)) {
        return None;
    }
    let queries: Vec<_> = parts
        .iter()
        .filter(|p| super::cursor_eligible(p, dialect))
        .collect();
    (queries.len() == sets).then_some(queries)
}

fn depends_on_batch(text: &str, dialect: &dyn Dialect) -> bool {
    let mut words = Tokens::new(text, Some(dialect.splitter_options()))
        .filter(|t| t.kind == TokenKind::Word)
        .map(|t| t.text)
        .peekable();
    while let Some(word) = words.next() {
        let local = word.starts_with('@') && !word.starts_with("@@");
        let block = word.eq_ignore_ascii_case("BEGIN")
            && !words.peek().is_some_and(|next| {
                ["TRAN", "TRANSACTION"]
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(next))
            });
        if local || block || FLOW.iter().any(|f| f.eq_ignore_ascii_case(word)) {
            return true;
        }
    }
    false
}

/// The statement of the batch holding the byte `offset` of the script.
pub(super) fn part_at(parts: &[StatementInfo], offset: usize) -> Option<&StatementInfo> {
    parts.iter().rev().find(|p| p.start_offset <= offset)
}
