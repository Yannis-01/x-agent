//! 版本化插件管理接口。权限来源于真实本机监听入口，命令使用短期二次确认。
//!
//! 只读的已安装插件清单（`GET /api/v1/plugins`）已迁至 `extension-management`
//! 插件，由宿主在启动时把 `PluginInventorySource` 作为构造参数传入。
//!
//! 以下路由依赖尚未契约化的宿主能力，因此保留在组合根：
//!
//! * `GET /api/v1/plugins/{plugin_id}/runtime` 需要进程级运行监管的可观察句柄：
//!   `PluginAdminRegistry`、`FixedWorkerHealth` 与 `WasiOnline`。
//! * `POST /api/v1/plugins/{plugin_id}/upgrade|rollback|disable` 需要代次切换与
//!   持久命令审计（`PluginAdminRuntime` 状态机），以及维护许可、实例租约和停机
//!   信号（`MaintenanceWrite`、`MaintenanceControl`、`LocalAccess`、
//!   `ShutdownSignal`）。

mod confirmation;
mod persistence;

use crate::{
    ErrorResponse, ServerState,
    service::{
        LocalAccess, ShutdownSignal, TrustedPluginOperator,
        operator_maintenance::{Control as MaintenanceControl, MaintenanceWrite},
        plugin_admin_runtime::{
            PluginAdminAction, PluginAdminCommand, PluginAdminError, PluginAdminRegistry,
            PluginAdminStatus,
        },
        wasi_online::{WasiHealthView, WasiOnline},
        worker_health::{FixedWorkerHealth, WorkerHealthView},
    },
    write_json::WriteJson,
};
use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, FromRequestParts, MatchedPath, Path, State},
    http::{Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use codeagent_plugin_extension_management::PluginPackagePin;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use confirmation::Confirmations;

const RUNTIME: &str = "/api/v1/plugins/{plugin_id}/runtime";
const UPGRADE: &str = "/api/v1/plugins/{plugin_id}/upgrade";
const ROLLBACK: &str = "/api/v1/plugins/{plugin_id}/rollback";
const DISABLE: &str = "/api/v1/plugins/{plugin_id}/disable";

pub(crate) fn is_operator_route(method: &Method, path: &str) -> bool {
    (method == Method::GET && path == RUNTIME)
        || (method == Method::POST && matches!(path, UPGRADE | ROLLBACK | DISABLE))
}

pub(crate) fn routes() -> agent_plugin_http::HostRoutes<crate::RouteState> {
    agent_plugin_http::HostRoutes::new()
        .route(RUNTIME, agent_plugin_http::HostMethod::get(status))
        .route(
            UPGRADE,
            agent_plugin_http::HostMethod::post(write).layer(DefaultBodyLimit::max(2048)),
        )
        .route(
            ROLLBACK,
            agent_plugin_http::HostMethod::post(write).layer(DefaultBodyLimit::max(2048)),
        )
        .route(
            DISABLE,
            agent_plugin_http::HostMethod::post(write).layer(DefaultBodyLimit::max(2048)),
        )
        .layer(Extension(Confirmations::default()))
}

struct Authorized(String);

impl<S: Send + Sync> FromRequestParts<S> for Authorized {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let local_control = !parts.headers.contains_key(header::ORIGIN);
        let actor = match parts.extensions.get::<TrustedPluginOperator>() {
            Some(TrustedPluginOperator::Launcher) if local_control => "launcher".into(),
            Some(TrustedPluginOperator::Managed(device)) if local_control => {
                format!("managed:{device}")
            }
            Some(TrustedPluginOperator::Device(device)) => format!("device:{device}"),
            _ => return Err(Failure::Denied),
        };
        Ok(Self(actor))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Upgrade,
    Rollback,
    Disable,
}

impl Action {
    fn from_path(path: &str) -> Option<Self> {
        match path {
            UPGRADE => Some(Self::Upgrade),
            ROLLBACK => Some(Self::Rollback),
            DISABLE => Some(Self::Disable),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Upgrade => "upgrade",
            Self::Rollback => "rollback",
            Self::Disable => "disable",
        }
    }

    fn runtime(self) -> PluginAdminAction {
        match self {
            Self::Upgrade => PluginAdminAction::Promote,
            Self::Rollback => PluginAdminAction::Rollback,
            Self::Disable => PluginAdminAction::Disable,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    request_id: String,
    idempotency_key: String,
    expected_revision: u64,
    target_version: String,
    package_sha256: String,
    confirmation_token: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Command {
    action: Action,
    actor: String,
    plugin_id: String,
    request_id: String,
    idempotency_key: String,
    expected_revision: u64,
    target_version: String,
    package_sha256: String,
}

impl Command {
    fn runtime(&self, command_digest: String) -> PluginAdminCommand {
        PluginAdminCommand {
            action: self.action.runtime(),
            plugin_id: self.plugin_id.clone(),
            expected_revision: self.expected_revision,
            target_version: self.target_version.clone(),
            package_sha256: self.package_sha256.clone(),
            command_digest,
        }
    }

    fn applies(&self, view: &RuntimeView) -> bool {
        view.plugin_id == self.plugin_id
            && view.revision == self.expected_revision + 1
            && match self.action {
                Action::Disable => {
                    view.active_version.is_none()
                        && view.active_package_sha256.is_none()
                        && view.previous_version.as_ref() == Some(&self.target_version)
                        && view.previous_package_sha256.as_ref() == Some(&self.package_sha256)
                }
                Action::Upgrade | Action::Rollback => {
                    view.active_version.as_ref() == Some(&self.target_version)
                        && view.active_package_sha256.as_ref() == Some(&self.package_sha256)
                }
            }
    }
}

#[derive(Deserialize, Serialize)]
struct RuntimeView {
    plugin_id: String,
    revision: u64,
    active_version: Option<String>,
    active_package_sha256: Option<String>,
    previous_version: Option<String>,
    previous_package_sha256: Option<String>,
}

impl From<PluginAdminStatus> for RuntimeView {
    fn from(status: PluginAdminStatus) -> Self {
        Self {
            plugin_id: status.plugin_id,
            revision: status.revision,
            active_version: status.active_version,
            active_package_sha256: status.active_package_sha256,
            previous_version: status.previous_version,
            previous_package_sha256: status.previous_package_sha256,
        }
    }
}

impl RuntimeView {
    fn fixed(plugin_id: String, pin: &PluginPackagePin) -> Self {
        // 固定实例仅有启动器绑定，没有可写修订或可执行的上一选版。
        Self {
            plugin_id,
            revision: 0,
            active_version: Some(pin.version.clone()),
            active_package_sha256: Some(pin.package_sha256.clone()),
            previous_version: None,
            previous_package_sha256: None,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Applied {
    state: String,
    action: Action,
    target_version: String,
    package_sha256: String,
    #[serde(flatten)]
    runtime: RuntimeView,
}

#[derive(Serialize)]
struct RuntimeObservation {
    #[serde(flatten)]
    selection: RuntimeView,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_health: Option<WorkerHealthView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wasi_health: Option<WasiHealthView>,
}

async fn status(
    Authorized(_): Authorized,
    Path(plugin_id): Path<String>,
    runtimes: Option<Extension<PluginAdminRegistry>>,
    fixed_worker: Option<Extension<FixedWorkerHealth>>,
    wasi: Option<Extension<WasiOnline>>,
) -> Result<Response, Failure> {
    if !valid_component(&plugin_id) {
        return Err(Failure::Invalid);
    }
    let (selection, worker_health, wasi_health) = if let Some(runtime) = runtimes
        .as_ref()
        .and_then(|registry| registry.get(&plugin_id))
    {
        let (status, worker, wasi) = match runtime.observe_wasi_runtime(&plugin_id).await? {
            Some((status, health)) => (status, None, Some(health)),
            None => {
                let (status, health) = runtime.observe_runtime(&plugin_id).await?;
                (status, health, None)
            }
        };
        if status.plugin_id != plugin_id {
            return Err(Failure::Unavailable);
        }
        (RuntimeView::from(status), worker, wasi)
    } else if let Some((pin, health)) = fixed_worker
        .as_ref()
        .and_then(|worker| worker.observe(&plugin_id))
    {
        (RuntimeView::fixed(plugin_id, pin), Some(health), None)
    } else if let Some((pin, health)) = wasi
        .as_ref()
        .and_then(|wasi| wasi.observe_fixed(&plugin_id))
    {
        (RuntimeView::fixed(plugin_id, &pin), None, Some(health))
    } else if runtimes.is_some() || fixed_worker.is_some() || wasi.is_some() {
        return Err(Failure::NotFound);
    } else {
        return Err(Failure::Unavailable);
    };
    Ok(json_response(
        StatusCode::OK,
        RuntimeObservation {
            selection,
            worker_health,
            wasi_health,
        },
    ))
}

type RuntimeOptions = (
    Option<Extension<LocalAccess>>,
    Option<Extension<ShutdownSignal>>,
    Option<Extension<PluginAdminRegistry>>,
    Option<Extension<MaintenanceWrite>>,
    Option<Extension<MaintenanceControl>>,
);

async fn write(
    Authorized(actor): Authorized,
    State(state): State<ServerState>,
    (access, shutdown, runtimes, maintenance_write, maintenance_control): RuntimeOptions,
    Extension(confirmations): Extension<Confirmations>,
    matched: MatchedPath,
    Path(plugin_id): Path<String>,
    WriteJson(input): WriteJson<Input>,
) -> Response {
    let Some(action) = Action::from_path(matched.as_str()) else {
        return Failure::NotFound.into_response();
    };
    if !valid_component(&plugin_id)
        || !valid_component(&input.target_version)
        || !valid_key(&input.request_id)
        || !valid_key(&input.idempotency_key)
        || !valid_digest(&input.package_sha256)
        || input.expected_revision == u64::MAX
    {
        return Failure::Invalid.into_response();
    }
    let command = Command {
        action,
        actor,
        plugin_id,
        request_id: input.request_id,
        idempotency_key: input.idempotency_key,
        expected_revision: input.expected_revision,
        target_version: input.target_version,
        package_sha256: input.package_sha256,
    };
    let request_id = command.request_id.clone();
    let maintenance_scope = maintenance_write.map(|Extension(marker)| marker);
    let result = async {
        let access = access.as_ref().map(|Extension(access)| access);
        let maintenance = if let Some(marker) = maintenance_scope {
            if command.actor != "launcher" {
                return Err(Failure::Denied);
            }
            let Extension(control) = maintenance_control.ok_or(Failure::Unavailable)?;
            // 正文读完后再核对同一维护代次。旧正文及尚未排空的维护不得取得许可。
            let guard = control.guard_write(marker).await.ok_or(Failure::Busy)?;
            let permit = access
                .and_then(LocalAccess::admit_emergency_write)
                .ok_or(Failure::Busy)?;
            Some((guard, permit))
        } else {
            None
        };
        let store = state.storage.ok_or(Failure::Unavailable)?;
        let runtime = runtimes
            .as_ref()
            .and_then(|Extension(runtimes)| runtimes.get(&command.plugin_id));
        let Some(token) = input.confirmation_token.map(Zeroizing::new) else {
            let _maintenance = maintenance;
            let runtime = runtime.ok_or(if runtimes.is_some() {
                Failure::NotFound
            } else {
                Failure::Unavailable
            })?;
            return persistence::preview(
                runtime.as_ref(),
                &confirmations,
                store,
                command,
                maintenance_scope,
            )
            .await;
        };
        if !valid_digest(&token) {
            return Err(Failure::Conflict);
        }
        let digest = confirmation::token_digest(&command.actor, &token);
        let claim = confirmations.claim(&command, digest, maintenance_scope);
        let lease = access.ok_or(Failure::Unavailable)?.instance_lease();
        // 保持已接纳的确认与其审计同属于这个实例，断开 HTTP 也不能取消提交。
        tokio::spawn(async move {
            let _lease = lease;
            // 即使客户端断开，退出维护及停机也须等已接纳的切流与审计回执完成。
            let _maintenance = maintenance;
            persistence::confirm(
                store,
                runtime,
                command,
                digest,
                claim,
                shutdown.map(|extension| extension.0),
            )
            .await
        })
        .await
        .map_err(|_| Failure::Unavailable)?
    }
    .await;
    result.unwrap_or_else(|failure| failure.response(Some(&request_id)))
}

fn valid_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+'))
}

fn valid_key(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Clone, Copy, Debug)]
enum Failure {
    Invalid,
    NotFound,
    Conflict,
    InDoubt,
    Denied,
    Busy,
    Unavailable,
    RejectedUnavailable,
}

impl From<PluginAdminError> for Failure {
    fn from(error: PluginAdminError) -> Self {
        match error {
            PluginAdminError::NotFound => Self::NotFound,
            PluginAdminError::Conflict => Self::Conflict,
            PluginAdminError::Denied => Self::Denied,
            PluginAdminError::Unavailable => Self::Unavailable,
            PluginAdminError::InDoubt => Self::InDoubt,
        }
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        self.response(None)
    }
}

impl Failure {
    fn response(self, request_id: Option<&str>) -> Response {
        let (status, code, detail, retryable) = match self {
            Self::Invalid => (
                StatusCode::BAD_REQUEST,
                "validation",
                "invalid plugin management command",
                false,
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "plugin or target version not found",
                false,
            ),
            Self::Conflict => (
                StatusCode::CONFLICT,
                "conflict",
                "plugin revision, command or confirmation conflicts",
                false,
            ),
            Self::InDoubt => (
                StatusCode::CONFLICT,
                "conflict",
                "plugin command outcome requires reconciliation",
                false,
            ),
            Self::Denied => (
                StatusCode::FORBIDDEN,
                "permission_denied",
                "local plugin management permission required",
                false,
            ),
            Self::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "plugin management is busy",
                true,
            ),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "plugin management is unavailable",
                true,
            ),
            Self::RejectedUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "plugin command was rejected before publication",
                false,
            ),
        };
        let mut error = ErrorResponse::new(code, detail, retryable).with_status(status);
        if let Some(request_id) = request_id {
            error = error.with_request_id(request_id);
        }
        json_response(status, error)
    }
}

fn json_response(status: StatusCode, body: impl Serialize) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}
