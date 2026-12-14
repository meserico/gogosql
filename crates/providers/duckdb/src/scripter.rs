//! Scripts DuckDB objects. Views keep the statement that
//! created them, so those are reported verbatim; tables are rebuilt from the information schema
//! through the designer's own reader and generator, key included.

use crate::catalog::{DuckDbCatalogHooks, catalog_reader, read_sequence_sql, read_view_sql};
use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind};
use gogosql_data::{CatalogReader, DriverConnection, ScripterTemplate};
use gogosql_sql::Dialect;

#[derive(Default)]
pub struct DuckDbObjectScripter;

impl ScripterTemplate for DuckDbObjectScripter {
    fn creatable_kinds(&self) -> &[MetadataNodeKind] {
        &[
            MetadataNodeKind::Table,
            MetadataNodeKind::View,
            MetadataNodeKind::Sequence,
        ]
    }

    fn selectable_kinds(&self) -> &[MetadataNodeKind] {
        &[MetadataNodeKind::Table, MetadataNodeKind::View]
    }

    fn droppable_kinds(&self) -> &[MetadataNodeKind] {
        &[
            MetadataNodeKind::Table,
            MetadataNodeKind::View,
            MetadataNodeKind::Sequence,
        ]
    }

    fn script_create(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        _qualified_name: &str,
    ) -> GgsResult<Option<String>> {
        if node.kind == MetadataNodeKind::View {
            return read_view_sql(&DuckDbCatalogHooks, conn, dialect, node);
        }
        if node.kind == MetadataNodeKind::Sequence {
            return read_sequence_sql(&DuckDbCatalogHooks, conn, dialect, node);
        }
        let table = catalog_reader().table_definition(conn, dialect, node)?;
        Ok(table.map(|t| dialect.ddl().generate_create(dialect, &t).to_script()))
    }
}
