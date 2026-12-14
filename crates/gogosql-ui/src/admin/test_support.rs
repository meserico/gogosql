//! Helpers shared by the admin dialogs' unit tests.

use gogosql_abstractions::{CancellationToken, ConnectionDescriptor, ProviderId};
use gogosql_data::Session;
use std::sync::Arc;

/// An open SQLite session on `<dir>/<name>.db`, a connection of its own.
pub(crate) fn sqlite(dir: &std::path::Path, name: &str) -> Arc<Session> {
    let provider = gogosql_providers::all()
        .into_iter()
        .find(|p| p.id() == ProviderId::new("sqlite"))
        .expect("sqlite provider");
    let descriptor = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: provider.id(),
        parameters: [(
            "DataSource".to_string(),
            dir.join(format!("{name}.db")).display().to_string(),
        )]
        .into(),
        environment: Default::default(),
        is_read_only: false,
    };
    let s = Arc::new(Session::new(provider, descriptor));
    s.open(&CancellationToken::none()).expect("open");
    s
}
