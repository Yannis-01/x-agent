//! 浏览器只读 WebSocket 票据。

use super::{BrowserState, BrowserStreamHandler, auth::csrf_matches};
use axum::{
    Json,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use context_management_contracts::session::service::SessionService;
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::ErrorResponse;
use cordis_plugin_sdk::ServiceRef;
use identity_and_credentials_contracts::services::DeviceCredentials;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{Instant, MissedTickBehavior};
use zeroize::Zeroizing;

pub const TICKET_PATH: &str = "/api/v1/sessions/{session_id}/events/ws-ticket";
pub const SOCKET_PATH: &str = "/api/v1/sessions/{session_id}/events/browser-ws";
pub const PROTOCOL: &str = "codeagent.v1";
const TICKET_TTL: Duration = Duration::from_secs(10);
const MAX_PENDING_TICKETS: usize = 128;
const RECHECK_INTERVAL: Duration = Duration::from_millis(500);

/// 一次性 WebSocket 票据池。只保存票据摘要和原设备令牌摘要。
#[derive(Clone, Default)]
pub struct BrowserTickets(Arc<Mutex<HashMap<String, Ticket>>>);

struct Ticket {
    session: String,
    device_digest: String,
    expires: Instant,
}

struct LeaseState {
    session: String,
    device_digest: String,
    sessions: ServiceRef<SessionService>,
    devices: ServiceRef<DeviceCredentials>,
}

/// 已兑换的浏览器连接租约。事件流用它复验原设备与会话归属，并在撤销后结束连接。
#[derive(Clone)]
pub struct BrowserLease(Arc<LeaseState>);

/// 交给宿主事件流处理器的已验证连接。
#[derive(Clone)]
pub struct BrowserConnection {
    pub lease: BrowserLease,
    pub owner: String,
}

impl BrowserLease {
    /// 复验原设备仍具备本地 Read 权限，且会话仍可访问。
    pub async fn authorized_owner(&self) -> Option<String> {
        let lease = self.clone();
        tokio::task::spawn_blocking(move || lease.read_owner())
            .await
            .ok()
            .flatten()
    }

    fn read_owner(&self) -> Option<String> {
        let Ok(principal) = self.0.devices.call(|devices, _| {
            devices.browser_read_principal(&self.0.device_digest)
        }) else {
            return None;
        };
        let Ok(principal) = principal else {
            return None;
        };
        let principal = principal?;
        let Ok(cwd) = self.0.sessions.call(|sessions, _| {
            sessions
                .api
                .get_cwd(&SessionId::from(self.0.session.clone()))
        }) else {
            return None;
        };
        cwd.ok()?;
        Some(principal.owner_id)
    }

    /// 原设备被撤销或失去会话归属时返回。
    pub async fn wait_for_revocation(&self) {
        let Ok(mut notices) = self.0.devices.call(|devices, _| devices.revocations()) else {
            return;
        };
        let mut interval = tokio::time::interval(RECHECK_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                change = notices.changed() => if change.is_err() { return; },
            }
            if self.authorized_owner().await.is_none() {
                return;
            }
        }
    }
}

impl BrowserTickets {
    fn issue(&self, session: String, device_digest: String) -> Result<String, StatusCode> {
        let mut raw = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut raw[..]).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let secret = hex::encode(&raw[..]);
        let now = Instant::now();
        let mut entries = self.0.lock().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        entries.retain(|_, ticket| ticket.expires > now);
        if entries.len() >= MAX_PENDING_TICKETS {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        // 仅保存票据摘要和原设备令牌摘要。任何握手响应都不回显秘密。
        let key = token_digest(&secret);
        if entries.contains_key(&key) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        entries.insert(
            key,
            Ticket {
                session,
                device_digest,
                expires: now + TICKET_TTL,
            },
        );
        Ok(secret)
    }

    /// 消费票据并创建连接租约。服务缺席与无效票据都按无效票据处理。
    pub(crate) async fn redeem(
        &self,
        context: &cordis_plugin_sdk::Context,
        session: &str,
        headers: &HeaderMap,
    ) -> Option<(BrowserLease, String)> {
        let secret = protocol_secret(headers)?;
        let ticket = self.consume(session, secret, Instant::now())?;
        let devices = context.get::<DeviceCredentials>().ok()?;
        let sessions = context.get::<SessionService>().ok()?;
        let lease = BrowserLease(Arc::new(LeaseState {
            session: session.into(),
            device_digest: ticket.device_digest,
            sessions,
            devices,
        }));
        let owner = lease.authorized_owner().await?;
        Some((lease, owner))
    }

