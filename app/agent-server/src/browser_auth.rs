//! 浏览器只提交一次性引导凭据，短期令牌和 CSRF 数据只返回一次。

mod issuance;
pub(crate) use issuance::{BrowserIssueSource, ISSUE_PATH, LauncherIssuer, issue, native_required};

use crate::{ErrorResponse, ServerState, service::LocalAccess, write_json::ShutdownJson};
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

pub(crate) const REDEEM_PATH: &str = "/api/v1/auth/browser/redeem";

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

pub(crate) async fn redeem(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    ShutdownJson(exchange): ShutdownJson<BrowserExchange>,
) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let Some((origin, Extension(access))) = origin.map(str::to_owned).zip(access) else {
        return error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "browser origin required",
        );
    };
    let Some(credentials) = state.devices else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "browser exchange is unavailable",
        );
    };
    let lease = access.instance_lease();
    let issued = tokio::task::spawn_blocking(move || {
        // 客户端断开后阻塞任务仍可能提交令牌，在提交完成前保留原服务实例锁。
        let _lease = lease;
        let issued =
            credentials.redeem_browser_nonce(&exchange.nonce, &exchange.device_id, &origin)?;
        Ok::<_, crate::device_credentials::CredentialError>(issued.map(|issued| BrowserSession {
            token: issued.expose_secret().to_owned(),
            csrf_token: credentials.browser_csrf_proof(issued.expose_secret()),
            expires_at: issued.expires_at,
        }))
    })
    .await;
    match issued {
        Ok(Ok(Some(session))) => {
            ([(header::CACHE_CONTROL, "no-store")], Json(session)).into_response()
        }
        Ok(Ok(None)) => error(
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

fn error(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorResponse::new(code, detail, status.is_server_error()).with_status(status)),
    )
        .into_response()
}

pub(crate) fn csrf_matches(state: &ServerState, headers: &HeaderMap) -> bool {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return false;
    };
    let mut proofs = headers.get_all("x-codeagent-csrf").iter();
    let Some(proof) = proofs.next().and_then(|value| value.to_str().ok()) else {
        return false;
    };
    proofs.next().is_none()
        && state
            .devices
            .as_ref()
            .is_some_and(|credentials| credentials.verify_browser_csrf(token, proof))
}
