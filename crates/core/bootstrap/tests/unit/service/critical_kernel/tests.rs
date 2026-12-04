//! 使用真实 Cordis Runtime 检查必需依赖和旧代际的执行入口。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use crate::service::critical_policy::PolicyPlugin;
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    KernelModelProvider, KernelModelRequest, KernelTextGateway, ModelReply, TextToolCall,
    TextToolOutcome,
};
use codeagent_plugin_authorization_and_approval::gateway::CapabilityGateway;
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_rs::{FiberState, Service};
use core_contracts::{ApprovalId, CallContext, ErrorCategory, PluginId};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn runner_factory_requires_both_dependencies_and_closes_each_disposed_generation() {
    let mut runtime = BuiltinRuntime::new();
    let kernel_id = PluginId::from(KernelService::NAME);
    let policy_id = PluginId::from(PolicyService::NAME);
    let persistence_id = PluginId::from(PersistenceService::NAME);
    assert_eq!(
        runtime
            .mount(kernel_id.clone(), KernelPlugin::new(), ())
            .await
            .unwrap(),
        FiberState::Pending
    );
    assert!(runtime.service::<KernelService>().is_err());
    mount_policy(&mut runtime, &policy_id).await;
    assert_eq!(
        runtime.settled_state(&kernel_id).await.unwrap(),
        Some(FiberState::Pending)
    );
    assert!(runtime.service::<KernelService>().is_err());

    runtime
        .mount(
            persistence_id.clone(),
            codeagent_plugin_session_management::storage::SqliteStoragePlugin,
            SqliteStore::open_in_memory().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        runtime.settled_state(&kernel_id).await.unwrap(),
        Some(FiberState::Active)
    );
    let first = runtime.service::<KernelService>().unwrap();
    assert!(first.kernel(&UnusedPorts, &UnusedPorts).is_ok());

    runtime.unmount(&policy_id).await.unwrap();
    assert_eq!(
        runtime.settled_state(&kernel_id).await.unwrap(),
        Some(FiberState::Pending)
    );
    assert!(runtime.service::<KernelService>().is_err());
    assert!(matches!(
        first.kernel(&UnusedPorts, &UnusedPorts),
        Err(codeagent_plugin_agent_runtime::v1::agent_loop::KernelUnavailable)
    ));

    mount_policy(&mut runtime, &policy_id).await;
    assert_eq!(
        runtime.settled_state(&kernel_id).await.unwrap(),
        Some(FiberState::Active)
    );
    let second = runtime.service::<KernelService>().unwrap();
    assert!(second.kernel(&UnusedPorts, &UnusedPorts).is_ok());
    assert!(matches!(
        first.kernel(&UnusedPorts, &UnusedPorts),
        Err(codeagent_plugin_agent_runtime::v1::agent_loop::KernelUnavailable)
    ));

    runtime.unmount(&persistence_id).await.unwrap();
    assert_eq!(
        runtime.settled_state(&kernel_id).await.unwrap(),
        Some(FiberState::Pending)
    );
    assert!(runtime.service::<KernelService>().is_err());
    assert!(matches!(
        second.kernel(&UnusedPorts, &UnusedPorts),
        Err(codeagent_plugin_agent_runtime::v1::agent_loop::KernelUnavailable)
    ));
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn closed_policy_blocks_creation_before_kernel_cleanup() {
    let mut runtime = BuiltinRuntime::new();
    let policy_id = PluginId::from(PolicyService::NAME);
    mount_policy(&mut runtime, &policy_id).await;
    let policy = runtime.service::<PolicyService>().unwrap();
    runtime
        .mount(
            PluginId::from(PersistenceService::NAME),
            codeagent_plugin_session_management::storage::SqliteStoragePlugin,
            SqliteStore::open_in_memory().unwrap(),
        )
        .await
        .unwrap();
    runtime
        .mount(PluginId::from(KernelService::NAME), KernelPlugin::new(), ())
        .await
        .unwrap();
    let waiting_for_cleanup = runtime.service::<KernelService>().unwrap();
    assert!(
        waiting_for_cleanup
            .kernel(&UnusedPorts, &UnusedPorts)
            .is_ok()
    );

    let (holding, admitted) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let task = tokio::task::spawn_blocking(move || {
        let _guard = policy.lock().unwrap();
        holding.send(()).unwrap();
        let _ = released.recv_timeout(std::time::Duration::from_secs(5));
    });
    admitted.await.unwrap();
    let retired = tokio::spawn(async move {
        runtime.unmount(&policy_id).await.unwrap();
        runtime.shutdown().await.unwrap();
    });
    let unavailable = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while waiting_for_cleanup
            .kernel(&UnusedPorts, &UnusedPorts)
            .is_ok()
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let cleanup_still_waiting = !retired.is_finished();
    release.send(()).unwrap();
    task.await.unwrap();
    retired.await.unwrap();
    assert!(unavailable.is_ok());
    assert!(cleanup_still_waiting);
}

async fn mount_policy(runtime: &mut BuiltinRuntime, id: &PluginId) {
    runtime
        .mount(
            id.clone(),
            PolicyPlugin::default(),
            Arc::new(Mutex::new(CapabilityGateway::default())),
        )
        .await
        .unwrap();
}

struct UnusedPorts;

impl KernelModelProvider for UnusedPorts {
    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, core_contracts::ModelFailure> {
        panic!("创建 Runner 不应调用模型")
    }
}

impl KernelTextGateway for UnusedPorts {
    async fn invoke(
        &self,
        _: &TextToolCall,
        _: Option<&ApprovalId>,
        _: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        panic!("创建 Runner 不应调用工具")
    }
}
