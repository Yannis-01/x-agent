//! 模型与审批续跑必须复用挂载的固定路由校验端口。

use super::*;
use crate::{
    service::builtin_runtime::BuiltinRuntime,
    turn_runner::{TurnContextPlugin, TurnContextService},
};
use agent_runtime_contracts::{
    TurnContextReadError, TurnContextReader, TurnContextRequest, TurnDispatchRequest,
    TurnExecutionContext, TurnProviderBinding, TurnProviderVerificationError, TurnProviderVerifier,
};
use codeagent_plugin_agent_runtime::v1::agent_loop::Budget;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_rs::Service;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

struct Store {
    identity: TextProviderIdentity,
    credential_checks: AtomicUsize,
    binding_checks: AtomicUsize,
}

impl TurnContextReader for Store {
    fn check_execution_health(&self) -> Result<(), TurnContextReadError> {
        unreachable!("验证路由不读取对话")
    }

    fn read_context(
        &self,
        _: TurnContextRequest<'_>,
    ) -> Result<Option<TurnExecutionContext>, TurnContextReadError> {
        unreachable!("验证路由不读取对话")
    }

    fn read_dispatch_binding(
        &self,
        _: TurnDispatchRequest<'_>,
    ) -> Result<Option<TurnProviderBinding>, TurnContextReadError> {
        unreachable!("执行前复验不重新选版")
    }
}

impl TurnProviderVerifier for Store {
    fn verify_credential_scope(
        &self,
        turn: &str,
        scope: Option<&str>,
    ) -> Result<(), TurnProviderVerificationError> {
        assert_eq!(turn, "pinned-turn");
        assert_eq!(scope, None);
        self.credential_checks.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn verify_provider_binding(
        &self,
        scope: &ProviderTurnScope<'_>,
        binding: Option<ProviderConfigBinding<'_>>,
        pin_if_missing: bool,
    ) -> Result<(), TurnProviderVerificationError> {
        assert_eq!(scope.turn_id, "pinned-turn");
        assert_eq!(scope.session_id, "session");
        assert_eq!(scope.workspace_id, "work");
        assert_eq!(scope.owner_id, "local-user");
        assert_eq!(scope.turn_version, 7);
        assert!(pin_if_missing);
        let binding = binding.unwrap();
        assert_eq!(binding.plugin_id, self.identity.plugin_id.as_ref());
        assert_eq!(
            binding.plugin_version,
            self.identity.plugin_version.as_ref()
        );
        assert_eq!(
            binding.config_digest,
            hex::encode(self.identity.config_digest)
        );
        self.binding_checks.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[tokio::test]
async fn verifies_pinned_identity_through_selected_service_and_refuses_retired_calls() {
    let provider = LoopbackModelProvider::new("127.0.0.1:9000".parse().unwrap(), "pinned", None)
        .unwrap()
        .with_tool_fingerprint([0x31; 32]);
    let pin = ProviderDispatchPin::new(&provider);
    let store = Arc::new(Store {
        identity: provider.approval_provider_identity().unwrap(),
        credential_checks: AtomicUsize::new(0),
        binding_checks: AtomicUsize::new(0),
    });
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    let mut runtime = BuiltinRuntime::new();
    let service = runtime
        .mount_service::<_, TurnContextService>(TurnContextPlugin, store.clone())
        .await
        .unwrap();
    state.bind_turn_context(service);
    let mut machine = TurnMachine::new("pinned-turn".into(), Budget::new(2, 1));
    machine.state_version = 7;
    let mut call = CallContext::new(
        "req".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(3),
        "local-user".into(),
    );
    call.session_id = Some("session".into());
    call.workspace_id = Some("work".into());
    pin.verify(&state, &machine, &call).await.unwrap();
    verify_approval_credential_route(&state, &machine.turn_id)
        .await
        .unwrap();
    runtime
        .unmount(&TurnContextService::NAME.into())
        .await
        .unwrap();
    assert_eq!(
        pin.verify(&state, &machine, &call)
            .await
            .unwrap_err()
            .category,
        ErrorCategory::Unavailable
    );
    assert!(matches!(
        verify_approval_credential_route(&state, &machine.turn_id).await,
        Err(TurnRunnerError::KernelUnavailable)
    ));
    assert_eq!(store.credential_checks.load(Ordering::Relaxed), 2);
    assert_eq!(store.binding_checks.load(Ordering::Relaxed), 1);
}
