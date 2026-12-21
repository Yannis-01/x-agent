//! 运行时审批决定的解析、归属校验与持久幂等回执。
//!
//! 决定摘要、回执重放、提交与 CAS 冲突复核由本插件持有。策略锁经
//! [`ApprovalHttpBackend::with_gateway`] 由宿主或本插件的 HTTP 后端提供，插件不读取
//! 组合根状态。

use crate::http::ApprovalHttpBackend;
use authorization_and_approval_contracts::{
    ApprovalBindingRecord, RuntimeApprovalActor, RuntimeApprovalDecision,
    RuntimeApprovalDecisionKind, RuntimeApprovalStoreError,
};
use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use core_contracts::capability::{ApprovalResponse, CapabilityRequest, GatewayError, RiskLevel};
use core_wire::ErrorResponse;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::time::UNIX_EPOCH;

pub use core_contracts::capability::binding_digest;

/// 运行时签发的审批决定；宿主从 HTTP 或 WebSocket 载荷反序列化。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeDecision {
    pub request_id: String,
    pub idempotency_key: String,
    pub approval_id: String,
    pub turn_state_version: i64,
    pub decision: String,
}

impl RuntimeDecision {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }
}

/// 接入层根据可信会话身份构建的决定所有者；设备标识不能由审批表单提供。
#[derive(Clone, Debug)]
pub struct DecisionOwner {
    pub subject: String,
    pub device: String,
}

pub fn parse_decision(value: &str) -> Option<(RuntimeApprovalDecisionKind, ApprovalResponse)> {
    use RuntimeApprovalDecisionKind::{Approved, Cancelled, Denied};
    match value.to_ascii_lowercase().as_str() {
        "approved" | "approve" => Some((Approved, ApprovalResponse::Approved)),
        "denied" | "deny" => Some((Denied, ApprovalResponse::Denied)),
        "cancelled" => Some((Cancelled, ApprovalResponse::Denied)),
        _ => None,
    }
}

/// 校验决定命令的幂等标识与版本字段。
pub fn validate_runtime_decision(input: &RuntimeDecision) -> Result<(), ApprovalHttpError> {
    if input.request_id.trim().is_empty()
        || input.idempotency_key.trim().is_empty()
        || input.turn_state_version < 0
    {
        return Err(ApprovalHttpError::Validation(
            "approval response requires request, idempotency and version",
            None,
        ));
    }
    Ok(())
}

pub fn is_runtime_approval_id(id: &str) -> bool {
    id.strip_prefix("approval-turn-").is_some_and(|reply| {
        reply.len() == 32
            && reply
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub fn binding<'a>(
    approval_id: &'a str,
    request: &'a CapabilityRequest,
    digest: &'a str,
) -> ApprovalBindingRecord<'a> {
    ApprovalBindingRecord {
        approval_id,
        subject_id: &request.subject_id,
        session_id: &request.session_id,
        turn_id: &request.turn_id,
        binding_digest: digest,
    }
}

pub fn risk(level: RiskLevel) -> &'static str {
    match level {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
        RiskLevel::Critical => "critical",
    }
}

/// 复核绑定、所有者与会话归属后提交决定；重复命令按原回执返回。
pub fn commit_runtime_decision(
    backend: &dyn ApprovalHttpBackend,
    approval_id: &str,
    input: &RuntimeDecision,
    decision: RuntimeApprovalDecisionKind,
    owner: Option<&DecisionOwner>,
    expected_session: Option<&str>,
) -> Result<(), ApprovalHttpError> {
    if !is_runtime_approval_id(approval_id) {
        return Err(ApprovalHttpError::NotFound);
    }
    let store = backend.store().ok_or(ApprovalHttpError::Unavailable)?;
    let binding = store
        .binding(approval_id)?
        .ok_or(ApprovalHttpError::NotFound)?;
    if owner.is_some_and(|owner| owner.subject != binding.subject_id)
        || expected_session.is_some_and(|session| session != binding.session_id)
    {
        return Err(ApprovalHttpError::NotFound);
    }
    let decision_digest = hash(json!([input.request_id, decision.as_str()]));
    let record = RuntimeApprovalDecision {
        binding: &binding,
        request_id: &input.request_id,
        idempotency_key: &input.idempotency_key,
        decision_digest: &decision_digest,
        decision,
        turn_state_version: input.turn_state_version,
        now: current_unix_time()?,
    };
    if store.replay_decision(record)? {
        return Ok(());
    }
    let actor = owner.map_or(RuntimeApprovalActor::Trusted, |owner| {
        RuntimeApprovalActor::OwnerDevice(&owner.device)
    });
    let committed = if decision == RuntimeApprovalDecisionKind::Approved {
        // 首次批准须由当前 Policy 代接纳，代际卸载等待这次事务结束。
        let mut outcome = None;
        let ran = backend.with_gateway(&mut |_gateway| {
            outcome = Some(store.commit_decision(record, actor));
        });
        if !ran {
            return Err(ApprovalHttpError::Unavailable);
        }
        outcome.ok_or(ApprovalHttpError::Unavailable)?
    } else {
        store.commit_decision(record, actor)
    };
    match committed {
        Ok(()) => Ok(()),
        Err(error) => {
            // 两个相同决定可能先后通过读取。输掉 CAS 后再核对原回执。
            if error == RuntimeApprovalStoreError::StateConflict && store.replay_decision(record)? {
                Ok(())
            } else {
                Err(error.into())
            }
        }
    }
}

