//! 本机宿主的握手、状态与停机入口。

use crate::{ErrorResponse, validation_response, write_json::WriteJson};
use axum::{
    Extension, Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use codeagent_plugin_updates_and_operations::shared_host::routes as host_routes;
pub(super) use host_routes::STOP as HOST_STOP;
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::watch;

pub(crate) const PATH: &str = "/api/v1/status/stop";

pub(super) const SDK_PATH: &str = "/api/v1/server/shutdown";

/// 仅真实监听入口完成启动器凭据校验后设置。
#[derive(Clone)]
pub(crate) struct TrustedLauncher;

pub(super) struct StopControl {
    pub(super) execution_recovery: Option<super::execution_recovery::Journal>,
    pub(super) monitor: Option<super::host_activity::Monitor>,
    pub(super) signal: watch::Sender<bool>,
    pub(super) data_dir: std::path::PathBuf,
    pub(super) boot_id: String,
    pub(super) cursor_available: bool,
    pub(super) media_available: bool,
    pub(super) maintenance: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StopRequest {
    confirm: bool,
}

/// Only control endpoints need the host monitor. Sharing it as router state
/// keeps both the monitor and its service handles independent of route count.
pub(super) fn routes(control: StopControl, sdk_ready: bool) -> agent_plugin_http::HostRoutes {
    declarations(sdk_ready).with_state(Arc::new(control))
}

pub(super) fn declarations(sdk_ready: bool) -> agent_plugin_http::HostRoutes<Arc<StopControl>> {
    let mut routes = agent_plugin_http::HostRoutes::new()
        .route(
            host_routes::STATUS,
            agent_plugin_http::HostMethod::get(host_status),
        )
        .route(
            host_routes::HANDSHAKE,
            agent_plugin_http::HostMethod::post(handshake)
                .layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route(
            HOST_STOP,
            agent_plugin_http::HostMethod::post(host_stop)
                .layer(axum::extract::DefaultBodyLimit::max(512)),
        )
        .route(
            PATH,
            agent_plugin_http::HostMethod::post(request)
                .layer(axum::extract::DefaultBodyLimit::max(128)),
        );
    if sdk_ready {
        routes = routes.route(SDK_PATH, agent_plugin_http::HostMethod::post(sdk_shutdown));
    }
    routes
}

async fn request(
    launcher: Option<Extension<TrustedLauncher>>,
    State(stop): State<Arc<StopControl>>,
    WriteJson(input): WriteJson<StopRequest>,
) -> Response {
    if launcher.is_none() {
        return launcher_required();
    }
    if !input.confirm {
        return validation_response("stopping the service requires confirmation", None);
    }
    accept(stop, None).await
}

async fn sdk_shutdown(
    Extension(_launcher): Extension<TrustedLauncher>,
    State(stop): State<Arc<StopControl>>,
) -> Response {
    // Closing an SDK-owned child must not disable its next launch.
    stop.signal.send_replace(true);
    StatusCode::ACCEPTED.into_response()
}

async fn accept(stop: Arc<StopControl>, expected: Option<u64>) -> Response {
    if *stop.signal.borrow() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let accepted = tokio::task::spawn_blocking(move || {
        use codeagent_plugin_updates_and_operations::shared_host::HostOperation;
        let mut operation =
            HostOperation::acquire(&stop.data_dir, std::time::Duration::from_secs(30))?;
        operation.set_running(false, expected)?;
        // Keep persistence and signaling in one owned operation if the caller disconnects.
        stop.signal.send_replace(true);
        Ok::<_, std::io::Error>(())
    })
    .await;
    match accepted {
        Ok(Ok(())) => {}
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::WouldBlock => return conflict(),
        _ => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
    // 停机意图已持久化，任务排空和长锁释放仍可在 202 之后完成。
    StatusCode::ACCEPTED.into_response()
}

pub(super) fn launcher_required() -> Response {
    let status = StatusCode::FORBIDDEN;
    (
        status,
        Json(
            ErrorResponse::new(
                "permission_denied",
                "a trusted launcher is required for this command",
                false,
            )
            .with_status(status),
        ),
    )
        .into_response()
}

const CAPABILITIES: &[&str] = &[
    "host.status.v1",
    "headless.shared.v2",
    "session.abort-run.v1",
    "session.progress.v1",
];

#[derive(Deserialize)]
pub(super) struct Handshake {
    protocol_range: String,
    #[serde(default)]
    boot_id: Option<String>,
    #[serde(default)]
    required_capabilities: Vec<String>,
    #[serde(default)]
    requested_scopes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostStop {
    boot_id: String,
    lifecycle_revision: u64,
    confirm: bool,
}

fn conflict() -> Response {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({"code": "revision_conflict"})),
    )
        .into_response()
}

fn supports_v1(range: &str) -> bool {
    let parse = |version: &str| {
        let (major, minor) = version.strip_prefix('v')?.split_once('.')?;
        Some((major.parse::<u16>().ok()?, minor.parse::<u16>().ok()?))
    };
    let (low, high) = range.split_once("..").unwrap_or((range, range));
    matches!((parse(low), parse(high)), (Some(low), Some(high)) if low <= (1, 0) && (1, 0) <= high)
}

/// Negotiate only capabilities the authenticated caller can use. This is
/// deliberately separate from credential issuance by the local broker.
async fn handshake(
    launcher: Option<Extension<TrustedLauncher>>,
    State(stop): State<Arc<StopControl>>,
    headers: axum::http::HeaderMap,
    WriteJson(input): WriteJson<Handshake>,
) -> Response {
    if input
        .boot_id
        .as_ref()
        .is_some_and(|boot| *boot != stop.boot_id)
    {
        return conflict();
    }
    if *stop.signal.borrow() || stop.maintenance {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if input
        .requested_scopes
        .iter()
        .any(|scope| scope != "session:rw" && !(scope == "host:admin" && launcher.is_some()))
    {
        return launcher_required();
    }
    let mut capabilities = CAPABILITIES.to_vec();
    if stop
        .execution_recovery
        .as_ref()
        .is_some_and(|journal| journal.work_items_available(&headers))
    {
        capabilities.push("work_item.takeover.v1");
    }
    if stop.media_available {
        capabilities.push("session.media.content.v1");
    }
    if stop.cursor_available {
        capabilities.push("sse.cursor.v1");
    }
    if launcher.is_some() {
        capabilities.push("host.stop.v1");
    }
    if !supports_v1(&input.protocol_range)
        || input
            .required_capabilities
            .iter()
            .any(|c| !capabilities.contains(&c.as_str()))
    {
        return (
            StatusCode::UPGRADE_REQUIRED,
            Json(serde_json::json!({"code":"version_incompatible"})),
        )
            .into_response();
    }
    host_view(stop, Some(capabilities)).await
}

async fn host_status(State(stop): State<Arc<StopControl>>) -> Response {
    host_view(stop, None).await
}

async fn host_view(stop: Arc<StopControl>, capabilities: Option<Vec<&'static str>>) -> Response {
    let directory = stop.data_dir.clone();
    let Ok(Ok(state)) = tokio::task::spawn_blocking(move || {
        codeagent_plugin_updates_and_operations::shared_host::status(&directory)
    })
    .await
    else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let phase = if *stop.signal.borrow()
        || !state.control.desired_running
        || stop
            .monitor
            .as_ref()
            .is_some_and(|monitor| monitor.access.gate.draining())
    {
        "Draining"
    } else if stop.maintenance {
        "Maintenance"
    } else {
        "Serving"
    };
    if capabilities.is_some() && phase != "Serving" {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let mut view = serde_json::json!({
        "boot_id": stop.boot_id,
        "phase": phase,
        "running_version": crate::build_info::installed_version(),
        "lifecycle_revision": state.control.revision,
        "desired_running": state.control.desired_running,
        "stop_reason": state.control.stop_reason,
    });
    if capabilities.is_none()
        && let Some(journal) = stop.execution_recovery.clone()
    {
        view["execution_recovery"] =
            match tokio::task::spawn_blocking(move || journal.recovery_status()).await {
                Ok(Ok(summary)) => summary,
                _ => serde_json::json!({"unavailable":true}),
            };
    }
    if capabilities.is_none()
        && let Some(monitor) = &stop.monitor
    {
        view["activity"] = serde_json::json!(monitor.sample().await);
    }
    if let Some(capabilities) = capabilities {
        view["negotiated_protocol"] = "v1.0".into();
        view["capabilities"] = capabilities.into();
    }
    Json(view).into_response()
}

async fn host_stop(
    launcher: Option<Extension<TrustedLauncher>>,
    State(stop): State<Arc<StopControl>>,
    WriteJson(input): WriteJson<HostStop>,
) -> Response {
    if launcher.is_none() {
        return launcher_required();
    }
    if !input.confirm {
        return validation_response("stopping the service requires confirmation", None);
    }
    if stop.boot_id != input.boot_id {
        return conflict();
    }
    accept(stop, Some(input.lifecycle_revision)).await
}
