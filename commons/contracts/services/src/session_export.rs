use agent_contracts::{
    SessionExportAudit, SessionExportError, SessionExportQuery, SessionExportReceipt,
    SessionExportSnapshot, SessionExportStore,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct SessionExportService(Arc<dyn SessionExportStore>);

impl SessionExportService {
    pub fn new(backend: Arc<dyn SessionExportStore>) -> Self {
        Self(backend)
    }
}

impl Service for SessionExportService {
    const NAME: &'static str = "codeagent.sessions.export";
}

impl SessionExportStore for SessionExportService {
    fn begin_export(
        &self,
        query: SessionExportQuery<'_>,
        key_digest: &str,
    ) -> Result<[u8; 32], SessionExportError> {
        self.0.begin_export(query, key_digest)
    }
    fn read_export(
        &self,
        query: SessionExportQuery<'_>,
    ) -> Result<SessionExportSnapshot, SessionExportError> {
        self.0.read_export(query)
    }
    fn commit_export(
        &self,
        audit: SessionExportAudit<'_>,
    ) -> Result<SessionExportReceipt, SessionExportError> {
        self.0.commit_export(audit)
    }
    fn authorize_export(&self, session: &str, owner: &str) -> Result<(), SessionExportError> {
        self.0.authorize_export(session, owner)
    }
}
