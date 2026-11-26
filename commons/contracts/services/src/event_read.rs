use agent_contracts::{VerifiedEventPage, VerifiedEventReadError, VerifiedEventReader};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct EventReadService(Arc<dyn VerifiedEventReader>);

impl EventReadService {
    pub fn new(backend: Arc<dyn VerifiedEventReader>) -> Self {
        Self(backend)
    }
}

impl Service for EventReadService {
    const NAME: &'static str = "codeagent.events.verified-reader";
}

impl VerifiedEventReader for EventReadService {
    fn event_head(&self, session: &str) -> Result<Option<i64>, VerifiedEventReadError> {
        self.0.event_head(session)
    }
    fn event_position_exists(
        &self,
        session: &str,
        sequence: i64,
    ) -> Result<bool, VerifiedEventReadError> {
        self.0.event_position_exists(session, sequence)
    }
    fn read_verified_events(
        &self,
        session: &str,
        after_sequence: i64,
        limit: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError> {
        self.0.read_verified_events(session, after_sequence, limit)
    }
}
