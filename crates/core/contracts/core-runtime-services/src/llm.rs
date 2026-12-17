//! Cordis 推理入口。调用身份及工作区授权由可信宿主提供。
//!
//! 契约由 `model-access-contracts` 发布；这里只保留原引用路径，保证发布方和消费方
//! 使用同一个服务类型，Cordis 按 Rust 类型而不是服务名查找服务。
//!
//! 传入工作区时须提供与主体、工作区一致的模型可见范围；已接纳的 Core Turn
//! 由调度器直接提供经核验的本轮运行时。

pub mod profiles;
use crate::http_server::RequestPrincipal;
use agent_runtime_contracts::TurnAdmissionScope;
use cordis_rs::{Context, Service, ServiceLookupError};
use core_contracts::ModelRouteScope;
use core_contracts::{CallContext, ModelRef, RequestId, SessionId, SubjectId, WorkspaceId};
use model_access_contracts::inference::CoreError;
use std::{future::Future, sync::Arc};

type SessionRouteLookup = dyn Fn(&SessionId, TurnAdmissionScope<'_>) -> Result<Option<ModelRouteScope>, CoreError>
    + Send
    + Sync;

/// Carry the authenticated identity across queued inputs without treating
/// other devices of the same owner as the native resident client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRouteIdentity {
    principal: RequestPrincipal,
    native: bool,
}

impl ModelRouteIdentity {
    /// Capture only host-verified request extensions, never client headers.
    pub fn from_extensions(extensions: &axum::http::Extensions) -> Option<Self> {
        Some(Self {
            principal: extensions.get::<RequestPrincipal>()?.clone(),
            native: extensions
                .get::<crate::http_server::NativeResidentClient>()
                .is_some(),
        })
    }
}

tokio::task_local! {
    static MODEL_ROUTE_IDENTITY: Option<ModelRouteIdentity>;
}

pub fn model_route_identity() -> Option<ModelRouteIdentity> {
    MODEL_ROUTE_IDENTITY.try_with(Clone::clone).ok().flatten()
}

/// Only a verified local caller can supplement a missing project binding.
/// An unscoped background task must never inherit launcher authority.
pub fn can_resolve_local_project(owner: Option<&str>) -> bool {
    match (owner, model_route_identity()) {
        (
            None,
            Some(ModelRouteIdentity {
                principal: RequestPrincipal::Launcher,
                ..
            }),
        ) => true,
        (
            Some(owner),
            Some(ModelRouteIdentity {
                principal: RequestPrincipal::Device { owner_id },
                native: true,
            }),
        ) => owner_id == "local-user" && owner == owner_id,
        _ => false,
    }
}

/// Carry the same verified caller onto a blocking transcript lookup.
pub fn with_blocking_model_identity<T>(
    identity: Option<ModelRouteIdentity>,
    run: impl FnOnce() -> T,
) -> T {
    MODEL_ROUTE_IDENTITY.sync_scope(identity, run)
}

pub async fn with_model_route_identity<F: Future>(
    identity: Option<ModelRouteIdentity>,
    future: F,
) -> F::Output {
    MODEL_ROUTE_IDENTITY.scope(identity, future).await
}

/// The host-authenticated principal, propagated separately from client input.
pub fn model_route_principal() -> Option<RequestPrincipal> {
    model_route_identity().map(|identity| identity.principal)
}

pub async fn with_model_route_principal<F: Future>(
    principal: Option<RequestPrincipal>,
    future: F,
) -> F::Output {
    let identity = principal.map(|principal| ModelRouteIdentity {
        principal,
        native: false,
    });
    with_model_route_identity(identity, future).await
}

/// Trusted lookup for background calls that already own a session.
pub struct SessionModelRoutes(pub Arc<SessionRouteLookup>);

impl Service for SessionModelRoutes {
    const NAME: &'static str = "codeagent.model.session_routes";
}

impl SessionModelRoutes {
    /// Apply the persisted identity to an internal call. Transcript-only deployments
    /// and legacy sessions without a persisted route retain the unscoped behavior.
    pub fn resolve(
        services: &Context,
        call: &mut CallContext,
    ) -> Result<Option<ModelRouteScope>, CoreError> {
        let Some(session) = &call.session_id else {
            return Ok(None);
        };
        let principal = model_route_principal();
        let admission = match principal.as_ref() {
            Some(RequestPrincipal::Launcher) => TurnAdmissionScope::Launcher,
            Some(RequestPrincipal::Device { owner_id }) => TurnAdmissionScope::Owner(owner_id),
            None => return Ok(None),
        };
        let service = match services.get::<Self>() {
            Ok(service) => service,
            Err(ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. }) => {
                return Ok(None);
            }
            Err(_) => return Err(route_lookup_failed()),
        };
        let scope = service
            .call(|service, _| (service.0)(session, admission))
            .map_err(|_| route_lookup_failed())??;
        if let Some(scope) = &scope {
            call.subject_id = SubjectId::from(scope.owner_id.clone());
            call.workspace_id = scope.workspace_id.clone().map(WorkspaceId::from);
        }
        Ok(scope)
    }
}

fn route_lookup_failed() -> CoreError {
    CoreError::Unavailable {
        code: "MODEL_ROUTE_UNAVAILABLE",
    }
}

pub use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService};

/// Trusted model state supplied by the agent running the current request.
#[derive(Clone)]
pub enum SessionModelFallback {
    /// The agent does not yet have a selected model.
    Initial,
    /// The model held by this live agent instance.
    Selected(ModelRef),
}

struct AgentModelScope {
    session_id: SessionId,
    request_id: RequestId,
    subject_id: SubjectId,
    workspace_id: Option<WorkspaceId>,
    fallback: SessionModelFallback,
}

tokio::task_local! {
    static AGENT_MODEL_SCOPE: AgentModelScope;
    static MODEL_CALL_SUBAGENT: Option<String>;
}

/// 子代理身份只在该代理执行期间可见，用于本机模型诊断。
pub async fn with_model_call_subagent<F: Future>(agent_id: Option<String>, future: F) -> F::Output {
    MODEL_CALL_SUBAGENT.scope(agent_id, future).await
}

/// 返回当前模型调用作用域内的子代理 ID。
pub fn model_call_subagent() -> Option<String> {
    MODEL_CALL_SUBAGENT.try_with(Clone::clone).ok().flatten()
}

impl SessionModelFallback {
    /// Expose the agent's model only within a trusted, authorized session call.
    pub async fn scope<F: Future>(self, context: &CallContext, future: F) -> F::Output {
        let Some(session_id) = context.session_id.clone() else {
            return future.await;
        };
        AGENT_MODEL_SCOPE
            .scope(
                AgentModelScope {
                    session_id,
                    request_id: context.request_id.clone(),
                    subject_id: context.subject_id.clone(),
                    workspace_id: context.workspace_id.clone(),
                    fallback: self,
                },
                future,
            )
            .await
    }

    /// Accept a fallback only for the same request, session, and authorized caller.
    pub fn for_call(context: &CallContext) -> Option<Self> {
        let session_id = context.session_id.as_ref()?;
        AGENT_MODEL_SCOPE
            .try_with(|scope| {
                (scope.session_id == *session_id
                    && scope.request_id == context.request_id
                    && scope.subject_id == context.subject_id
                    && scope.workspace_id == context.workspace_id)
                    .then(|| scope.fallback.clone())
            })
            .ok()
            .flatten()
    }
}
