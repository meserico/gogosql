//! Statement splitter.
//!
//! Splits a buffer into statements with a single forward scan that tracks the lexical state.
//! Splitting on bare semicolons is wrong in every real editor buffer: a semicolon inside a string
//! literal, a comment, a dollar-quoted function body or the body of a stored routine must not end
//! the statement.

use crate::classifier;
use crate::lex::{byte_at, char_at, is_identifier_char, matches_ci_at, prev_char, prev_index};
use crate::tokenizer::{TokenKind, read_dollar_tag, tokenize};
use gogosql_abstractions::{RoutineBodyRule, SplitterOptions, StatementInfo};

/// The kinds of object whose CREATE carries a body of statements.
const ROUTINE_WORDS: &[&str] = &[
    "PROCEDURE",
    "PROC",
    "FUNCTION",
    "TRIGGER",
    "PACKAGE",
    "EVENT",
];

/// The kinds of object whose CREATE never does, which settle the question early.
const PLAIN_OBJECT_WORDS: &[&str] = &[
    "TABLE",
    "VIEW",
    "INDEX",
    "SEQUENCE",
    "SCHEMA",
    "DATABASE",
    "USER",
    "ROLE",
    "LOGIN",
    "SYNONYM",
    "DOMAIN",
    "EXTENSION",
    "MATERIALIZED",
    "CAST",
    "OPERATOR",
    "POLICY",
    "RULE",
    "STATISTICS",
    "SERVER",
    "PUBLICATION",
    "SUBSCRIPTION",
    "TABLESPACE",
    "COLLATION",
    "AGGREGATE",
    "CONSTRAINT",
    "DIRECTORY",
    "PROFILE",
];

/// Splits a buffer into statements, with offsets back into the original text. Each statement is
/// classified with [`crate::classifier::classify`].
pub fn split(sql: &str, options: &SplitterOptions) -> Vec<StatementInfo> {
    let bytes = sql.as_bytes();
    let mut statements = Vec::new();
    let mut start = 0;
    let mut routine_scan: Option<RoutineScan> = None;
    let mut line = 1;
    let mut start_line = 1;
    let mut index = 0;
    let mut delimiter = String::from(";");

    // Tracks whether anything executable has been seen since the last terminator. Without it a
    // buffer holding only comments would be sent to the engine as a statement.
    let mut has_content = false;

    while index < bytes.len() {
        let current = bytes[index];

        if current == b'\n' {
            line += 1;
        }

        if options.supports_delimiter_directive
            && (current == b'D' || current == b'd')
            && let Some((new_delimiter, after_directive)) =
                try_match_delimiter_directive(sql, index)
        {
            add_statement(
                &mut statements,
                sql,
                start,
                index,
                start_line,
                has_content,
                options,
            );
            if after_directive > 0 && bytes[after_directive - 1] == b'\n' {
                line += 1;
            }
            delimiter = new_delimiter;
            index = after_directive;
            start = index;
            start_line = line;
            has_content = false;
            continue;
        }

        if is_line_comment_start(sql, index, options) {
            index = skip_line_comment(sql, index);
            continue;
        }

        if current == b'/' && byte_at(sql, index + 1) == b'*' {
            index = skip_block_comment(
                sql,
                index,
                options.supports_nested_block_comments,
                &mut line,
            );
            continue;
        }

        if current == b'\'' {
            has_content = true;
            index = skip_quoted(
                sql,
                index,
                b'\'',
                honours_backslash(sql, index, options),
                &mut line,
            );
            continue;
        }

        if current == b'"' {
            has_content = true;
            // A backslash never escapes inside a quoted identifier, whatever literals do.
            index = skip_quoted(sql, index, b'"', false, &mut line);
            continue;
        }

        if options.supports_backtick_identifiers && current == b'`' {
            has_content = true;
            index = skip_quoted(sql, index, b'`', false, &mut line);
            continue;
        }

        if options.supports_bracket_identifiers && current == b'[' {
            has_content = true;
            index = skip_bracket_identifier(sql, index, &mut line);
            continue;
        }

        if options.supports_dollar_quoting
            && current == b'$'
            && !is_identifier_char(prev_char(sql, index))
            && let Some(tag) = read_dollar_tag(sql, index)
        {
            has_content = true;
            index = skip_dollar_quoted(sql, index, tag, &mut line);
            continue;
        }

        if let Some(separator) = options.batch_separator_word
            && let Some(after_separator) = try_match_batch_separator(sql, index, separator)
        {
            add_statement(
                &mut statements,
                sql,
                start,
                index,
                start_line,
                has_content,
                options,
            );
            // The separator line ends with the newline it consumed; that line has to be
            // counted, or every statement after a GO reports its errors one line too early.
            if after_separator > 0 && bytes[after_separator - 1] == b'\n' {
                line += 1;
            }
            index = after_separator;
            start = index;
            start_line = line;
            has_content = false;
            continue;
        }

        if bytes[index..].starts_with(delimiter.as_bytes()) {
            // Inside the body of a routine a semicolon ends one of its statements, not the
            // CREATE. Splitting there created a procedure holding half its body and then ran the
            // other half on its own — a DELETE meant for later, executed at once.
            if delimiter == ";"
                && keeps_routine_together(&mut routine_scan, sql, start, index, options)
            {
                index += 1;
                continue;
            }
            add_statement(
                &mut statements,
                sql,
                start,
                index,
                start_line,
                has_content,
                options,
            );
            index += delimiter.len();
            start = index;
            start_line = line;
            has_content = false;
            continue;
        }

        let c = char_at(sql, index).unwrap_or('\0');
        if !c.is_whitespace() {
            has_content = true;
        }
        index += c.len_utf8();
    }

    add_statement(
        &mut statements,
        sql,
        start,
        sql.len(),
        start_line,
        has_content,
        options,
    );
    statements
}

