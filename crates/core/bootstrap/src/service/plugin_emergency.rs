//! 可信本机原生操作者显式触发的签名插件包紧急撤销。

use super::LocalAccess;
use crate::{ErrorResponse, InstalledPluginInventory, write_json::WriteJson};
use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_extension_management::{
    InstallationError, PluginPackagePin, RevokedPluginVersion,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

pub(super) const PATH: &str = "/api/v1/plugins/{plugin_id}/emergency-revoke";

/// 仅由真实本机监听入口授予，标记需要在完整正文后复验的短期凭据。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NativeEmergencyOperator {
    Launcher,
    Managed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    version: String,
    package_sha256: String,
    reason: String,
    confirm: bool,
}

#[derive(Serialize)]
struct Receipt {
    plugin_id: String,
    version: String,
    package_sha256: String,
    revoked_at_unix_seconds: i64,
    status: &'static str,
}

pub(super) fn routes(storage: Option<SqliteStore>) -> agent_plugin_http::HostRoutes {
    agent_plugin_http::HostRoutes::new()
        .route(
            PATH,
            agent_plugin_http::HostMethod::post(revoke).layer(DefaultBodyLimit::max(2048)),
        )
        .with_state(storage)
}

async fn revoke(
    operator: Option<Extension<NativeEmergencyOperator>>,
    Extension(access): Extension<LocalAccess>,
    inventory: Option<Extension<InstalledPluginInventory>>,
    State(storage): State<Option<SqliteStore>>,
    Path(plugin_id): Path<String>,
    headers: HeaderMap,
    WriteJson(command): WriteJson<Command>,
) -> Response {
    let Some(Extension(operator)) = operator else {
        return forbidden();
    };
    if !command.confirm
        || !valid_text(&plugin_id, 128)
        || !valid_text(&command.version, 128)
        || !valid_text(&command.reason, 256)
        || command.package_sha256.len() != 64
        || !command
            .package_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return failure(
            StatusCode::BAD_REQUEST,
            "validation",
            "confirmation and an exact signed package identity are required",
        );
    }
    // 头部鉴权只允许读取正文。完整确认后重新核对摘要与双时钟期限，再接纳写入。
    if operator == NativeEmergencyOperator::Managed
        && !access.authorizes_managed_emergency(&headers)
    {
        let mut response = failure(
            StatusCode::UNAUTHORIZED,
            "permission_denied",
            "a current emergency credential is required",
        );
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return response;
    }
    let Some(Extension(inventory)) = inventory else {
        return unavailable();
    };
    let Some(permit) = access.admit_emergency_write() else {
        return unavailable();
    };
    let pin = PluginPackagePin {
        version: command.version,
        package_sha256: command.package_sha256,
    };
    let lease = access.instance_lease();
    let stop = access.emergency_shutdown();
    // 连接中止不能丢下半完成撤销。包括独立证据和运行时收束在内的工作保留实例锁。
    let result = tokio::spawn(async move {
        let _permit = permit;
        let _lease = lease;
        apply(inventory, storage, plugin_id, pin, command.reason, stop).await
    })
    .await;
    match result {
        Ok(Ok(receipt)) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(Receipt {
                plugin_id: receipt.receipt.plugin_id,
                version: receipt.receipt.version,
                package_sha256: receipt.receipt.package_sha256,
                revoked_at_unix_seconds: receipt.revoked_at_unix_seconds,
                status: "revoked",
            }),
        )
            .into_response(),
        Ok(Err(ApplyError::Conflict)) => failure(
            StatusCode::CONFLICT,
            "conflict",
            "emergency revocation conflicts with the exact installed package or prior command",
        ),
        Ok(Err(ApplyError::VisibleUnconfirmed)) => incomplete("visible_sync_unconfirmed"),
        Ok(Err(ApplyError::Recorded)) => incomplete("recorded_pending_confirmation"),
        _ => unavailable(),
    }
}

