//! Contracts and immutable models shared by every GoGoSql layer.
//!
//! This crate holds plain data and the
//! small set of traits every other crate agrees on. It depends on nothing but serialization and
//! time types, so any layer can use it without pulling in a driver or a UI toolkit.
//!
//! The *closed sets* (statement outcomes, export sources) are enums, which turns the "the UI picks a view per concrete type" rule into an exhaustive `match`.

pub mod atomic_file;
pub mod connection;
pub mod connection_import;
pub mod connection_options;
pub mod design;
pub mod diagnostics;
pub mod execution;
pub mod extended_settings;
pub mod file_names;
pub mod mcp_permissions;
pub mod metadata;
pub mod notifications;
pub mod plan;
pub mod query;
pub mod settings;
pub mod splitter;
pub mod tasks;
pub mod transfer;
pub mod value;

pub use connection::*;
pub use connection_import::ImportedConnection;
pub use connection_options::{ConfirmStatements, EnvironmentRules, SafetyRules};
pub use design::*;
pub use diagnostics::*;
pub use execution::*;
pub use extended_settings::*;
pub use mcp_permissions::*;
pub use metadata::*;
pub use notifications::*;
pub use plan::*;
pub use query::*;
pub use settings::*;
pub use splitter::*;
pub use tasks::*;
pub use transfer::*;
pub use value::*;
