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

#[test]
fn admission_failure_keeps_503_and_logs_only_the_backend_category() {
    use codeagent_plugin_session_management::storage::StorageError;
    let detail = "/private/user/db https://private.invalid/?token=private-token";
    let logs = crate::tests::diagnostic_logs::capture(|| {
        for source in [
            TurnAdmissionError::Unavailable(Some(Box::new(StorageError::Recovery(detail.into())))),
            TurnAdmissionError::Unavailable(Some(Box::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                detail,
            )))),
            TurnAdmissionError::Unavailable(None),
        ] {
            let response = store_problem(source, "private-request");
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        }
    });
    assert_eq!(logs.len(), 2);
    for (log, category) in logs.iter().zip(["recovery", "permission_denied"]) {
        assert_eq!(
            log["fields"]["message"],
            "Turn admission backend unavailable"
        );
        assert_eq!(log["fields"]["error.type"], category);
        assert!(!log.to_string().contains("private"));
    }
}
