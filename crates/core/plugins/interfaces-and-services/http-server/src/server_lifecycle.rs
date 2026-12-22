//! HTTP forwarding for server lifecycle operations. Handlers only validate,
//! dispatch Cordis events, collect participant results, and map status codes.

use agent_plugin_http::{ApiError, Json, Query};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::{Context, Dispatch, DispatchError, DispatchMode, Event, EventRouting};
use core_runtime_services::server_lifecycle::{
    InstanceDisposeRequested, ReloadRequested, ReloadScope, ReloadType,
};
use core_wire::requests::server::{
    ReloadExtensionType as WireReloadType, ReloadRequest, ReloadScope as WireReloadScope,
    ServerReloadQuery,
};
use core_wire::responses::instance::InstanceDisposeResponse200;
use core_wire::responses::server::{ReloadResult, ReloadResultResultsValue};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// 生命周期处理器对外发布的事件；传输层投影由宿主完成。
pub struct LifecycleEvent {
    pub event_type: &'static str,
    pub payload: serde_json::Value,
}

pub(crate) struct LifecycleRoutes {
    context: Option<Context>,
    pub(crate) allows_write: Arc<dyn Fn(&HeaderMap) -> bool + Send + Sync>,
    pub(crate) publish: Arc<dyn Fn(LifecycleEvent) + Send + Sync>,
    reload_lock: tokio::sync::Mutex<()>,
}

impl LifecycleRoutes {
    pub(crate) fn new(
        context: Option<Context>,
        allows_write: Arc<dyn Fn(&HeaderMap) -> bool + Send + Sync>,
        publish: Arc<dyn Fn(LifecycleEvent) + Send + Sync>,
    ) -> Self {
        Self {
            context,
            allows_write,
            publish,
            reload_lock: tokio::sync::Mutex::const_new(()),
        }
    }
}

/// Routes and reload serialization for one HTTP instance.
pub fn routes<S: Clone + Send + Sync + 'static>(
    context: Option<Context>,
    allows_write: impl Fn(&HeaderMap) -> bool + Send + Sync + 'static,
    publish: impl Fn(LifecycleEvent) + Send + Sync + 'static,
) -> agent_plugin_http::HostRoutes<S> {
    agent_plugin_http::HostRoutes::new()
        .route(
            "/api/v1/server/reload",
            agent_plugin_http::HostMethod::post(reload),
        )
        .route(
            "/api/v2/server/reload",
            agent_plugin_http::HostMethod::post(reload),
        )
        .route(
            "/api/v1/instance/dispose",
            agent_plugin_http::HostMethod::post(dispose),
        )
        .route(
            "/api/v2/instance/dispose",
            agent_plugin_http::HostMethod::post(dispose),
        )
        .with_state(Arc::new(LifecycleRoutes::new(
            context,
            Arc::new(allows_write),
            Arc::new(publish),
        )))
}

static RELOAD_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const ALL_RELOAD_TYPES: [WireReloadType; 6] = [
    WireReloadType::Skills,
    WireReloadType::Commands,
    WireReloadType::Agents,
    WireReloadType::Extensions,
    WireReloadType::Mcp,
    WireReloadType::Plugins,
];

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    agent_plugin_http::ApiError::from_status(status, code, message)
        .with_retryable(false)
        .into_response()
}

fn optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn optional_path(value: Option<String>) -> Option<PathBuf> {
    optional_text(value).map(PathBuf::from)
}

fn reload_scope(value: Option<WireReloadScope>) -> ReloadScope {
    match value {
        Some(WireReloadScope::User) => ReloadScope::User,
        Some(WireReloadScope::Project) => ReloadScope::Project,
        Some(WireReloadScope::All) | None => ReloadScope::All,
    }
}

fn reload_type(value: WireReloadType) -> ReloadType {
    match value {
        WireReloadType::Skills => ReloadType::Skills,
        WireReloadType::Commands => ReloadType::Commands,
        WireReloadType::Agents => ReloadType::Agents,
        WireReloadType::Extensions => ReloadType::Extensions,
        WireReloadType::Mcp => ReloadType::Mcp,
        WireReloadType::Plugins => ReloadType::Plugins,
    }
}

fn next_reload_id() -> String {
    let sequence = RELOAD_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis())
        .unwrap_or_default();
    format!("reload-{timestamp}-{sequence}")
}

