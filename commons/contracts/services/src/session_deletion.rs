use agent_contracts::{
    SessionDeletion, SessionDeletionCommit, SessionDeletionError, SessionDeletionPreview,
    SessionDeletionStore,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct SessionDeletionService(Arc<dyn SessionDeletionStore>);

impl SessionDeletionService {
    pub fn new(backend: Arc<dyn SessionDeletionStore>) -> Self {
        Self(backend)
    }
}

impl Service for SessionDeletionService {
    const NAME: &'static str = "codeagent.sessions.deletion";
}

impl SessionDeletionStore for SessionDeletionService {
    fn preview(
        &self,
        command: SessionDeletion<'_>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionPreview, SessionDeletionError> {
        self.0.preview(command, token_digest)
    }
    fn stage_confirmation<'a>(
        &'a self,
        command: SessionDeletion<'a>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionCommit<'a>, SessionDeletionError> {
        self.0.stage_confirmation(command, token_digest)
    }
}