enum ApplyError {
    Conflict,
    Unavailable,
    VisibleUnconfirmed,
    Recorded,
}

async fn apply(
    inventory: InstalledPluginInventory,
    storage: Option<SqliteStore>,
    plugin_id: String,
    pin: PluginPackagePin,
    reason: String,
    stop: watch::Receiver<bool>,
) -> Result<RevokedPluginVersion, ApplyError> {
    let writer = inventory.clone();
    let id = plugin_id.clone();
    let package = pin.clone();
    let published = tokio::task::spawn_blocking(move || {
        let result = writer.publish_emergency_revocation(&id, &package, &reason, || *stop.borrow());
        // 原子发布后的目录同步也可能失败。可见证据先行阻断，返回可重试错误。
        let visible_after_error = matches!(result, Err(InstallationError::Io(_)))
            && writer.has_exact_revocation(&id, &package);
        (result, visible_after_error)
    })
    .await
    .map_err(|_| ApplyError::Unavailable)?;
    let record = match published {
        (Ok((record, first_publish)), _) => {
            if first_publish {
                log_evidence(&plugin_id, &pin, "revocation_recorded");
            }
            Some(record)
        }
        (Err(_), true) => {
            log_evidence(&plugin_id, &pin, "revocation_visible_pending_sync");
            None
        }
        (Err(error), false) => return Err(classify(error)),
    };
    let (worker, ()) = tokio::join!(
        inventory.stop_revoked_workers(&plugin_id, &pin),
        inventory.stop_wasi_package(&plugin_id, &pin),
    );
    let Some(record) = record else {
        return Err(ApplyError::VisibleUnconfirmed);
    };
    let Some(storage) = storage else {
        // 只读维护仍可撤销。主库恢复后从同一份独立证据补投，不写维护备份。
        return Err(ApplyError::Recorded);
    };
    let record = tokio::task::spawn_blocking(move || {
        inventory.project_revocation(&storage, &record)?;
        Ok::<_, std::io::Error>(record)
    })
    .await
    .map_err(|_| ApplyError::Recorded)?
    .map_err(|_| ApplyError::Recorded)?;
    worker.map_err(|_| ApplyError::Recorded)?;
    Ok(record)
}

fn log_evidence(plugin_id: &str, pin: &PluginPackagePin, state: &'static str) {
    tracing::error!(
        target: crate::observability::LOCAL_SECURITY_TARGET,
        severity = "P0",
        scope = "signed_plugin_package",
        plugin_id,
        version = pin.version.as_str(),
        package_sha256 = pin.package_sha256.as_str(),
        state,
        suggested_action = "inspect_affected_turns",
        "plugin emergency revocation evidence observed"
    );
}

fn classify(error: InstallationError) -> ApplyError {
    match error {
        InstallationError::RevocationConflict
        | InstallationError::Package(_)
        | InstallationError::InvalidInstallation => ApplyError::Conflict,
        InstallationError::Io(error) if error.kind() == std::io::ErrorKind::NotFound => {
            ApplyError::Conflict
        }
        _ => ApplyError::Unavailable,
    }
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

pub(super) fn forbidden() -> Response {
    failure(
        StatusCode::FORBIDDEN,
        "permission_denied",
        "emergency revocation requires a trusted native operator credential",
    )
}

pub(super) fn unavailable() -> Response {
    failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "emergency revocation could not be fully confirmed",
    )
}

fn failure(status: StatusCode, code: &str, detail: &str) -> Response {
    respond(
        status,
        ErrorResponse::new(code, detail, status.is_server_error()).with_status(status),
    )
}

fn incomplete(state: &'static str) -> Response {
    let mut problem = ErrorResponse::new(
        "unavailable",
        "emergency revocation could not be fully confirmed",
        true,
    );
    problem
        .details
        .insert("revocation_state".into(), state.into());
    respond(StatusCode::SERVICE_UNAVAILABLE, problem)
}

fn respond(status: StatusCode, problem: ErrorResponse) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(problem)).into_response()
}
