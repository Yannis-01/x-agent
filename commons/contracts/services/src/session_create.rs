use agent_contracts::{SessionCreateCommand, SessionCreateError, SessionCreator};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct SessionCreateService(Arc<dyn SessionCreator>);

impl SessionCreateService {
    pub fn new(backend: Arc<dyn SessionCreator>) -> Self {
        Self(backend)
    }
}

impl Service for SessionCreateService {
    const NAME: &'static str = "codeagent.sessions.create";
}

impl SessionCreator for SessionCreateService {
    fn create_session(&self, command: SessionCreateCommand<'_>) -> Result<(), SessionCreateError> {
        self.0.create_session(command)
    }
}
