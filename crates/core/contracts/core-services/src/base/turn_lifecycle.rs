use core_contracts::{
    DurableTurnTransition, PublicModelError, TurnControlCommand, TurnControlReceipt,
    TurnLifecycleError, TurnLifecycleStore,
};

use std::sync::Arc;

use cordis_rs::Service;

pub struct TurnLifecycleService(Arc<dyn TurnLifecycleStore>);

impl TurnLifecycleService {
    pub fn new(backend: Arc<dyn TurnLifecycleStore>) -> Self {
        Self(backend)
    }
}

impl Service for TurnLifecycleService {
    const NAME: &'static str = "codeagent.turns.lifecycle";
}

impl TurnLifecycleStore for TurnLifecycleService {
    fn pending_external_invocation(
        &self,
        turn_id: &str,
        version: i64,
    ) -> Result<bool, TurnLifecycleError> {
        self.0.pending_external_invocation(turn_id, version)
    }
    fn find_control(
        &self,
        command: TurnControlCommand<'_>,
    ) -> Result<Option<TurnControlReceipt>, TurnLifecycleError> {
        self.0.find_control(command)
    }
    fn commit_control(
        &self,
        command: TurnControlCommand<'_>,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        self.0.commit_control(command, transition, promotion)
    }
    fn commit_completion(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        output_json: Option<&str>,
    ) -> Result<(), TurnLifecycleError> {
        self.0.commit_completion(transition, promotion, output_json)
    }
    fn commit_runtime_transition(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        self.0.commit_runtime_transition(transition, promotion)
    }
    fn commit_model_failure(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        error: PublicModelError,
    ) -> Result<(), TurnLifecycleError> {
        self.0.commit_model_failure(transition, promotion, error)
    }
}
