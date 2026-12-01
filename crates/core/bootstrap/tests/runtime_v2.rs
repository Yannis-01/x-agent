use codeagent_plugin_agent_runtime_v2::{Factory, PLUGIN_ID, runtime::AgentRuntime};
use codeagent_plugin_plugin_framework::BuiltinRuntime;
use cordis_rs::FiberState;
use core_contracts::PluginId;

#[tokio::test]
async fn builtin_runtime_tracks_and_retires_the_v2_service() {
    let mut builtin = BuiltinRuntime::new();
    let _runtime = builtin
        .mount_service::<_, AgentRuntime>(Factory, ())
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
