//! SSE 事件总线端点：实例级 `GET /event` 与全局级 `GET /global/event`。
//!
//! 两条端点由 `codeagent-plugin-sdk-integration` 的 SSE 事件总线组件支撑：
//! Last-Event-ID 断线重连（积压区优先、持久化兜底、截断通知）、directory
//! 硬过滤、per-session 流式增量定向通道与心跳。鉴权沿用服务端读接入门禁。

use super::authorize_reader;
use crate::service::{ShutdownSignal, wait_for_shutdown};
use crate::{ErrorResponse, ServerState};
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventRouting, SseStreamOptions, create_global_sse_stream, create_instance_sse_stream,
};
use core_runtime_services::edge::EdgeCancellation;
use futures_util::StreamExt;
use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct EventStreamQuery {
    /// 事件目录过滤键（服务端硬过滤）。
    pub directory: Option<String>,
    /// 名义维度：沿用查询参数兼容，不作为实际隔离键。
    pub workspace: Option<String>,
    /// 绑定会话：设置后流额外接入该会话的流式增量定向通道。
    pub session_id: Option<String>,
}

pub(crate) async fn event_snapshot(
    State(state): State<ServerState>,
    Query(query): Query<EventStreamQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = authorize_reader(&state, &headers) {
        return error.into_response();
    }
    let Some(bus) = state.sse_event_bus() else {
        return unavailable();
    };
    if let Some(error) = check_scope(&bus, &query).await {
        return error;
    }
    match bus
        .snapshot_async("local-user".into(), query.directory, query.session_id)
        .await
    {
        Ok(snapshot) => ([(header::CACHE_CONTROL, "no-store")], Json(snapshot)).into_response(),
        Err(core_contracts::sse_event::EventAppendError::RecoveryRequired) => {
            super::EventReadError::RecoveryRequired.into_response()
        }
        Err(_) => unavailable(),
    }
}

/// 实例级事件流：扁平格式 `{ id, type, properties }`，directory 硬过滤。
pub(crate) async fn stream_instance_events(
    State(state): State<ServerState>,
    Query(query): Query<EventStreamQuery>,
    headers: HeaderMap,
    (stop, edge): (
        Option<Extension<ShutdownSignal>>,
        Option<Extension<EdgeCancellation>>,
    ),
) -> Response {
    if let Err(error) = authorize_reader(&state, &headers) {
        return error.into_response();
    }
    let Some(bus) = state.sse_event_bus() else {
        return unavailable();
    };
    if let Some(error) = check_scope(&bus, &query).await {
        return error;
    }
    let scope = query.clone();
    let options = SseStreamOptions {
        routing: EventRouting {
            owner_id: Some("local-user".into()),
            directory: query.directory,
            workspace: query.workspace,
            session_id: query.session_id,
        },
        heartbeat_interval: None,
        last_event_id: last_event_id(&headers),
        termination: termination(stop, edge, state.clone(), headers.clone(), Some(scope)),
    };
    observe_response(sse_response(create_instance_sse_stream(
        bus.as_ref().clone(),
        options,
    )))
}

/// 全局级事件流：嵌套格式 `{ directory, payload: { id, type, properties } }`。
pub(crate) async fn stream_global_events(
    State(state): State<ServerState>,
    headers: HeaderMap,
    (stop, edge): (
        Option<Extension<ShutdownSignal>>,
        Option<Extension<EdgeCancellation>>,
    ),
) -> Response {
    if let Err(error) = authorize_reader(&state, &headers) {
        return error.into_response();
    }
    let Some(bus) = state.sse_event_bus() else {
        return unavailable();
    };
    let options = SseStreamOptions {
        routing: EventRouting {
            owner_id: Some("local-user".into()),
            ..EventRouting::default()
        },
        heartbeat_interval: None,
        last_event_id: last_event_id(&headers),
        termination: termination(stop, edge, state.clone(), headers.clone(), None),
    };
    observe_response(sse_response(create_global_sse_stream(
        bus.as_ref().clone(),
        options,
    )))
}

/// 组合服务停机与 Edge 退役信号：任一触发即收流，保证优雅停机
/// 不被空闲 SSE 长连接阻塞。
fn termination(
    stop: Option<Extension<ShutdownSignal>>,
    edge: Option<Extension<EdgeCancellation>>,
    state: ServerState,
    headers: HeaderMap,
    scope: Option<EventStreamQuery>,
) -> Option<codeagent_plugin_sdk_integration::sse_event_bus::Termination> {
    Some(Box::pin(async move {
        tokio::select! {
            () = wait_for_shutdown(stop.map(|extension| extension.0)) => {}
            () = wait_for_edge_retirement(edge.map(|extension| extension.0)) => {}
            () = wait_for_read_revocation(state, headers, scope) => {}
        }
    }))
}

async fn wait_for_read_revocation(
    state: ServerState,
    headers: HeaderMap,
    scope: Option<EventStreamQuery>,
) {
    let mut changes = state.devices.as_ref().map(|devices| devices.revocations());
    loop {
        let check_state = state.clone();
        let check_headers = headers.clone();
        let allowed =
            tokio::task::spawn_blocking(move || check_state.allows_read(&check_headers)).await;
        if !matches!(allowed, Ok(true)) {
            return;
        }
        if let Some(scope) = &scope {
            let Some(bus) = state.sse_event_bus() else {
                return;
            };
            if check_scope(&bus, scope).await.is_some() {
                return;
            }
        }
        match changes.as_mut() {
            Some(changes) => tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() { return; }
                }
                () = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
            },
            None => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
        }
    }
}

async fn wait_for_edge_retirement(edge: Option<EdgeCancellation>) {
    match edge {
        Some(generation) => generation.cancelled().await,
        None => std::future::pending().await,
    }
}

/// v1 出口契约响应头：`Cache-Control: no-cache, no-transform` 与带 charset 的
/// 事件流类型由传输层统一施加（Sse 自身只设置裸 text/event-stream）。
fn sse_response(stream: impl axum::response::IntoResponse) -> Response {
    let mut response = stream.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-transform"),
    );
    if response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
    {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
    }
    response
}

fn last_event_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

async fn check_scope(
    bus: &sdk_integration_contracts::services::sse_event::SseEventBusService,
    query: &EventStreamQuery,
) -> Option<Response> {
    match bus
        .allows_scope_async(
            "local-user".into(),
            query.directory.clone(),
            query.session_id.clone(),
        )
        .await
    {
        Ok(true) => None,
        Ok(false) => Some(
            (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse::new(
                    "not_found",
                    "event scope not found",
                    false,
                )),
            )
                .into_response(),
        ),
        Err(core_contracts::sse_event::EventAppendError::RecoveryRequired) => {
            Some(super::EventReadError::RecoveryRequired.into_response())
        }
        Err(_) => Some(unavailable()),
    }
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "SSE event bus is not configured",
            true,
        )),
    )
        .into_response()
}

fn observe_response(response: Response) -> Response {
    let connection = crate::observability::event_connections::connect(
        crate::observability::event_connections::Transport::Sse,
        None,
        "",
        0,
    );
    let (parts, body) = response.into_parts();
    Response::from_parts(
        parts,
        axum::body::Body::from_stream(body.into_data_stream().map(move |frame| {
            let _connection = &connection;
            frame
        })),
    )
}
