use agent_contracts::{SessionProjection, SessionProjectionError, SessionProjectionReader};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct SessionProjectionService(Arc<dyn SessionProjectionReader>);

impl SessionProjectionService {
    pub fn new(backend: Arc<dyn SessionProjectionReader>) -> Self {
        Self(backend)
    }
}

impl Service for SessionProjectionService {
    const NAME: &'static str = "codeagent.sessions.projection";
}

impl SessionProjectionReader for SessionProjectionService {
    fn session_visible(
        &self,
        session_id: &str,
        owner: Option<&str>,
    ) -> Result<bool, SessionProjectionError> {
        self.0.session_visible(session_id, owner)
    }
    fn turn_owned(&self, turn_id: &str, owner: &str) -> Result<bool, SessionProjectionError> {
        self.0.turn_owned(turn_id, owner)
    }
    fn read_session_projection(
        &self,
        session_id: &str,
        owner: Option<&str>,
        schema_version: &str,
    ) -> Result<Option<SessionProjection>, SessionProjectionError> {
        self.0
            .read_session_projection(session_id, owner, schema_version)
    }
}
