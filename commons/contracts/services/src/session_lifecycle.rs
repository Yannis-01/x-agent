use agent_contracts::{
    SessionCommand, SessionLifecycleError, SessionLifecycleStore, SessionTransition,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct SessionLifecycleService(Arc<dyn SessionLifecycleStore>);

impl SessionLifecycleService {
    pub fn new(backend: Arc<dyn SessionLifecycleStore>) -> Self {
        Self(backend)
    }
}

impl Service for SessionLifecycleService {
    const NAME: &'static str = "codeagent.sessions.lifecycle";
}

impl SessionLifecycleStore for SessionLifecycleService {
    fn change(
        &self,
        command: SessionCommand<'_>,
    ) -> Result<SessionTransition, SessionLifecycleError> {
        self.0.change(command)
    }
}
