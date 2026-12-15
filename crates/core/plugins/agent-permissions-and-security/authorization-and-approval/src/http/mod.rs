//! 运行时审批接口的 HTTP 边界：能力评估、审批回复与授权查询。
//!
//! 协议转换和持久幂等语义由本插件持有；宿主鉴权中间件已经完成令牌与浏览器校验，
//! 处理器只读取请求扩展里的身份，不重复校验令牌。

mod renewal;
pub use renewal::{CANDIDATES_PATH, RenewalHttpBackend, renewal_routes};

use crate::plugin::approval::decision::{
    ApprovalHttpError, ApprovalInputError, DecisionOwner, RuntimeDecision, accepted,
    commit_runtime_decision, current_unix_time, hash, is_runtime_approval_id, parse_decision,
    validate_runtime_decision,
};
use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use authorization_and_approval_contracts::services::GatewayGuard;
use authorization_and_approval_contracts::{
    ApprovalBindingRecord, AutomaticPolicyDecision, NewApprovalRequest, PolicyEvaluationAudit,
    RuntimeApprovalActor, RuntimeApprovalBinding, RuntimeApprovalDecision,
    RuntimeApprovalDecisionKind, RuntimeApprovalService, RuntimeApprovalStore,
};
use axum::{
    Json, Router,
    extract::{Extension, Path, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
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
use std::{io, sync::Arc};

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

fn validation(detail: &'static str, request_id: Option<&str>) -> Response {
    ApprovalHttpError::Validation(detail, request_id.map(str::to_owned)).into_response()
}

fn require_launcher(principal: Option<RequestPrincipal>) -> Result<(), ApprovalHttpError> {
    match principal {
        Some(RequestPrincipal::Launcher) => Ok(()),
        Some(RequestPrincipal::Device { .. }) => Err(ApprovalHttpError::Launcher(
            StatusCode::FORBIDDEN,
            "a trusted launcher is required for this command",
        )),
        None => Err(ApprovalHttpError::Launcher(
            StatusCode::UNAUTHORIZED,
            "Bearer token required",
        )),
    }
}

fn runtime_owner(
    approval_id: &str,
    principal: Option<RequestPrincipal>,
    device: Option<DeviceIdentity>,
) -> Result<Option<DecisionOwner>, ApprovalHttpError> {
    if !is_runtime_approval_id(approval_id) {
        require_launcher(principal)?;
        return Ok(None);
    }
    match principal {
        Some(RequestPrincipal::Launcher) => Ok(None),
        Some(RequestPrincipal::Device { owner_id }) => {
            // 审批专用操作员令牌不携带设备身份，按可信操作者处理。
            Ok(device.map(|device| DecisionOwner {
                subject: owner_id,
                device: device.device_id,
            }))
        }
        None => Err(ApprovalHttpError::Launcher(
            StatusCode::UNAUTHORIZED,
            "Bearer token required",
        )),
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

fn durable_evaluate(
    gateway: &mut GatewayGuard<'_>,
    store: &dyn RuntimeApprovalStore,
    request: &CapabilityRequest,
) -> Result<PolicyDecision, ApprovalHttpError> {
    // 审批标识在进程重启后也不可复用。
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| ApprovalHttpError::Unavailable)?;
    let decision = gateway
        .evaluate_with_approval_id(request, format!("approval-http-{}", hex::encode(bytes)))
        .map_err(ApprovalHttpError::Gateway)?;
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
) -> Result<(), ApprovalHttpError> {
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
        .map_err(ApprovalHttpError::from)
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
) -> Result<(), ApprovalHttpError> {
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
        .map_err(ApprovalHttpError::Gateway)?;
    if !matches!(current, PolicyDecision::RequireApproval { .. }) {
        return Err(GatewayError::ApprovalAlreadyResolved.into());
    }
    store.commit_decision(record, RuntimeApprovalActor::Trusted)?;
    gateway
        .respond(command.approval_id, command.request, command.response)
        .map_err(ApprovalHttpError::Gateway)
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
            Err(error) => return ApprovalHttpError::Input(error).into_response(),
        };
        let backend = self.backend.clone();
        let result = tokio::task::spawn_blocking(move || evaluate_with(backend, request))
            .await
            .unwrap_or(Err(ApprovalHttpError::OutcomeUnknown));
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
                if let Err(error) = validate_runtime_decision(&input) {
                    return error.into_response();
                }
                let owner = match runtime_owner(&approval_id, principal, device) {
                    Ok(owner) => owner,
                    Err(error) => return error.into_response(),
                };
                let backend = self.backend.clone();
                let path = approval_id.clone();
                let receipt = input.approval_id.clone();
                let result = tokio::task::spawn_blocking(move || {
                    commit_runtime_decision(
                        backend.as_ref(),
                        &path,
                        &input,
                        decision,
                        owner.as_ref(),
                        None,
                    )
                })
                .await
                .unwrap_or(Err(ApprovalHttpError::OutcomeUnknown));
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
                    Err(error) => return ApprovalHttpError::Input(error).into_response(),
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
                .unwrap_or(Err(ApprovalHttpError::OutcomeUnknown));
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
            Err(error) => return ApprovalHttpError::Input(error).into_response(),
        };
        let backend = self.backend.clone();
        let result =
            tokio::task::spawn_blocking(move || authorize_with(backend, &approval_id, request))
                .await
                .unwrap_or(Err(ApprovalHttpError::OutcomeUnknown));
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
) -> Result<PolicyDecision, ApprovalHttpError> {
    let mut outcome = None;
    let ran = backend.with_gateway(&mut |gateway| {
        let store = backend.store();
        if store.is_none() && !backend.permits_ephemeral() {
            outcome = Some(Err(ApprovalHttpError::Unavailable));
            return;
        }
        request.now = match current_unix_time() {
            Ok(now) => now,
            Err(error) => {
                outcome = Some(Err(ApprovalHttpError::Input(error)));
                return;
            }
        };
        outcome = Some(match store {
            Some(store) => durable_evaluate(gateway, store, &request),
            None => gateway
                .evaluate(&request)
                .map_err(ApprovalHttpError::Gateway),
        });
    });
    if !ran {
        return Err(ApprovalHttpError::Unavailable);
    }
    outcome.ok_or(ApprovalHttpError::Unavailable)?
}

fn respond_legacy_with(
    backend: Arc<dyn ApprovalHttpBackend>,
    approval_id: &str,
    mut request: CapabilityRequest,
    idempotency_key: Option<String>,
    turn_state_version: Option<i64>,
    decision: RuntimeApprovalDecisionKind,
    response: ApprovalResponse,
) -> Result<(), ApprovalHttpError> {
    let mut outcome = None;
    let ran = backend.with_gateway(&mut |gateway| {
        let store = backend.store();
        if store.is_none() && !backend.permits_ephemeral() {
            outcome = Some(Err(ApprovalHttpError::Unavailable));
            return;
        }
        request.now = match current_unix_time() {
            Ok(now) => now,
            Err(error) => {
                outcome = Some(Err(ApprovalHttpError::Input(error)));
                return;
            }
        };
        let Some(store) = store else {
            outcome = Some(
                gateway
                    .respond(approval_id, &request, response)
                    .map_err(ApprovalHttpError::Gateway),
            );
            return;
        };
        let Some(key) = idempotency_key
            .as_deref()
            .filter(|key| !key.trim().is_empty())
        else {
            outcome = Some(Err(ApprovalHttpError::Validation(
                "approval response requires idempotency_key",
                Some(request.request_id.clone()),
            )));
            return;
        };
        let Some(version) = turn_state_version.filter(|version| *version >= 0) else {
            outcome = Some(Err(ApprovalHttpError::Validation(
                "approval response requires a valid turn_state_version",
                Some(request.request_id.clone()),
            )));
            return;
        };
        if request.request_id.trim().is_empty() {
            outcome = Some(Err(ApprovalHttpError::Validation(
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
        return Err(ApprovalHttpError::Unavailable);
    }
    outcome.ok_or(ApprovalHttpError::Unavailable)?
}

fn authorize_with(
    backend: Arc<dyn ApprovalHttpBackend>,
    approval_id: &str,
    mut request: CapabilityRequest,
) -> Result<PolicyDecision, ApprovalHttpError> {
    let mut outcome = None;
    let ran = backend.with_gateway(&mut |gateway| {
        let store = backend.store();
        if store.is_none() && !backend.permits_ephemeral() {
            outcome = Some(Err(ApprovalHttpError::Unavailable));
            return;
        }
        request.now = match current_unix_time() {
            Ok(now) => now,
            Err(error) => {
                outcome = Some(Err(ApprovalHttpError::Input(error)));
                return;
            }
        };
        outcome = Some((|| {
            let decision = gateway
                .authorize(approval_id, &request)
                .map_err(ApprovalHttpError::Gateway)?;
            if let Some(store) = store {
                let digest = binding_digest(&request);
                store
                    .verify_legacy_approval(
                        &binding(approval_id, &request, &digest),
                        request.now,
                        matches!(decision, PolicyDecision::Allow),
                    )
                    .map_err(ApprovalHttpError::from)?;
            }
            Ok(decision)
        })());
    });
    if !ran {
        return Err(ApprovalHttpError::Unavailable);
    }
    outcome.ok_or(ApprovalHttpError::Unavailable)?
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
    standalone_host_routes(backend).into_router()
}

pub fn standalone_host_routes(
    backend: Arc<dyn ApprovalHttpBackend>,
) -> agent_plugin_http::HostRoutes {
    let evaluate = HttpState {
        backend: backend.clone(),
    };
    let respond = HttpState {
        backend: backend.clone(),
    };
    let authorize = HttpState { backend };
    agent_plugin_http::HostRoutes::new()
        .route(
            EVALUATE_PATH,
            agent_plugin_http::HostMethod::post(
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
            agent_plugin_http::HostMethod::post(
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
            agent_plugin_http::HostMethod::post(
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

/// Mount the pending read at the host boundary. `Listener` is a trusted request
/// extension inserted by the host, and the resolver verifies read credentials.
pub fn pending_routes<Listener: Clone + Send + Sync + 'static>(
    backend: Arc<dyn ApprovalHttpBackend>,
    resolve_subject: impl Fn(&HeaderMap, bool) -> Option<String> + Send + Sync + 'static,
) -> agent_plugin_http::HostRoutes {
    let resolve_subject = Arc::new(resolve_subject);
    agent_plugin_http::HostRoutes::new().route(
        "/api/v1/sessions/{session_id}/approval",
        agent_plugin_http::HostMethod::get(
            move |access: Option<Extension<Listener>>,
                  headers: HeaderMap,
                  Path(session_id): Path<String>| {
                let backend = backend.clone();
                let resolve_subject = resolve_subject.clone();
                async move {
                    let actual_listener = access.is_some();
                    let result = tokio::task::spawn_blocking(move || {
                        let subject = resolve_subject(&headers, actual_listener).ok_or(
                            ApprovalHttpError::Launcher(
                                StatusCode::UNAUTHORIZED,
                                "Bearer token required",
                            ),
                        )?;
                        let store = backend.store().ok_or(ApprovalHttpError::Unavailable)?;
                        let approval = store.pending(&session_id, &subject)?;
                        if approval
                            .as_ref()
                            .is_some_and(|value| !is_runtime_approval_id(&value.approval_id))
                        {
                            return Err(ApprovalHttpError::Unavailable);
                        }
                        Ok(approval)
                    })
                    .await
                    .unwrap_or(Err(ApprovalHttpError::Unavailable));
                    match result {
                        Ok(approval) => {
                            ([(header::CACHE_CONTROL, "no-store")], Json(approval)).into_response()
                        }
                        Err(error) => error.into_response(),
                    }
                }
            },
        ),
    )
}
