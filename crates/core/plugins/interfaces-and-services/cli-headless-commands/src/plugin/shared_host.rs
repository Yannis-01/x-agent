//! Exposes the same headless execution port through authenticated shared access.
use crate::{HeadlessAccepted, HeadlessRequest};
use agent_runtime_contracts::services::AgentRuntimeService;
use axum::{
    body::{Body, to_bytes},
    extract::Extension,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use context_management_contracts::session::service::SessionService;
use cordis_rs::{InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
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
        registrar.register(&ctx, agent_plugin_http::Method::POST, "/api/v2/host/headless",
            move |principal: Option<Extension<RequestPrincipal>>, body: Body| {
                let context = context.clone();
                let cancellation = cancellation.clone();
                async move {
                    if principal.is_none() { return StatusCode::UNAUTHORIZED.into_response(); }
                    if matches!(principal, Some(Extension(RequestPrincipal::Device { ref owner_id })) if owner_id != "local-user") {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                    if cancellation.is_cancelled() { return StatusCode::SERVICE_UNAVAILABLE.into_response(); }
                    let bytes = match to_bytes(body, 64 * 1024).await {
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
                    execute(&context, request).await
                }
            })?;
        let context = ctx.context().clone();
        let cancellation = ctx.cancellation();
        registrar.register(&ctx, agent_plugin_http::Method::GET,
            "/api/v2/host/headless/{session_id}/{submission_id}",
            move |principal: Option<Extension<RequestPrincipal>>, axum::extract::Path((session_id, submission_id)): axum::extract::Path<(String, String)>| {
                let context = context.clone();
                let cancellation = cancellation.clone();
                async move {
                    if principal.is_none() { return StatusCode::UNAUTHORIZED.into_response(); }
                    if matches!(principal, Some(Extension(RequestPrincipal::Device { ref owner_id })) if owner_id != "local-user") {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                    if cancellation.is_cancelled() { return StatusCode::SERVICE_UNAVAILABLE.into_response(); }
                    let Ok(runtime) = context.get::<AgentRuntimeService>() else { return StatusCode::SERVICE_UNAVAILABLE.into_response(); };
                    let outcome = tokio::select! {
                        _ = cancellation.cancelled() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        outcome = crate::runtime::wait_prompt(&runtime, HeadlessAccepted { session_id, submission_id }) => outcome,
                    };
                    match outcome {
                        Ok(outcome) => axum::Json(outcome).into_response(),
                        Err(_) => StatusCode::CONFLICT.into_response(),
                    }
                }
            })?;
        Ok(())
    }
}

async fn execute(context: &cordis_rs::Context, request: HeadlessRequest) -> Response {
    let (Ok(runtime), Ok(sessions)) = (
        context.get::<AgentRuntimeService>(),
        context.get::<SessionService>(),
    ) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match crate::runtime::submit_prompt(&runtime, &sessions, &request).await {
        Ok(accepted) => (StatusCode::ACCEPTED, axum::Json(accepted)).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
