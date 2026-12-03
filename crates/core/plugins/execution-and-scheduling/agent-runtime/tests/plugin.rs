//! 通过 Cordis 的服务查询检验插件发布、退役及旧服务引用的行为。

use agent_runtime_contracts::execution_and_scheduling::{
    AgentId, AgentOptions, Prompt, RunAgentRequest,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeApi;
use codeagent_plugin_agent_runtime::{
    AgentRuntimePlugin, PLUGIN_ID, v2::runtime::AgentRuntimeController,
};
use cordis_plugin_sdk::{Runtime, Service, ServiceVisibility, sdk::PropertyContextExt};

#[tokio::test]
async fn activation_publishes_the_runtime_and_retirement_closes_cached_handles() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context = host.context();
    assert!(context.get::<AgentRuntimeController>().is_err());
    let activation = AgentRuntimePlugin.activate(&context).await.unwrap();
    assert_eq!(activation.plugin_id(), PLUGIN_ID);
    assert_eq!(AgentRuntimeController::NAME, PLUGIN_ID);
    let controller = context
        .reflect()
        .get::<AgentRuntimeController>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let request = RunAgentRequest::new(
        "session".into(),
        Prompt::text("hello"),
        AgentOptions::new(AgentId::from("a"), "assistant"),
    );
    controller.run_agent(request.clone()).await.unwrap();
    assert!(
        activation
            .deactivate()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    assert!(context.get::<AgentRuntimeController>().is_err());
    assert!(controller.run_agent(request).await.is_err());
}

// 使用同一套件验证 V1 的插件生命周期和应用服务事务。
#[path = "plugin/v1/mod.rs"]
mod v1;
