//! 本机短期凭据注销和可信启动器的设备撤销入口。

use crate::{CredentialError, DeviceCredentials, LocalDeviceRevocationError, revoke_local_device};
use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use core_wire::ErrorResponse;
use serde::Deserialize;
use std::{fs::File, sync::Arc};
use tokio::sync::watch;

pub const LOGOUT: &str = "/api/v1/auth/logout";
pub const REVOKE_DEVICE: &str = "/api/v1/auth/devices/{device_id}/revoke";

/// Verified by the local host after checking the request's origin and credentials.
#[derive(Clone)]
pub struct RevocationAccess {
    pub launcher: bool,
    pub instance_lease: Arc<File>,
}

/// Refresh discovery after a successful revocation, using only the revoked token digest.
#[derive(Clone)]
pub struct OnLogout(pub Arc<dyn Fn(&str) -> std::io::Result<()> + Send + Sync>);

#[derive(Clone)]
struct RevocationState {
    credentials: Option<DeviceCredentials>,
    shutdown: watch::Receiver<bool>,
}

/// Mount under the local host's access middleware, with `RevocationAccess`
/// populated from the verified request before dispatch.
pub fn routes(
    credentials: Option<DeviceCredentials>,
    shutdown: watch::Receiver<bool>,
) -> agent_plugin_http::HostRoutes {
    agent_plugin_http::HostRoutes::new()
        .route(LOGOUT, agent_plugin_http::HostMethod::post(logout))
        .route(
            REVOKE_DEVICE,
            agent_plugin_http::HostMethod::post(revoke_device),
        )
        .layer(DefaultBodyLimit::max(128))
        .with_state(RevocationState {
            credentials,
            shutdown,
        })
}

struct WriteJson<T>(T);

impl<T: serde::de::DeserializeOwned> FromRequest<RevocationState> for WriteJson<T> {
    type Rejection = (StatusCode, Json<ErrorResponse>);

    async fn from_request(
        request: Request,
        state: &RevocationState,
    ) -> Result<Self, Self::Rejection> {
        let mut shutdown = state.shutdown.clone();
        tokio::select! {
            biased;
            _ = shutdown.wait_for(|stopped| *stopped) => {
                let status = StatusCode::SERVICE_UNAVAILABLE;
                Err((status, Json(ErrorResponse::new("unavailable", "local service is shutting down", true).with_status(status))))
            }
            result = Json::<T>::from_request(request, state) => result
                .map(|Json(value)| Self(value))
                .map_err(|error| {
                    let status = match error.status() {
                        StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
                        status => status,
                    };
                    (status, Json(ErrorResponse::new("validation", "invalid JSON request body", false).with_status(status)))
                }),
        }
    }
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
    State(state): State<RevocationState>,
    Extension(access): Extension<RevocationAccess>,
    refresh: Option<Extension<OnLogout>>,
    headers: HeaderMap,
    WriteJson(_): WriteJson<Logout>,
) -> Response {
    let Some(credentials) = state.credentials else {
        return unavailable();
    };
    let lease = access.instance_lease;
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
                // Revocation is durable even when the owning host cannot republish discovery.
                if revoked
                    && let Some(Extension(OnLogout(refresh))) = refresh
                    && refresh(&crate::token_digest(secret)).is_err()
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
    State(state): State<RevocationState>,
    Extension(access): Extension<RevocationAccess>,
    Path(device_id): Path<String>,
    WriteJson(command): WriteJson<RevokeDevice>,
) -> Response {
    if !access.launcher {
        return forbidden();
    }
    let credentials = state.credentials;
    let lease = access.instance_lease;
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

pub fn forbidden() -> Response {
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
