//! 通过 Cordis 的服务查询检验插件发布、退役及旧服务引用的行为。

#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::agent_kernel::AgentKernelRunStoreService;
use codeagent_plugin_agent_kernel::{AgentKernelPlugin, PLUGIN_ID};
use cordis_plugin_sdk::Runtime;
use support::*;

#[tokio::test]
async fn activation_publishes_the_run_store_and_retirement_invalidates_handles() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context = host.context();
    assert!(context.get::<AgentKernelRunStoreService>().is_err());
    let activation = AgentKernelPlugin::new().activate(&context).await.unwrap();
    assert_eq!(activation.plugin_id(), PLUGIN_ID);
    // 消费方只依赖契约类型即可取得 RunStore，不需要引用实现插件的具体类型。
    let service = context.get::<AgentKernelRunStoreService>().unwrap();
    let lease = service
        .call_async(|lease, _| async move {
            lease.api.admit(admit_request("turn-1", "run-1", "op-admit", None)).await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.fencing_token.0, 1);
    let report = activation.deactivate().await.unwrap();
    assert!(report.cleanup_failures.is_empty());
    assert!(context.get::<AgentKernelRunStoreService>().is_err());
    // 保留的旧引用不得触达已退役的代次。
    let retired = service
        .call_async(|lease, _| async move {
            lease.api.admit(admit_request("turn-1", "run-1", "op-admit", None)).await
        })
        .await;
    assert!(retired.is_err());
}
