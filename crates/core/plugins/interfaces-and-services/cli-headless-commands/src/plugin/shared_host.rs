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
use core_contracts::SessionId;
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal, ShutdownSignal};
use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

// Only an explicit capacity rejection is reusable. Losing an accepted response
// never places a session here. Entries are local to this plugin generation.
#[derive(Default)]
struct Rejected(Vec<(Instant, SessionId, RequestPrincipal, HeadlessRequest)>);

impl Rejected {
    fn retain_recent(&mut self) {
        self.0
            .retain(|(time, ..)| time.elapsed() < Duration::from_secs(60));
    }

    fn remember(
        &mut self,
        session: SessionId,
        principal: RequestPrincipal,
        request: HeadlessRequest,
    ) {
        self.retain_recent();
        if self.0.len() == 64 {
            self.0.remove(0);
        }
        self.0.push((Instant::now(), session, principal, request));
    }

    fn claim(
        &mut self,
        retry: Option<&str>,
        principal: &RequestPrincipal,
        request: &HeadlessRequest,
    ) -> Result<Option<SessionId>, StatusCode> {
        self.retain_recent();
        let found = self.0.iter().position(|(_, id, owner, original)| {
            retry.is_none_or(|expected| expected == id.as_str())
                && owner == principal
                && original == request
        });
        match found {
            Some(i) => Ok(Some(self.0.remove(i).1)),
            None if retry.is_some() => Err(StatusCode::CONFLICT),
            None => Ok(None),
        }
    }
}

/// Authenticated shared ingress for the headless execution adapter.
pub struct SharedHeadlessPlugin;

impl SharedHeadlessPlugin {
    /// GET probes readiness and POST submits a prompt at the same endpoint.
    pub const PATH: &str = "/api/v2/host/headless";

    /// Result route for the validated IDs from an acceptance receipt.
    pub fn result_path(session_id: &str, submission_id: &str) -> String {
        format!("{}/{session_id}/{submission_id}", Self::PATH)
    }
}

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
            Self::PATH,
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
        let rejected = Arc::new(Mutex::new(Rejected::default()));
        registrar.register(&ctx, agent_plugin_http::Method::POST, Self::PATH,
            move |principal: Option<Extension<RequestPrincipal>>, Extension(shutdown): Extension<ShutdownSignal>, headers: axum::http::HeaderMap, body: Body| {
                let rejected = rejected.clone();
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
                    let retry = match headers.get("x-codeagent-retry-session").map(|id| id.to_str()).transpose() {
                        Ok(retry) => retry,
                        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
                    };
                    execute(&context, request, principal, &rejected, retry).await
                }
            })?;
        let context = ctx.context().clone();
        let cancellation = ctx.cancellation();
        registrar.register(&ctx, agent_plugin_http::Method::GET,
            &Self::result_path("{session_id}", "{submission_id}"),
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
    rejected: &Mutex<Rejected>,
    retry: Option<&str>,
) -> Response {
    let (Ok(runtime), Ok(sessions)) = (
        context.get::<AgentRuntimeService>(),
        context.get::<SessionService>(),
    ) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let claimed = rejected
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .claim(retry, &principal, &request);
    let session = match claimed {
        Err(status) => return status.into_response(),
        Ok(Some(id)) => id,
        Ok(None) => match crate::runtime::create_prompt_session(&sessions, &request).await {
            Ok(session) => session,
            Err(error) => return error_status(&error).into_response(),
        },
    };
    match crate::runtime::submit_in_session(&runtime, session.clone(), &request, principal.clone())
        .await
    {
        Ok(accepted) => (StatusCode::ACCEPTED, axum::Json(accepted)).into_response(),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            rejected.lock().unwrap_or_else(|e| e.into_inner()).remember(
                session.clone(),
                principal,
                request,
            );
            (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "1")],
                axum::Json(serde_json::json!({"code":"queue_full","retry_session":session.as_str(),"retry_window_seconds":60})),
            ).into_response()
        }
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

#[cfg(test)]
#[path = "../../tests/unit/plugin/shared_host.rs"]
mod tests;
