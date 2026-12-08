//! 浏览器只读 WebSocket 票据。普通设备令牌仍由原 HTTP 边界管理。

use crate::{
    ErrorResponse, RequestIdentity, ServerState, browser_auth,
    device_credentials::{DeviceCredentials, TokenScope, token_digest},
    service::LocalAccess,
    write_json::WriteJson,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{Instant, MissedTickBehavior};
use zeroize::Zeroizing;

pub(crate) const TICKET_PATH: &str = "/api/v1/sessions/{session_id}/events/ws-ticket";
pub(crate) const SOCKET_PATH: &str = "/api/v1/sessions/{session_id}/events/browser-ws";
pub(crate) const PROTOCOL: &str = "codeagent.v1";
const TICKET_TTL: Duration = Duration::from_secs(10);
const MAX_PENDING_TICKETS: usize = 128;
const RECHECK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Default)]
pub(crate) struct BrowserTickets(Arc<Mutex<HashMap<String, Ticket>>>);

struct Ticket {
    session: String,
    device_digest: String,
    expires: Instant,
}

struct LeaseState {
    session: String,
    device_digest: String,
    sessions: Arc<context_management_contracts::session::service::SessionService>,
    devices: DeviceCredentials,
}

#[derive(Clone)]
pub(crate) struct BrowserLease(Arc<LeaseState>);

impl BrowserLease {
    pub(crate) async fn authorized_owner(&self) -> Option<String> {
        let lease = self.clone();
        tokio::task::spawn_blocking(move || lease.read_owner())
            .await
            .ok()
            .flatten()
    }

    fn read_owner(&self) -> Option<String> {
        let principal = self
            .0
            .devices
            .browser_read_principal(&self.0.device_digest)
            .ok()??;
        self.0
            .sessions
            .api
            .get_cwd(&core_contracts::SessionId::from(self.0.session.clone()))
            .ok()
            .map(|_| principal.owner_id)
    }

    pub(crate) async fn wait_for_revocation(&self) {
        let mut notices = self.0.devices.revocations();
        let mut interval = tokio::time::interval(RECHECK_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = interval.tick() => {},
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

    pub(crate) async fn redeem(
        &self,
        state: &ServerState,
        session: &str,
        headers: &HeaderMap,
    ) -> Option<(BrowserLease, String)> {
        let secret = protocol_secret(headers)?;
        let device_digest = self.consume(session, secret, Instant::now())?.device_digest;
        let lease = BrowserLease(Arc::new(LeaseState {
            session: session.into(),
            device_digest,
            sessions: state.session_service()?.clone(),
            devices: state.devices.clone()?,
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

pub(crate) fn invalid_ticket() -> Response {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TicketRequest {}

pub(crate) async fn issue(
    State(state): State<ServerState>,
    Path(session): Path<String>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    WriteJson(_input): WriteJson<TicketRequest>,
) -> Response {
    let Some(Extension(access)) = access else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "browser WebSocket unavailable",
        );
    };
    let tickets = access.browser_tickets;
    if !headers.contains_key(header::ORIGIN) || !browser_auth::csrf_matches(&state, &headers) {
        return problem(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "browser Origin and CSRF proof required",
        );
    }
    let result = tokio::task::spawn_blocking(move || {
        let Some(RequestIdentity::Device { owner_id, .. }) =
            state.identify(&headers, TokenScope::Read)
        else {
            return Err((
                StatusCode::UNAUTHORIZED,
                "permission_denied",
                "browser device required",
            ));
        };
        let owns_session = state.session_service().is_some_and(|sessions| {
            sessions
                .api
                .get_cwd(&core_contracts::SessionId::from(session.clone()))
                .is_ok()
                && !owner_id.is_empty()
        });
        if !owns_session {
            return Err((StatusCode::NOT_FOUND, "not_found", "session not found"));
        }
        let device_digest = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(token_digest)
            .ok_or((
                StatusCode::UNAUTHORIZED,
                "permission_denied",
                "browser device required",
            ))?;
        tickets.issue(session, device_digest).map_err(|status| {
            let code = if status == StatusCode::TOO_MANY_REQUESTS {
                "rate_limited"
            } else {
                "unavailable"
            };
            (status, code, "browser WebSocket ticket unavailable")
        })
    })
    .await;
    match result {
        Ok(Ok(ticket)) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ticket": ticket})),
        )
            .into_response(),
        Ok(Err((status, code, detail))) => problem(status, code, detail),
        Err(_) => problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "browser WebSocket unavailable",
        ),
    }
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
#[path = "../tests/unit/browser_socket/tests.rs"]
mod tests;
