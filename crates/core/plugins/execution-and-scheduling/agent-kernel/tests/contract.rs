//! 校验工厂、服务名与逻辑插件目录使用相同的身份。

use agent_runtime_contracts::agent_kernel::AgentKernelRunStoreService;
use codeagent_plugin_agent_kernel::{AgentKernelPlugin, PLUGIN_ID};
use cordis_plugin_sdk::Service;

#[test]
fn agent_kernel_plugin_owns_the_logical_plugin_identity() {
    assert_eq!(PLUGIN_ID, "agent_kernel");
    assert_eq!(AgentKernelPlugin::new().descriptor().plugin_id, PLUGIN_ID);
    assert_eq!(AgentKernelRunStoreService::NAME, "agent_kernel.run_store.v1");
}
