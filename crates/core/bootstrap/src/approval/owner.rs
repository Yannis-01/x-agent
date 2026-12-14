//! 普通消费端只能读取和处理自身会话的运行时审批。
//!
//! 身份与设备归属依赖组合根的本机令牌鉴别（`ServerState::identify`），因此处理器和
//! 所有者判定保留在此；所需接口是可验证启动器/设备身份及审批作用域的身份端口。

use super::{ApprovalError, RequestIdentity, TokenScope, require_launcher, require_operator};
use crate::{ServerState, service::LocalAccess};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};

pub(crate) const READ_PATH: &str = "/api/v1/sessions/{session_id}/approval";
pub(crate) const RESPOND_PATH: &str = "/api/v1/approvals/{approval_id}/respond";

pub(super) struct Owner {
    pub(super) subject: String,
    pub(super) device: String,
}

pub(super) fn decision_owner(
    state: &ServerState,
    headers: &HeaderMap,
    approval_id: &str,
    actual_listener: bool,
) -> Result<Option<Owner>, ApprovalError> {
    if !super::is_runtime_approval_id(approval_id) {
        require_launcher(state, headers)?;
        return Ok(None);
    }
    if actual_listener
        && let Some(RequestIdentity::Device {
            owner_id,
            device_id,
        }) = state.identify(headers, TokenScope::Write)
    {
        // 只有经过真实本机监听入口的设备才能依赖其 Host、Origin 和 CSRF 校验。
        return Ok(Some(Owner {
            subject: owner_id,
            device: device_id,
        }));
    }
    require_operator(state, headers).map(|()| None)
}

pub(crate) async fn pending(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let subject = match state.identify(&headers, TokenScope::Read) {
            Some(RequestIdentity::Launcher) => "local-user".into(),
            Some(RequestIdentity::Device { owner_id, .. }) if access.is_some() => owner_id,
            Some(RequestIdentity::Device { .. }) | None => {
                return Err(ApprovalError::Launcher(
                    StatusCode::UNAUTHORIZED,
                    "Bearer token required",
                ));
            }
        };
        let store = state.runtime_approval().ok_or(ApprovalError::Unavailable)?;
        let approval = store.pending(&session_id, &subject)?;
        if approval
            .as_ref()
            .is_some_and(|value| !super::is_runtime_approval_id(&value.approval_id))
        {
            return Err(ApprovalError::Unavailable);
        }
        Ok(approval)
    })
    .await
    .map_err(|_| ApprovalError::Unavailable)
    .and_then(|result| result);
    match result {
        Ok(approval) => ([(header::CACHE_CONTROL, "no-store")], Json(approval)).into_response(),
        Err(error) => error.into_response(),
    }
}
