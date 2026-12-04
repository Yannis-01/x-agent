//! 通过 Cordis 的服务查询检验插件发布、退役及旧服务引用的行为。

use agent_runtime_contracts::execution_and_scheduling::{
    AgentId, AgentOptions, Prompt, RunAgentRequest,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_plugin_agent_runtime::{AgentRuntimePlugin, PLUGIN_ID};
use cordis_plugin_sdk::{Runtime, Service, ServiceVisibility, sdk::PropertyContextExt};

#[path = "support/mod.rs"]
mod support;

#[tokio::test]
async fn activation_publishes_the_runtime_and_retirement_closes_cached_handles() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    // Runtime 经上下文插件获取或创建会话，因此上下文服务是它的必需依赖。
    support::loop_services::publish_context(&host, support::loop_services::TestContext::default())
        .await;
    let context = host.context();
    assert!(context.get::<AgentRuntimeService>().is_err());
    let activation = AgentRuntimePlugin.activate(&context).await.unwrap();
    assert_eq!(activation.plugin_id(), PLUGIN_ID);
    assert_eq!(AgentRuntimeService::NAME, PLUGIN_ID);
    // 消费方只依赖契约类型即可取得 Runtime，不需要引用实现插件的具体类型。
    let runtime = context
        .reflect()
        .get::<AgentRuntimeService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let request = RunAgentRequest::new(
        "session".into(),
        Prompt::text("hello"),
        AgentOptions::new(AgentId::from("a"), "assistant"),
    );
    runtime.api.run_agent(request.clone()).await.unwrap();
    assert!(
        activation
            .deactivate()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    assert!(context.get::<AgentRuntimeService>().is_err());
    assert!(runtime.api.run_agent(request).await.is_err());
}

// 使用同一套件验证 V1 的插件生命周期和应用服务事务。
#[path = "plugin/v1/mod.rs"]
mod v1;
