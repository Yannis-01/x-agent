//! 入站接口：会话的创建（[`session`]）与更新（[`session_update`]）、工作目录切换（[`cd`]），以及
//! `prompt_async`、`abort`、`status`、`history` 与 `children`；公共部分是代次依赖与错误响应。

pub mod abort;
pub mod cd;
pub mod compact;
pub mod history;
pub mod prompt_async;
pub(crate) mod queue;
pub mod session;
pub mod session_children;
pub mod session_update;
pub mod shared;
pub mod status;

use agent_plugin_http::{ApiError, ApiErrorCode};
use agent_runtime_contracts::execution_and_scheduling::AgentError;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_runtime_control_contracts::RuntimeSessionControlService;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session_meta_cwd::CwdError;
use cordis_plugin_sdk::{Context, GenerationCancellation, ServiceRef};
use core_wire::ErrorResponse;
use model_selection_contracts::services::ModelSelector;
use serde::de::DeserializeOwned;
use session_state_contracts::SessionStateService;
use std::path::Path;
use std::sync::Arc;
use subagent_management_contracts::SubagentCatalogService;

/// 一次输入请求体的字节上限，与转发层原有路由的限额一致。
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;

/// `POST /api/v2/session/{session_id}/prompt_async` 的 HTTP 路径。
pub const PROMPT_ASYNC_PATH: &str = "/api/v2/session/{session_id}/prompt_async";
/// `POST /api/v2/session/{session_id}/abort` 的 HTTP 路径。
pub const ABORT_PATH: &str = "/api/v2/session/{session_id}/abort";
/// `session.status` 契约在 v1 与 v2 的 HTTP 路径；两个版本共用同一处理器。
pub const SESSION_STATUS_PATHS: [&str; 2] = ["/api/v1/session/status", "/api/v2/session/status"];
/// 一次插件代次持有的依赖：受理输入的 Runtime、`agent` 的类型定义、会话、宿主根上下文与
/// 代次的存活信号。
///
/// 路由处理器不能携带状态，所以在注册路由时把本代次的一份引用绑定进去。代次退役后
/// Cordis 撤销路由；在撤销完成前到达的请求由 `active` 拦下，不再访问已释放的服务。
///
/// 需要**按请求**解析的可选能力（会话元数据、子代理元数据）不在这里快照：它们由别的插件
/// 发布，挂载顺序可能晚于本插件（`session.children` 依赖的元数据服务就晚于本插件挂载）。
/// 每次请求从 [`Generation::root`] 解析，拿到的是当下仍然存活的那一份。
pub struct Generation {
    /// V2 代次在激活时绑定控制入口，旧内核仅支持原有运行接口。
    pub(crate) controls: Option<ServiceRef<RuntimeSessionControlService>>,
    /// State 服务，会话状态的唯一事实来源。
    pub(crate) state: ServiceRef<SessionStateService>,
    /// 原有运行服务，负责提交输入和按编号中断。
    runtime: Arc<AgentRuntimeService>,
    /// 按 `agent` 取定义的定义目录；宿主没有发布时为 `None`，带 `agent` 的输入按不可用拒绝。
    catalog: Option<Arc<SubagentCatalogService>>,
    /// 解析定义里角色别名用的选模服务；缺席时别名按不可用拒绝。
    selector: Option<Arc<ModelSelector>>,
    /// 会话服务：`session.children` 用它枚举下级会话并读取会话详情。
    sessions: Arc<SessionService>,
    /// 宿主根上下文：按请求解析后挂载的元数据服务。
    root: Context,
    /// 插件停止时拒绝尚未执行的请求。
    cancellation: GenerationCancellation,
}

impl Generation {
    /// 取本代次 Runtime 的组合状态和队列控制入口。
    fn controls(&self) -> ApiResult<&ServiceRef<RuntimeSessionControlService>> {
        self.controls
            .as_ref()
            .ok_or_else(|| Box::new(runtime_unavailable()))
    }

    /// 用本次代次已解析的依赖构造句柄。
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        catalog: Option<Arc<SubagentCatalogService>>,
        selector: Option<Arc<ModelSelector>>,
        sessions: Arc<SessionService>,
        root: Context,
        cancellation: GenerationCancellation,
    ) -> Self {
        Self {
            controls: root.get().ok(),
            state: root
                .get()
                .expect("session state service must be available for session controller"),
            runtime,
            catalog,
            selector,
            sessions,
            root,
            cancellation,
        }
    }

    /// 代次仍然有效时返回自身；已退役时返回 `None`。
    pub fn active(self: Arc<Self>) -> Option<Arc<Self>> {
        (!self.cancellation.is_cancelled()).then_some(self)
    }
}

