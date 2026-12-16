//! The dialect: every engine-specific SQL fact lives here and nowhere else.
//!
//! Template Method: [`Dialect`] supplies the algorithm for each piece of SQL it writes (a row
//! limited select, a view replace, a routine rename, a literal) as default methods, built from
//! small hooks (`identifier_quotes`, `boolean_literal`, `view_replace_prefix`, ...) that an engine
//! overrides only where it differs from the standard.

use crate::ddl::DdlGenerator;
use crate::identifiers::IdentifierRules;
use crate::{routine_header, splitter, view_statement};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use gogosql_abstractions::{
    GgsError, InferredColumnType, Interval, ProviderId, RoutineArgument, RoutineDefinition,
    RowLimitPlacement, SplitterOptions, StatementInfo, Value, format_float,
};

/// The standard SQL string literal: quoted, with each `'` doubled. Engines whose literals treat
/// other characters specially (MySQL's backslash) override [`Dialect::escape_literal`].
pub fn standard_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// A T-SQL Unicode literal (`N'…'`) through the dialect's own rule; the SQL Server dialect
/// already writes `N'…'`, so the prefix is added only when missing.
pub fn unicode_literal(dialect: &dyn Dialect, value: &str) -> String {
    let literal = dialect.escape_literal(value);
    if literal.starts_with('N') {
        literal
    } else {
        format!("N{literal}")
    }
}

/// How a statement of literal values ends ([`Dialect::finish_literal_statement`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementEnd<'a> {
    /// Written into a script, followed by this terminator (`;`, or nothing).
    Script(&'a str),
    /// Sent to the engine on its own, with no terminator.
    Executed,
}

/// The [`Dialect::server_flavour`] of a MariaDB session (served by the MySQL provider). Shared
/// here so collaborators without the provider (the admin statements) tell the two apart.
pub const MARIADB_FLAVOUR: &str = "mariadb";

/// How far a failed statement reaches: the statement alone (a bad value, a constraint, a missing
/// table), so later statements on the connection still run, or the whole session (a lost
/// connection, an aborted transaction, a cancel), which no later statement survives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorScope {
    Statement,
    Session,
}

/// The standard reading of [`ErrorScope`] from the SQLSTATE: class 25 (invalid transaction
/// state), 40 (rollback), 53 (resources), 57 (operator intervention), 58 (system error) and IM
/// (driver manager) end the session, as do the timeouts HYT00/HYT01 and the unspecified HY000;
/// a lost connection, a cancel or an I/O failure always do. Engines whose HY000 also carries
/// ordinary statement errors override [`Dialect::error_scope`].
pub fn standard_error_scope(error: &GgsError) -> ErrorScope {
    if error.is_connection_lost() {
        return ErrorScope::Session;
    }
    let statement = match error {
        GgsError::Cancelled | GgsError::Io { .. } => false,
        GgsError::Database {
            sql_state: Some(state),
            ..
        } => {
            let class = state.get(..2).unwrap_or("");
            !matches!(class, "25" | "40" | "53" | "57" | "58" | "IM")
                && !matches!(state.as_str(), "HYT00" | "HYT01" | "HY000")
        }
        GgsError::Database { .. } | GgsError::Detailed(_) | GgsError::Other(_) => true,
    };
    if statement {
        ErrorScope::Statement
    } else {
        ErrorScope::Session
    }
}

pub trait Dialect: Send + Sync {
    // ---- identity and lexical rules (required) -------------------------------------------------

    /// **Chain of Responsibility** (GoF) step for errors: whether a failure ends only its own
    /// statement or the whole session ([`standard_error_scope`] unless the engine knows better).
    /// The one rule for skipping a bad row and for reading a "does the table exist" probe.
    fn error_scope(&self, error: &GgsError) -> ErrorScope {
        standard_error_scope(error)
    }

    /// Whether one INSERT may carry several rows (`VALUES (..), (..)`). Oracle before 23ai
    /// refuses it (ORA-00933), as do several ODBC back ends.
    fn multi_row_values(&self) -> bool {
        true
    }

    /// The engine this dialect belongs to.
    fn provider_id(&self) -> ProviderId;

    /// The lexical rules shared by the splitter, tokenizer, classifier and formatter.
    fn splitter_options(&self) -> &SplitterOptions;

    /// Reserved words offered by completion and highlighted as keywords (upper case).
    fn keywords(&self) -> &[&'static str];

    /// The generator turning a table design into statements for this engine.
    fn ddl(&self) -> &dyn DdlGenerator;

    // ---- hooks with standard defaults ---------------------------------------------------------

    /// The server family this dialect was read from, when one engine key serves several (MariaDB
    /// under the MySQL provider); `None` for the engine's main line. The dialect owns it, so a
    /// collaborator handed `&dyn Dialect` asks it rather than guessing.
    fn server_flavour(&self) -> Option<&'static str> {
        None
    }

    /// The version of the server this dialect was read from, when the engine binds one to its
    /// session; `None` for a shared instance. Saves a round trip to readers that depend on it.
    fn server_version(&self) -> Option<&str> {
        None
    }

    fn row_limit_placement(&self) -> RowLimitPlacement {
        RowLimitPlacement::TrailingLimit
    }

    /// The row-limit syntax used to read one page of a table (the data editor). `None` means
    /// the engine (or connection) has no portable OFFSET form: the caller writes no limit, caps
    /// the read with `max_rows` and skips the earlier pages' rows itself.
    fn page_row_limit(&self) -> Option<RowLimitPlacement> {
        Some(self.row_limit_placement()).filter(|p| p.can_page())
    }