fn add_statement(
    statements: &mut Vec<StatementInfo>,
    sql: &str,
    start: usize,
    end: usize,
    mut start_line: usize,
    has_content: bool,
    options: &SplitterOptions,
) {
    if !has_content {
        return;
    }
    let raw = &sql[start..end];

    // Trim only for the text handed to the engine; the offsets keep pointing at the original
    // buffer so an error can still be highlighted exactly where the user typed it.
    let mut leading = 0;
    for c in raw.chars() {
        if !c.is_whitespace() {
            break;
        }
        if c == '\n' {
            start_line += 1;
        }
        leading += c.len_utf8();
    }
    let text = raw[leading..].trim_end();
    if text.is_empty() {
        return;
    }

    statements.push(StatementInfo {
        index: statements.len(),
        text: text.to_string(),
        start_offset: start + leading,
        length: text.len(),
        start_line,
        kind: classifier::classify(text, Some(options)),
    });
}

/// What has been read of the current statement so far, so that each semicolon tokenizes only
/// the text since the previous one: re-reading the whole statement at every semicolon made a
/// long routine (or a long batch) quadratic.
struct RoutineScan {
    start: usize,
    scanned_to: usize,
    words: Vec<String>,
    /// Words whose block effect is folded into `depth` (the last word waits for its successor).
    processed: usize,
    depth: usize,
}

impl RoutineScan {
    fn new(start: usize) -> Self {
        Self {
            start,
            scanned_to: start,
            words: Vec::new(),
            processed: 0,
            depth: 0,
        }
    }

    fn extend(&mut self, sql: &str, index: usize, options: &SplitterOptions) {
        if index > self.scanned_to {
            self.words.extend(
                tokenize(&sql[self.scanned_to..index], Some(options))
                    .into_iter()
                    .filter(|t| t.kind == TokenKind::Word)
                    .map(|t| t.text.to_uppercase()),
            );
            self.scanned_to = index;
        }
        while self.processed + 1 < self.words.len() {
            let (depth, step) = block_step(
                self.depth,
                &self.words[self.processed],
                &self.words[self.processed + 1],
            );
            self.depth = depth;
            self.processed += step;
        }
    }

    /// The open block count with every word read, the last as if nothing followed it.
    fn depth(&self) -> usize {
        match self.words.get(self.processed) {
            Some(last) if self.processed + 1 == self.words.len() => {
                block_step(self.depth, last, "").0
            }
            _ => self.depth,
        }
    }
}

/// Decides whether the semicolon at `index` belongs inside the routine being created.
fn keeps_routine_together(
    scan: &mut Option<RoutineScan>,
    sql: &str,
    start: usize,
    index: usize,
    options: &SplitterOptions,
) -> bool {
    if options.routine_bodies == RoutineBodyRule::None {
        return false;
    }
    if scan.as_ref().is_none_or(|s| s.start != start) {
        *scan = Some(RoutineScan::new(start));
    }
    let scan = scan.as_mut().expect("just set");
    scan.extend(sql, index, options);
    if !is_routine_start(&scan.words, options) {
        return false;
    }
    options.routine_bodies == RoutineBodyRule::UntilBatchSeparator || scan.depth() > 0
}

