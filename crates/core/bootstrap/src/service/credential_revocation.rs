//! 本机短期凭据注销和可信启动器的设备撤销入口。

use super::{LocalAccess, stop_control::TrustedLauncher};
use crate::{
    ErrorResponse, ServerState, device_credentials::CredentialError, write_json::WriteJson,
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use codeagent_plugin_identity_and_credentials::{LocalDeviceRevocationError, revoke_local_device};
use serde::Deserialize;

pub(super) const LOGOUT: &str = "/api/v1/auth/logout";
pub(super) const REVOKE_DEVICE: &str = "/api/v1/auth/devices/{device_id}/revoke";

#[derive(Clone, Copy)]
pub(crate) struct CanLogout;

pub(super) fn routes(state: ServerState) -> Router {
    Router::new()
        .route(LOGOUT, post(logout))
        .route(REVOKE_DEVICE, post(revoke_device))
        .layer(DefaultBodyLimit::max(128))
        .with_state(state)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Logout {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeDevice {
    confirm: bool,
}

async fn logout(
    State(state): State<ServerState>,
    Extension(access): Extension<LocalAccess>,
    headers: HeaderMap,
    WriteJson(_): WriteJson<Logout>,
) -> Response {
    let Some(credentials) = state.devices else {
        return unavailable();
    };
    let lease = access.instance_lease();
    let rotate = state.host.resident.map(|resident| resident.logout);
    let result = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let secret = values
            .next()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "));
        match secret {
            Some(secret) if values.next().is_none() => {
                let revoked = credentials.revoke_presented(secret)?;
                // The credential is already invalid. A publication failure cannot undo logout.
                if revoked
                    && let Some(rotate) = rotate
                    && rotate(&crate::device_credentials::token_digest(secret)).is_err()
                {
                    tracing::warn!("could not refresh resident discovery after logout");
                }
                Ok::<_, CredentialError>(revoked)
            }
            _ => Ok(false),
        }
    })
    .await;
    match result {
        Ok(Ok(true)) => done(),
        Ok(Ok(false)) => forbidden(),
        _ => unavailable(),
    }
}

async fn revoke_device(
    State(state): State<ServerState>,
    Extension(access): Extension<LocalAccess>,
    launcher: Option<Extension<TrustedLauncher>>,
    Path(device_id): Path<String>,
    WriteJson(command): WriteJson<RevokeDevice>,
) -> Response {
    if launcher.is_none() {
        return forbidden();
    }
    let credentials = state.devices;
    let lease = access.instance_lease();
    let result = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        revoke_local_device(credentials.as_ref(), &device_id, command.confirm)
    })
    .await;
    match result {
        Ok(Ok(())) => done(),
        Ok(Err(LocalDeviceRevocationError::ConfirmationRequired)) => failure(
            StatusCode::BAD_REQUEST,
            "validation",
            "device revocation requires confirmation",
        ),
        Ok(Err(LocalDeviceRevocationError::Credential(CredentialError::InvalidDevice))) => failure(
            StatusCode::BAD_REQUEST,
            "validation",
            "device identity is invalid",
        ),
        _ => unavailable(),
    }
}

fn done() -> Response {
    (
        StatusCode::NO_CONTENT,
        [(header::CACHE_CONTROL, "no-store")],
    )
        .into_response()
}

pub(super) fn forbidden() -> Response {
    failure(
        StatusCode::FORBIDDEN,
        "permission_denied",
        "credential action is not authorized",
    )
}

fn unavailable() -> Response {
    failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "credential revocation is unavailable",
    )
}

fn failure(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorResponse::new(code, detail, status.is_server_error()).with_status(status)),
    )
        .into_response()
}
