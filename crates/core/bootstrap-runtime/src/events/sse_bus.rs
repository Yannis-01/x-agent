use super::authorize_reader;
use crate::{
    RequestIdentity, ServerState,
    device_credentials::TokenScope,
    service::{ShutdownSignal, wait_for_shutdown},
};
use agent_event_journal::{EventView, JournalError};
use agent_plugin_http::Query;
use axum::{
    Extension,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventRouting, SseStreamOptions, create_global_sse_stream, create_instance_sse_stream,
};
use core_runtime_services::{edge::EdgeCancellation, event_scopes::normalize_workspace};
use futures_util::StreamExt;
use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventStreamQuery {
    pub workspace: Option<String>,
    pub cursor: Option<String>,
}

pub(crate) async fn stream_instance_events(
    State(state): State<ServerState>,
    Query(query): Query<core_wire::requests::event::EventSubscribeQuery>,
    headers: HeaderMap,
    (stop, edge): (
        Option<Extension<ShutdownSignal>>,
        Option<Extension<EdgeCancellation>>,
    ),
) -> Response {
    // directory 只在 HTTP 边界作为别名接受，进入订阅读取后统一使用 workspace。
    let query = EventStreamQuery {
        workspace: query.workspace.or(query.directory),
        cursor: query.cursor,
    };
    open(state, query, headers, stop, edge, false).await
}

pub(crate) async fn stream_global_events(
    State(state): State<ServerState>,
    Query(query): Query<EventStreamQuery>,
    headers: HeaderMap,
    (stop, edge): (
        Option<Extension<ShutdownSignal>>,
        Option<Extension<EdgeCancellation>>,
    ),
) -> Response {
    open(state, query, headers, stop, edge, true).await
}

async fn open(
    state: ServerState,
    query: EventStreamQuery,
    headers: HeaderMap,
    stop: Option<Extension<ShutdownSignal>>,
    edge: Option<Extension<EdgeCancellation>>,
    global: bool,
) -> Response {
    if let Err(response) = authorize_view(&state, &headers, global) {
        return response;
    }
    let workspace = match workspace(query.workspace, !global) {
        Ok(workspace) => workspace,
        Err(response) => return response,
    };
    let Some(bus) = state.sse_event_bus() else {
        return unavailable();
    };
    if let Some(path) = state.host.host_config.as_ref() {
        use codeagent_plugin_sdk_integration::sse_event_bus::StreamLimits;
        #[derive(serde::Deserialize, Default)]
        struct Config {
            #[serde(default)]
            sse: StreamLimits,
        }
        match tokio::fs::read(path).await {
            Ok(bytes) => match serde_json::from_slice::<Config>(&bytes) {
                Ok(config) => bus.set_stream_limits(config.sse),
                Err(_) => return unavailable(),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                bus.set_stream_limits(Default::default())
            }
            Err(_) => return unavailable(),
        }
    }
    let admission = match bus.stream_registration() {
        Ok(admission) => admission,
        Err(_) => {
            return problem(
                StatusCode::TOO_MANY_REQUESTS,
                "event_stream_limit",
                "event stream capacity is exhausted",
                true,
            );
        }
    };
    let view = EventView {
        global,
        workspace: workspace.clone(),
    };
    let cursor = match headers.get("last-event-id") {
        Some(cursor) => match cursor.to_str() {
            Ok(cursor) if !cursor.is_empty() => Some(cursor.to_owned()),
            _ => {
                return problem(
                    StatusCode::BAD_REQUEST,
                    "validation",
                    "Last-Event-ID must contain a valid cursor",
                    false,
                );
            }
        },
        None => query.cursor,
    };
    let after = match cursor {
        Some(cursor) => {
            let journal = bus.journal();
            match tokio::task::spawn_blocking(move || journal.resolve_cursor(&view, &cursor)).await
            {
                Ok(Ok(position)) => Some(position),
                Ok(Err(JournalError::HistoryExpired)) => {
                    return problem(
                        StatusCode::CONFLICT,
                        "event_history_expired",
                        "event history has expired; reload business state",
                        false,
                    );
                }
                Ok(Err(JournalError::CursorMismatch)) => {
                    return problem(
                        StatusCode::CONFLICT,
                        "event_cursor_mismatch",
                        "cursor does not belong to this event view",
                        false,
                    );
                }
                _ => return unavailable(),
            }
        }
        None => None,
    };
    // Old SDKs rely on the original event framing. Only a negotiated reader
    // requests cursor-bearing frames; both modes share authorization and journal.
    let cursor_frames = headers
        .get("x-codeagent-event-cursor")
        .is_some_and(|v| v == "v1");
    let options = SseStreamOptions {
        routing: EventRouting { workspace },
        after,
        heartbeat_interval: None,
        termination: termination(stop, edge, state, headers, global),
        admission: Some(admission),
        cursor_frames: Some(cursor_frames),
    };
    let response = if global {
        create_global_sse_stream(bus.as_ref().clone(), options).into_response()
    } else {
        create_instance_sse_stream(bus.as_ref().clone(), options).into_response()
    };
    observe_response(sse_response(response))
}

