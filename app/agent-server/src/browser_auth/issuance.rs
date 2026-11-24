//! 可信启动器签发一次性连接码，来源和委托范围由服务端决定。

use super::error;
use crate::{
    ServerState,
    device_credentials::{
        BROWSER_NONCE_TTL, CredentialError, DeviceCredentials, IssuedBrowserNonce, IssuedToken,
        MAX_TOKEN_TTL, TokenScope,
    },
    service::LocalAccess,
    write_json::WriteJson,
};
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const ISSUE_PATH: &str = "/api/v1/auth/browser/issue";
const BROWSER_SCOPES: [TokenScope; 2] = [TokenScope::Read, TokenScope::Write];
const ISSUER_SCOPES: [TokenScope; 3] = [TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write];
const LAUNCHER_DEVICE: &str = "local-launcher-browser-issuer";
const LAUNCHER_REFERENCE: &str = "internal://codeagent/browser-issuer";

#[derive(Clone, Copy)]
pub(crate) enum BrowserIssueSource {
    Launcher,
    Bootstrap,
}

#[derive(Default, Clone)]
pub(crate) struct LauncherIssuer(Arc<Mutex<Option<IssuedToken>>>);

impl LauncherIssuer {
    fn issue(
        &self,
        credentials: &DeviceCredentials,
        origin: &str,
    ) -> Result<Option<IssuedBrowserNonce>, CredentialError> {
        let mut current = self
            .0
            .lock()
            .map_err(|_| CredentialError::BrowserBootstrapUnavailable)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|value| i64::try_from(value.as_secs()).ok())
            .ok_or(CredentialError::ClockUnavailable)?;
        if let Some(issuer) = current.as_ref()
            && issuer.expires_at.saturating_sub(now) >= BROWSER_NONCE_TTL.as_secs() as i64
            && let Some(code) = credentials.issue_browser_nonce(
                issuer.expose_secret(),
                origin,
                &BROWSER_SCOPES,
                MAX_TOKEN_TTL,
            )?
        {
            return Ok(Some(code));
        }
        credentials.register_device(LAUNCHER_DEVICE, "local-user", LAUNCHER_REFERENCE)?;
        let issuer = credentials.issue_token(LAUNCHER_DEVICE, &ISSUER_SCOPES, MAX_TOKEN_TTL)?;
        let code = credentials.issue_browser_nonce(
            issuer.expose_secret(),
            origin,
            &BROWSER_SCOPES,
            MAX_TOKEN_TTL,
        )?;
        // 旧签发令牌留到自然过期。兑换引擎需要重新核验它，旧连接码仍应在期限内有效。
        *current = Some(issuer);
        Ok(code)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IssueBrowserCode {}

#[derive(Serialize)]
struct BrowserCode<'a> {
    origin: &'a str,
    device_id: &'a str,
    nonce: &'a str,
    expires_at: i64,
}

pub(crate) async fn issue(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    source: Option<Extension<BrowserIssueSource>>,
    headers: HeaderMap,
    WriteJson(_): WriteJson<IssueBrowserCode>,
) -> Response {
    let (Some(Extension(access)), Some(Extension(source))) = (access, source) else {
        return native_required();
    };
    if headers.contains_key(header::ORIGIN) {
        return native_required();
    }
    let Some(credentials) = state.devices else {
        return unavailable();
    };
    let issued = tokio::task::spawn_blocking(move || {
        let (origin, issuer) = access.browser_issuance();
        let code = match source {
            BrowserIssueSource::Launcher => issuer.issue(&credentials, origin)?,
            BrowserIssueSource::Bootstrap => {
                let Some(token) = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("Bearer "))
                else {
                    return Ok(None);
                };
                credentials.issue_browser_nonce(token, origin, &BROWSER_SCOPES, MAX_TOKEN_TTL)?
            }
        };
        Ok::<_, CredentialError>(code.map(|code| {
            (
                StatusCode::CREATED,
                [(header::CACHE_CONTROL, "no-store")],
                Json(BrowserCode {
                    origin,
                    device_id: &code.device_id,
                    nonce: code.expose_secret(),
                    expires_at: code.expires_at,
                }),
            )
                .into_response()
        }))
    })
    .await;
    match issued {
        Ok(Ok(Some(response))) => response,
        Ok(Ok(None)) => native_required(),
        _ => unavailable(),
    }
}

pub(crate) fn native_required() -> Response {
    error(
        StatusCode::FORBIDDEN,
        "permission_denied",
        "native browser bootstrap permission required",
    )
}

fn unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "browser code issuance is unavailable",
    )
}

#[cfg(test)]
#[path = "../../tests/unit/browser_auth/issuance/tests.rs"]
mod tests;
