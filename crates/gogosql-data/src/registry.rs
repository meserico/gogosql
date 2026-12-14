//! The engines the application knows, registered explicitly at start-up.

use crate::provider::DatabaseProvider;
use gogosql_abstractions::{GgsResult, ProviderId};
use std::sync::Arc;

pub struct ProviderRegistry {
    providers: Vec<Arc<dyn DatabaseProvider>>,
}

impl ProviderRegistry {
    pub fn new(providers: Vec<Arc<dyn DatabaseProvider>>) -> Self {
        Self { providers }
    }
    pub fn providers(&self) -> &[Arc<dyn DatabaseProvider>] {
        &self.providers
    }
    pub fn find(&self, id: &ProviderId) -> Option<Arc<dyn DatabaseProvider>> {
        self.providers.iter().find(|p| &p.id() == id).cloned()
    }
    pub fn get_required(&self, id: &ProviderId) -> GgsResult<Arc<dyn DatabaseProvider>> {
        self.find(id)
            .ok_or_else(|| crate::errors::no_provider(id.as_str()))
    }
}
