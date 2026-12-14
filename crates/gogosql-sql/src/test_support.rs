//! Small dialects for this crate's tests. The real engine dialects live in the provider crates;
//! these only override the hooks the tests exercise, in the shape each engine has them.

use crate::ddl::{AnsiDdlGenerator, DdlGenerator};
use crate::dialect::Dialect;
use gogosql_abstractions::{ProviderId, RowLimitPlacement, SplitterOptions};

pub(crate) const KEYWORDS: &[&str] = &[
    "SELECT",
    "IF",
    "ONLY",
    "LATERAL",
    "TEMP",
    "FROM",
    "WHERE",
    "GROUP",
    "BY",
    "HAVING",
    "ORDER",
    "LIMIT",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "INSERT",
    "INTO",
    "UPDATE",
    "DELETE",
    "SET",
    "VALUES",
    "RETURNING",
    "FETCH",
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "CROSS",
    "OUTER",
    "AND",
    "OR",
    "ON",
    "AS",
    "IN",
    "IS",
    "NOT",
    "NULL",
    "LIKE",
    "DESC",
    "ASC",
    "CREATE",
    "TABLE",
    "VIEW",
    "COUNT",
    "DISTINCT",
];

pub(crate) struct TestDialect {
    pub options: SplitterOptions,
    pub quotes: (char, char),
    pub placement: RowLimitPlacement,
    pub terminator: &'static str,
    pub as_for_table_alias: bool,
    pub wildcards: &'static str,
    /// `N` on SQL Server.
    pub literal_prefix: &'static str,
    /// MySQL reads a backslash inside a literal as an escape.
    pub doubles_backslashes: bool,
    pub ddl: AnsiDdlGenerator,
}

impl TestDialect {
    pub fn ansi() -> Self {
        Self {
            options: SplitterOptions::ansi(),
            quotes: ('"', '"'),
            placement: RowLimitPlacement::TrailingLimit,
            terminator: ";",
            as_for_table_alias: true,
            wildcards: "%_",
            literal_prefix: "",
            doubles_backslashes: false,
            ddl: AnsiDdlGenerator::default(),
        }
    }

    pub fn mysql() -> Self {
        Self {
            options: SplitterOptions {
                supports_backtick_identifiers: true,
                supports_backslash_escapes: true,
                supports_hash_line_comments: true,
                supports_delimiter_directive: true,
                dash_comment_needs_space: true,
                supports_executable_comments: true,
                double_quote_is_string: true,
                backslash_depends_on_session: true,
                double_quote_depends_on_session: true,
                ..SplitterOptions::default()
            },
            quotes: ('`', '`'),
            doubles_backslashes: true,
            ..Self::ansi()
        }
    }

    pub fn sqlserver() -> Self {
        Self {
            options: SplitterOptions {
                supports_bracket_identifiers: true,
                batch_separator_word: Some("GO"),
                ..SplitterOptions::default()
            },
            quotes: ('[', ']'),
            placement: RowLimitPlacement::LeadingTop,
            wildcards: "%_[",
            literal_prefix: "N",
            ..Self::ansi()
        }
    }

    pub fn oracle() -> Self {
        Self {
            options: SplitterOptions {
                batch_separator_word: Some("/"),
                supports_plsql_blocks: true,
                supports_q_quotes: true,
                routine_bodies: gogosql_abstractions::RoutineBodyRule::UntilBatchSeparator,
                ..SplitterOptions::default()
            },
            placement: RowLimitPlacement::TrailingFetchFirst,
            terminator: "",
            as_for_table_alias: false,
            ..Self::ansi()
        }
    }
}

impl Dialect for TestDialect {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new("test")
    }
    fn splitter_options(&self) -> &SplitterOptions {
        &self.options
    }
    fn keywords(&self) -> &[&'static str] {
        KEYWORDS
    }
    fn ddl(&self) -> &dyn DdlGenerator {
        &self.ddl
    }
    fn row_limit_placement(&self) -> RowLimitPlacement {
        self.placement
    }
    fn statement_terminator(&self) -> &'static str {
        self.terminator
    }
    fn supports_as_for_table_alias(&self) -> bool {
        self.as_for_table_alias
    }
    fn identifier_quotes(&self) -> (char, char) {
        self.quotes
    }
    fn like_wildcards(&self) -> &'static str {
        self.wildcards
    }
    fn escape_literal(&self, value: &str) -> String {
        let mut escaped = value.replace('\'', "''");
        if self.doubles_backslashes {
            escaped = escaped.replace('\\', "\\\\");
        }
        format!("{}'{escaped}'", self.literal_prefix)
    }
}

/// Nothing a user can type makes a scanner panic: every piece of SQL text, however broken, is fed
/// through each of them under every dialect's rules, and the tokenizer still round-trips it.
#[test]
fn no_input_makes_a_scanner_panic() {
    use gogosql_abstractions::RoutineBodyRule;

    const PIECES: &[&str] = &[
        "'",
        "\"",
        "`",
        "[",
        "]",
        "$",
        "$$",
        "$a$",
        "e'",
        "E'",
        "N'",
        "\\",
        "--",
        "#",
        "/*",
        "*/",
        "/",
        ";",
        "\n",
        "\r\n",
        " ",
        "é",
        "ü€",
        "😀",
        "(",
        ")",
        ".",
        ",",
        "GO",
        "go",
        "DELIMITER //",
        "DELIMITER",
        "CREATE",
        "PROCEDURE",
        "BEGIN",
        "END",
        "CASE",
        "VIEW",
        "AS",
        "SELECT",
        "FROM",
        "x",
        "1.5e-",
        "1e+3",
        "->>",
        "U&",
        ":",
        "@",
    ];
    let option_sets = [
        SplitterOptions::ansi(),
        TestDialect::mysql().options,
        TestDialect::sqlserver().options,
        SplitterOptions {
            supports_dollar_quoting: true,
            supports_escape_string_prefix: true,
            supports_nested_block_comments: true,
            routine_bodies: RoutineBodyRule::BeginEnd,
            ..SplitterOptions::default()
        },
        TestDialect::oracle().options,
    ];

    // A small deterministic generator, so a failure is reproducible.
    let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for _ in 0..3000 {
        let length = (next() % 12) as usize;
        let text: String = (0..length)
            .map(|_| PIECES[(next() % PIECES.len() as u64) as usize])
            .collect();
        for options in &option_sets {
            let tokens = crate::tokenizer::tokenize(&text, Some(options));
            assert_eq!(tokens.iter().map(|t| t.text).collect::<String>(), text);
            for statement in crate::splitter::split(&text, options) {
                assert_eq!(
                    &text[statement.start_offset..statement.start_offset + statement.length],
                    statement.text
                );
                let _ = crate::classifier::is_read_only_safe(
                    &statement.text,
                    crate::mcp_guard::McpEngine::Other,
                    options,
                );
            }
        }
        let dialect = TestDialect::ansi();
        let _ = crate::formatter::format(&text, &dialect);
        let _ = crate::classifier::leading_keyword(&text);
        let _ = crate::query_writer::normalize_number(&text);
        for options in option_sets.iter().map(Some).chain([None]) {
            let _ = crate::view_statement::try_parse(&text, options);
            let _ = crate::routine_header::try_read_name(&text, options);
            let _ = crate::dialect::as_plain_create(&text, options);
            for caret in [0, text.len() / 2, text.len(), text.len() + 3] {
                let _ = crate::completion::read_sources(&text, caret, options);
            }
        }
        for caret in [0, text.len() / 2, text.len(), text.len() + 3] {
            let _ = crate::completion::describe(&text, caret);
        }
    }
}