fn is_routine_start(words: &[String], options: &SplitterOptions) -> bool {
    let Some(first) = words.first() else {
        return false;
    };
    if options.supports_plsql_blocks && (first == "DECLARE" || first == "BEGIN") {
        return true;
    }
    if first != "CREATE" && first != "ALTER" {
        return false;
    }

    // The kind of object is the first object word after CREATE; what comes before it is OR
    // REPLACE, OR ALTER, EDITIONABLE, DEFINER = …, and the like.
    for word in words.iter().skip(1).take(10) {
        if ROUTINE_WORDS.contains(&word.as_str()) {
            return true;
        }
        if word == "TYPE" {
            return options.supports_plsql_blocks;
        }
        if PLAIN_OBJECT_WORDS.contains(&word.as_str()) {
            return false;
        }
    }
    false
}

/// One word's effect on the open block count: the new count and how many words it consumed.
fn block_step(depth: usize, word: &str, next: &str) -> (usize, usize) {
    match word {
        "BEGIN"
            if !matches!(
                next,
                "TRANSACTION" | "WORK" | "TRAN" | "DEFERRED" | "IMMEDIATE" | "EXCLUSIVE"
            ) =>
        {
            (depth + 1, 1)
        }
        "CASE" => (depth + 1, 1),
        // These close a construct that was never counted as opening a block.
        "END" if matches!(next, "IF" | "LOOP" | "WHILE" | "REPEAT" | "FOR") => (depth, 2),
        // END CASE closes the CASE statement it names; that CASE is not a new one.
        "END" if next == "CASE" => (depth.saturating_sub(1), 2),
        "END" => (depth.saturating_sub(1), 1),
        _ => (depth, 1),
    }
}

fn is_line_comment_start(sql: &str, index: usize, options: &SplitterOptions) -> bool {
    let current = byte_at(sql, index);
    (current == b'-' && byte_at(sql, index + 1) == b'-')
        || (options.supports_hash_line_comments && current == b'#')
}

fn skip_line_comment(sql: &str, mut index: usize) -> usize {
    let bytes = sql.as_bytes();
    while index < bytes.len() && bytes[index] != b'\n' {
        index += 1;
    }
    index
}

fn skip_block_comment(sql: &str, mut index: usize, nested: bool, line: &mut usize) -> usize {
    let bytes = sql.as_bytes();
    let mut depth = 1;
    index += 2;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            *line += 1;
        }
        if nested && bytes[index] == b'/' && byte_at(sql, index + 1) == b'*' {
            depth += 1;
            index += 2;
            continue;
        }
        if bytes[index] == b'*' && byte_at(sql, index + 1) == b'/' {
            depth -= 1;
            index += 2;
            if depth == 0 {
                return index;
            }
            continue;
        }
        index += 1;
    }
    index
}

/// Whether a backslash escapes the next character in the literal whose opening quote is here.
fn honours_backslash(sql: &str, index: usize, options: &SplitterOptions) -> bool {
    if options.supports_backslash_escapes {
        return true;
    }
    // E'...' is PostgreSQL's escape string. The E has to stand alone: in name'...' it is the last
    // letter of an identifier, not a prefix.
    options.supports_escape_string_prefix
        && matches!(prev_char(sql, index), 'E' | 'e')
        && !is_identifier_char(prev_char(sql, prev_index(sql, index)))
}

