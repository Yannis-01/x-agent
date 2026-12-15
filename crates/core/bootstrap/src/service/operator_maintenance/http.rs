//! 原生 HTTP 路由、维护命令输入和不含敏感数据的回执。

use super::super::{
    access::LocalAccess,
    stop_control::{TrustedLauncher, launcher_required},
};
use super::{Action, Command, Control, Failure, Phase, State};
use crate::{ErrorResponse, write_json::WriteJson};
use axum::{
    Extension, Json,
    extract::DefaultBodyLimit,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_updates_and_operations::maintenance_command::{
    CommandIntent, CommandRejection, classify,
};
use serde_json::{Value, json};

const PATH: &str = "/api/v1/admin/maintenance";
const ENTER: &str = "/api/v1/admin/maintenance/enter";
const EXIT: &str = "/api/v1/admin/maintenance/exit";

pub(in crate::service) fn is_route(method: &Method, path: &str) -> bool {
    (matches!(*method, Method::GET | Method::HEAD) && path == PATH)
        || (*method == Method::POST && matches!(path, ENTER | EXIT))
}

pub(in crate::service) fn routes() -> agent_plugin_http::HostRoutes {
    agent_plugin_http::HostRoutes::new()
        .route(PATH, agent_plugin_http::HostMethod::get(status))
        .route(
            ENTER,
            agent_plugin_http::HostMethod::post(transition).layer(Extension(Action::Enter)),
        )
        .route(
            EXIT,
            agent_plugin_http::HostMethod::post(transition).layer(Extension(Action::Exit)),
        )
        .layer(DefaultBodyLimit::max(2048))
}

async fn status(
    launcher: Option<Extension<TrustedLauncher>>,
    control: Option<Extension<Control>>,
) -> Response {
    if launcher.is_none() {
        return launcher_required();
    }
    let Some(Extension(control)) = control else {
        return failure(Failure::Unavailable);
    };
    match control.status().await {
        Ok(state) => success(state),
        Err(error) => failure(error),
    }
}

async fn transition(
    launcher: Option<Extension<TrustedLauncher>>,
    control: Option<Extension<Control>>,
    Extension(access): Extension<LocalAccess>,
    Extension(action): Extension<Action>,
    WriteJson(command): WriteJson<Command>,
) -> Response {
    if launcher.is_none() {
        return launcher_required();
    }
    let Some(Extension(control)) = control else {
        return failure(Failure::Unavailable);
    };
    let digest = match classify(
        &command.request_id,
        &command.idempotency_key,
        command.confirmation_token.as_deref(),
    ) {
        Err(CommandRejection::InvalidIdentity) => {
            return crate::validation_response("invalid maintenance command identity", None);
        }
        Err(CommandRejection::InvalidToken) => return failure(Failure::Conflict),
        Ok(CommandIntent::Confirm { digest }) => digest,
        Ok(CommandIntent::Preview) => {
            return match control.preview(action, command).await {
                Ok((token, expires)) => respond(
                    StatusCode::ACCEPTED,
                    json!({
                        "state": "confirmation_required", "confirmation_token": token, "expires_in_seconds": expires,
                    }),
                ),
                Err(error) => failure(error),
            };
        }
    };
    let Some(permit) = access.admit_emergency_write() else {
        return failure(Failure::Unavailable);
    };
    let Ok(activity) = control.admit() else {
        return failure(Failure::Unavailable);
    };
    let lease = access.instance_lease();
    // 确认后的排空和建快照独立于等待回执的 HTTP 客户端。
    match tokio::spawn(async move {
        let (_permit, _lease) = (permit, lease);
        control.apply(activity, action, command, digest).await
    })
    .await
    {
        Ok(Ok(state)) => success(state),
        Ok(Err(error)) => failure(error),
        Err(_) => failure(Failure::Unavailable),
    }
}

fn success(state: State) -> Response {
    let phase = match state.phase {
        Phase::Ready => "ready",
        Phase::Draining => "draining",
        Phase::Maintenance => "maintenance",
    };
    respond(
        StatusCode::OK,
        json!({ "phase": phase, "revision": state.revision }),
    )
}

fn failure(error: Failure) -> Response {
    let (status, code, detail, retryable) = match error {
        Failure::Conflict => (
            StatusCode::CONFLICT,
            "conflict",
            "maintenance command conflicts with the confirmed revision",
            false,
        ),
        Failure::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "maintenance action is not currently available",
            true,
        ),
        Failure::DrainIncomplete => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "restart the local service to retry incomplete maintenance drain",
            false,
        ),
    };
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorResponse::new(code, detail, retryable).with_status(status)),
    )
        .into_response()
}

fn respond(status: StatusCode, json: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(json)).into_response()
}