    /// What terminates a statement in a script; empty where a plain query rejects a semicolon.
    fn statement_terminator(&self) -> &'static str {
        ";"
    }

    /// Oracle allows AS only for column aliases.
    fn supports_as_for_table_alias(&self) -> bool {
        true
    }

    /// Opening and closing identifier quote.
    fn identifier_quotes(&self) -> (char, char) {
        ('"', '"')
    }

    /// An expression read as text, for text tests (LIKE, contains) on a column of another type.
    fn cast_to_text(&self, expr: &str) -> String {
        ansi_cast_to_text(expr)
    }

    /// An expression with its case folded, for a case-insensitive text test.
    fn case_fold(&self, expr: &str) -> String {
        format!("LOWER({expr})")
    }

    /// The fold [`case_fold`](Self::case_fold) applies, done here to a literal so both sides of
    /// a comparison agree. Engines whose `LOWER` folds only ASCII letters override
    /// [`case_fold`](Self::case_fold) with a Unicode-aware function instead.
    fn case_fold_text(&self, text: &str) -> String {
        text.to_lowercase()
    }

    /// The characters that act as wildcards inside LIKE, besides the escape character.
    fn like_wildcards(&self) -> &'static str {
        "%_"
    }

    /// What stands after an object's definition so the next runs on its own: a blank line on
    /// most engines, `GO` on SQL Server, a slash on Oracle.
    fn script_separator(&self) -> String {
        "\n\n".to_string()
    }

    /// The words that replace a view in place.
    fn view_replace_prefix(&self) -> &'static str {
        "CREATE OR REPLACE VIEW"
    }

    /// The placeholder standing for a parameter inside a statement.
    fn parameter_reference(&self, name: &str) -> String {
        format!("@{name}")
    }

    /// The name a driver expects for a parameter; separate from the reference because some
    /// drivers want the sigil and others reject it.
    fn parameter_binding_name(&self, name: &str) -> String {
        self.parameter_reference(name)
    }

    /// The column type to declare for an inferred kind of value.
    fn column_type_name(&self, kind: InferredColumnType) -> String {
        match kind {
            InferredColumnType::WholeNumber => "BIGINT",
            InferredColumnType::FractionalNumber => "DECIMAL(38, 10)",
            InferredColumnType::Boolean => "BOOLEAN",
            InferredColumnType::Date => "DATE",
            InferredColumnType::DateTime => "TIMESTAMP",
            InferredColumnType::ZonedDateTime => "TIMESTAMP WITH TIME ZONE",
            InferredColumnType::Text => "VARCHAR(4000)",
        }
        .to_string()
    }

    /// A routine to start from, in this engine's own shape; `None` where there are none.
    fn write_routine_template(
        &self,
        _schema: Option<&str>,
        _name: &str,
        _is_function: bool,
    ) -> Option<String> {
        None
    }

    fn boolean_literal(&self, value: bool) -> String {
        if value { "TRUE" } else { "FALSE" }.to_string()
    }

    fn binary_literal(&self, value: &[u8]) -> String {
        format!("X'{}'", hex_upper(value))
    }

    /// A finished statement written with [`Dialect::format_literal`] values, made runnable
    /// where one of its literals is longer than the engine's SQL accepts, and ended as `end`
    /// says. Every writer of such statements (scripts, Copy as, data copies) goes through here.
    /// Most engines return the statement with the script's terminator; Oracle builds a binary
    /// value over 2000 bytes in a PL/SQL block, which ends itself.
    fn finish_literal_statement(&self, statement: String, end: StatementEnd<'_>) -> String {
        match end {
            StatementEnd::Script(terminator) => {
                let mut statement = statement;
                statement.push_str(terminator);
                statement
            }
            StatementEnd::Executed => statement,
        }
    }

    fn datetime_literal(&self, value: &NaiveDateTime) -> String {
        self.escape_literal(&format_timestamp(value, ' '))
    }

    /// The offset follows the time with no space: with a space DuckDB reads it as a time zone
    /// name and fails (`Unknown TimeZone '+02:00'`), and MySQL rejects it.
    fn datetime_tz_literal(&self, value: &chrono::DateTime<chrono::FixedOffset>) -> String {
        self.escape_literal(&format!(
            "{}{}",
            format_timestamp(&value.naive_local(), ' '),
            value.format("%:z")
        ))
    }

    fn date_literal(&self, value: &NaiveDate) -> String {
        self.escape_literal(&value.format("%Y-%m-%d").to_string())
    }

    fn time_literal(&self, value: &NaiveTime) -> String {
        self.escape_literal(&format_time_of_day(value))
    }

    /// An interval literal; engines with an INTERVAL type override this.
    fn interval_literal(&self, value: &Interval) -> String {
        self.escape_literal(&value.to_string())
    }

    fn uuid_literal(&self, value: &uuid::Uuid) -> String {
        self.escape_literal(&value.to_string())
    }

    /// Replaces a routine whose name is unchanged.
    fn write_routine_replace_in_place(&self, _routine: &RoutineDefinition, body: &str) -> String {
        match routine_opening(body, Some(self.splitter_options())) {
            // T-SQL's CREATE OR ALTER is this engine's CREATE OR REPLACE, not a word to keep
            // after it.
            Some((RoutineOpening::Create | RoutineOpening::CreateOrAlter, start, end)) => {
                format!("{}CREATE OR REPLACE{}", &body[..start], &body[end..])
            }
            _ => body.to_string(),
        }
    }

    /// Creates the routine under its new name, then drops the old one.
    fn write_routine_rename(&self, routine: &RoutineDefinition, body: &str) -> String {
        // A body keeps its own ending (PL/SQL's `END;` stays): only a missing terminator is
        // added, on a line of its own after a line comment, or the DROP after it would run on
        // inside the CREATE.
        let options = self.splitter_options();
        let mut created = as_plain_create(body, Some(options)).trim_end().to_string();
        let terminator = self.statement_terminator();
        if !terminator.is_empty() && !created.ends_with(terminator) {
            created = crate::lexer::terminate(&created, terminator, Some(options));
        }
        created + &self.script_separator() + &self.write_routine_drop(routine)
    }

    fn write_routine_drop(&self, routine: &RoutineDefinition) -> String {
        format!(
            "DROP {} {}{}",
            if routine.is_function {
                "FUNCTION"
            } else {
                "PROCEDURE"
            },
            self.qualified_name(routine.schema_name.as_deref(), &routine.name),
            self.statement_terminator()
        )
    }

    // ---- template methods ---------------------------------------------------------------------

    /// Quotes an identifier, doubling the closing quote.
    fn quote_identifier(&self, identifier: &str) -> String {
        let (open, close) = self.identifier_quotes();
        let escaped = identifier.replace(close, &format!("{close}{close}"));
        format!("{open}{escaped}{close}")
    }

    /// `schema.name` or `name`, quoted.
    fn qualified_name(&self, schema: Option<&str>, name: &str) -> String {
        match schema {
            Some(s) if !s.is_empty() => format!(
                "{}.{}",
                self.quote_identifier(s),
                self.quote_identifier(name)
            ),
            _ => self.quote_identifier(name),
        }
    }

    /// `catalog.schema.name`: the catalogue (database) prefixed when one is given, so a table
    /// the engine reported in another database is never mistaken for a same-named one in the
    /// current database. With no schema the engine's default schema is kept (`catalog..name`
    /// would be engine-specific), so the name becomes `catalog.name`.
    fn qualified_name_in(&self, catalog: Option<&str>, schema: Option<&str>, name: &str) -> String {
        let local = self.qualified_name(schema, name);
        match catalog {
            Some(c) if !c.is_empty() => format!("{}.{local}", self.quote_identifier(c)),
            _ => local,
        }
    }

    // ---- server-side cursors (Template Method hooks) ------------------------------------------

    /// The statement that opens a server-side cursor named `name` over `query`, kept open after
    /// the first rows are read so "Load more" fetches the next ones without running the query
    /// again. `None` (the default) when the engine has no cursor reachable from plain SQL: the
    /// application then runs the statement again with a larger limit. When the statement returns
    /// a row, its first value is the cursor's handle (SQL Server's API cursors); otherwise the
    /// handle is `name`.
    fn open_cursor_sql(&self, _name: &str, _query: &str) -> Option<String> {
        None
    }

    /// Reads the next `rows` rows of an open cursor.
    fn fetch_cursor_sql(&self, handle: &str, rows: usize) -> String {
        format!("FETCH NEXT {rows} FROM {handle}")
    }

    /// Columns the engine adds after the query's own in every fetch of an open cursor (SQL
    /// Server's `sp_cursorfetch` adds `ROWSTAT`): dropped from the result, never shown.
    fn cursor_fetch_extra_columns(&self) -> usize {
        0
    }

    /// Closes an open cursor.
    fn close_cursor_sql(&self, handle: &str) -> String {
        format!("CLOSE {handle}")
    }

    /// The cursor lives only inside a transaction: the session opens one for it when none is
    /// open and ends it when the cursor closes (PostgreSQL's non-holdable cursors).
    fn cursor_needs_transaction(&self) -> bool {
        false
    }

    /// Escapes a string literal, including its surrounding quotes.
    fn escape_literal(&self, value: &str) -> String {
        standard_literal(value)
    }

    /// A SELECT returning at most `row_count` rows of an already quoted object.
    fn build_row_limited_select(&self, qualified_name: &str, row_count: u32) -> String {
        let mut sql = String::from("SELECT ");
        append_leading_limit(&mut sql, self.row_limit_placement(), row_count);
        sql.push_str("*\nFROM ");
        sql.push_str(qualified_name);
        append_trailing_limit(&mut sql, self.row_limit_placement(), row_count);
        sql.push_str(self.statement_terminator());
        sql
    }

    /// Any value as a literal this engine reads back as the same value.
    fn format_literal(&self, value: &Value) -> String {
        match value {
            Value::Null => "NULL".to_string(),
            Value::Bool(b) => self.boolean_literal(*b),
            Value::Int(i) => i.to_string(),
            Value::UInt(u) => u.to_string(),
            Value::Float(f) if !f.is_finite() => self.escape_literal(&format_float(*f)),
            Value::Float(f) => format_float(*f),
            // Written bare only when it is decimal syntax: `nan` or `inf` pasted in would be read
            // as a column name.
            Value::Decimal(d) if is_decimal_syntax(d) => d.clone(),
            Value::Decimal(d) => self.escape_literal(d),
            Value::Text(s) => self.escape_literal(s),
            Value::Bytes(b) => self.binary_literal(b),
            Value::Date(d) => self.date_literal(d),
            Value::Time(t) => self.time_literal(t),
            Value::DateTime(dt) => self.datetime_literal(dt),
            Value::DateTimeTz(dt) => self.datetime_tz_literal(dt),
            Value::Uuid(u) => self.uuid_literal(u),
            Value::Interval(iv) => self.interval_literal(iv),
        }
    }

    /// The statement calling a routine: a function inside a SELECT, a procedure through CALL.
    fn write_routine_call(
        &self,
        routine: &RoutineDefinition,
        arguments: &[RoutineArgument],
    ) -> String {
        let args: Vec<&str> = arguments.iter().map(|a| a.value.as_str()).collect();
        let call = format!(
            "{}({})",
            self.qualified_name(routine.schema_name.as_deref(), &routine.name),
            args.join(", ")
        );
        if routine.is_function {
            format!("SELECT {call}{}", self.statement_terminator())
        } else {
            format!("CALL {call}{}", self.statement_terminator())
        }
    }

    /// How column names compare: as every other identifier unless the engine says otherwise
    /// (MySQL and MariaDB match column names regardless of case, whatever their table names do).
    fn column_rules(&self) -> IdentifierRules {
        self.identifier_rules()
    }

    /// How the engine matches identifiers: the one rule for "is this the same name" that the
    /// rename checks and the editors following a renamed object share.
    fn identifier_rules(&self) -> IdentifierRules {
        IdentifierRules::CASE_INSENSITIVE
    }

    /// Replaces a routine with `body`; a body naming the routine differently (under
    /// [`Dialect::identifier_rules`]) is a rename.
    fn write_routine_replace(&self, routine: &RoutineDefinition, body: &str) -> String {
        let rules = self.identifier_rules();
        if let Some((schema, name)) =
            routine_header::try_read_stored_name(rules, body, Some(self.splitter_options()))
        {
            let renamed = !rules.same(&name, &routine.name)
                || schema.as_deref().is_some_and(|s| {
                    !routine
                        .schema_name
                        .as_deref()
                        .is_some_and(|r| rules.same(r, s))
                });
            if renamed {
                return self.write_routine_rename(routine, body);
            }
        }
        self.write_routine_replace_in_place(routine, body)
    }

    /// Rewrites only the words before the view's name, carrying modifiers (MySQL DEFINER) through.
    fn write_view_statement(
        &self,
        prefix: &str,
        schema: Option<&str>,
        view_name: &str,
        definition: &str,
    ) -> String {
        let body = definition.trim();
        let statement =
            if let Some(parts) = view_statement::try_parse(body, Some(self.splitter_options())) {
                // An unqualified name in the statement still belongs to the view's schema: left bare
                // it would land in whatever schema the session defaults to.
                let name = match (parts.schema_name.as_deref(), schema) {
                    (Some(s), _) if !s.is_empty() => format!("{s}.{}", parts.name),
                    (_, Some(s)) if !s.is_empty() => {
                        format!("{}.{}", self.quote_identifier(s), parts.name)
                    }
                    _ => parts.name.clone(),
                };
                let created = view_statement::write_as(&parts, prefix, &name);
                if parts.materialized && prefix != "CREATE VIEW" {
                    // Replaced in place: dropped first, since it has no OR REPLACE.
                    format!(
                        "DROP MATERIALIZED VIEW {}{}{}{created}",
                        self.qualified_name(schema, view_name),
                        self.statement_terminator(),
                        self.script_separator()
                    )
                } else {
                    created
                }
            } else {
                format!(
                    "{prefix} {} AS\n{body}",
                    self.qualified_name(schema, view_name)
                )
            };
        let terminator = self.statement_terminator();
        if terminator.is_empty() {
            return statement.trim_end().to_string();
        }
        crate::lexer::terminate(&statement, terminator, Some(self.splitter_options()))
    }

    fn write_view_replace(
        &self,
        schema: Option<&str>,
        view_name: &str,
        definition: &str,
    ) -> String {
        self.write_view_statement(self.view_replace_prefix(), schema, view_name, definition)
    }

    /// Creates under the new name first, drops the old one after.
    fn write_view_rename(
        &self,
        schema: Option<&str>,
        current_name: &str,
        create_statement: &str,
    ) -> String {
        let created =
            self.write_view_statement("CREATE VIEW", schema, current_name, create_statement);
        let kind = if view_statement::try_parse(create_statement, Some(self.splitter_options()))
            .is_some_and(|p| p.materialized)
        {
            "MATERIALIZED VIEW"
        } else {
            "VIEW"
        };
        let dropped = format!(
            "DROP {kind} {}{}",
            self.qualified_name(schema, current_name),
            self.statement_terminator()
        );
        created + &self.script_separator() + &dropped
    }

    fn write_create_view(&self, schema: Option<&str>, view_name: &str, query: &str) -> String {
        let statement = format!(
            "CREATE VIEW {} AS\n{}",
            self.qualified_name(schema, view_name),
            query
        );
        crate::lexer::terminate(
            &statement,
            self.statement_terminator(),
            Some(self.splitter_options()),
        )
    }

    /// Splits a buffer into statements with this dialect's lexical rules.
    fn split(&self, sql: &str) -> Vec<StatementInfo> {
        splitter::split(sql, self.splitter_options())
    }

    /// Splits a script into what is sent to the server: see [`splitter::split_script`].
    fn split_script(&self, sql: &str) -> splitter::ScriptRun {
        splitter::split_script(sql, self.splitter_options())
    }

    /// Every statement of a run, the ones inside its batches included: what the safety rules
    /// read.
    fn statements_within<'a>(
        &self,
        run: &'a [StatementInfo],
    ) -> std::borrow::Cow<'a, [StatementInfo]> {
        if !self.splitter_options().whole_batches {
            return run.into();
        }
        run.iter()
            .flat_map(|unit| {
                let parts = splitter::batch_parts(unit, self.splitter_options());
                if parts.is_empty() {
                    vec![unit.clone()]
                } else {
                    parts
                }
            })
            .collect::<Vec<_>>()
            .into()
    }
}

