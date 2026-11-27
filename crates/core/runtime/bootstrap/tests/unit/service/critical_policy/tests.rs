//! 验证真实 Cordis 卸载、关闭与取消边界。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use crate::{ArtifactGateway, ServerState, turn_runner::TurnRunnerError};
use codeagent_plugin_authorization_and_approval::gateway::CapabilityGateway;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use cordis_rs::FiberState;
use cordis_rs::Service;
use core_contracts::PluginId;
use std::sync::{Arc, Mutex};
use std::{collections::BTreeSet, sync::mpsc, time::Duration};
use tokio::sync::oneshot;

#[path = "tests/risk_rules.rs"]
mod risk_rules;

#[tokio::test]
async fn a_disposed_policy_generation_cannot_authorize_even_after_remount() {
    let mut runtime = BuiltinRuntime::new();
    let id = PluginId::from(PolicyService::NAME);
    let mut state = ServerState::default();
    let gateway = state.capability_gateway.clone();
    let permissions = BTreeSet::from(["workspace.read".to_owned()]);
    gateway
        .lock()
        .unwrap()
        .register_permissions("fixture.policy", permissions.clone());
    assert_eq!(
        runtime
            .mount(id.clone(), PolicyPlugin::default(), gateway.clone())
            .await
            .unwrap(),
        FiberState::Active
    );
    let old = runtime.service::<PolicyService>().unwrap();
    state.bind_policy(old.clone()).unwrap();
    let old_state = state.clone();
    assert!(
        old.lock()
            .unwrap()
            .allows_permissions("fixture.policy", &permissions)
    );
    assert!(runtime.unmount(&id).await.unwrap());
    assert!(runtime.service::<PolicyService>().is_err());
    assert!(old.lock().is_none());
    assert!(old_state.lock_policy().is_none());

    assert_eq!(
        runtime
            .mount(id, PolicyPlugin::default(), gateway)
            .await
            .unwrap(),
        FiberState::Active
    );
    let current = runtime.service::<PolicyService>().unwrap();
    state.bind_policy(current.clone()).unwrap();
    assert!(state.lock_policy().is_some());
    assert!(
        current
            .lock()
            .unwrap()
            .allows_permissions("fixture.policy", &permissions)
    );
    assert!(old.lock().is_none());
    assert!(old_state.lock_policy().is_none());
    runtime.shutdown().await.unwrap();
    assert!(current.lock().is_none());
}

#[test]
fn production_without_mounted_policy_or_kernel_cannot_use_standalone_fallback() {
    let mut state = ServerState::default();
    let provider =
        LoopbackModelProvider::new("127.0.0.1:1".parse().unwrap(), "fixture", None).unwrap();
    let gateway = ArtifactGateway::default();
    assert!(state.lock_policy().is_some());
    assert!(state.turn_runner(&provider, &gateway).is_ok());

    state.disable_policy();
    assert!(state.lock_policy().is_none());
    assert!(matches!(
        state.turn_runner(&provider, &gateway),
        Err(TurnRunnerError::KernelUnavailable)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unloading_closes_new_policy_admission_and_waits_for_the_current_guard() {
    let mut runtime = BuiltinRuntime::new();
    let id = PluginId::from(PolicyService::NAME);
    runtime
        .mount(
            id.clone(),
            PolicyPlugin::default(),
            Arc::new(Mutex::new(CapabilityGateway::default())),
        )
        .await
        .unwrap();
    let old = runtime.service::<PolicyService>().unwrap();
    let (release, authorization) = hold_authorization(old.clone()).await;
    let unmount = tokio::spawn(async move { runtime.unmount(&id).await });
    let closing = wait_until_closed(&old).await;
    let still_waiting = !unmount.is_finished();
    release.send(()).unwrap();
    authorization.await.unwrap();
    assert!(unmount.await.unwrap().unwrap());
    assert!(closing.is_ok(), "卸载应先封闭旧代的后续授权");
    assert!(still_waiting, "当前授权持锁时不能完成卸载");
    assert!(old.lock().is_none());
}

#[tokio::test]
async fn cancelling_the_unmount_caller_does_not_reopen_the_policy_generation() {
    let mut runtime = BuiltinRuntime::new();
    let id = PluginId::from(PolicyService::NAME);
    runtime
        .mount(id.clone(), PolicyPlugin::default(), Arc::default())
        .await
        .unwrap();
    let observer = runtime.health_observer();
    let old = runtime.service::<PolicyService>().unwrap();
    let (release, authorization) = hold_authorization(old.clone()).await;
    let mut unmount = tokio::spawn(async move { runtime.unmount(&id).await });
    let closing = wait_until_closed(&old).await;
    unmount.abort();
    let cancelled = tokio::time::timeout(Duration::from_secs(2), &mut unmount).await;
    let remains_closed = !old.is_active();
    release.send(()).unwrap();
    authorization.await.unwrap();
    assert!(closing.is_ok());
    assert!(matches!(cancelled, Ok(Err(error)) if error.is_cancelled()));
    assert!(remains_closed);
    tokio::time::timeout(Duration::from_secs(2), async {
        while observer.snapshot().unavailable_fibers != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(old.lock().is_none());
}

async fn hold_authorization(
    service: Arc<PolicyService>,
) -> (mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
    let (admitted, wait_admitted) = oneshot::channel();
    let (release, wait_release) = mpsc::channel();
    let authorization = tokio::task::spawn_blocking(move || {
        let _guard = service.lock().unwrap();
        admitted.send(()).unwrap();
        // 即使回归阻塞了 Tokio 线程，也给测试保留可退出的原生时限。
        let _ = wait_release.recv_timeout(Duration::from_secs(8));
    });
    wait_admitted.await.unwrap();
    (release, authorization)
}

async fn wait_until_closed(service: &PolicyService) -> Result<(), tokio::time::error::Elapsed> {
    tokio::time::timeout(Duration::from_secs(2), async {
        while service.is_active() {
            tokio::task::yield_now().await;
        }
    })
    .await
}
