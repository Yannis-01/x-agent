//! 校验工厂、服务名与逻辑插件目录使用相同的身份。

use codeagent_plugin_agent_runtime_v2::{Factory, PLUGIN_ID};

#[test]
fn factory_owns_the_v2_logical_plugin_identity() {
    assert_eq!(PLUGIN_ID, "agent_runtime_v2");
    assert_eq!(Factory::new().descriptor().plugin_id, PLUGIN_ID);
}