/// Responder outputs, or the callback failures when any responder failed.
/// Cordis settles every callback but discards successful rows once one fails,
/// so callers report failures instead of treating the type as unhandled.
async fn collect<E: Event>(
    dispatch: Result<Dispatch<E>, DispatchError>,
) -> Result<Vec<E::Output>, Vec<String>> {
    match dispatch {
        Err(error) => Err(vec![error.to_string()]),
        Ok(dispatch) => match dispatch.collect().await {
            Ok(outputs) => Ok(outputs),
            Err(DispatchError::Callbacks(failures)) => Err(failures
                .into_iter()
                .map(|failure| failure.error.to_string())
                .collect()),
            Err(error) => Err(vec![error.to_string()]),
        },
    }
}

pub(crate) async fn reload(
    State(state): State<Arc<LifecycleRoutes>>,
    headers: HeaderMap,
    Query(query): Query<ServerReloadQuery>,
    Json(body): Json<ReloadRequest>,
) -> Response {
    if !(state.allows_write)(&headers) {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Authentication required",
        );
    }
    let mut requested = body.types.unwrap_or_else(|| ALL_RELOAD_TYPES.to_vec());
    if requested.is_empty() {
        return ApiError::validation_error(
            "server.invalid_request",
            "types",
            "types must contain >=1 item",
            &[],
        )
        .into_response();
    }
    requested.sort_by_key(|value| ALL_RELOAD_TYPES.iter().position(|item| item == value));
    requested.dedup();
    let scope = reload_scope(body.scope);
    let Some(context) = state.context.clone() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "lifecycle context unavailable",
        );
    };
    let Ok(_guard) = state.reload_lock.try_lock() else {
        return error(
            StatusCode::CONFLICT,
            "active_prompt_conflict",
            "Reload already in progress",
        );
    };
    let context = context.with_event_routing(EventRouting::Broadcast);
    let reload_id = next_reload_id();
    let directory = optional_path(query.directory.clone());
    let workspace = optional_text(query.workspace.clone());
    let requested_types: Vec<&'static str> = requested
        .iter()
        .cloned()
        .map(|value| reload_type(value).as_str())
        .collect();
    let mut results = BTreeMap::new();
    let mut total_success = 0i64;
    let mut total_failed = 0i64;
    for target in requested {
        let domain = reload_type(target);
        let mut success = 0u64;
        let mut failed = 0u64;
        let mut errors = Vec::new();
        let dispatch = context.events().dispatch::<ReloadRequested>(
            DispatchMode::Parallel,
            ReloadRequested {
                reload_id: reload_id.clone(),
                scope,
                target: domain,
                directory: directory.clone(),
                workspace: workspace.clone(),
            },
        );
        match collect(dispatch).await {
            Ok(outputs) if !outputs.is_empty() => {
                for output in outputs {
                    success = success.saturating_add(output.success);
                    failed = failed.saturating_add(output.failed);
                    errors.extend(output.errors);
                }
            }
            // A domain without a registered participant is skipped silently: the
            // sidecar is optional, so its absence is neither a failure nor a diagnostic.
            Ok(_) => {}
            Err(failures) => {
                failed = u64::try_from(failures.len()).unwrap_or(u64::MAX);
                errors.extend(
                    failures
                        .into_iter()
                        .map(|failure| format!("reload participant callback failed: {failure}")),
                );
            }
        }
        total_success = total_success.saturating_add(i64::try_from(success).unwrap_or(i64::MAX));
        total_failed = total_failed.saturating_add(i64::try_from(failed).unwrap_or(i64::MAX));
        results.insert(
            domain.as_str().to_owned(),
            ReloadResultResultsValue {
                success: i64::try_from(success).unwrap_or(i64::MAX),
                failed: i64::try_from(failed).unwrap_or(i64::MAX),
                errors,
            },
        );
    }
    let status = reload_status(total_success, total_failed);
    // 全部失败时资产没有变化，不发布；200 / 207 都可能有订阅者完成了刷新。
    if status != StatusCode::INTERNAL_SERVER_ERROR {
        let mut payload = serde_json::Map::new();
        payload.insert(
            "scope".into(),
            serde_json::Value::String(scope.as_str().into()),
        );
        payload.insert(
            "types".into(),
            serde_json::Value::Array(
                requested_types
                    .iter()
                    .map(|value| serde_json::Value::String((*value).into()))
                    .collect(),
            ),
        );
        payload.insert(
            "results".into(),
            serde_json::to_value(&results).unwrap_or(serde_json::Value::Null),
        );
        if let Some(directory) = directory.as_ref() {
            payload.insert(
                "directory".into(),
                serde_json::Value::String(directory.to_string_lossy().to_string()),
            );
        }
        if let Some(workspace) = workspace.clone() {
            payload.insert("workspace".into(), serde_json::Value::String(workspace));
        }
        (state.publish)(LifecycleEvent {
            event_type: "server.reloaded",
            payload: serde_json::Value::Object(payload),
        });
    }
    reload_response(status, ReloadResult { results })
}

