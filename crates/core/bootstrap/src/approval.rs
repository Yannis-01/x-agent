use super::*;
use crate::device_credentials::TokenScope;
use authorization_and_approval_contracts::services::GatewayGuard;
use authorization_and_approval_contracts::{RuntimeApprovalDecisionKind, RuntimeApprovalStore};
use linked_decision::RuntimeDecision;
use std::time::UNIX_EPOCH;

mod durable;
mod errors;
pub(crate) mod linked_decision;
pub(crate) mod owner;
pub(crate) mod renewal;
pub(crate) mod store;

pub(crate) use durable::{binding, binding_digest, is_runtime_approval_id, risk};
use errors::ApprovalError;

enum ApprovalInputError {
    ClockUnavailable,
}

impl IntoResponse for ApprovalInputError {
    fn into_response(self) -> axum::response::Response {
        match self {
            Self::ClockUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse::new(
                    "unavailable",
                    "approval clock is unavailable",
                    true,
                )),
            )
                .into_response(),
        }
    }
}

fn current_unix_time() -> Result<u64, ApprovalInputError> {
    system_time()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| ApprovalInputError::ClockUnavailable)
}

fn accepted(result: Result<String, ApprovalError>) -> axum::response::Response {
    match result {
        Ok(receipt_id) => (
            StatusCode::ACCEPTED,
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({ "approval_id": receipt_id, "state": "resolved" })),
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

fn parse_decision(value: &str) -> Option<(RuntimeApprovalDecisionKind, ApprovalResponse)> {
    use RuntimeApprovalDecisionKind::{Approved, Cancelled, Denied};
    match value.to_ascii_lowercase().as_str() {
        "approved" | "approve" => Some((Approved, ApprovalResponse::Approved)),
        "denied" | "deny" => Some((Denied, ApprovalResponse::Denied)),
        "cancelled" => Some((Cancelled, ApprovalResponse::Denied)),
        _ => None,
    }
}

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
