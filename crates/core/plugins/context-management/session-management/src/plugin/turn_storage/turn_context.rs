use agent_runtime_contracts::{
    ProviderConfigBinding, ProviderTurnScope, TurnContextReadError, TurnContextReader,
    TurnContextRequest, TurnContextStore, TurnDispatchRequest, TurnExecutionContext,
    TurnProviderBinding, TurnProviderVerificationError, TurnProviderVerifier,
};

use agent_runtime_contracts::services::TurnContextService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedTurnContext {
    store: Arc<dyn TurnContextStore>,
    cancellation: GenerationCancellation,
}

impl ManagedTurnContext {
    fn verify_active(
        &self,
        verify: impl FnOnce(&dyn TurnContextStore) -> Result<(), TurnProviderVerificationError>,
    ) -> Result<(), TurnProviderVerificationError> {
        if self.cancellation.is_cancelled() {
            return Err(TurnProviderVerificationError::Unavailable);
        }
        let result = verify(self.store.as_ref());
        // 退役期间完成的复验不得触发模型调用。已补写的同一固定装配可幂等复验。
        if self.cancellation.is_cancelled() {
            return Err(TurnProviderVerificationError::Unavailable);
        }
        result
    }
}

impl TurnContextReader for ManagedTurnContext {
    fn check_execution_health(&self) -> Result<(), TurnContextReadError> {
        if self.cancellation.is_cancelled() {
            return Err(TurnContextReadError::Unavailable);
        }
        self.store.check_execution_health()?;
        if self.cancellation.is_cancelled() {
            return Err(TurnContextReadError::Unavailable);
        }
        Ok(())
    }

    fn read_context(
        &self,
        request: TurnContextRequest<'_>,
    ) -> Result<Option<TurnExecutionContext>, TurnContextReadError> {
        if self.cancellation.is_cancelled() {
            return Err(TurnContextReadError::Unavailable);
        }
        let result = self.store.read_context(request);
        // 代次在读事务期间退役时，已取出的消息不能成为新的模型输入。
        if self.cancellation.is_cancelled() {
            return Err(TurnContextReadError::Unavailable);
        }
        result
    }

    fn read_dispatch_binding(
        &self,
        request: TurnDispatchRequest<'_>,
    ) -> Result<Option<TurnProviderBinding>, TurnContextReadError> {
        if self.cancellation.is_cancelled() {
            return Err(TurnContextReadError::Unavailable);
        }
        let result = self.store.read_dispatch_binding(request);
        // 读事务期间退役也不能为后续派发提供路由。
        if self.cancellation.is_cancelled() {
            return Err(TurnContextReadError::Unavailable);
        }
        result
    }
}

impl TurnProviderVerifier for ManagedTurnContext {
    fn verify_credential_scope(
        &self,
        turn: &str,
        scope: Option<&str>,
    ) -> Result<(), TurnProviderVerificationError> {
        self.verify_active(|store| store.verify_credential_scope(turn, scope))
    }

    fn verify_provider_binding(
        &self,
        scope: &ProviderTurnScope<'_>,
        binding: Option<ProviderConfigBinding<'_>>,
        pin_if_missing: bool,
    ) -> Result<(), TurnProviderVerificationError> {
        self.verify_active(|store| store.verify_provider_binding(scope, binding, pin_if_missing))
    }
}

pub struct TurnContextPlugin;

impl Plugin for TurnContextPlugin {
    type Config = Arc<dyn TurnContextStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TurnContextService::NAME
    }

    fn prepare(&self, store: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(store)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        store: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(TurnContextService::new(Arc::new(
            ManagedTurnContext {
                store: store.clone(),
                cancellation: ctx.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