/// An identifier in standard double quotes (embedded quotes doubled), used where no engine
/// dialect is known.
pub fn ansi_quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The standard cast of an expression to text, used where no engine dialect is known.
pub fn ansi_cast_to_text(expr: &str) -> String {
    format!("CAST({expr} AS VARCHAR(4000))")
}

/// Writes the part of a row limit that goes right after `SELECT ` (`TOP (n)`). With
/// [`append_trailing_limit`], the one place a row limit is spelled.
pub fn append_leading_limit(sql: &mut String, placement: RowLimitPlacement, row_count: u32) {
    if placement == RowLimitPlacement::LeadingTop {
        sql.push_str(&format!("TOP ({row_count}) "));
    }
}

/// Finishes the row limit of a whole query (`sql` holds all of it, without its terminator):
/// appends `LIMIT n` or `FETCH FIRST`, or wraps the query in a ROWNUM filter.
pub fn append_trailing_limit(sql: &mut String, placement: RowLimitPlacement, row_count: u32) {
    match placement {
        RowLimitPlacement::WrappingRownum => {
            *sql = format!("SELECT *\nFROM (\n{sql}\n)\nWHERE ROWNUM <= {row_count}");
        }
        RowLimitPlacement::TrailingLimit => sql.push_str(&format!("\nLIMIT {row_count}")),
        RowLimitPlacement::TrailingFetchFirst => {
            sql.push_str(&format!("\nFETCH FIRST {row_count} ROWS ONLY"))
        }
        RowLimitPlacement::LeadingTop => {}
    }
}

