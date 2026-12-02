//! 通过 bootstrap 的内置宿主验证 Agent Runtime 插件的激活状态和卸载后的服务撤销。

use codeagent_plugin_agent_runtime::{Factory, PLUGIN_ID, v2::runtime::AgentRuntime};
use codeagent_plugin_plugin_framework::BuiltinRuntime;
use cordis_rs::FiberState;
use core_contracts::PluginId;

#[tokio::test]
async fn builtin_runtime_tracks_and_retires_the_agent_runtime_service() {
    let mut builtin = BuiltinRuntime::new();
    let _runtime = builtin
        .mount_service::<_, AgentRuntime>(Factory, None)
        .await
        .unwrap();
    let id = PluginId::from(PLUGIN_ID);
    assert_eq!(
        builtin.settled_state(&id).await.unwrap(),
        Some(FiberState::Active)
    );
    assert!(builtin.unmount(&id).await.unwrap());
    assert!(builtin.service::<AgentRuntime>().is_err());
}
