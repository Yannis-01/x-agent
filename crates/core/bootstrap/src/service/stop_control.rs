//! Web 状态面板发出的本机停机请求。

use crate::{ErrorResponse, validation_response, write_json::WriteJson};
use axum::{
    Extension, Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use tokio::sync::watch;

pub(crate) const PATH: &str = "/api/v1/status/stop";

pub(super) const SDK_PATH: &str = "/api/v1/server/shutdown";

/// 仅真实监听入口完成启动器凭据校验后设置。
#[derive(Clone)]
pub(crate) struct TrustedLauncher;

#[derive(Clone)]
pub(super) struct StopControl {
    pub(super) signal: watch::Sender<bool>,
    pub(super) data_dir: std::path::PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StopRequest {
    confirm: bool,
}

pub(super) async fn request(
    launcher: Option<Extension<TrustedLauncher>>,
    Extension(stop): Extension<StopControl>,
    WriteJson(input): WriteJson<StopRequest>,
) -> Response {
    if launcher.is_none() {
        return launcher_required();
    }
    if !input.confirm {
        return validation_response("stopping the service requires confirmation", None);
    }
    accept(stop).await
}

pub(super) async fn sdk_shutdown(
    Extension(_launcher): Extension<TrustedLauncher>,
    Extension(stop): Extension<StopControl>,
) -> Response {
    accept(stop).await
}

async fn accept(stop: StopControl) -> Response {
    let accepted = tokio::task::spawn_blocking(move || {
        use codeagent_plugin_updates_and_operations::shared_host::HostOperation;
        let mut operation =
            HostOperation::acquire(&stop.data_dir, std::time::Duration::from_secs(30))?;
        operation.set_running(false, None)?;
        // Keep persistence and signaling in one owned operation if the caller disconnects.
        stop.signal.send_replace(true);
        Ok::<_, std::io::Error>(())
    })
    .await;
    if !matches!(accepted, Ok(Ok(()))) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    // 和系统退出信号共用排空开关。202 只确认请求已接受，随后才完成最终持久化。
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