/// How a routine's text opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoutineOpening {
    Create,
    CreateOrReplace,
    CreateOrAlter,
    Alter,
}

/// The opening words of a routine's text, read with the dialect's lexer (`options`) so any
/// spacing, comments or line breaks between them count the same: the opening, and the byte
/// range the words cover. The one reader for the in-place replace and the rename.
fn routine_opening(
    body: &str,
    options: Option<&SplitterOptions>,
) -> Option<(RoutineOpening, usize, usize)> {
    let mut s = crate::header::HeaderScanner::new(body, options);
    let start = s.offset();
    if s.take_word("ALTER") {
        return Some((RoutineOpening::Alter, start, s.end_of_taken()));
    }
    if !s.take_word("CREATE") {
        return None;
    }
    let opening = if s.take_words(&["OR", "REPLACE"]) {
        RoutineOpening::CreateOrReplace
    } else if s.take_words(&["OR", "ALTER"]) {
        RoutineOpening::CreateOrAlter
    } else {
        RoutineOpening::Create
    };
    Some((opening, start, s.end_of_taken()))
}

/// `CREATE OR REPLACE`, `CREATE OR ALTER` and `ALTER` become plain `CREATE`, whatever spacing or
/// comments (under the dialect's lexical rules, `options`) stand between or before the words.
pub fn as_plain_create(body: &str, options: Option<&SplitterOptions>) -> String {
    match routine_opening(body, options) {
        Some((RoutineOpening::Create, ..)) | None => body.trim_start().to_string(),
        Some((_, start, end)) => format!("{}CREATE{}", &body[..start], &body[end..])
            .trim_start()
            .to_string(),
    }
}

