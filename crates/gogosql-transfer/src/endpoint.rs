//! Adapter: what a transfer needs from a connection, so the pipeline runs on a [`Session`] in the
//! application and on a fake in the tests.

use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, GgsResult, MetadataNode, ScriptKind, TableDefinition,
};
use gogosql_data::{DriverConnection, Session};
use gogosql_sql::Dialect;
use std::sync::Arc;

/// The database end of a transfer.
pub trait TransferEndpoint: Send + Sync {
    fn descriptor(&self) -> &ConnectionDescriptor;
    /// The dialect of the server the endpoint is connected to.
    fn dialect(&self) -> Arc<dyn Dialect>;
    /// Opens a connection of the transfer's own. A connection serves one command at a time, so
    /// borrowing the user's would make a long export block every query they try to run meanwhile.
    fn open_connection(&self, cancel: &CancellationToken) -> GgsResult<Box<dyn DriverConnection>>;
    /// A table's design, read on the transfer's connection; `None` where the engine gives none.
    fn table_definition(
        &self,
        conn: &mut dyn DriverConnection,
        node: &MetadataNode,
    ) -> GgsResult<Option<TableDefinition>>;
    fn can_script(&self, node: &MetadataNode, kind: ScriptKind) -> bool;
    /// A statement for an object, read on the transfer's connection.
    fn script(
        &self,
        conn: &mut dyn DriverConnection,
        node: &MetadataNode,
        kind: ScriptKind,
    ) -> GgsResult<Option<String>>;
}

impl TransferEndpoint for Session {
    fn descriptor(&self) -> &ConnectionDescriptor {
        Session::descriptor(self)
    }
    fn dialect(&self) -> Arc<dyn Dialect> {
        Session::dialect(self)
    }
    fn open_connection(&self, cancel: &CancellationToken) -> GgsResult<Box<dyn DriverConnection>> {
        self.open_private_connection(cancel)
    }
    fn table_definition(
        &self,
        conn: &mut dyn DriverConnection,
        node: &MetadataNode,
    ) -> GgsResult<Option<TableDefinition>> {
        let dialect = Session::dialect(self);
        self.provider()
            .catalog()
            .table_definition(conn, dialect.as_ref(), node)
    }
    fn can_script(&self, node: &MetadataNode, kind: ScriptKind) -> bool {
        Session::can_script(self, node, kind)
    }
    fn script(
        &self,
        conn: &mut dyn DriverConnection,
        node: &MetadataNode,
        kind: ScriptKind,
    ) -> GgsResult<Option<String>> {
        let dialect = Session::dialect(self);
        self.provider()
            .scripter()
            .script(conn, dialect.as_ref(), node, kind)
    }
}

/// Where the catalogue of a connection is read from, for [`crate::export_catalogue`].
pub trait CatalogueSource {
    fn roots(&self) -> GgsResult<Vec<MetadataNode>>;
    fn children(&self, node: &MetadataNode) -> GgsResult<Vec<MetadataNode>>;
}

impl CatalogueSource for Session {
    fn roots(&self) -> GgsResult<Vec<MetadataNode>> {
        Session::roots(self)
    }
    fn children(&self, node: &MetadataNode) -> GgsResult<Vec<MetadataNode>> {
        Session::children(self, node)
    }
}
