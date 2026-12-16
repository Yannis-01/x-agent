//! 一次性引导码的兑换与签发。

use super::BrowserState;
use axum::{
    Json,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use core_wire::ErrorResponse;
use identity_and_credentials_contracts::identity::{
    BROWSER_NONCE_TTL, CredentialError, IssuedBrowserNonce, IssuedToken, MAX_TOKEN_TTL, TokenScope,
};
use identity_and_credentials_contracts::services::DeviceCredentials;
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub const REDEEM_PATH: &str = "/api/v1/auth/browser/redeem";
pub const ISSUE_PATH: &str = "/api/v1/auth/browser/issue";
const BROWSER_SCOPES: [TokenScope; 2] = [TokenScope::Read, TokenScope::Write];
const ISSUER_SCOPES: [TokenScope; 3] = [TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write];
const LAUNCHER_DEVICE: &str = "local-launcher-browser-issuer";
const LAUNCHER_REFERENCE: &str = "internal://codeagent/browser-issuer";

/// 签发请求的来源，由宿主中间件在完成令牌鉴别后写入请求扩展。
#[derive(Clone, Copy)]
pub enum BrowserIssueSource {
    Launcher,
    Bootstrap,
}

/// 可信启动器的短期签发凭据缓存。
///
/// 旧签发令牌留到自然过期；兑换引擎会重新核验它，因此旧连接码在期限内仍然有效。
#[derive(Default, Clone)]
pub struct LauncherIssuer(Arc<Mutex<Option<IssuedToken>>>);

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

/// `POST /api/v1/auth/browser/redeem` 的请求体。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserExchange {
    device_id: String,
    nonce: String,
}

#[derive(Serialize)]
struct BrowserSession {
    token: String,
    csrf_token: String,
    expires_at: i64,
}

/// 兑换一次性引导码。身份由引导码本身证明，宿主中间件不要求 Bearer 令牌。
pub(crate) async fn redeem(
    state: BrowserState,
    headers: HeaderMap,
    exchange: BrowserExchange,
) -> Response {
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
    else {
        return error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "browser origin required",
        );
    };
    let Ok(credentials) = state.context.get::<DeviceCredentials>() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "browser exchange is unavailable",
        );
    };
    let issued = tokio::task::spawn_blocking(move || {
        let issued = credentials.call(|credentials, _| {
            credentials.redeem_browser_nonce(&exchange.nonce, &exchange.device_id, &origin)
        });
        match issued {
            Ok(Ok(Some(token))) => {
                let csrf_token = credentials.call(|credentials, _| {
                    credentials.browser_csrf_proof(token.expose_secret())
                });
                match csrf_token {
                    Ok(csrf_token) => Redeemed::Session(BrowserSession {
                        token: token.expose_secret().to_owned(),
                        csrf_token,
                        expires_at: token.expires_at,
                    }),
                    Err(_) => Redeemed::Unavailable,
                }
            }
            Ok(Ok(None)) => Redeemed::Rejected,
            Ok(Err(_)) | Err(_) => Redeemed::Unavailable,
        }
    })
    .await;
    match issued {
        Ok(Redeemed::Session(session)) => {
            ([(header::CACHE_CONTROL, "no-store")], Json(session)).into_response()
        }
        Ok(Redeemed::Rejected) => error(
            StatusCode::UNAUTHORIZED,
            "permission_denied",
            "browser exchange rejected",
        ),
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "browser exchange is unavailable",
        ),
    }
}

enum Redeemed {
    Session(BrowserSession),
    Rejected,
    Unavailable,
}

/// `POST /api/v1/auth/browser/issue` 的请求体。只接受空对象。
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

/// 签发一次性引导码。来源由宿主中间件写入的 [`BrowserIssueSource`] 决定。
pub(crate) async fn issue(
    state: BrowserState,
    headers: HeaderMap,
    source: Option<BrowserIssueSource>,
    _: IssueBrowserCode,
) -> Response {
    let Some(source) = source else {
        return native_required();
    };
    if headers.contains_key(header::ORIGIN) {
        return native_required();
    }
    let Ok(credentials) = state.context.get::<DeviceCredentials>() else {
        return unavailable();
    };
    let issued = tokio::task::spawn_blocking(move || {
        let origin = state.origin.as_str();
        let code = match source {
            BrowserIssueSource::Launcher => credentials
                .call(|credentials, _| state.issuer.issue(credentials, origin))
                .map_err(|_| CredentialError::ServiceUnavailable)
                .and_then(|result| result),
            BrowserIssueSource::Bootstrap => {
                let Some(token) = super::bearer(&headers) else {
                    return Ok(None);
                };
                credentials
                    .call(|credentials, _| {
                        credentials.issue_browser_nonce(
                            token,
                            origin,
                            &BROWSER_SCOPES,
                            MAX_TOKEN_TTL,
                        )
                    })
                    .map_err(|_| CredentialError::ServiceUnavailable)
                    .and_then(|result| result)
            }
        };
        code.map(|code| {
            code.map(|code| {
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
            })
        })
    })
    .await;
    match issued {
        Ok(Ok(Some(response))) => response,
        Ok(Ok(None)) => native_required(),
        _ => unavailable(),
    }
}

/// 宿主中间件缺少签发来源时的响应。
pub fn native_required() -> Response {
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

/// 校验浏览器写请求的 CSRF proof。令牌与 proof 都由宿主中间件先行鉴别。
pub fn csrf_matches(devices: Option<&DeviceCredentials>, headers: &HeaderMap) -> bool {
    let Some(token) = super::bearer(headers) else {
        return false;
    };
    let mut proofs = headers.get_all("x-codeagent-csrf").iter();
    let Some(proof) = proofs.next().and_then(|value| value.to_str().ok()) else {
        return false;
    };
    proofs.next().is_none()
        && devices.is_some_and(|credentials| credentials.verify_browser_csrf(token, proof))
}

/// 与宿主写接口一致的 JSON 请求体：解码失败返回 400 `validation`。
pub(crate) struct WriteJson<T>(pub(crate) T);

impl<S: Send + Sync, T: serde::de::DeserializeOwned> axum::extract::FromRequest<S> for WriteJson<T> {
    type Rejection = (StatusCode, Json<ErrorResponse>);

    async fn from_request(
        request: axum::extract::Request,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let Json(value) = Json::<T>::from_request(request, state).await.map_err(|error| {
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
        })?;
        Ok(Self(value))
    }
}

fn error(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorResponse::new(code, detail, status.is_server_error()).with_status(status)),
    )
        .into_response()
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/browser/auth.rs"]
mod tests;