/// 接口编排的返回类型。错误装箱传递，避免每个 `Result` 都携带完整的问题详情。
pub type ApiResult<T> = Result<T, Box<ErrorResponse>>;

/// 会话标识的格式校验：不能为空，首尾不能带空白。
fn valid_session_id(session_id: &str) -> bool {
    !session_id.is_empty() && session_id.trim() == session_id
}

/// 请求未携带宿主鉴别出的调用者身份。
fn unauthenticated() -> ErrorResponse {
    ErrorResponse::new("permission_denied", "Bearer token required", false).with_status(401u16)
}

/// 所属代次已经退役，或 Runtime 无法受理输入。
fn runtime_unavailable() -> ErrorResponse {
    ErrorResponse::new("unavailable", "agent runtime is unavailable", false)
}

fn problem(code: &str, detail: &str, retryable: bool) -> ErrorResponse {
    ErrorResponse::new(code, detail, retryable)
}

/// 按错误响应自带的状态码生成 HTTP 响应。
pub fn error_response(error: Box<ErrorResponse>) -> Response {
    // `ErrorResponse` 只会产生合法的 HTTP 状态码；越界值说明契约类型被误用。
    let status =
        StatusCode::from_u16(error.status).expect("ErrorResponse carries a valid HTTP status");
    (status, Json(error)).into_response()
}

/// 读取并解码 JSON 请求体；超过 `limit` 或无法解码时返回固定文案的 `ErrorResponse`。
///
/// 解码库的错误文本会回显客户端提交的字段名与内容，所以这里不转述失败原因。
pub async fn read_json<T: DeserializeOwned>(
    body: axum::body::Body,
    limit: usize,
) -> Result<T, Box<ErrorResponse>> {
    let invalid = |status: StatusCode| {
        Box::new(
            ErrorResponse::new("validation", "invalid JSON request body", false)
                .with_status(status.as_u16()),
        )
    };
    let bytes = axum::body::to_bytes(body, limit)
        .await
        .map_err(|_| invalid(StatusCode::PAYLOAD_TOO_LARGE))?;
    serde_json::from_slice(&bytes).map_err(|_| invalid(StatusCode::BAD_REQUEST))
}

/// 受理错误按稳定错误码映射，供客户端按状态码与错误码分流。
fn agent_error(error: AgentError) -> Box<ErrorResponse> {
    let (code, detail, retryable) = match error {
        AgentError::InvalidInput => ("validation", "invalid prompt submission", false),
        AgentError::SessionNotFound | AgentError::NotFound => {
            ("not_found", "session not found", false)
        }
        AgentError::Closing
        | AgentError::ClosingDuringCreation
        | AgentError::Disposed
        | AgentError::AgentOptionsConflict
        | AgentError::StaleInstance
        | AgentError::CancelledBeforeStart => (
            "conflict",
            "agent instance is not accepting this input",
            false,
        ),
        AgentError::QueueFull => ("queue_full", "session queue is full", true),
        AgentError::InstanceLimit => ("resource_exhausted", "agent instance limit reached", true),
        AgentError::CreationTimeout | AgentError::CreationInterrupted => {
            ("timeout", "session preparation timed out", true)
        }
        AgentError::RuntimeClosed
        | AgentError::WorkerFaulted
        | AgentError::InstanceFaulted
        | AgentError::CleanupTimeout
        | AgentError::SessionUnavailable
        | AgentError::SessionLoadFailed
        | AgentError::SessionCreateFailed
        | AgentError::LoopCreateFailed
        | AgentError::StaleReport
        | AgentError::ReportExpired
        | AgentError::UnknownId
        | AgentError::ConfigError => return Box::new(runtime_unavailable()),
    };
    Box::new(problem(code, detail, retryable))
}

/// 目录切换（`cd`）的业务错误映射。
///
/// 不可访问的目录 400，未受信任且调用方没有声明 `trust=true` 的目录 403，会话不存在 404，转录
/// 迁移失败 500。失败细节可能带本机路径，不回显给调用方。
pub(super) fn cwd_error(error: CwdError) -> ApiError {
    match error {
        CwdError::InvalidDirectory(_) => {
            ApiError::invalid_request("session.invalid_request", "directory is not accessible")
        }
        CwdError::NotTrusted(_) => ApiError::new(
            StatusCode::FORBIDDEN,
            ApiErrorCode::Forbidden,
            "directory is not trusted",
        )
        .unwrap_or_else(|_| ApiError::internal("directory is not trusted"))
        .with_error_code("session.not_trusted"),
        CwdError::NotFound => ApiError::not_found("session.not_found", "session not found"),
        CwdError::Migration(_) => ApiError::internal("directory migration failed")
            .with_error_code("session.migration_failed"),
    }
}

/// 契约里的目录字段是字符串；无法用 UTF-8 表示的路径按有损转换输出。
pub(super) fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
