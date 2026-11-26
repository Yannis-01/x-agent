use agent_contracts::{
    TurnAdmissionError, TurnAdmissionPlan, TurnAdmissionReceipt, TurnAdmissionRequest,
    TurnAdmissionStore, TurnAdmissionWrite,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct TurnAdmissionService(Arc<dyn TurnAdmissionStore>);

impl TurnAdmissionService {
    pub fn new(backend: Arc<dyn TurnAdmissionStore>) -> Self {
        Self(backend)
    }
}

impl Service for TurnAdmissionService {
    const NAME: &'static str = "codeagent.turn.admission";
}

impl TurnAdmissionStore for TurnAdmissionService {
    fn queue_capacity(&self) -> usize {
        self.0.queue_capacity()
    }
    fn check_admission_health(&self) -> Result<(), TurnAdmissionError> {
        self.0.check_admission_health()
    }
    fn inspect_admission(
        &self,
        request: TurnAdmissionRequest<'_>,
    ) -> Result<Option<TurnAdmissionReceipt>, TurnAdmissionError> {
        self.0.inspect_admission(request)
    }
    fn commit_admission(
        &self,
        plan: TurnAdmissionPlan<'_>,
    ) -> Result<TurnAdmissionWrite, TurnAdmissionError> {
        self.0.commit_admission(plan)
    }
}
