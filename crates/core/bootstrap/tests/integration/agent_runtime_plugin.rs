//! 通过 bootstrap 的内置宿主验证 Agent Runtime 插件的激活状态、模型服务注入和卸载后的服务撤销。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{AgentRuntimePlugin, PLUGIN_ID};
use codeagent_plugin_plugin_framework::BuiltinRuntime;
use context_management_contracts::context::service::ContextService;
use cordis_rs::{FiberState, PluginRunContext, Service, sdk::FunctionPlugin};
use core_contracts::PluginId;
use model_access_contracts::LlmRuntimeService;
use std::{convert::Infallible, sync::Arc};

#[path = "../support/agent_context.rs"]
mod agent_context;
#[path = "../support/agent_model.rs"]
mod agent_model;
use agent_context::TestContextPlugin;
use agent_model::{TestModel, echo};

#[tokio::test]
async fn builtin_runtime_tracks_and_retires_the_agent_runtime_service() {
    let mut builtin = BuiltinRuntime::new();
    // Runtime 经上下文插件获取或创建会话，因此先发布上下文服务。
    builtin
        .mount_service::<_, ContextService>(TestContextPlugin, ())
        .await
        .unwrap();
    builtin
        .mount_service::<_, session_state_contracts::SessionStateService>(
            codeagent_plugin_session_state::SessionStatePlugin,
            (),
        )
        .await
        .unwrap();
    let _runtime = builtin
        .mount_service::<_, AgentRuntimeService>(AgentRuntimePlugin, None)
        .await
        .unwrap();
    let id = PluginId::from(PLUGIN_ID);
    assert_eq!(
        builtin.settled_state(&id).await.unwrap(),
        Some(FiberState::Active)
    );
    assert!(builtin.unmount(&id).await.unwrap());
    assert!(builtin.service::<AgentRuntimeService>().is_err());
}

#[tokio::test]
async fn published_model_service_is_used_by_the_runtime_and_retired_with_it() {
    let mut builtin = BuiltinRuntime::new();
    // Runtime 经上下文插件获取或创建会话，因此先发布上下文服务。
    builtin
        .mount_service::<_, ContextService>(TestContextPlugin, ())
        .await
        .unwrap();
    builtin
        .mount_service::<_, LlmRuntimeService>(
            FunctionPlugin::new(
                LlmRuntimeService::NAME,
                |ctx: PluginRunContext, service: Arc<LlmRuntimeService>| async move {
                    ctx.provide(service).unwrap();
                    Ok::<_, Infallible>(())
                },
            ),
            LlmRuntimeService::new(TestModel(echo)),
        )
        .await
        .unwrap();
    builtin
        .mount_service::<_, session_state_contracts::SessionStateService>(
            codeagent_plugin_session_state::SessionStatePlugin,
            (),
        )
        .await
        .unwrap();
    let runtime = builtin
        .mount_service::<_, AgentRuntimeService>(AgentRuntimePlugin, None)
        .await
        .unwrap();
    let receipt = runtime
        .api
        .run_agent(RunAgentRequest::new(
            "session".into(),
            Prompt::text("hello"),
            AgentOptions::new("a".into(), "assistant"),
        ))
        .await
        .unwrap();
    let RunDisposition::Started { run_id } = receipt.disposition else {
        panic!("idle prompt must start immediately");
    };
    // 宿主只依赖契约接口即可领取终态，不需要实现类的实例句柄。
    let report = runtime
        .api
        .wait_submission(&"session".into(), &receipt.submission_id)
        .await
        .unwrap();
    let SubmissionOutcome::Executed(run) = report.outcome else {
        panic!("the accepted input must be executed");
    };
    assert_eq!(run.run_id, run_id);
    assert_eq!(run.reply.as_deref(), Some("echo: hello"));

    // 先退役 Runtime 再撤销模型服务；退役动作必须收敛 worker 并关闭受理门禁。
    assert!(
        builtin
            .unmount(&PluginId::from(AgentRuntimeService::NAME))
            .await
            .unwrap()
    );
    assert!(
        builtin
            .unmount(&PluginId::from(LlmRuntimeService::NAME))
            .await
            .unwrap()
    );
    assert_eq!(
        runtime
            .api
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