/// `yyyy-MM-dd<sep>hh:mm:ss[.fffffff]` with the fraction's trailing zeros trimmed.
pub fn format_timestamp(value: &NaiveDateTime, separator: char) -> String {
    format!(
        "{}{separator}{}",
        value.format("%Y-%m-%d"),
        format_time_of_day(&value.time())
    )
}

/// `hh:mm:ss[.fffffff]`: 100 ns ticks, trailing zeros trimmed.
pub fn format_time_of_day(value: &NaiveTime) -> String {
    let base = value.format("%H:%M:%S").to_string();
    let ticks = value.nanosecond() % 1_000_000_000 / 100;
    if ticks == 0 {
        base
    } else {
        format!("{base}.{}", format!("{ticks:07}").trim_end_matches('0'))
    }
}

/// `[+-]digits[.digits][e[+-]digits]` with at least one digit in the mantissa: a number every
/// engine reads as one.
pub fn is_decimal_syntax(text: &str) -> bool {
    let b = text.as_bytes();
    let mut k = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    let digits = |k: &mut usize| {
        let start = *k;
        while b.get(*k).is_some_and(u8::is_ascii_digit) {
            *k += 1;
        }
        *k - start
    };
    let mut mantissa = digits(&mut k);
    if b.get(k) == Some(&b'.') {
        k += 1;
        mantissa += digits(&mut k);
    }
    if mantissa == 0 {
        return false;
    }
    if matches!(b.get(k), Some(b'e' | b'E')) {
        k += 1;
        if matches!(b.get(k), Some(b'+' | b'-')) {
            k += 1;
        }
        if digits(&mut k) == 0 {
            return false;
        }
    }
    k == b.len()
}

pub fn hex_upper(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 0x0F)] as char);
    }
    out
}