pub(crate) fn hash(value: serde_json::Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

pub(crate) fn current_unix_time() -> Result<u64, ApprovalInputError> {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| ApprovalInputError::ClockUnavailable)
}

/// 审批 HTTP 边界与宿主共用的错误映射。
pub enum ApprovalHttpError {
    Input(ApprovalInputError),
    Validation(&'static str, Option<String>),
    Launcher(StatusCode, &'static str),
    Gateway(GatewayError),
    NotFound,
    Conflict,
    SessionRecoveryRequired,
    WriteContention,
    OutcomeUnknown,
    Unavailable,
}

#[derive(Debug)]
pub enum ApprovalInputError {
    InvalidRisk(String),
    ClockUnavailable,
}

impl From<ApprovalInputError> for ApprovalHttpError {
    fn from(error: ApprovalInputError) -> Self {
        Self::Input(error)
    }
}

impl From<GatewayError> for ApprovalHttpError {
    fn from(error: GatewayError) -> Self {
        Self::Gateway(error)
    }
}

impl From<RuntimeApprovalStoreError> for ApprovalHttpError {
    fn from(error: RuntimeApprovalStoreError) -> Self {
        match error {
            RuntimeApprovalStoreError::NotFound => Self::NotFound,
            RuntimeApprovalStoreError::StateConflict
            | RuntimeApprovalStoreError::IdempotencyConflict => Self::Conflict,
            RuntimeApprovalStoreError::SessionRecoveryRequired => Self::SessionRecoveryRequired,
            RuntimeApprovalStoreError::WriteContention => Self::WriteContention,
            RuntimeApprovalStoreError::OutcomeUnknown => Self::OutcomeUnknown,
            RuntimeApprovalStoreError::Unavailable => Self::Unavailable,
        }
    }
}

impl IntoResponse for ApprovalHttpError {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            Self::Input(error) => return input_error(error),
            Self::Validation(detail, request_id) => {
                return validation(detail, request_id.as_deref());
            }
            Self::Gateway(error) => return gateway_error(error),
            Self::Launcher(status, detail) => (
                status,
                ErrorResponse::new("permission_denied", detail, false).with_status(status),
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                ErrorResponse::new("not_found", "approval not found", false),
            ),
            Self::Conflict => (
                StatusCode::CONFLICT,
                ErrorResponse::new(
                    "conflict",
                    "approval binding, version, or decision changed",
                    false,
                ),
            ),
            Self::SessionRecoveryRequired => (
                StatusCode::CONFLICT,
                ErrorResponse::new(
                    "session_recovery_required",
                    "Session requires operator recovery",
                    false,
                ),
            ),
            Self::WriteContention => (
                StatusCode::CONFLICT,
                ErrorResponse::new("conflict", "approval write lock is busy", true),
            ),
            Self::OutcomeUnknown => (
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorResponse::new(
                    "unavailable",
                    "approval write outcome is unavailable",
                    false,
                ),
            ),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorResponse::new("unavailable", "approval persistence is unavailable", true),
            ),
        };
        agent_plugin_http::ApiError::from(body.with_status(status)).into_response()
    }
}

fn input_error(error: ApprovalInputError) -> Response {
    match error {
        ApprovalInputError::InvalidRisk(detail) => validation(&detail, None),
        ApprovalInputError::ClockUnavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            agent_plugin_http::ApiError::from(ErrorResponse::new(
                "unavailable",
                "approval clock is unavailable",
                true,
            )),
        )
            .into_response(),
    }
}

fn validation(detail: &str, request_id: Option<&str>) -> Response {
    let mut error = ErrorResponse::new("validation", detail, false);
    if let Some(request_id) = request_id {
        error = error.with_request_id(request_id);
    }
    agent_plugin_http::ApiError::from(error).into_response()
}

fn gateway_error(error: GatewayError) -> Response {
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
    agent_plugin_http::ApiError::from(body.with_status(status)).into_response()
}

/// 决定受理后的统一回执响应。
pub fn accepted(result: Result<String, ApprovalHttpError>) -> Response {
    match result {
        Ok(receipt_id) => (
            StatusCode::ACCEPTED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "approval_id": receipt_id, "state": "resolved" })),
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

/// Validate and commit a decision carried by the session transport.
pub fn execute_linked_decision(
    backend: &dyn crate::ApprovalHttpBackend,
    input: &RuntimeDecision,
    expected_approval: Option<&str>,
    expected_session: Option<&str>,
    resolve_owner: impl FnOnce(&str) -> Result<Option<DecisionOwner>, ApprovalHttpError>,
) -> Response {
    let Some((decision, _)) = parse_decision(&input.decision) else {
        return validation("decision must be approved, denied, or cancelled", None);
    };
    if expected_approval.is_some_and(|id| id != input.approval_id) {
        return validation("approval identifier must match the request path", None);
    }
    if let Err(error) = validate_runtime_decision(input) {
        return error.into_response();
    }
    let owner = match resolve_owner(&input.approval_id) {
        Ok(owner) => owner,
        Err(error) => return error.into_response(),
    };
    let result = commit_runtime_decision(
        backend,
        &input.approval_id,
        input,
        decision,
        owner.as_ref(),
        expected_session,
    );
    accepted(result.map(|()| input.approval_id.clone()))
}
