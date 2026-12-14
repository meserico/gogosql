//! Shared scripting behaviour.
//!
//! Template Method: the row preview and the DROP statement follow from the dialect, so an engine
//! implementing [`ScripterTemplate`] writes only the CREATE script, the part that genuinely
//! differs between engines. Every [`ScripterTemplate`] is an [`ObjectScripter`].

use crate::driver::DriverConnection;
use crate::provider::ObjectScripter;
use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind, ScriptKind};
use gogosql_sql::Dialect;

/// The number of rows a generated preview returns.
pub const PREVIEW_ROW_LIMIT: u32 = 200;

pub trait ScripterTemplate: Send + Sync {
    /// Node kinds this engine can produce a CREATE script for.
    fn creatable_kinds(&self) -> &[MetadataNodeKind];
    /// Node kinds that can be queried with a SELECT.
    fn selectable_kinds(&self) -> &[MetadataNodeKind];
    /// Node kinds this engine can produce a DROP script for.
    fn droppable_kinds(&self) -> &[MetadataNodeKind];

    /// The statement recreating an object; `None` when the engine cannot produce it.
    fn script_create(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        qualified_name: &str,
    ) -> GgsResult<Option<String>>;

    /// The keyword a DROP statement uses for a node.
    fn drop_keyword(&self, node: &MetadataNode) -> &'static str {
        drop_keyword(node.kind)
    }
}

impl<T: ScripterTemplate> ObjectScripter for T {
    fn can_script(&self, node: &MetadataNode, kind: ScriptKind) -> bool {
        match kind {
            ScriptKind::Create => self.creatable_kinds().contains(&node.kind),
            ScriptKind::SelectRows => self.selectable_kinds().contains(&node.kind),
            ScriptKind::Drop => self.droppable_kinds().contains(&node.kind),
        }
    }

    fn script(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        kind: ScriptKind,
    ) -> GgsResult<Option<String>> {
        if !self.can_script(node, kind) {
            return Ok(None);
        }
        let qualified = qualified_name(dialect, node);
        match kind {
            ScriptKind::SelectRows => Ok(Some(
                dialect.build_row_limited_select(&qualified, PREVIEW_ROW_LIMIT),
            )),
            // The terminator is the dialect's: Oracle rejects a trailing semicolon.
            ScriptKind::Drop => Ok(Some(format!(
                "DROP {} {qualified}{}",
                self.drop_keyword(node),
                dialect.statement_terminator()
            ))),
            ScriptKind::Create => self.script_create(conn, dialect, node, &qualified),
        }
    }
}

/// Maps a node kind to the keyword a DROP statement uses for it.
pub fn drop_keyword(kind: MetadataNodeKind) -> &'static str {
    match kind {
        MetadataNodeKind::View => "VIEW",
        MetadataNodeKind::MaterializedView => "MATERIALIZED VIEW",
        MetadataNodeKind::Index => "INDEX",
        MetadataNodeKind::Trigger => "TRIGGER",
        MetadataNodeKind::Sequence => "SEQUENCE",
        MetadataNodeKind::Procedure => "PROCEDURE",
        MetadataNodeKind::Function => "FUNCTION",
        _ => "TABLE",
    }
}

/// The name a generated statement refers to the object by.
pub fn qualified_name(dialect: &dyn Dialect, node: &MetadataNode) -> String {
    node.qualified_name
        .clone()
        .unwrap_or_else(|| dialect.quote_identifier(&node.name))
}