fn skip_quoted(
    sql: &str,
    mut index: usize,
    quote: u8,
    backslash_escapes: bool,
    line: &mut usize,
) -> usize {
    let bytes = sql.as_bytes();
    index += 1;
    while index < bytes.len() {
        let current = bytes[index];
        if current == b'\n' {
            *line += 1;
        }
        if backslash_escapes && current == b'\\' && index + 1 < bytes.len() {
            if bytes[index + 1] == b'\n' {
                *line += 1;
            }
            // Skip the backslash and the whole character it escapes.
            index = crate::lex::next_index(sql, index + 1);
            continue;
        }
        if current == quote {
            // A doubled quote is an escaped quote, not the end of the literal.
            if byte_at(sql, index + 1) == quote {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    index
}

fn skip_bracket_identifier(sql: &str, mut index: usize, line: &mut usize) -> usize {
    let bytes = sql.as_bytes();
    index += 1;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            *line += 1;
        }
        if bytes[index] == b']' {
            if byte_at(sql, index + 1) == b']' {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    index
}

fn skip_dollar_quoted(sql: &str, index: usize, tag: &str, line: &mut usize) -> usize {
    let body_start = index + tag.len();
    let end = sql[body_start..]
        .find(tag)
        .map_or(sql.len(), |p| body_start + p + tag.len());
    *line += sql.as_bytes()[index..end]
        .iter()
        .filter(|&&b| b == b'\n')
        .count();
    end
}

/// Recognizes the MySQL client's `DELIMITER x` line: the new delimiter and the position after
/// the directive's line.
fn try_match_delimiter_directive(sql: &str, index: usize) -> Option<(String, usize)> {
    const WORD: &str = "DELIMITER";
    let bytes = sql.as_bytes();
    // The cheap forward match comes first: the backward line-start walk would otherwise run
    // at every byte and make a long run of whitespace quadratic.
    if index + WORD.len() >= bytes.len()
        || !matches_ci_at(sql, index, WORD)
        || !matches!(bytes[index + WORD.len()], b' ' | b'\t')
        || !is_at_line_start(sql, index)
    {
        return None;
    }

    let mut cursor = index + WORD.len();
    while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
        cursor += 1;
    }
    let token_start = cursor;
    while let Some(c) = char_at(sql, cursor) {
        if c.is_whitespace() {
            break;
        }
        cursor += c.len_utf8();
    }
    if cursor == token_start {
        return None;
    }
    let delimiter = sql[token_start..cursor].to_string();
    while cursor < bytes.len() && bytes[cursor] != b'\n' {
        cursor += 1;
    }
    let after_line = if cursor < bytes.len() {
        cursor + 1
    } else {
        cursor
    };
    Some((delimiter, after_line))
}

fn try_match_batch_separator(sql: &str, index: usize, separator: &str) -> Option<usize> {
    // The separator only counts when it stands alone on its own line. The forward match is
    // tested first so the backward line-start walk runs only where the word is, not at every
    // byte of a long whitespace run.
    if !matches_ci_at(sql, index, separator) || !is_at_line_start(sql, index) {
        return None;
    }
    let bytes = sql.as_bytes();
    let mut cursor = index + separator.len();
    while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t' | b'\r') {
        cursor += 1;
    }
    if cursor < bytes.len() && bytes[cursor] != b'\n' {
        return None;
    }
    Some(if cursor < bytes.len() {
        cursor + 1
    } else {
        cursor
    })
}

fn is_at_line_start(sql: &str, index: usize) -> bool {
    for &b in sql.as_bytes()[..index].iter().rev() {
        if b == b'\n' {
            return true;
        }
        if !matches!(b, b' ' | b'\t' | b'\r') {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::StatementKind;

    fn ansi(sql: &str) -> Vec<StatementInfo> {
        split(sql, &SplitterOptions::ansi())
    }

    fn texts(statements: &[StatementInfo]) -> Vec<&str> {
        statements.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn a_long_batch_splits_in_linear_time() {
        let sql = "SELECT 1;\n".repeat(20_000);
        let started = std::time::Instant::now();
        assert_eq!(ansi(&sql).len(), 20_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn a_long_whitespace_run_with_a_separator_splits_in_linear_time() {
        let options = SplitterOptions {
            batch_separator_word: Some("GO"),
            supports_delimiter_directive: true,
            ..SplitterOptions::ansi()
        };
        let sql = format!("SELECT 1{}\nGO\nSELECT 2", " ".repeat(400_000));
        let started = std::time::Instant::now();
        assert_eq!(split(&sql, &options).len(), 2);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn a_routine_read_in_pieces_keeps_its_blocks() {
        let mut options = SplitterOptions::ansi();
        options.routine_bodies = RoutineBodyRule::BeginEnd;
        let sql = "CREATE PROCEDURE p() BEGIN IF x THEN SELECT 1; END IF; CASE WHEN 1 THEN SELECT 2; END CASE; SELECT 3; END; SELECT 4;";
        let statements = split(sql, &options);
        assert_eq!(statements.len(), 2, "{:?}", texts(&statements));
    }

    #[test]
    fn splits_on_semicolons() {
        assert_eq!(
            texts(&ansi("SELECT 1; SELECT 2;")),
            ["SELECT 1", "SELECT 2"]
        );
    }

    #[test]
    fn ignores_trailing_semicolon() {
        assert_eq!(ansi("SELECT 1;   ").len(), 1);
    }

    #[test]
    fn ignores_semicolon_inside_string_literal() {
        assert_eq!(
            texts(&ansi("SELECT 'a;b' AS value")),
            ["SELECT 'a;b' AS value"]
        );
    }

    #[test]
    fn handles_doubled_quote_inside_string_literal() {
        let statements = ansi("SELECT 'it''s here; really' AS value; SELECT 2");
        assert_eq!(statements.len(), 2);
        assert_eq!(statements[0].text, "SELECT 'it''s here; really' AS value");
    }

    #[test]
    fn ignores_semicolons_inside_comments_and_identifiers() {
        assert_eq!(ansi("SELECT 1 -- a; comment\n; SELECT 2").len(), 2);
        assert_eq!(ansi("SELECT /* a; b */ 1").len(), 1);
        assert_eq!(ansi("SELECT \"weird;name\" FROM t").len(), 1);
    }

    #[test]
    fn keeps_dollar_quoted_body_together() {
        let options = SplitterOptions {
            supports_dollar_quoting: true,
            ..SplitterOptions::default()
        };
        let sql = "CREATE FUNCTION f() RETURNS int AS $$\nBEGIN\n    RETURN 1;\nEND;\n$$ LANGUAGE plpgsql;\nSELECT f();";
        let statements = split(sql, &options);
        assert_eq!(statements.len(), 2);
        assert!(statements[0].text.contains("RETURN 1;"));
        assert_eq!(statements[1].text, "SELECT f()");
        assert_eq!(statements[1].start_line, 6);
    }

    #[test]
    fn splits_on_batch_separator_alone_on_its_line() {
        let options = SplitterOptions {
            batch_separator_word: Some("GO"),
            ..SplitterOptions::default()
        };
        let statements = split("SELECT 1\nGO\nSELECT 2\n", &options);
        assert_eq!(texts(&statements), ["SELECT 1", "SELECT 2"]);
        assert_eq!(statements[1].start_line, 3);
        assert_eq!(split("SELECT 'GO' AS marker", &options).len(), 1);
        assert_eq!(split("SELECT 1 go", &options).len(), 1);
        assert_eq!(split("SELECT 1\n  go  \r\nSELECT 2", &options).len(), 2);
    }

    #[test]
    fn reports_offsets_and_lines_of_each_statement() {
        let statements = ansi("SELECT 1;\nSELECT 2;");
        assert_eq!(
            (statements[0].start_offset, statements[0].start_line),
            (0, 1)
        );
        assert_eq!(
            (statements[1].start_offset, statements[1].start_line),
            (10, 2)
        );
        assert_eq!(statements[1].length, 8);
    }

    #[test]
    fn offsets_are_bytes_into_the_original_text() {
        let sql = "SELECT 'é';\n\n  SELECT 'ü'";
        let statements = ansi(sql);
        assert_eq!(statements.len(), 2);
        let second = &statements[1];
        assert_eq!(
            &sql[second.start_offset..second.start_offset + second.length],
            "SELECT 'ü'"
        );
        assert_eq!(second.start_line, 3);
    }

    #[test]
    fn returns_nothing_for_whitespace_or_comment_only_input() {
        assert!(ansi("   \n\t  ").is_empty());
        assert!(ansi("-- just a note\n/* and another */").is_empty());
        assert!(ansi("").is_empty());
    }

    #[test]
    fn classifies_each_statement() {
        let statements = ansi("SELECT 1; DELETE FROM t; CREATE TABLE x (a int)");
        let kinds: Vec<_> = statements.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            [
                StatementKind::Query,
                StatementKind::DataModification,
                StatementKind::SchemaChange
            ]
        );
        assert_eq!(statements[2].index, 2);
    }

    #[test]
    fn keeps_a_begin_end_routine_together() {
        let options = SplitterOptions {
            routine_bodies: RoutineBodyRule::BeginEnd,
            ..SplitterOptions::default()
        };
        let sql = "CREATE TRIGGER trg AFTER INSERT ON t BEGIN\n  UPDATE x SET a = 1;\n  DELETE FROM y;\nEND;\nSELECT 1;";
        let statements = split(sql, &options);
        assert_eq!(statements.len(), 2);
        assert!(statements[0].text.ends_with("END"));
        assert_eq!(statements[1].text, "SELECT 1");
    }

    #[test]
    fn counts_case_and_control_flow_ends_correctly() {
        let options = SplitterOptions {
            routine_bodies: RoutineBodyRule::BeginEnd,
            ..SplitterOptions::default()
        };
        let sql = "CREATE PROCEDURE p() BEGIN\n IF a THEN SET b = CASE WHEN c THEN 1 END; END IF;\n CASE x WHEN 1 THEN SELECT 1; END CASE;\nEND;\nSELECT 2";
        let statements = split(sql, &options);
        assert_eq!(statements.len(), 2);
        assert_eq!(statements[1].text, "SELECT 2");
    }

    #[test]
    fn begin_transaction_is_not_a_block() {
        let options = SplitterOptions {
            routine_bodies: RoutineBodyRule::BeginEnd,
            ..SplitterOptions::default()
        };
        assert_eq!(split("BEGIN TRANSACTION; SELECT 1;", &options).len(), 2);
        // A plain CREATE TABLE never keeps going.
        assert_eq!(
            split("CREATE TABLE t (a int); SELECT 1;", &options).len(),
            2
        );
    }

    #[test]
    fn keeps_a_routine_until_the_batch_separator() {
        let options = SplitterOptions {
            routine_bodies: RoutineBodyRule::UntilBatchSeparator,
            batch_separator_word: Some("GO"),
            ..SplitterOptions::default()
        };
        let sql = "CREATE OR ALTER PROCEDURE p AS\nSELECT 1;\nSELECT 2;\nGO\nSELECT 3;";
        let statements = split(sql, &options);
        assert_eq!(statements.len(), 2);
        assert!(statements[0].text.contains("SELECT 2;"));
        assert_eq!(statements[1].start_line, 5);
    }

    #[test]
    fn keeps_a_plsql_block_together() {
        let options = SplitterOptions {
            routine_bodies: RoutineBodyRule::UntilBatchSeparator,
            batch_separator_word: Some("/"),
            supports_plsql_blocks: true,
            ..SplitterOptions::default()
        };
        let sql = "DECLARE x NUMBER;\nBEGIN\n  x := 1;\nEND;\n/\nCREATE TYPE t AS OBJECT (a NUMBER);\n/\nSELECT 1 FROM dual";
        let statements = split(sql, &options);
        assert_eq!(statements.len(), 3);
        assert_eq!(statements[2].text, "SELECT 1 FROM dual");
    }

    #[test]
    fn follows_the_delimiter_directive() {
        let options = SplitterOptions {
            supports_delimiter_directive: true,
            supports_hash_line_comments: true,
            supports_backtick_identifiers: true,
            supports_backslash_escapes: true,
            ..SplitterOptions::default()
        };
        let sql = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END//\nDELIMITER ;\nSELECT 2; # done";
        let statements = split(sql, &options);
        assert_eq!(
            texts(&statements),
            ["CREATE PROCEDURE p() BEGIN SELECT 1; END", "SELECT 2"]
        );
        assert_eq!(statements[0].start_line, 2);
        assert_eq!(statements[1].start_line, 4);
    }

    #[test]
    fn honours_backslashes_only_where_the_dialect_does() {
        let sql = r"SELECT 'a\'; SELECT 'b'; SELECT 3";
        let mysql = SplitterOptions {
            supports_backslash_escapes: true,
            ..SplitterOptions::default()
        };
        assert_eq!(split(sql, &mysql).len(), 1);
        assert_eq!(split(sql, &SplitterOptions::ansi()).len(), 3);
        let pg = SplitterOptions {
            supports_escape_string_prefix: true,
            ..SplitterOptions::default()
        };
        assert_eq!(split(r"SELECT E'a\'; SELECT 'b'; SELECT 3", &pg).len(), 1);
        assert_eq!(
            split(r"SELECT name'a\'; SELECT 'b'; SELECT 3", &pg).len(),
            3
        );
    }

    #[test]
    fn honours_bracket_identifiers() {
        let mssql = SplitterOptions {
            supports_bracket_identifiers: true,
            ..SplitterOptions::default()
        };
        assert_eq!(split("SELECT [a;]]b] FROM t; SELECT 2", &mssql).len(), 2);
    }
}
