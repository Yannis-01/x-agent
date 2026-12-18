//! 会话备份状态查询的路由处理器。

use crate::{ErrorResponse, ServerState, ServiceState};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use codeagent_plugin_session_management::storage::BackupEventPosition;

pub(crate) use core_bootstrap_backup::backup_status::BackupStatus;

/// 本机访问层在路由处理之前校验读权限和路径对应的 Session 归属。
pub(crate) async fn get_session_backup(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    Extension(status): Extension<BackupStatus>,
    Extension(mode): Extension<ServiceState>,
) -> Response {
    let Some(store) = state.storage else {
        return storage_unavailable();
    };
    // 先读取镜像清单，再观察当前事件尾部。只使用就绪主库的事件位置。
    let recoverable_sequence = status.recoverable_sequence(&session_id);
    let primary_mode = mode == ServiceState::Ready;
    let requested = session_id.clone();
    let read_store = store.clone();
    let primary = match tokio::task::spawn_blocking(move || {
        if primary_mode && read_store.runtime_fault().is_none() {
            let position = read_store.backup_event_position(&requested, recoverable_sequence);
            if read_store.runtime_fault().is_none() {
                return position;
            }
        }
        // 故障后的备份证据独立于事件表，只需复核请求的会话仍存在。
        read_store.session_exists(&requested).map(|exists| {
            exists.then_some(BackupEventPosition {
                head: None,
                uncovered: None,
            })
        })
    })
    .await
    {
        Ok(Ok(Some(primary))) => primary,
        Ok(Ok(None)) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse::new("not_found", "resource not found", false)),
            )
                .into_response();
        }
        _ => return storage_unavailable(),
    };
    Json(
        status.session_status(&session_id, (primary.head, primary.uncovered), || {
            primary_mode && store.runtime_fault().is_none()
        }),
    )
    .into_response()
}

fn storage_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "session event position is unavailable",
            true,
        )),
    )
        .into_response()
}
