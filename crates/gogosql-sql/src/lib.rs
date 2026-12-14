//! SQL text and per-engine SQL rules: the dialect (Template Method over a set of overridable
//! hooks), the statement splitter, tokenizer, classifier and formatter (which share one set of
//! lexical rules), the completion scope, and the generators that write SQL from data (DDL from a
//! table design, a SELECT from a visually built query).

pub(crate) mod callee;
pub mod classifier;
pub mod completion;
pub mod ddl;
pub mod ddl_reader;
pub mod dialect;
pub mod directives;
pub mod formatter;
mod functions;
mod header;
pub mod identifiers;
mod lex;
pub mod lexer;
pub mod mcp_guard;
pub mod name_resolver;
pub mod package_sync;
pub mod params;
mod pragma;
pub mod query_reader;
pub mod query_writer;
pub mod references;
pub mod routine_header;
mod settings;
pub mod splitter;
pub mod sqlcmd;
pub mod tokenizer;
pub mod view_statement;

#[cfg(test)]
mod test_support;

pub use ddl::{AlterPhase, AnsiDdlGenerator, DdlGenerator};
pub use dialect::{
    Dialect, ErrorScope, MARIADB_FLAVOUR, StatementEnd, format_time_of_day, standard_error_scope,
    standard_literal, unicode_literal,
};
pub use tokenizer::{Token, TokenKind};
