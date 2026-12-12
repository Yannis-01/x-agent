//! Exposes the same headless execution port through authenticated shared access.
use crate::{HeadlessAccepted, HeadlessRequest};
use agent_runtime_contracts::execution_and_scheduling::RuntimeLifecycle;
use agent_runtime_contracts::services::AgentRuntimeService;
use axum::{
    body::{Body, to_bytes},
    extract::Extension,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal, ShutdownSignal};
use std::{convert::Infallible, io};

/// Authenticated shared ingress for the headless execution adapter.
pub struct SharedHeadlessPlugin;

impl Plugin for SharedHeadlessPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "shared_host.headless"
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
            .require::<HttpServerService>()
            .require::<AgentRuntimeService>()
            .require::<SessionService>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        let context = ctx.context().clone();
        let cancellation = ctx.cancellation();
        registrar.register(
            &ctx,
            agent_plugin_http::Method::GET,
            "/api/v2/host/headless",
            move |principal: Option<Extension<RequestPrincipal>>,
                  Extension(shutdown): Extension<ShutdownSignal>| {
                let context = context.clone();
                let cancellation = cancellation.clone();
                async move {
                    if let Err(status) = authorize(principal) {
                        return status;
                    }
                    if *shutdown.0.borrow() || cancellation.is_cancelled() {
                        return StatusCode::SERVICE_UNAVAILABLE;
                    }
                    let Ok(runtime) = context.get::<AgentRuntimeService>() else {
                        return StatusCode::SERVICE_UNAVAILABLE;
                    };
                    if context.get::<SessionService>().is_err() {
                        return StatusCode::SERVICE_UNAVAILABLE;
                    }
                    match runtime
                        .call(|service, _| service.api.lifecycle() == RuntimeLifecycle::Open)
                    {
                        Ok(true) => StatusCode::NO_CONTENT,
                        _ => StatusCode::SERVICE_UNAVAILABLE,
                    }
                }
            },
        )?;
        let context = ctx.context().clone();
        let cancellation = ctx.cancellation();
        registrar.register(&ctx, agent_plugin_http::Method::POST, "/api/v2/host/headless",
            move |principal: Option<Extension<RequestPrincipal>>, Extension(shutdown): Extension<ShutdownSignal>, body: Body| {
                let context = context.clone();
                let cancellation = cancellation.clone();
                async move {
                    let principal = match authorize(principal) { Ok(p) => p, Err(status) => return status.into_response() };
                    if cancellation.is_cancelled() { return StatusCode::SERVICE_UNAVAILABLE.into_response(); }
                    let body = tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        _ = cancellation.cancelled() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        body = to_bytes(body, 64 * 1024) => body,
                    };
                    let bytes = match body {
                        Ok(bytes) => bytes,
                        Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
                    };
                    let request: HeadlessRequest = match serde_json::from_slice(&bytes) {
                        Ok(request) => request,
                        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
                    };
                    if request.prompt.trim().is_empty() || request.sdk_url.is_some()
                        || request.execution_mode != crate::ExecutionMode::Shared
                        || !request.cwd.as_ref().is_some_and(|path| path.is_absolute() && path.is_dir()) {
                        return StatusCode::BAD_REQUEST.into_response();
                    }
                    if *shutdown.0.borrow() || cancellation.is_cancelled() {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    execute(&context, request, principal).await
                }
            })?;
        let context = ctx.context().clone();
        let cancellation = ctx.cancellation();
        registrar.register(&ctx, agent_plugin_http::Method::GET,
            "/api/v2/host/headless/{session_id}/{submission_id}",
            move |principal: Option<Extension<RequestPrincipal>>, Extension(shutdown): Extension<ShutdownSignal>, axum::extract::Path((session_id, submission_id)): axum::extract::Path<(String, String)>| {
                let context = context.clone();
                let cancellation = cancellation.clone();
                async move {
                    if let Err(status) = authorize(principal) { return status.into_response(); }
                    if cancellation.is_cancelled() { return StatusCode::SERVICE_UNAVAILABLE.into_response(); }
                    let Ok(runtime) = context.get::<AgentRuntimeService>() else { return StatusCode::SERVICE_UNAVAILABLE.into_response(); };
                    let outcome = tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        _ = cancellation.cancelled() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        outcome = crate::runtime::wait_prompt(&runtime, HeadlessAccepted { session_id, submission_id }) => outcome,
                    };
                    match outcome {
                        Ok(outcome) => axum::Json(outcome).into_response(),
                        Err(error) => error_status(&error).into_response(),
                    }
                }
            })?;
        Ok(())
    }
}

fn authorize(
    principal: Option<Extension<RequestPrincipal>>,
) -> Result<RequestPrincipal, StatusCode> {
    match principal {
        None => Err(StatusCode::UNAUTHORIZED),
        Some(Extension(RequestPrincipal::Device { owner_id })) if owner_id != "local-user" => {
            Err(StatusCode::FORBIDDEN)
        }
        Some(Extension(principal)) => Ok(principal),
    }
}

async fn execute(
    context: &Context,
    request: HeadlessRequest,
    principal: RequestPrincipal,
) -> Response {
    let (Ok(runtime), Ok(sessions)) = (
        context.get::<AgentRuntimeService>(),
        context.get::<SessionService>(),
    ) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match crate::runtime::submit_prompt(&runtime, &sessions, &request, principal).await {
        Ok(accepted) => (StatusCode::ACCEPTED, axum::Json(accepted)).into_response(),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "1")],
            axum::Json(serde_json::json!({"code":"queue_full"})),
        )
            .into_response(),
        Err(error) => error_status(&error).into_response(),
    }
}

fn error_status(error: &io::Error) -> StatusCode {
    match error.kind() {
        io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        io::ErrorKind::NotConnected => StatusCode::SERVICE_UNAVAILABLE,
        io::ErrorKind::WouldBlock => StatusCode::TOO_MANY_REQUESTS,
        io::ErrorKind::InvalidInput => StatusCode::BAD_REQUEST,
        io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