fn workspace(workspace: Option<String>, required: bool) -> Result<Option<String>, Response> {
    match workspace {
        Some(workspace) => normalize_workspace(&workspace).map(Some).map_err(|_| {
            problem(
                StatusCode::BAD_REQUEST,
                "validation",
                "workspace must be an absolute directory",
                false,
            )
        }),
        None if required => Err(problem(
            StatusCode::BAD_REQUEST,
            "validation",
            "workspace is required",
            false,
        )),
        None => Ok(None),
    }
}

fn authorize_view(state: &ServerState, headers: &HeaderMap, global: bool) -> Result<(), Response> {
    authorize_reader(state, headers).map_err(IntoResponse::into_response)?;
    if global
        && !matches!(
            state.identify(headers, TokenScope::Read),
            Some(RequestIdentity::Launcher)
        )
    {
        return Err(problem(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "global event access requires launcher authority",
            false,
        ));
    }
    Ok(())
}

fn termination(
    stop: Option<Extension<ShutdownSignal>>,
    edge: Option<Extension<EdgeCancellation>>,
    state: ServerState,
    headers: HeaderMap,
    global: bool,
) -> Option<codeagent_plugin_sdk_integration::sse_event_bus::Termination> {
    Some(Box::pin(async move {
        tokio::select! {
            () = wait_for_shutdown(stop.map(|extension| extension.0)) => {}
            () = wait_for_edge_retirement(edge.map(|extension| extension.0)) => {}
            () = wait_for_read_revocation(state, headers, global) => {}
        }
    }))
}

async fn wait_for_read_revocation(state: ServerState, headers: HeaderMap, global: bool) {
    let mut changes = state.devices.as_ref().map(|devices| devices.revocations());
    loop {
        let check_state = state.clone();
        let check_headers = headers.clone();
        if !matches!(
            tokio::task::spawn_blocking(move || authorize_view(
                &check_state,
                &check_headers,
                global
            )
            .is_ok())
            .await,
            Ok(true)
        ) {
            return;
        }
        match changes.as_mut() {
            Some(changes) => tokio::select! {
                changed = changes.changed() => { if changed.is_err() { return; } }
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

fn sse_response(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-transform"),
    );
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response
}

fn problem(status: StatusCode, code: &str, detail: &str, retryable: bool) -> Response {
    agent_plugin_http::ApiError::from_status(status, code, detail)
        .with_retryable(retryable)
        .into_response()
}

fn unavailable() -> Response {
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "SSE event runtime is unavailable",
        true,
    )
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

#[cfg(test)]
#[path = "../../tests/unit/events/sse_bus/tests.rs"]
mod tests;
