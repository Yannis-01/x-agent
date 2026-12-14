//! 记忆服务经生命周期上下文解析；服务缺席时托管 Turn 不注入记忆，也不致命。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use codeagent_plugin_memory_management::SqliteMemoryPlugin;

fn managed_state(runtime: &BuiltinRuntime) -> ServerState {
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_lifecycle_context(runtime.context());
    state
}

#[tokio::test]
async fn managed_turn_without_memory_service_injects_no_memory() {
    let mut runtime = BuiltinRuntime::new();
    crate::service::critical_kernel::mount_fixture(&mut runtime).await;
    let state = managed_state(&runtime);
    let store = state.storage.clone().unwrap();
    assert!(turn_memory(&state, &store).is_none());
}

#[tokio::test]
async fn memory_service_is_resolved_through_the_lifecycle_context() {
    let mut runtime = BuiltinRuntime::new();
    crate::service::critical_kernel::mount_fixture(&mut runtime).await;
    runtime
        .mount_service::<_, MemoryService>(SqliteMemoryPlugin, ())
        .await
        .unwrap();
    let state = managed_state(&runtime);
    let store = state.storage.clone().unwrap();
    assert!(turn_memory(&state, &store).is_some());
}
