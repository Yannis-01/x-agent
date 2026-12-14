use super::*;
use crate::device_credentials::TokenScope;
use authorization_and_approval_contracts::RuntimeApprovalStore;
use authorization_and_approval_contracts::services::GatewayGuard;

mod errors;
pub(crate) mod linked_decision;
pub(crate) mod owner;
pub(crate) mod renewal;
pub(crate) mod store;

pub(crate) use codeagent_plugin_authorization_and_approval::plugin::approval::decision::{
    binding, binding_digest, is_runtime_approval_id, risk,
};
use errors::ApprovalError;

fn gateway_error_response(error: GatewayError) -> axum::response::Response {
    let (status, body) = match error {
        GatewayError::InvalidField(field) => (
            StatusCode::BAD_REQUEST,
            ErrorResponse::new(
                "validation",
                format!("invalid capability field: {field}"),
                false,
            ),
        ),
        GatewayError::PermissionDenied(reason) => (
            StatusCode::FORBIDDEN,
            ErrorResponse::new("permission_denied", reason, false),
        ),
        GatewayError::ApprovalNotFound(_) => (
            StatusCode::NOT_FOUND,
            ErrorResponse::new("not_found", "approval not found", false),
        ),
        GatewayError::ApprovalBindingMismatch
        | GatewayError::ApprovalExpired
        | GatewayError::ApprovalAlreadyResolved => (
            StatusCode::CONFLICT,
            ErrorResponse::new("conflict", error.to_string(), false),
        ),
    };
    (status, Json(body)).into_response()
}

fn require_operator(state: &ServerState, headers: &HeaderMap) -> Result<(), ApprovalError> {
    // 专用令牌只用于已签发的运行时审批。浏览器和普通连接不继承该权限。
    if !headers.contains_key(axum::http::header::ORIGIN)
        && let Some(RequestIdentity::Device { .. }) = state.identify(headers, TokenScope::Approve)
    {
        return Ok(());
    }
    require_launcher(state, headers)
}

fn require_launcher(state: &ServerState, headers: &HeaderMap) -> Result<(), ApprovalError> {
    let (status, detail) = match state.identify(headers, TokenScope::Write) {
        Some(RequestIdentity::Launcher) => return Ok(()),
        Some(RequestIdentity::Device { .. }) => (
            StatusCode::FORBIDDEN,
            "a trusted launcher is required for this command",
        ),
        None => (StatusCode::UNAUTHORIZED, "Bearer token required"),
    };
    Err(ApprovalError::Launcher(status, detail))
}

/// 独立 `router()` 的审批后端：把组合根状态适配给插件导出的协议转换。
struct StandaloneApprovalBackend(ServerState);

impl codeagent_plugin_authorization_and_approval::ApprovalHttpBackend
    for StandaloneApprovalBackend
{
    fn store(&self) -> Option<&dyn RuntimeApprovalStore> {
        self.0.runtime_approval()
    }

    fn permits_ephemeral(&self) -> bool {
        self.0.permits_ephemeral_approval()
    }

    fn with_gateway(&self, run: &mut dyn FnMut(&mut GatewayGuard<'_>)) -> bool {
        let Some(mut guard) = self.0.lock_policy() else {
            return false;
        };
        run(&mut guard);
        true
    }
}

/// 供独立 `router()` 合并的审批路由；处理器与插件激活时登记的完全相同。
pub(crate) fn standalone_routes(state: ServerState) -> axum::Router<ServerState> {
    codeagent_plugin_authorization_and_approval::standalone_routes(std::sync::Arc::new(
        StandaloneApprovalBackend(state),
    ))
    .with_state(())
}

/// Adapt host-specific read credentials and the trusted listener marker.
pub(crate) fn pending_routes(state: ServerState) -> axum::Router<ServerState> {
    let backend = std::sync::Arc::new(StandaloneApprovalBackend(state.clone()));
    codeagent_plugin_authorization_and_approval::pending_routes::<crate::service::LocalAccess>(
        backend,
        move |headers, actual_listener| match state.identify(headers, TokenScope::Read) {
            Some(RequestIdentity::Launcher) => Some("local-user".into()),
            Some(RequestIdentity::Device { owner_id, .. }) if actual_listener => Some(owner_id),
            _ => None,
        },
    )
    .with_state(())
}
