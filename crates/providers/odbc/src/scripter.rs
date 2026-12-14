//! Scripts what can be scripted without knowing the engine.
//!
//! A row preview and a DROP follow from standard SQL, but no CREATE is produced: reconstructing a
//! definition from ODBC's generic type names would emit statements the real engine might reject,
//! and a script that looks right and is not is worse than none at all.

use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind};
use gogosql_data::{DriverConnection, ScripterTemplate};
use gogosql_sql::Dialect;

/// Template Method: the shared scripter with no creatable kinds.
#[derive(Default)]
pub struct OdbcObjectScripter;

impl ScripterTemplate for OdbcObjectScripter {
    fn creatable_kinds(&self) -> &[MetadataNodeKind] {
        &[]
    }

    fn selectable_kinds(&self) -> &[MetadataNodeKind] {
        &[MetadataNodeKind::Table, MetadataNodeKind::View]
    }

    fn droppable_kinds(&self) -> &[MetadataNodeKind] {
        &[MetadataNodeKind::Table, MetadataNodeKind::View]
    }

    fn script_create(
        &self,
        _conn: &mut dyn DriverConnection,
        _dialect: &dyn Dialect,
        _node: &MetadataNode,
        _qualified_name: &str,
    ) -> GgsResult<Option<String>> {
        Ok(None)
    }
}
