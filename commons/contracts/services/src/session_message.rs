use agent_contracts::{CompletedSessionMessage, SessionMessageQuery, SessionMessageReader};

use std::{io, sync::Arc};

use cordis_kernel::Service;

pub struct SessionMessageService(Arc<dyn SessionMessageReader>);

impl SessionMessageService {
    pub fn new(backend: Arc<dyn SessionMessageReader>) -> Self {
        Self(backend)
    }
}

impl Service for SessionMessageService {
    const NAME: &'static str = "codeagent.sessions.messages";
}

impl SessionMessageReader for SessionMessageService {
    fn completed_message(
        &self,
        query: SessionMessageQuery<'_>,
    ) -> io::Result<Option<CompletedSessionMessage>> {
        self.0.completed_message(query)
    }
}