pub fn starts_with_ci(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Replaces the first case-insensitive occurrence of `from`.
pub fn replace_ci(text: &str, from: &str, to: &str) -> String {
    let lower = text.to_ascii_lowercase();
    match lower.find(&from.to_ascii_lowercase()) {
        Some(i) => format!("{}{}{}", &text[..i], to, &text[i + from.len()..]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDialect;
    use chrono::{FixedOffset, TimeZone};

    #[test]
    fn the_standard_scope_keeps_hy000_and_lost_connections_fatal() {
        let db = |state: &str| GgsError::Database {
            message: "x".into(),
            sql_state: Some(state.into()),
            engine_code: None,
            position: None,
        };
        assert_eq!(standard_error_scope(&db("23505")), ErrorScope::Statement);
        assert_eq!(standard_error_scope(&db("42P01")), ErrorScope::Statement);
        assert_eq!(standard_error_scope(&db("HY000")), ErrorScope::Session);
        assert_eq!(standard_error_scope(&db("40001")), ErrorScope::Session);
        assert_eq!(
            standard_error_scope(&GgsError::Cancelled),
            ErrorScope::Session
        );
        assert!(ansi().multi_row_values());
    }

    fn ansi() -> TestDialect {
        TestDialect::ansi()
    }

    fn routine(schema: Option<&str>, name: &str, is_function: bool) -> RoutineDefinition {
        RoutineDefinition {
            name: name.into(),
            schema_name: schema.map(Into::into),
            is_function,
            return_type_name: None,
            parameters: vec![],
        }
    }

    #[test]
    fn quotes_an_identifier_and_escapes_its_own_quote() {
        assert_eq!(ansi().quote_identifier("odd name"), "\"odd name\"");
        assert_eq!(ansi().quote_identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(TestDialect::sqlserver().quote_identifier("a]b"), "[a]]b]");
        assert_eq!(TestDialect::mysql().quote_identifier("a`b"), "`a``b`");
        assert_eq!(ansi().qualified_name(Some("s"), "t"), "\"s\".\"t\"");
        assert_eq!(ansi().qualified_name(Some(""), "t"), "\"t\"");
        assert_eq!(ansi().qualified_name(None, "t"), "\"t\"");
    }

    #[test]
    fn escapes_a_single_quote_in_a_literal() {
        assert_eq!(ansi().escape_literal("it's"), "'it''s'");
    }

    #[test]
    fn limits_the_rows_of_a_preview_in_each_placement() {
        assert_eq!(
            ansi().build_row_limited_select("\"t\"", 25),
            "SELECT *\nFROM \"t\"\nLIMIT 25;"
        );
        assert_eq!(
            TestDialect::sqlserver().build_row_limited_select("[dbo].[t]", 10),
            "SELECT TOP (10) *\nFROM [dbo].[t];"
        );
        let oracle = TestDialect::oracle().build_row_limited_select("\"HR\".\"EMPLOYEES\"", 50);
        assert_eq!(
            oracle,
            "SELECT *\nFROM \"HR\".\"EMPLOYEES\"\nFETCH FIRST 50 ROWS ONLY"
        );
        let mut wrapped = String::from("SELECT a FROM t ORDER BY a");
        append_trailing_limit(&mut wrapped, RowLimitPlacement::WrappingRownum, 3);
        assert_eq!(
            wrapped,
            "SELECT *\nFROM (\nSELECT a FROM t ORDER BY a\n)\nWHERE ROWNUM <= 3"
        );
    }

    #[test]
    fn splits_with_its_own_rules() {
        assert_eq!(ansi().split("SELECT 1; SELECT 2").len(), 2);
        assert_eq!(
            TestDialect::sqlserver()
                .split("SELECT 1\nGO\nSELECT 2\n")
                .len(),
            2
        );
        assert_eq!(
            TestDialect::mysql()
                .split("SELECT 1 # a; comment\n; SELECT 2")
                .len(),
            2
        );
        assert_eq!(TestDialect::mysql().split(r"SELECT 'a\'; b' AS v").len(), 1);
        assert_eq!(ansi().split("SELECT 1 # x\n; SELECT 2").len(), 2);
    }

    #[test]
    fn spells_parameters_with_an_at_sign_by_default() {
        assert_eq!(ansi().parameter_reference("p0"), "@p0");
        assert_eq!(ansi().parameter_binding_name("p0"), "@p0");
    }

    #[test]
    fn formats_every_kind_of_value_as_a_literal() {
        let d = ansi();
        assert_eq!(d.format_literal(&Value::Null), "NULL");
        assert_eq!(d.format_literal(&Value::Bool(true)), "TRUE");
        assert_eq!(d.format_literal(&Value::Int(-5)), "-5");
        assert_eq!(d.format_literal(&Value::UInt(7)), "7");
        assert_eq!(d.format_literal(&Value::Float(1.5)), "1.5");
        assert_eq!(d.format_literal(&Value::Float(f64::NAN)), "'NaN'");
        assert_eq!(
            d.format_literal(&Value::Float(f64::NEG_INFINITY)),
            "'-Infinity'"
        );
        assert_eq!(d.format_literal(&Value::Decimal("12.50".into())), "12.50");
        assert_eq!(d.format_literal(&Value::Decimal("-1.5e3".into())), "-1.5e3");
        assert_eq!(d.format_literal(&Value::Decimal("nan".into())), "'nan'");
        assert_eq!(d.format_literal(&Value::Decimal("inf".into())), "'inf'");
        assert_eq!(
            d.format_literal(&Value::Text("O'Brien".into())),
            "'O''Brien'"
        );
        assert_eq!(d.format_literal(&Value::Bytes(vec![0xDE, 0xAD])), "X'DEAD'");
        let date = NaiveDate::from_ymd_opt(2024, 1, 2).unwrap();
        assert_eq!(d.format_literal(&Value::Date(date)), "'2024-01-02'");
        let time = NaiveTime::from_hms_nano_opt(3, 4, 5, 120_000_000).unwrap();
        assert_eq!(d.format_literal(&Value::Time(time)), "'03:04:05.12'");
        assert_eq!(
            d.format_literal(&Value::DateTime(date.and_time(time))),
            "'2024-01-02 03:04:05.12'"
        );
        let whole = NaiveTime::from_hms_opt(3, 4, 5).unwrap();
        assert_eq!(
            d.format_literal(&Value::DateTime(date.and_time(whole))),
            "'2024-01-02 03:04:05'"
        );
        let offset = FixedOffset::east_opt(2 * 3600).unwrap();
        let tz = offset.from_local_datetime(&date.and_time(whole)).unwrap();
        assert_eq!(
            d.format_literal(&Value::DateTimeTz(tz)),
            "'2024-01-02 03:04:05+02:00'"
        );
        let id = uuid::Uuid::nil();
        assert_eq!(
            d.format_literal(&Value::Uuid(id)),
            "'00000000-0000-0000-0000-000000000000'"
        );
        assert_eq!(
            d.format_literal(&Value::Interval(Interval::from_micros(90 * 1_000_000))),
            "'00:01:30'"
        );
    }

    #[test]
    fn a_time_keeps_only_the_digits_it_has() {
        assert_eq!(
            format_time_of_day(&NaiveTime::from_hms_nano_opt(1, 2, 3, 99).unwrap()),
            "01:02:03"
        );
        assert_eq!(
            format_time_of_day(&NaiveTime::from_hms_nano_opt(1, 2, 3, 1_000).unwrap()),
            "01:02:03.000001"
        );
    }

    #[test]
    fn calls_a_function_in_a_select_and_a_procedure_through_call() {
        let args = [RoutineArgument {
            name: "x".into(),
            value: "42".into(),
        }];
        assert_eq!(
            ansi().write_routine_call(&routine(Some("app"), "f", true), &args),
            "SELECT \"app\".\"f\"(42);"
        );
        assert_eq!(
            ansi().write_routine_call(&routine(None, "purge", false), &args),
            "CALL \"purge\"(42);"
        );
    }

    #[test]
    fn replaces_a_routine_in_place_or_renames_it() {
        let r = routine(Some("app"), "p", false);
        assert_eq!(
            ansi().write_routine_replace(&r, "CREATE PROCEDURE app.p() BEGIN END"),
            "CREATE OR REPLACE PROCEDURE app.p() BEGIN END"
        );
        assert_eq!(
            ansi().write_routine_replace(&r, "CREATE OR REPLACE PROCEDURE app.p() BEGIN END"),
            "CREATE OR REPLACE PROCEDURE app.p() BEGIN END"
        );
        // A body under another name creates that routine first and drops the old one after.
        let renamed =
            ansi().write_routine_replace(&r, "CREATE OR REPLACE PROCEDURE app.q() BEGIN END");
        assert_eq!(
            renamed,
            "CREATE PROCEDURE app.q() BEGIN END;\n\nDROP PROCEDURE \"app\".\"p\";"
        );
        // A body naming another schema is a move, hence also a rename.
        let moved = ansi().write_routine_replace(&r, "CREATE PROCEDURE other.p() BEGIN END");
        assert!(moved.ends_with("DROP PROCEDURE \"app\".\"p\";"));
        // Case alone does not rename.
        assert!(
            !ansi()
                .write_routine_replace(&r, "create procedure APP.P() begin end")
                .contains("DROP")
        );
    }

    /// Audit cycle 32: a body ending in a line comment still ends before the DROP.
    #[test]
    fn a_rename_terminates_a_body_ending_in_a_line_comment() {
        let d = ansi();
        let sql = d.write_routine_rename(
            &routine(None, "p", false),
            "CREATE PROCEDURE q() BEGIN END -- done",
        );
        assert!(
            sql.starts_with("CREATE PROCEDURE q() BEGIN END -- done\n;"),
            "{sql}"
        );
        assert!(sql.ends_with("DROP PROCEDURE \"p\";"), "{sql}");
    }

    #[test]
    fn as_plain_create_rewrites_every_opening() {
        assert_eq!(
            as_plain_create("  create or replace function f", None),
            "CREATE function f"
        );
        assert_eq!(
            as_plain_create("CREATE OR ALTER PROC p", None),
            "CREATE PROC p"
        );
        assert_eq!(
            as_plain_create("ALTER PROCEDURE p", None),
            "CREATE PROCEDURE p"
        );
        assert_eq!(as_plain_create("CREATE VIEW v", None), "CREATE VIEW v");
        assert_eq!(
            as_plain_create("-- note\nALTER  PROCEDURE q AS", None),
            "-- note\nCREATE  PROCEDURE q AS"
        );
        assert_eq!(
            as_plain_create("CREATE  OR\n ALTER /* x */ PROC q", None),
            "CREATE /* x */ PROC q"
        );
    }

    #[test]
    fn a_mysql_comment_holding_another_header_is_not_a_rename() {
        let routine = RoutineDefinition {
            name: "p".into(),
            ..Default::default()
        };
        let body = "# was CREATE PROCEDURE old_p\nCREATE PROCEDURE p() BEGIN END";
        let script = TestDialect::mysql().write_routine_replace(&routine, body);
        assert!(!script.to_ascii_uppercase().contains("DROP"), "{script}");
        // A body that does not open with a header is never a rename either.
        let script = TestDialect::mysql()
            .write_routine_replace(&routine, "SET @a = 1;\nCREATE PROCEDURE q() BEGIN END");
        assert!(!script.to_ascii_uppercase().contains("DROP"), "{script}");
    }

    #[test]
    fn create_or_alter_is_not_doubled() {
        let routine = RoutineDefinition {
            name: "p".into(),
            ..Default::default()
        };
        assert_eq!(
            ansi().write_routine_replace_in_place(&routine, "CREATE OR ALTER PROCEDURE p AS x"),
            "CREATE OR REPLACE PROCEDURE p AS x"
        );
        for body in [
            "create  or\n alter PROCEDURE p AS x",
            "CREATE PROCEDURE p AS x",
        ] {
            assert_eq!(
                ansi().write_routine_replace_in_place(&routine, body),
                "CREATE OR REPLACE PROCEDURE p AS x",
                "{body}"
            );
        }
        let kept = "CREATE  OR  REPLACE FUNCTION f() AS x";
        assert_eq!(ansi().write_routine_replace_in_place(&routine, kept), kept);
    }

    #[test]
    fn a_header_in_a_comment_is_not_a_rename() {
        let routine = RoutineDefinition {
            name: "p".into(),
            ..Default::default()
        };
        let script = ansi().write_routine_replace(
            &routine,
            "-- copied from CREATE PROCEDURE old_p\nCREATE PROCEDURE p() AS x",
        );
        assert!(!script.contains("DROP"), "{script}");
    }

    #[test]
    fn changes_a_view_rather_than_creating_it_again() {
        let script = ansi().write_view_replace(
            Some("sales"),
            "v_orders",
            "CREATE VIEW v_orders AS SELECT 1 AS n",
        );
        assert_eq!(
            script,
            "CREATE OR REPLACE VIEW \"sales\".v_orders AS\nSELECT 1 AS n;"
        );

        // A query offered on its own is wrapped.
        let script = ansi().write_view_replace(None, "v_orders", "SELECT 1 AS n;");
        assert_eq!(
            script,
            "CREATE OR REPLACE VIEW \"v_orders\" AS\nSELECT 1 AS n;"
        );

        for opening in [
            "CREATE VIEW",
            "ALTER VIEW",
            "CREATE OR REPLACE VIEW",
            "CREATE OR ALTER VIEW",
        ] {
            let script = ansi().write_view_replace(
                None,
                "v_orders",
                &format!("{opening} v_orders AS SELECT 1 AS n"),
            );
            assert_eq!(
                script.to_ascii_uppercase().matches("VIEW").count(),
                1,
                "{script}"
            );
            assert!(script.contains("SELECT 1 AS n"));
        }
    }

    #[test]
    fn carries_engine_modifiers_through_a_replace() {
        struct AlterViews(TestDialect);
        impl Dialect for AlterViews {
            fn provider_id(&self) -> ProviderId {
                self.0.provider_id()
            }
            fn splitter_options(&self) -> &SplitterOptions {
                self.0.splitter_options()
            }
            fn keywords(&self) -> &[&'static str] {
                self.0.keywords()
            }
            fn ddl(&self) -> &dyn DdlGenerator {
                self.0.ddl()
            }
            fn identifier_quotes(&self) -> (char, char) {
                ('`', '`')
            }
            fn view_replace_prefix(&self) -> &'static str {
                "ALTER VIEW"
            }
        }
        let mysql = AlterViews(TestDialect::mysql());
        let script = mysql.write_view_replace(
            Some("shop"),
            "v",
            "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `shop`.`v` AS select 1",
        );
        assert!(script.starts_with("ALTER ALGORITHM=UNDEFINED"), "{script}");
        assert!(script.contains("DEFINER=`root`@`%`"));
        assert!(script.contains("VIEW `shop`.`v` AS"));
    }

    #[test]
    fn renames_a_view_by_creating_it_first() {
        let script =
            ansi().write_view_rename(Some("sales"), "v_old", "CREATE VIEW v_new AS SELECT 1 AS n");
        let created = script.find("CREATE VIEW").unwrap();
        let dropped = script.find("DROP VIEW").unwrap();
        assert!(dropped > created);
        assert!(script.contains("v_new") && script.contains("DROP VIEW \"sales\".\"v_old\";"));
    }

    #[test]
    fn creates_a_view_over_a_query() {
        assert_eq!(
            ansi().write_create_view(Some("s"), "v", "SELECT 1;\n"),
            "CREATE VIEW \"s\".\"v\" AS\nSELECT 1;"
        );
        assert_eq!(
            TestDialect::oracle().write_create_view(None, "v", "SELECT 1 FROM dual;"),
            "CREATE VIEW \"v\" AS\nSELECT 1 FROM dual"
        );
    }

    #[test]
    fn drops_a_routine() {
        assert_eq!(
            ansi().write_routine_drop(&routine(None, "f", true)),
            "DROP FUNCTION \"f\";"
        );
        assert_eq!(ansi().write_routine_template(None, "f", true), None);
    }

    #[test]
    fn helpers_behave() {
        assert!(starts_with_ci("Create view", "CREATE"));
        assert!(!starts_with_ci("CRE", "CREATE"));
        assert!(!starts_with_ci("CREATé", "CREATE"));
        assert_eq!(
            replace_ci("create or replace view", " VIEW", " X VIEW"),
            "create or replace X VIEW"
        );
        assert_eq!(hex_upper(&[0x0a, 0xff]), "0AFF");
    }
}
