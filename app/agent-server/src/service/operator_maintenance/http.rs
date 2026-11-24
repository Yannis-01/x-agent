//! 原生 HTTP 路由、维护命令输入和不含敏感数据的回执。

use super::super::{
    access::LocalAccess,
    stop_control::{TrustedLauncher, launcher_required},
};
use super::{Action, Command, Control, Failure, Phase, State};
use crate::{ErrorResponse, write_json::WriteJson};
use axum::{
    Extension, Json, Router,
    extract::DefaultBodyLimit,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const PATH: &str = "/api/v1/admin/maintenance";
const ENTER: &str = "/api/v1/admin/maintenance/enter";
const EXIT: &str = "/api/v1/admin/maintenance/exit";

pub(in crate::service) fn is_route(method: &Method, path: &str) -> bool {
    (matches!(*method, Method::GET | Method::HEAD) && path == PATH)
        || (*method == Method::POST && matches!(path, ENTER | EXIT))
}

pub(in crate::service) fn routes() -> Router {
    Router::new()
        .route(PATH, get(status))
        .route(ENTER, post(transition).layer(Extension(Action::Enter)))
        .route(EXIT, post(transition).layer(Extension(Action::Exit)))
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
    let valid_identity = |value: &str| {
        !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
    };
    if !valid_identity(&command.request_id) || !valid_identity(&command.idempotency_key) {
        return crate::validation_response("invalid maintenance command identity", None);
    }
    let Some(token) = &command.confirmation_token else {
        return match control.preview(action, command).await {
            Ok((token, expires)) => respond(
                StatusCode::ACCEPTED,
                json!({
                    "state": "confirmation_required", "confirmation_token": token, "expires_in_seconds": expires,
                }),
            ),
            Err(error) => failure(error),
        };
    };
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return failure(Failure::Conflict);
    }
    let digest = hex::encode(Sha256::digest(token));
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
