//! 通过 bootstrap 的内置宿主验证 Agent Runtime 插件的激活状态、模型服务注入和卸载后的服务撤销。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{
    AgentRuntimeController, AgentRuntimePlugin, PLUGIN_ID, SharedModel, SharedModelPlugin,
};
use codeagent_plugin_plugin_framework::BuiltinRuntime;
use cordis_rs::{FiberState, Service};
use core_contracts::PluginId;
use core_contracts::{CancellationToken, KernelMessage};

#[tokio::test]
async fn builtin_runtime_tracks_and_retires_the_agent_runtime_service() {
    let mut builtin = BuiltinRuntime::new();
    let _runtime = builtin
        .mount_service::<_, AgentRuntimeController>(AgentRuntimePlugin, ())
        .await
        .unwrap();
    let id = PluginId::from(PLUGIN_ID);
    assert_eq!(
        builtin.settled_state(&id).await.unwrap(),
        Some(FiberState::Active)
    );
    assert!(builtin.unmount(&id).await.unwrap());
    assert!(builtin.service::<AgentRuntimeController>().is_err());
}

/// 只回显最后一条用户输入；用于确认宿主模型确实经由 Cordis 服务进入实例装配。
struct EchoModel;

impl ModelRequestDelegate for EchoModel {
    async fn execute_model_request(
        &self,
        input: ModelRequestInput,
        _: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        let text = input
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                KernelMessage::User(text) => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default();
        Ok(ModelRequestOutput {
            submitted: true,
            response: format!("echo: {text}"),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn published_model_service_is_used_by_the_runtime_and_retired_with_it() {
    let mut builtin = BuiltinRuntime::new();
    builtin
        .mount_service::<_, SharedModel>(SharedModelPlugin::new(SharedModel::new(EchoModel)), ())
        .await
        .unwrap();
    let controller = builtin
        .mount_service::<_, AgentRuntimeController>(AgentRuntimePlugin, ())
        .await
        .unwrap();
    let receipt = controller
        .run_agent(RunAgentRequest::new(
            "session".into(),
            Prompt::text("hello"),
            AgentOptions::new("a".into(), "assistant"),
        ))
        .await
        .unwrap();
    let report = controller
        .get(&"session".into())
        .unwrap()
        .wait_run(match receipt.disposition {
            RunDisposition::Started { run_id } => run_id,
            RunDisposition::Queued { .. } => panic!("first input must start immediately"),
        })
        .await
        .unwrap();
    assert_eq!(report.reply.as_deref(), Some("echo: hello"));

    // 先退役 Runtime 再撤销模型服务；退役动作必须收敛 worker 并关闭受理门禁。
    assert!(
        builtin
            .unmount(&PluginId::from(AgentRuntimeController::NAME))
            .await
            .unwrap()
    );
    assert!(
        builtin
            .unmount(&PluginId::from(SharedModel::NAME))
            .await
            .unwrap()
    );
    assert_eq!(
        controller
            .run_agent(RunAgentRequest::new(
                "session".into(),
                Prompt::text("again"),
                AgentOptions::new("a".into(), "assistant"),
            ))
            .await
            .unwrap_err(),
        AgentError::RuntimeClosed
    );
}
