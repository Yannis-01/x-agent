//! Turn 接纳后端在请求时解析当前代次；服务未发布时保留独立存储回退。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use codeagent_plugin_session_management::plugin::turn_storage::TurnAdmissionPlugin;
use codeagent_plugin_session_management::storage::{SqliteStoragePlugin, SqliteStore};
use codeagent_plugin_session_management::turn_storage::SqliteTurnAdmissionService;
use std::sync::Arc;

#[tokio::test]
async fn admission_backend_is_absent_without_service_or_storage() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.resolve_turn_admission().is_none());
}

#[tokio::test]
async fn admission_backend_keeps_the_standalone_storage_fallback() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.bind_lifecycle_context(runtime.context());
    assert!(state.resolve_turn_admission().is_some());
}

#[tokio::test]
async fn admission_backend_resolves_the_registered_service() {
    let store = SqliteStore::open_in_memory().unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, SqliteStore>(SqliteStoragePlugin, store.clone())
        .await
        .unwrap();
    runtime
        .mount_service::<_, SqliteTurnAdmissionService>(TurnAdmissionPlugin, Arc::new(store))
        .await
        .unwrap();

    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(state.resolve_turn_admission().is_some());
}
