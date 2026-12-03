use super::*;
use crate::device_credentials::TokenScope;
use crate::write_json::WriteJson;
use authorization_and_approval_contracts::{RuntimeApprovalDecisionKind, RuntimeApprovalStore};
use std::{fs::File, sync::Arc, time::UNIX_EPOCH};
use tokio::task::spawn_blocking;

mod durable;
mod errors;
pub(crate) mod linked_decision;
pub(crate) mod owner;
pub(crate) mod renewal;
pub(crate) mod store;

pub(crate) use durable::{binding, binding_digest, is_runtime_approval_id, risk};
use errors::ApprovalError;
use linked_decision::RuntimeDecision;
use serde::Deserialize;

enum ApprovalInputError {
    InvalidRisk(String),
    ClockUnavailable,
}

impl IntoResponse for ApprovalInputError {
    fn into_response(self) -> axum::response::Response {
        match self {
            Self::InvalidRisk(detail) => validation_response(&detail, None),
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

fn parse_risk(value: &str) -> Result<RiskLevel, String> {
    match value.to_ascii_lowercase().as_str() {
        "low" => Ok(RiskLevel::Low),
        "medium" => Ok(RiskLevel::Medium),
        "high" => Ok(RiskLevel::High),
        "critical" => Ok(RiskLevel::Critical),
        _ => Err(format!("unsupported risk level: {value}")),
    }
}

fn to_capability_request(
    input: CapabilityHttpRequest,
) -> Result<CapabilityRequest, ApprovalInputError> {
    let risk = parse_risk(&input.risk).map_err(ApprovalInputError::InvalidRisk)?;
    // HTTP 只接收旧版 now 字段以维持兼容，网关统一使用服务端 Unix 时间。
    let now = current_unix_time()?;
    Ok(CapabilityRequest {
        request_id: input.request_id,
        subject_id: input.subject_id,
        session_id: input.session_id,
        turn_id: input.turn_id,
        plugin_id: input.plugin_id,
        plugin_version: input.plugin_version,
        capability: input.capability,
        action: input.action,
        parameter_digest: input.parameter_digest,
        permissions: input.permissions.into_iter().collect(),
        risk,
        policy_version: input.policy_version,
        now,
    })
}

fn current_unix_time() -> Result<u64, ApprovalInputError> {
    system_time()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| ApprovalInputError::ClockUnavailable)
}

fn policy_decision_response(decision: PolicyDecision) -> PolicyDecisionResponse {
    match decision {
        PolicyDecision::Allow => PolicyDecisionResponse {
            decision: "allow".into(),
            approval_id: None,
            expires_at: None,
            reason: None,
        },
        PolicyDecision::Deny { reason } => PolicyDecisionResponse {
            decision: "deny".into(),
            approval_id: None,
            expires_at: None,
            reason: Some(reason),
        },
        PolicyDecision::RequireApproval {
            approval_id,
            expires_at,
        } => PolicyDecisionResponse {
            decision: "require_approval".into(),
            approval_id: Some(approval_id),
            expires_at: Some(expires_at),
            reason: None,
        },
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

pub(crate) async fn evaluate_capability(
    State(state): State<ServerState>,
    access: Option<Extension<crate::service::LocalAccess>>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<CapabilityHttpRequest>,
) -> impl IntoResponse {
    if let Err(error) = require_launcher(&state, &headers) {
        return error.into_response();
    }
    let request = match to_capability_request(input) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    let trace_id = crate::observability::trace_id(&tracing::Span::current());
    let lease = access.map(|access| access.instance_lease());
    let result = with_gateway(
        state,
        request,
        lease,
        move |gateway, store, request| match store {
            Some(store) => durable::evaluate(
                gateway,
                store,
                request,
                trace_id.as_deref().unwrap_or(&request.request_id),
            ),
            None => gateway.evaluate(request).map_err(ApprovalError::from),
        },
    )
    .await;
    match result {
        Ok(decision) => (StatusCode::OK, Json(policy_decision_response(decision))).into_response(),
        Err(error) => error.into_response(),
    }
}

pub(crate) async fn respond_approval(
    State(state): State<ServerState>,
    access: Option<Extension<crate::service::LocalAccess>>,
    headers: HeaderMap,
    Path(approval_id): Path<String>,
    WriteJson(input): WriteJson<DecisionInput>,
) -> impl IntoResponse {
    let input = match input {
        DecisionInput::Runtime(input) => {
            return linked_decision::http_response(
                state,
                headers,
                approval_id,
                input,
                access.map(|ext| ext.0),
            )
            .await;
        }
        DecisionInput::Legacy(input) => *input,
    };
    if let Err(error) = require_launcher(&state, &headers) {
        return error.into_response();
    }
    let Some((decision, response)) = parse_decision(&input.decision) else {
        return validation_response("decision must be approved, denied, or cancelled", None);
    };
    if input
        .approval_id
        .as_ref()
        .is_some_and(|id| id != &approval_id)
    {
        return validation_response("approval identifier must match the request path", None);
    }
    let request = match to_capability_request(input.capability) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    let receipt_id = approval_id.clone();
    let lease = access.map(|access| access.instance_lease());
    let result = with_gateway(state, request, lease, move |gateway, store, request| {
        let Some(store) = store else {
            return gateway
                .respond(&approval_id, request, response)
                .map_err(ApprovalError::from);
        };
        let Some(key) = input
            .idempotency_key
            .as_deref()
            .filter(|key| !key.trim().is_empty())
        else {
            return Err(ApprovalError::Validation(
                "approval response requires idempotency_key",
                Some(request.request_id.clone()),
            ));
        };
        let Some(version) = input.turn_state_version.filter(|version| *version >= 0) else {
            return Err(ApprovalError::Validation(
                "approval response requires a valid turn_state_version",
                Some(request.request_id.clone()),
            ));
        };
        if request.request_id.trim().is_empty() {
            return Err(ApprovalError::Validation(
                "approval response requires request_id",
                None,
            ));
        }
        durable::respond(
            gateway,
            store,
            durable::Command {
                approval_id: &approval_id,
                request,
                idempotency_key: key,
                state_version: version,
                decision,
                response,
            },
        )
    })
    .await;
    accepted(result.map(|()| receipt_id))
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

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum DecisionInput {
    Runtime(RuntimeDecision),
    Legacy(Box<ApprovalRespondRequest>),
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

pub(crate) async fn authorize_approval(
    State(state): State<ServerState>,
    access: Option<Extension<crate::service::LocalAccess>>,
    headers: HeaderMap,
    Path(approval_id): Path<String>,
    WriteJson(input): WriteJson<CapabilityHttpRequest>,
) -> impl IntoResponse {
    if let Err(error) = require_launcher(&state, &headers) {
        return error.into_response();
    }
    let request = match to_capability_request(input) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    let lease = access.map(|access| access.instance_lease());
    let result = with_gateway(state, request, lease, move |gateway, store, request| {
        let decision = gateway
            .authorize(&approval_id, request)
            .map_err(ApprovalError::from)?;
        if let Some(store) = store {
            durable::verify(store, &approval_id, request, &decision)?;
        }
        Ok(decision)
    })
    .await;
    match result {
        Ok(decision) => (StatusCode::OK, Json(policy_decision_response(decision))).into_response(),
        Err(error) => error.into_response(),
    }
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

async fn with_gateway<T: Send + 'static>(
    state: ServerState,
    mut request: CapabilityRequest,
    lease: Option<Arc<File>>,
    run: impl FnOnce(
        &mut authorization_and_approval_contracts::services::GatewayGuard<'_>,
        Option<&dyn RuntimeApprovalStore>,
        &CapabilityRequest,
    ) -> Result<T, ApprovalError>
    + Send
    + 'static,
) -> Result<T, ApprovalError> {
    spawn_blocking(move || {
        // 请求断开不释放实例锁，已接纳的持久操作继续完成。
        let _lease = lease;
        let mut gateway = state.lock_policy().ok_or(ApprovalError::Unavailable)?;
        // 等待网关锁的时间计入有效期，避免使用排队前的过期判断。
        request.now = current_unix_time()?;
        let store = state.runtime_approval();
        if store.is_none() && !state.permits_ephemeral_approval() {
            return Err(ApprovalError::Unavailable);
        }
        run(&mut gateway, store, &request)
    })
    .await
    .map_err(|_| ApprovalError::OutcomeUnknown)?
}