    fn consume(&self, session: &str, secret: &str, now: Instant) -> Option<Ticket> {
        let key = token_digest(secret);
        let mut entries = self.0.lock().ok()?;
        entries.retain(|_, ticket| ticket.expires > now);
        // 不允许其他会话的错误尝试消耗合法订阅的票据。
        if entries.get(&key)?.session != session {
            return None;
        }
        entries.remove(&key)
    }
}

/// 票据缺失、过期或重复使用时的响应。
pub fn invalid_ticket() -> Response {
    problem(
        StatusCode::UNAUTHORIZED,
        "permission_denied",
        "valid browser WebSocket ticket required",
    )
}

fn protocol_secret(headers: &HeaderMap) -> Option<&str> {
    if !headers.contains_key(header::ORIGIN) || headers.contains_key(header::AUTHORIZATION) {
        return None;
    }
    let mut values = headers.get_all(header::SEC_WEBSOCKET_PROTOCOL).iter();
    let mut protocols = values.next()?.to_str().ok()?.split(',').map(str::trim);
    if protocols.next()? != PROTOCOL || values.next().is_some() {
        return None;
    }
    let secret = protocols.next()?.strip_prefix("ticket.")?;
    (protocols.next().is_none()
        && secret.len() == 64
        && secret
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(secret)
}

fn token_digest(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

/// `POST .../ws-ticket` 的请求体。只接受空对象。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TicketRequest {}

/// 签发一次性 WebSocket 票据。身份来自宿主中间件写入的 [`RequestPrincipal`]。
pub(crate) async fn issue(
    state: BrowserState,
    session: String,
    headers: HeaderMap,
    principal: Option<RequestPrincipal>,
    _: TicketRequest,
) -> Response {
    let devices = state.context.get::<DeviceCredentials>().ok();
    let csrf = devices.as_ref().is_some_and(|credentials| {
        credentials
            .call(|credentials, _| csrf_matches(Some(credentials), &headers))
            .unwrap_or(false)
    });
    if !headers.contains_key(header::ORIGIN) || !csrf {
        return problem(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "browser Origin and CSRF proof required",
        );
    }
    let Some(RequestPrincipal::Device { owner_id }) = principal else {
        return problem(
            StatusCode::UNAUTHORIZED,
            "permission_denied",
            "browser device required",
        );
    };
    let Some(sessions) = state.context.get::<SessionService>().ok() else {
        return problem(StatusCode::NOT_FOUND, "not_found", "session not found");
    };
    let owns_session = sessions
        .call(|sessions, _| {
            sessions
                .api
                .get_cwd(&SessionId::from(session.clone()))
                .is_ok()
                && !owner_id.is_empty()
        })
        .unwrap_or(false);
    if !owns_session {
        return problem(StatusCode::NOT_FOUND, "not_found", "session not found");
    }
    let Some(token) = super::bearer(&headers) else {
        return problem(
            StatusCode::UNAUTHORIZED,
            "permission_denied",
            "browser device required",
        );
    };
    match state
        .tickets
        .issue(session, token_digest(token))
    {
        Ok(ticket) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ticket": ticket})),
        )
            .into_response(),
        Err(status) => {
            let code = if status == StatusCode::TOO_MANY_REQUESTS {
                "rate_limited"
            } else {
                "unavailable"
            };
            problem(status, code, "browser WebSocket ticket unavailable")
        }
    }
}

/// 校验票据并把连接交给宿主提供的事件流处理器。
pub(crate) async fn socket(
    state: BrowserState,
    stream: BrowserStreamHandler,
    session: String,
    headers: HeaderMap,
    mut request: axum::extract::Request,
) -> Response {
    let Some((lease, owner)) = state
        .tickets
        .redeem(&state.context, &session, &headers)
        .await
    else {
        return invalid_ticket();
    };
    request
        .extensions_mut()
        .insert(BrowserConnection { lease, owner });
    stream(request).await
}

fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
    let retryable = status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorResponse::new(code, detail, retryable).with_status(status)),
    )
        .into_response()
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/browser/tickets.rs"]
mod tests;