fn reload_response(status: StatusCode, result: ReloadResult) -> Response {
    if status == StatusCode::INTERNAL_SERVER_ERROR {
        let mut details = serde_json::Map::new();
        details.insert("results".into(), serde_json::json!(result.results));
        return ApiError::internal("All reload participants failed")
            .with_error_code("server.reload_failed")
            .with_details(details)
            .into_response();
    }
    (status, Json(result)).into_response()
}

pub(crate) async fn dispose(
    State(state): State<Arc<LifecycleRoutes>>,
    headers: HeaderMap,
    Query(query): Query<core_wire::requests::instance::InstanceDisposeQuery>,
) -> Response {
    if !(state.allows_write)(&headers) {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Authentication required",
        );
    }
    let directory = optional_path(query.directory.clone()).or_else(|| std::env::current_dir().ok());
    let workspace = optional_text(query.workspace.clone());
    let mut aborted_sessions = 0u64;
    let mut closed_sessions = 0u64;
    let mut errors = Vec::new();
    if let Some(context) = state
        .context
        .clone()
        .map(|context| context.with_event_routing(EventRouting::Broadcast))
    {
        let request = InstanceDisposeRequested {
            directory: directory.clone(),
            workspace: workspace.clone(),
            session_id: None,
        };
        let dispatch = context
            .events()
            .dispatch::<InstanceDisposeRequested>(DispatchMode::Parallel, request);
        match collect(dispatch).await {
            Ok(outputs) => {
                for output in outputs {
                    aborted_sessions = aborted_sessions.saturating_add(output.aborted_sessions);
                    closed_sessions = closed_sessions.saturating_add(output.closed_sessions);
                    errors.extend(output.errors);
                }
            }
            Err(failures) => errors.extend(
                failures
                    .into_iter()
                    .map(|failure| format!("dispose participant callback failed: {failure}")),
            ),
        }
    }
    {
        let mut payload = serde_json::Map::new();
        payload.insert(
            "directory".into(),
            serde_json::Value::String(
                directory
                    .as_ref()
                    .map(|value| value.to_string_lossy().to_string())
                    .unwrap_or_default(),
            ),
        );
        if let Some(workspace) = workspace.clone() {
            payload.insert("workspace".into(), serde_json::Value::String(workspace));
        }
        payload.insert(
            "reason".into(),
            serde_json::Value::String("instance.dispose".into()),
        );
        (state.publish)(LifecycleEvent {
            event_type: "server.instance.disposed",
            payload: serde_json::Value::Object(payload),
        });
    }
    if !errors.is_empty() {
        agent_telemetry::event!(
            Warn,
            "server.instance.dispose completed with participant errors"
        );
        tracing::warn!(
            target: crate::LOG_TARGET,
            aborted_sessions,
            closed_sessions,
            error_count = errors.len(),
            "server.instance.dispose completed with participant errors"
        );
    }
    Json::<InstanceDisposeResponse200>(true).into_response()
}

/// Reload status mirrors the legacy service: no failures is a full success, a mix
/// is multi-status, and only all-failed is an error. Domains without a registered
/// participant report zero failures, so an optional sidecar keeps the reload green.
fn reload_status(total_success: i64, total_failed: i64) -> StatusCode {
    if total_failed == 0 {
        StatusCode::OK
    } else if total_success > 0 {
        StatusCode::MULTI_STATUS
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

#[cfg(test)]
#[path = "../tests/unit/server_lifecycle/tests.rs"]
mod tests;
