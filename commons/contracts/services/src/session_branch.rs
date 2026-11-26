use agent_contracts::{BranchCreateError, SessionBranchCommand, SessionBranchWriter};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct SessionBranchService(Arc<dyn SessionBranchWriter>);

impl SessionBranchService {
    pub fn new(backend: Arc<dyn SessionBranchWriter>) -> Self {
        Self(backend)
    }
}

impl Service for SessionBranchService {
    const NAME: &'static str = "codeagent.sessions.branches";
}

impl SessionBranchWriter for SessionBranchService {
    fn create_checked_branch(
        &self,
        command: SessionBranchCommand<'_>,
    ) -> Result<(), BranchCreateError> {
        self.0.create_checked_branch(command)
    }
}
