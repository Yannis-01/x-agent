//! 运行时审批接口的 HTTP 边界：能力评估、审批回复与授权查询。
//!
//! 协议转换和持久幂等语义由本插件持有；宿主鉴权中间件已经完成令牌与浏览器校验，
//! 处理器只读取请求扩展里的身份，不重复校验令牌。

use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use authorization_and_approval_contracts::services::GatewayGuard;
use authorization_and_approval_contracts::{
    ApprovalBindingRecord, AutomaticPolicyDecision, NewApprovalRequest, PolicyEvaluationAudit,
    RuntimeApprovalActor, RuntimeApprovalBinding, RuntimeApprovalDecision,
    RuntimeApprovalDecisionKind, RuntimeApprovalService, RuntimeApprovalStore,
    RuntimeApprovalStoreError,
};
use axum::{
    Json, Router,
    extract::{Extension, Path, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::capability::{
    ApprovalResponse, CapabilityRequest, GatewayError, PolicyDecision, RiskLevel, binding_digest,
    risk,
};
use core_runtime_services::http_server::{DeviceIdentity, RequestPrincipal};
use core_wire::ErrorResponse;
use core_wire::requests::permission::{ApprovalRespondRequest, CapabilityHttpRequest};
use core_wire::responses::permission::PolicyDecisionResponse;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{io, sync::Arc, time::UNIX_EPOCH};

const EVALUATE_PATH: &str = "/api/v1/capabilities/evaluate";
const RESPOND_PATH: &str = "/api/v1/approvals/{approval_id}/respond";
const AUTHORIZE_PATH: &str = "/api/v1/approvals/{approval_id}/authorize";

/// 审批接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::POST,
        path: EVALUATE_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "approval persistence is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: RESPOND_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "approval persistence is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: AUTHORIZE_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "approval persistence is unavailable",
    },
];

