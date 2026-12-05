//! 校验工厂、服务名与逻辑插件目录使用相同的身份。

use codeagent_plugin_agent_runtime::{AgentRuntimePlugin, PLUGIN_ID};

#[test]
fn agent_runtime_plugin_owns_the_logical_plugin_identity() {
    assert_eq!(PLUGIN_ID, "agent_runtime");
    assert_eq!(AgentRuntimePlugin::new().descriptor().plugin_id, PLUGIN_ID);
}
