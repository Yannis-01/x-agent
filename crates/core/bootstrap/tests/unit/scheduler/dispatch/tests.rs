//! 派发必须从挂载的 Turn 读服务选版，退役后保留等待状态。

use super::*;
use crate::{
    service::builtin_runtime::BuiltinRuntime,
    turn_runner::{TurnContextPlugin, TurnContextService},
};
use agent_runtime_contracts::{
    ProviderConfigBinding, ProviderTurnScope, TurnContextReadError, TurnContextReader,
    TurnContextRequest, TurnDispatchRequest, TurnExecutionContext, TurnProviderBinding,
    TurnProviderVerificationError, TurnProviderVerifier,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_rs::Service;
use core_contracts::TurnState;
use std::{
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

struct Reader(Box<dyn Fn() + Send + Sync>);

impl TurnContextReader for Reader {
    fn check_execution_health(&self) -> Result<(), TurnContextReadError> {
        Ok(())
    }

    fn read_context(
        &self,
        _: TurnContextRequest<'_>,
    ) -> Result<Option<TurnExecutionContext>, TurnContextReadError> {
        unreachable!("派发不读取会话正文")
    }

    fn read_dispatch_binding(
        &self,
        request: TurnDispatchRequest<'_>,
    ) -> Result<Option<TurnProviderBinding>, TurnContextReadError> {
        assert_eq!(request.turn_id, "t");
        assert_eq!(request.session_id, "s");
        assert_eq!(request.expected_state_version, 3);
        (self.0)();
        Ok(Some(TurnProviderBinding {
            plugin_id: "worker".into(),
            plugin_version: "1.2.3".into(),
            config_digest: "dispatch-fingerprint".into(),
            model: None,
        }))
    }
}

impl TurnProviderVerifier for Reader {
    fn verify_credential_scope(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<(), TurnProviderVerificationError> {
        unreachable!("派发选版不校验凭据")
    }

    fn verify_provider_binding(
        &self,
        _: &ProviderTurnScope<'_>,
        _: Option<ProviderConfigBinding<'_>>,
        _: bool,
    ) -> Result<(), TurnProviderVerificationError> {
        unreachable!("派发选版不写入绑定")
    }
}

async fn setup(reader: Reader) -> (ServerState, TurnSnapshot, BuiltinRuntime) {
    let storage = SqliteStore::open_in_memory().unwrap();
    let mut state = ServerState::with_storage(storage);
    let turn = TurnSnapshot {
        turn_id: "t".into(),
        session_id: "s".into(),
        state: TurnState::Running,
        state_version: 3,
    };
    let mut runtime = BuiltinRuntime::new();
    let service = runtime
        .mount_service::<_, TurnContextService>(TurnContextPlugin, Arc::new(reader))
        .await
        .unwrap();
    state.bind_turn_context(service);
    (state, turn, runtime)
}

#[tokio::test]
async fn uses_exact_binding_from_selected_generation_and_refuses_retired_reads() {
    let (state, turn, mut runtime) = setup(Reader(Box::new(|| {}))).await;
    let binding = load_pin(&state, &turn).await.unwrap().unwrap();
    assert_eq!(binding.config_digest, "dispatch-fingerprint");
    runtime
        .unmount(&TurnContextService::NAME.into())
        .await
        .unwrap();
    assert!(matches!(
        load_pin(&state, &turn).await,
        Err(TurnRunnerError::KernelUnavailable)
    ));
}

#[tokio::test]
async fn retirement_during_a_read_discards_the_resolved_binding() {
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let (finish, hold) = mpsc::channel();
    let hold = Mutex::new(hold);
    let (state, turn, mut runtime) = setup(Reader(Box::new(move || {
        entered.lock().unwrap().take().unwrap().send(()).unwrap();
        hold.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
    })))
    .await;
    let read = tokio::spawn(async move { load_pin(&state, &turn).await });
    waiting.await.unwrap();
    runtime
        .unmount(&TurnContextService::NAME.into())
        .await
        .unwrap();
    finish.send(()).unwrap();
    assert!(matches!(
        read.await.unwrap(),
        Err(TurnRunnerError::KernelUnavailable)
    ));
}