/// 审批 HTTP 边界需要的宿主能力。
///
/// 生产装配由插件自己的服务与策略服务实现；独立 `core_bootstrap::router` 入口用
/// 组合根状态实现同一组方法，保证嵌入宿主和既有测试不需要挂载完整服务。
pub trait ApprovalHttpBackend: Send + Sync + 'static {
    fn store(&self) -> Option<&dyn RuntimeApprovalStore>;
    fn permits_ephemeral(&self) -> bool;
    /// 取得策略网关并执行一次操作；无法取得当前代次的网关时返回 `false`。
    fn with_gateway(&self, run: &mut dyn FnMut(&mut GatewayGuard<'_>)) -> bool;
}

struct PluginBackend {
    context: cordis_plugin_sdk::Context,
    store: Arc<RuntimeApprovalService>,
}

impl ApprovalHttpBackend for PluginBackend {
    fn store(&self) -> Option<&dyn RuntimeApprovalStore> {
        Some(self.store.as_ref())
    }

    fn permits_ephemeral(&self) -> bool {
        false
    }

    fn with_gateway(&self, run: &mut dyn FnMut(&mut GatewayGuard<'_>)) -> bool {
        let Ok(reference) = self
            .context
            .get::<authorization_and_approval_contracts::PolicyService>()
        else {
            return false;
        };
        reference
            .trace(self.context.clone())
            .call(|service, _| {
                let Some(mut guard) = service.lock() else {
                    return false;
                };
                run(&mut guard);
                true
            })
            .unwrap_or(false)
    }
}

pub(crate) fn plugin_backend(
    context: cordis_plugin_sdk::Context,
    store: Arc<RuntimeApprovalService>,
) -> Arc<dyn ApprovalHttpBackend> {
    Arc::new(PluginBackend { context, store })
}

#[derive(Clone)]
struct HttpState {
    backend: Arc<dyn ApprovalHttpBackend>,
}

#[derive(Clone)]
struct Owner {
    subject: String,
    device: String,
}

enum HttpError {
    Input(InputError),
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

enum InputError {
    InvalidRisk(String),
    ClockUnavailable,
}

impl From<InputError> for HttpError {
    fn from(error: InputError) -> Self {
        Self::Input(error)
    }
}

impl From<GatewayError> for HttpError {
    fn from(error: GatewayError) -> Self {
        Self::Gateway(error)
    }
}

impl From<RuntimeApprovalStoreError> for HttpError {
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

impl IntoResponse for HttpError {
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
        (status, Json(body.with_status(status))).into_response()
    }
}

fn input_error(error: InputError) -> Response {
    match error {
        InputError::InvalidRisk(detail) => validation(&detail, None),
        InputError::ClockUnavailable => (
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

fn validation(detail: &str, request_id: Option<&str>) -> Response {
    let mut error = ErrorResponse::new("validation", detail, false);
    if let Some(request_id) = request_id {
        error = error.with_request_id(request_id);
    }
    (StatusCode::BAD_REQUEST, Json(error)).into_response()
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
    (status, Json(body)).into_response()
}

fn json_rejection(error: JsonRejection) -> Response {
    let status = match error.status() {
        StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
        status => status,
    };
    (
        status,
        Json(
            ErrorResponse::new("validation", "invalid JSON request body", false)
                .with_status(status),
        ),
    )
        .into_response()
}

fn accepted(result: Result<String, HttpError>) -> Response {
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

fn require_launcher(principal: Option<RequestPrincipal>) -> Result<(), HttpError> {
    match principal {
        Some(RequestPrincipal::Launcher) => Ok(()),
        Some(RequestPrincipal::Device { .. }) => Err(HttpError::Launcher(
            StatusCode::FORBIDDEN,
            "a trusted launcher is required for this command",
        )),
        None => Err(HttpError::Launcher(
            StatusCode::UNAUTHORIZED,
            "Bearer token required",
        )),
    }
}

fn runtime_owner(
    approval_id: &str,
    principal: Option<RequestPrincipal>,
    device: Option<DeviceIdentity>,
) -> Result<Option<Owner>, HttpError> {
    if !is_runtime_approval_id(approval_id) {
        require_launcher(principal)?;
        return Ok(None);
    }
    match principal {
        Some(RequestPrincipal::Launcher) => Ok(None),
        Some(RequestPrincipal::Device { owner_id }) => {
            // 审批专用操作员令牌不携带设备身份，按可信操作者处理。
            Ok(device.map(|device| Owner {
                subject: owner_id,
                device: device.device_id,
            }))
        }
        None => Err(HttpError::Launcher(
            StatusCode::UNAUTHORIZED,
            "Bearer token required",
        )),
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

fn parse_risk(value: &str) -> Result<RiskLevel, String> {
    match value.to_ascii_lowercase().as_str() {
        "low" => Ok(RiskLevel::Low),
        "medium" => Ok(RiskLevel::Medium),
        "high" => Ok(RiskLevel::High),
        "critical" => Ok(RiskLevel::Critical),
        _ => Err(format!("unsupported risk level: {value}")),
    }
}

fn to_capability_request(input: CapabilityHttpRequest) -> Result<CapabilityRequest, InputError> {
    let risk = parse_risk(&input.risk).map_err(InputError::InvalidRisk)?;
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

fn current_unix_time() -> Result<u64, InputError> {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| InputError::ClockUnavailable)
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

fn binding<'a>(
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

fn hash(value: serde_json::Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

fn is_runtime_approval_id(id: &str) -> bool {
    id.strip_prefix("approval-turn-").is_some_and(|reply| {
        reply.len() == 32
            && reply
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn durable_evaluate(
    gateway: &mut GatewayGuard<'_>,
    store: &dyn RuntimeApprovalStore,
    request: &CapabilityRequest,
) -> Result<PolicyDecision, HttpError> {
    // 审批标识在进程重启后也不可复用。
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| HttpError::Unavailable)?;
    let decision = gateway
        .evaluate_with_approval_id(request, format!("approval-http-{}", hex::encode(bytes)))
        .map_err(HttpError::Gateway)?;
    match &decision {
        PolicyDecision::Allow => {
            persist_automatic_decision(store, request, AutomaticPolicyDecision::Allow)?
        }
        PolicyDecision::Deny { .. } => {
            persist_automatic_decision(store, request, AutomaticPolicyDecision::Deny)?
        }
        PolicyDecision::RequireApproval {
            approval_id,
            expires_at,
        } => {
            let digest = binding_digest(request);
            let result = store.create_legacy_approval(NewApprovalRequest {
                binding: binding(approval_id, request, &digest),
                plugin_id: &request.plugin_id,
                parameter_digest: &request.parameter_digest,
                risk: risk(request.risk),
                policy_version: &request.policy_version,
                expires_at: *expires_at,
                overview: None,
            });
            if let Err(error) = result {
                gateway.discard_pending_approval(approval_id);
                return Err(error.into());
            }
        }
    }
    Ok(decision)
}

fn persist_automatic_decision(
    store: &dyn RuntimeApprovalStore,
    request: &CapabilityRequest,
    decision: AutomaticPolicyDecision,
) -> Result<(), HttpError> {
    // 能力名、操作、参数摘要和权限集都不作为审计自由文本写入。
    let resource = hash(json!([
        request.plugin_id,
        request.capability,
        request.action
    ]));
    store
        .audit_policy_evaluation(PolicyEvaluationAudit {
            trace_id: &request.request_id,
            request_id: &request.request_id,
            subject_id: &request.subject_id,
            session_id: &request.session_id,
            turn_id: &request.turn_id,
            plugin_id: &request.plugin_id,
            plugin_version: &request.plugin_version,
            resource_digest: &resource,
            binding_digest: &binding_digest(request),
            decision,
            now: request.now,
        })
        .map_err(HttpError::from)
}

struct Command<'a> {
    approval_id: &'a str,
    request: &'a CapabilityRequest,
    idempotency_key: &'a str,
    state_version: i64,
    decision: RuntimeApprovalDecisionKind,
    response: ApprovalResponse,
}

fn durable_respond(
    gateway: &mut GatewayGuard<'_>,
    store: &dyn RuntimeApprovalStore,
    command: Command<'_>,
) -> Result<(), HttpError> {
    let binding = RuntimeApprovalBinding {
        approval_id: command.approval_id.to_owned(),
        subject_id: command.request.subject_id.clone(),
        session_id: command.request.session_id.clone(),
        turn_id: command.request.turn_id.clone(),
        binding_digest: binding_digest(command.request),
    };
    let decision_digest = hash(json!([
        command.request.request_id,
        command.decision.as_str()
    ]));
    let record = RuntimeApprovalDecision {
        binding: &binding,
        request_id: &command.request.request_id,
        idempotency_key: command.idempotency_key,
        decision_digest: &decision_digest,
        decision: command.decision,
        turn_state_version: command.state_version,
        now: command.request.now,
    };
    if store.replay_decision(record)? {
        return Ok(());
    }
    // 持有同一网关锁直至持久提交，通过校验的决定才在进程内可见。
    let current = gateway
        .authorize(command.approval_id, command.request)
        .map_err(HttpError::Gateway)?;
    if !matches!(current, PolicyDecision::RequireApproval { .. }) {
        return Err(GatewayError::ApprovalAlreadyResolved.into());
    }
    store.commit_decision(record, RuntimeApprovalActor::Trusted)?;
    gateway
        .respond(command.approval_id, command.request, command.response)
        .map_err(HttpError::Gateway)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeDecision {
    request_id: String,
    idempotency_key: String,
    approval_id: String,
    turn_state_version: i64,
    decision: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DecisionInput {
    Runtime(RuntimeDecision),
    Legacy(Box<ApprovalRespondRequest>),
}

impl HttpState {
    async fn evaluate(
        &self,
        principal: Option<RequestPrincipal>,
        input: Result<Json<CapabilityHttpRequest>, JsonRejection>,
    ) -> Response {
        if let Err(error) = require_launcher(principal) {
            return error.into_response();
        }
        let input = match input {
            Ok(Json(input)) => input,
            Err(error) => return json_rejection(error),
        };
        let request = match to_capability_request(input) {
            Ok(request) => request,
            Err(error) => return HttpError::Input(error).into_response(),
        };
        let backend = self.backend.clone();
        let result = tokio::task::spawn_blocking(move || evaluate_with(backend, request))
            .await
            .unwrap_or(Err(HttpError::OutcomeUnknown));
        match result {
            Ok(decision) => {
                (StatusCode::OK, Json(policy_decision_response(decision))).into_response()
            }
            Err(error) => error.into_response(),
        }
    }

    async fn respond(
        &self,
        principal: Option<RequestPrincipal>,
        device: Option<DeviceIdentity>,
        approval_id: String,
        input: Result<Json<DecisionInput>, JsonRejection>,
    ) -> Response {
        let input = match input {
            Ok(Json(input)) => input,
            Err(error) => return json_rejection(error),
        };
        match input {
            DecisionInput::Runtime(input) => {
                let Some((decision, _)) = parse_decision(&input.decision) else {
                    return validation("decision must be approved, denied, or cancelled", None);
                };
                if input.approval_id != approval_id {
                    return validation("approval identifier must match the request path", None);
                }
                if input.request_id.trim().is_empty()
                    || input.idempotency_key.trim().is_empty()
                    || input.turn_state_version < 0
                {
                    return validation(
                        "approval response requires request, idempotency and version",
                        None,
                    );
                }
                let owner = match runtime_owner(&approval_id, principal, device) {
                    Ok(owner) => owner,
                    Err(error) => return error.into_response(),
                };
                let backend = self.backend.clone();
                let path = approval_id.clone();
                let receipt = input.approval_id.clone();
                let result = tokio::task::spawn_blocking(move || {
                    respond_runtime_with(backend, &path, &input, decision, owner.as_ref())
                })
                .await
                .unwrap_or(Err(HttpError::OutcomeUnknown));
                accepted(result.map(|()| receipt))
            }
            DecisionInput::Legacy(input) => {
                if let Err(error) = require_launcher(principal) {
                    return error.into_response();
                }
                let Some((decision, response)) = parse_decision(&input.decision) else {
                    return validation("decision must be approved, denied, or cancelled", None);
                };
                if input
                    .approval_id
                    .as_ref()
                    .is_some_and(|id| id != &approval_id)
                {
                    return validation("approval identifier must match the request path", None);
                }
                let idempotency_key = input.idempotency_key.clone();
                let turn_state_version = input.turn_state_version;
                let request = match to_capability_request(input.capability) {
                    Ok(request) => request,
                    Err(error) => return HttpError::Input(error).into_response(),
                };
                let backend = self.backend.clone();
                let path = approval_id.clone();
                let receipt_id = approval_id;
                let result = tokio::task::spawn_blocking(move || {
                    respond_legacy_with(
                        backend,
                        &path,
                        request,
                        idempotency_key,
                        turn_state_version,
                        decision,
                        response,
                    )
                })
                .await
                .unwrap_or(Err(HttpError::OutcomeUnknown));
                accepted(result.map(|()| receipt_id))
            }
        }
    }

    async fn authorize(
        &self,
        principal: Option<RequestPrincipal>,
        approval_id: String,
        input: Result<Json<CapabilityHttpRequest>, JsonRejection>,
    ) -> Response {
        if let Err(error) = require_launcher(principal) {
            return error.into_response();
        }
        let input = match input {
            Ok(Json(input)) => input,
            Err(error) => return json_rejection(error),
        };
        let request = match to_capability_request(input) {
            Ok(request) => request,
            Err(error) => return HttpError::Input(error).into_response(),
        };
        let backend = self.backend.clone();
        let result =
            tokio::task::spawn_blocking(move || authorize_with(backend, &approval_id, request))
                .await
                .unwrap_or(Err(HttpError::OutcomeUnknown));
        match result {
            Ok(decision) => {
                (StatusCode::OK, Json(policy_decision_response(decision))).into_response()
            }
            Err(error) => error.into_response(),
        }
    }
}

fn evaluate_with(
    backend: Arc<dyn ApprovalHttpBackend>,
    mut request: CapabilityRequest,
) -> Result<PolicyDecision, HttpError> {
    let mut outcome = None;
    let ran = backend.with_gateway(&mut |gateway| {
        let store = backend.store();
        if store.is_none() && !backend.permits_ephemeral() {
            outcome = Some(Err(HttpError::Unavailable));
            return;
        }
        request.now = match current_unix_time() {
            Ok(now) => now,
            Err(error) => {
                outcome = Some(Err(HttpError::Input(error)));
                return;
            }
        };
        outcome = Some(match store {
            Some(store) => durable_evaluate(gateway, store, &request),
            None => gateway.evaluate(&request).map_err(HttpError::Gateway),
        });
    });
    if !ran {
        return Err(HttpError::Unavailable);
    }
    outcome.ok_or(HttpError::Unavailable)?
}

fn respond_runtime_with(
    backend: Arc<dyn ApprovalHttpBackend>,
    approval_id: &str,
    input: &RuntimeDecision,
    decision: RuntimeApprovalDecisionKind,
    owner: Option<&Owner>,
) -> Result<(), HttpError> {
    if !is_runtime_approval_id(approval_id) {
        return Err(HttpError::NotFound);
    }
    let store = backend.store().ok_or(HttpError::Unavailable)?;
    let binding = store.binding(approval_id)?.ok_or(HttpError::NotFound)?;
    if owner.is_some_and(|owner| owner.subject != binding.subject_id) {
        return Err(HttpError::NotFound);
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
            return Err(HttpError::Unavailable);
        }
        outcome.ok_or(HttpError::Unavailable)?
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

fn respond_legacy_with(
    backend: Arc<dyn ApprovalHttpBackend>,
    approval_id: &str,
    mut request: CapabilityRequest,
    idempotency_key: Option<String>,
    turn_state_version: Option<i64>,
    decision: RuntimeApprovalDecisionKind,
    response: ApprovalResponse,
) -> Result<(), HttpError> {
    let mut outcome = None;
    let ran = backend.with_gateway(&mut |gateway| {
        let store = backend.store();
        if store.is_none() && !backend.permits_ephemeral() {
            outcome = Some(Err(HttpError::Unavailable));
            return;
        }
        request.now = match current_unix_time() {
            Ok(now) => now,
            Err(error) => {
                outcome = Some(Err(HttpError::Input(error)));
                return;
            }
        };
        let Some(store) = store else {
            outcome = Some(
                gateway
                    .respond(approval_id, &request, response)
                    .map_err(HttpError::Gateway),
            );
            return;
        };
        let Some(key) = idempotency_key
            .as_deref()
            .filter(|key| !key.trim().is_empty())
        else {
            outcome = Some(Err(HttpError::Validation(
                "approval response requires idempotency_key",
                Some(request.request_id.clone()),
            )));
            return;
        };
        let Some(version) = turn_state_version.filter(|version| *version >= 0) else {
            outcome = Some(Err(HttpError::Validation(
                "approval response requires a valid turn_state_version",
                Some(request.request_id.clone()),
            )));
            return;
        };
        if request.request_id.trim().is_empty() {
            outcome = Some(Err(HttpError::Validation(
                "approval response requires request_id",
                None,
            )));
            return;
        }
        outcome = Some(durable_respond(
            gateway,
            store,
            Command {
                approval_id,
                request: &request,
                idempotency_key: key,
                state_version: version,
                decision,
                response,
            },
        ));
    });
    if !ran {
        return Err(HttpError::Unavailable);
    }
    outcome.ok_or(HttpError::Unavailable)?
}

fn authorize_with(
    backend: Arc<dyn ApprovalHttpBackend>,
    approval_id: &str,
    mut request: CapabilityRequest,
) -> Result<PolicyDecision, HttpError> {
    let mut outcome = None;
    let ran = backend.with_gateway(&mut |gateway| {
        let store = backend.store();
        if store.is_none() && !backend.permits_ephemeral() {
            outcome = Some(Err(HttpError::Unavailable));
            return;
        }
        request.now = match current_unix_time() {
            Ok(now) => now,
            Err(error) => {
                outcome = Some(Err(HttpError::Input(error)));
                return;
            }
        };
        outcome = Some((|| {
            let decision = gateway
                .authorize(approval_id, &request)
                .map_err(HttpError::Gateway)?;
            if let Some(store) = store {
                let digest = binding_digest(&request);
                store
                    .verify_legacy_approval(
                        &binding(approval_id, &request, &digest),
                        request.now,
                        matches!(decision, PolicyDecision::Allow),
                    )
                    .map_err(HttpError::from)?;
            }
            Ok(decision)
        })());
    });
    if !ran {
        return Err(HttpError::Unavailable);
    }
    outcome.ok_or(HttpError::Unavailable)?
}

/// 为当前代次登记全部审批路由。任何一条登记失败都会阻止插件激活。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    backend: Arc<dyn ApprovalHttpBackend>,
) -> io::Result<()> {
    let state = HttpState { backend };

    let approval = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        EVALUATE_PATH,
        move |principal: Option<Extension<RequestPrincipal>>,
              input: Result<Json<CapabilityHttpRequest>, JsonRejection>| {
            let approval = approval.clone();
            async move {
                approval
                    .evaluate(principal.map(|Extension(principal)| principal), input)
                    .await
            }
        },
    )?;

    let approval = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        RESPOND_PATH,
        move |principal: Option<Extension<RequestPrincipal>>,
              device: Option<Extension<DeviceIdentity>>,
              Path(approval_id): Path<String>,
              input: Result<Json<DecisionInput>, JsonRejection>| {
            let approval = approval.clone();
            async move {
                approval
                    .respond(
                        principal.map(|Extension(principal)| principal),
                        device.map(|Extension(device)| device),
                        approval_id,
                        input,
                    )
                    .await
            }
        },
    )?;

    let approval = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        AUTHORIZE_PATH,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(approval_id): Path<String>,
              input: Result<Json<CapabilityHttpRequest>, JsonRejection>| {
            let approval = approval.clone();
            async move {
                approval
                    .authorize(
                        principal.map(|Extension(principal)| principal),
                        approval_id,
                        input,
                    )
                    .await
            }
        },
    )?;

    Ok(())
}

/// 独立 `core_bootstrap::router` 使用的路由表；与插件激活时登记的处理器完全相同。
pub fn standalone_routes(backend: Arc<dyn ApprovalHttpBackend>) -> Router {
    let evaluate = HttpState {
        backend: backend.clone(),
    };
    let respond = HttpState {
        backend: backend.clone(),
    };
    let authorize = HttpState { backend };
    Router::new()
        .route(
            EVALUATE_PATH,
            post(
                move |principal: Option<Extension<RequestPrincipal>>,
                      input: Result<Json<CapabilityHttpRequest>, JsonRejection>| {
                    let evaluate = evaluate.clone();
                    async move {
                        evaluate
                            .evaluate(principal.map(|Extension(principal)| principal), input)
                            .await
                    }
                },
            ),
        )
        .route(
            RESPOND_PATH,
            post(
                move |principal: Option<Extension<RequestPrincipal>>,
                      device: Option<Extension<DeviceIdentity>>,
                      Path(approval_id): Path<String>,
                      input: Result<Json<DecisionInput>, JsonRejection>| {
                    let respond = respond.clone();
                    async move {
                        respond
                            .respond(
                                principal.map(|Extension(principal)| principal),
                                device.map(|Extension(device)| device),
                                approval_id,
                                input,
                            )
                            .await
                    }
                },
            ),
        )
        .route(
            AUTHORIZE_PATH,
            post(
                move |principal: Option<Extension<RequestPrincipal>>,
                      Path(approval_id): Path<String>,
                      input: Result<Json<CapabilityHttpRequest>, JsonRejection>| {
                    let authorize = authorize.clone();
                    async move {
                        authorize
                            .authorize(
                                principal.map(|Extension(principal)| principal),
                                approval_id,
                                input,
                            )
                            .await
                    }
                },
            ),
        )
}
