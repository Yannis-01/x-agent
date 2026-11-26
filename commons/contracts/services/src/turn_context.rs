use agent_contracts::{
    ProviderConfigBinding, ProviderTurnScope, TurnContextReadError, TurnContextReader,
    TurnContextRequest, TurnContextStore, TurnDispatchRequest, TurnExecutionContext,
    TurnProviderBinding, TurnProviderVerificationError, TurnProviderVerifier,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct TurnContextService(Arc<dyn TurnContextStore>);

impl TurnContextService {
    pub fn new(backend: Arc<dyn TurnContextStore>) -> Self {
        Self(backend)
    }
}

impl Service for TurnContextService {
    const NAME: &'static str = "codeagent.turns.context";
}

impl TurnContextReader for TurnContextService {
    fn check_execution_health(&self) -> Result<(), TurnContextReadError> {
        self.0.check_execution_health()
    }
    fn read_context(
        &self,
        request: TurnContextRequest<'_>,
    ) -> Result<Option<TurnExecutionContext>, TurnContextReadError> {
        self.0.read_context(request)
    }
    fn read_dispatch_binding(
        &self,
        request: TurnDispatchRequest<'_>,
    ) -> Result<Option<TurnProviderBinding>, TurnContextReadError> {
        self.0.read_dispatch_binding(request)
    }
}

impl TurnProviderVerifier for TurnContextService {
    fn verify_credential_scope(
        &self,
        turn: &str,
        scope: Option<&str>,
    ) -> Result<(), TurnProviderVerificationError> {
        self.0.verify_credential_scope(turn, scope)
    }
    fn verify_provider_binding(
        &self,
        scope: &ProviderTurnScope<'_>,
        binding: Option<ProviderConfigBinding<'_>>,
        pin_if_missing: bool,
    ) -> Result<(), TurnProviderVerificationError> {
        self.0
            .verify_provider_binding(scope, binding, pin_if_missing)
    }
}
