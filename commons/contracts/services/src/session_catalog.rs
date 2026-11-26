use agent_contracts::{SessionCatalogEntry, SessionCatalogError, SessionCatalogReader};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct SessionCatalogService(Arc<dyn SessionCatalogReader>);

impl SessionCatalogService {
    pub fn new(backend: Arc<dyn SessionCatalogReader>) -> Self {
        Self(backend)
    }
}

impl Service for SessionCatalogService {
    const NAME: &'static str = "codeagent.sessions.catalog";
}

impl SessionCatalogReader for SessionCatalogService {
    fn read_session_catalog(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionCatalogEntry>, SessionCatalogError> {
        self.0.read_session_catalog(owner, after, limit)
    }
}
