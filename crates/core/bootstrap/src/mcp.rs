//! MCP 的 HTTP 边界，与 `core-openapi` 中的 OpenAPI 契约对齐：
//!
//! GET    /api/v{1,2}/mcp                        状态（`mcp.status`）
//! POST   /api/v{1,2}/mcp                        添加（`mcp.add`）
//! DELETE /api/v{1,2}/mcp/{name}                 移除（`mcp.remove`）
//! POST   /api/v{1,2}/mcp/{name}/connect         连接（`mcp.connect`；v1 返回布尔值）
//! POST   /api/v{1,2}/mcp/{name}/disconnect      断开（`mcp.disconnect`；v1 返回布尔值）
//! POST   /api/v2/mcp/kill                       断开全部（`mcp.kill`）
//! POST   /api/v2/mcp/{name}/elicitation/reply   答复问询（`mcp.elicitation.reply`）
//!
//! MCP 服务器配置取自服务的工作目录。请求里的 `directory` 只在指向这个目录时
//! 接受；`workspace` 无法解析成目录，带了就拒绝。按客户端给出的其他目录读写
//! 配置不在本次交付内。

use crate::models::{ErrorResponse, RequestIdentity, ServerState};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use extension_management_contracts::requests::mcp::{
    McpAddBody, McpAddQuery, McpAddRequestConfigScope, McpConfig, McpConfigHttp, McpConfigSse,
    McpConfigStdio, McpConnectPath, McpConnectQuery, McpDisconnectPath, McpDisconnectQuery,
    McpRemovePath, McpRemoveQuery, McpRemoveQueryScope, McpStatusQuery,
};
use extension_management_contracts::responses::mcp::{
    DeleteResponse, McpAddResponse, McpConnectResponse, McpConnectResponseStatus,
    McpDisconnectResponse, McpDisconnectResponseStatus, McpKillResponse, McpStatusDetail,
    McpStatusDetailAuth, McpStatusDetailStatus, McpStatusDetailToolsItem, McpStatusDetailTransport,
};
use mcp_contracts::{
    ElicitationAction, McpError, McpErrorKind, McpScope, McpServerState, McpToolOverride,
    McpTransportConfig,
};
use std::collections::BTreeMap;

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "the MCP service is not mounted",
            false,
        )),
    )
        .into_response()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(ErrorResponse::new(
            "permission_denied",
            "Bearer token required",
            false,
        )),
    )
        .into_response()
}

/// 查看状态接受 read 作用域的 token。
fn require_read(state: &ServerState, headers: &HeaderMap) -> Option<RequestIdentity> {
    state.identify(headers, crate::device_credentials::TokenScope::Read)
}

/// 其余操作会连接进程、改写配置或答复问询，要求 write 作用域的 token。
fn require_write(state: &ServerState, headers: &HeaderMap) -> Option<RequestIdentity> {
    state.identify(headers, crate::device_credentials::TokenScope::Write)
}

fn mcp_error(error: McpError) -> Response {
    let (status, code, retryable) = match error.kind() {
        McpErrorKind::Invalid => (StatusCode::BAD_REQUEST, "validation", false),
        McpErrorKind::NotFound => (StatusCode::NOT_FOUND, "not_found", false),
        McpErrorKind::Conflict => (StatusCode::CONFLICT, "conflict", false),
        McpErrorKind::Unsupported => (StatusCode::BAD_REQUEST, "unsupported", false),
        McpErrorKind::PermissionDenied => (StatusCode::FORBIDDEN, "permission_denied", false),
        McpErrorKind::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable", true),
        McpErrorKind::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal", true),
        McpErrorKind::Timeout => (StatusCode::GATEWAY_TIMEOUT, "timeout", true),
        McpErrorKind::Cancelled => (
            StatusCode::from_u16(499).unwrap_or(StatusCode::BAD_REQUEST),
            "cancelled",
            false,
        ),
    };
    (
        status,
        Json(ErrorResponse::new(code, error.to_string(), retryable).with_status(status.as_u16())),
    )
        .into_response()
}

fn validation(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(ErrorResponse::new("validation", message, false)),
    )
        .into_response()
}

/// 处理过程可能直接以 HTTP 响应结束。响应占用的空间较大，装箱后传递。
type HttpResult<T> = Result<T, Box<Response>>;

/// 按契约解析请求体。缺失、不是 JSON 或者形状不符时统一返回带错误码的 400。
fn parse_body<T: serde::de::DeserializeOwned>(body: &Bytes) -> HttpResult<T> {
    serde_json::from_slice(body).map_err(|error| {
        Box::new(validation(format!(
            "the request body does not match the contract: {error}"
        )))
    })
}

/// 项目级配置取自服务的工作目录；`directory` 只在指向它时接受。
fn check_directory(directory: Option<&str>, workspace: Option<&str>) -> HttpResult<()> {
    if workspace.is_some() {
        return Err(Box::new(validation(
            "workspace cannot be resolved to a directory; pass the working directory of the \
             service in \"directory\", or omit both",
        )));
    }
    let Some(directory) = directory else {
        return Ok(());
    };
    let service_directory = std::env::current_dir().and_then(std::fs::canonicalize);
    let requested = std::fs::canonicalize(std::path::Path::new(directory));
    match (requested, service_directory) {
        (Ok(requested), Ok(service)) if requested == service => Ok(()),
        _ => Err(Box::new(validation(
            "\"directory\" must be the working directory of the service",
        ))),
    }
}

fn state_of(state: McpServerState) -> McpStatusDetailStatus {
    match state {
        McpServerState::Connected => McpStatusDetailStatus::Connected,
        McpServerState::Disabled => McpStatusDetailStatus::Disabled,
        McpServerState::Failed => McpStatusDetailStatus::Failed,
        McpServerState::NeedsAuth => McpStatusDetailStatus::NeedsAuth,
        McpServerState::Pending => McpStatusDetailStatus::Pending,
    }
}

fn detail(status: &mcp_contracts::McpServerStatus) -> McpStatusDetail {
    McpStatusDetail {
        status: state_of(status.state),
        error: status.error.clone(),
        name: Some(status.name.clone()),
        transport: status.transport.map(|transport| match transport {
            mcp_contracts::McpTransport::Stdio => McpStatusDetailTransport::Stdio,
            mcp_contracts::McpTransport::Http => McpStatusDetailTransport::Http,
            mcp_contracts::McpTransport::Sse => McpStatusDetailTransport::Sse,
        }),
        scope: Some(status.scope.as_str().to_owned()),
        tool_count: Some(status.tools.len() as f64),
        tools: Some(
            status
                .tools
                .iter()
                .map(|tool| McpStatusDetailToolsItem {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    server: tool.server.clone(),
                    input_schema: tool.input_schema.clone(),
                })
                .collect(),
        ),
        auth: status
            .authenticated
            .map(|authenticated| McpStatusDetailAuth {
                authenticated: Some(authenticated),
            }),
        // 配置原文、来源和文件路径由后续版本补充；这里只报告位置。
        config: None,
        source: None,
        config_path: status.config_path.clone(),
    }
}

/// `GET /api/v{1,2}/mcp`。
pub(crate) async fn status(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(query): Query<McpStatusQuery>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    if let Err(rejected) = check_directory(query.directory.as_deref(), query.workspace.as_deref()) {
        return *rejected;
    }
    let Some(service) = state.managed_mcp() else {
        return unavailable();
    };
    match service.servers().await {
        Ok(servers) => Json(
            servers
                .iter()
                .map(|status| (status.name.clone(), detail(status)))
                .collect::<BTreeMap<String, McpStatusDetail>>(),
        )
        .into_response(),
        Err(error) => mcp_error(error),
    }
}

fn scope_of_config(scope: Option<McpAddRequestConfigScope>) -> McpScope {
    match scope {
        Some(McpAddRequestConfigScope::Project) | None => McpScope::Project,
        Some(McpAddRequestConfigScope::Local) => McpScope::Local,
        Some(McpAddRequestConfigScope::User) => McpScope::User,
    }
}

/// 把契约里的传输参数转成插件使用的形式。契约没有定义的传输方式不会出现在
/// 这里，因为请求体已经按契约解析过。
fn transport_of(config: &McpConfig) -> (McpTransportConfig, Vec<McpToolOverride>) {
    match config {
        McpConfig::Stdio(McpConfigStdio {
            command,
            args,
            env,
            tools,
            ..
        }) => (
            McpTransportConfig::Stdio {
                command: command.clone(),
                args: args.clone().unwrap_or_default(),
                env: env.clone().unwrap_or_default(),
            },
            overrides(tools.as_deref()),
        ),
        McpConfig::Http(McpConfigHttp {
            url,
            headers,
            tools,
            ..
        }) => (
            McpTransportConfig::Http {
                url: url.clone(),
                headers: headers.clone().unwrap_or_default(),
            },
            overrides(tools.as_deref()),
        ),
        McpConfig::Sse(McpConfigSse {
            url,
            headers,
            tools,
            ..
        }) => (
            McpTransportConfig::Sse {
                url: url.clone(),
                headers: headers.clone().unwrap_or_default(),
            },
            overrides(tools.as_deref()),
        ),
    }
}

/// 契约里三种传输的条目各有一组同形的工具覆盖项。
trait WireToolOverride {
    fn wire_name(&self) -> &str;
    fn wire_description(&self) -> Option<&str>;
    fn wire_enabled(&self) -> bool;
}

macro_rules! wire_tool_override {
    ($($item:ty),* $(,)?) => {$(
        impl WireToolOverride for $item {
            fn wire_name(&self) -> &str {
                &self.name
            }
            fn wire_description(&self) -> Option<&str> {
                self.description.as_deref()
            }
            fn wire_enabled(&self) -> bool {
                self.enabled
            }
        }
    )*};
}

wire_tool_override!(
    extension_management_contracts::requests::mcp::McpConfigStdioToolsItem,
    extension_management_contracts::requests::mcp::McpConfigHttpToolsItem,
    extension_management_contracts::requests::mcp::McpConfigSseToolsItem,
);

fn overrides<T: WireToolOverride>(tools: Option<&[T]>) -> Vec<McpToolOverride> {
    tools
        .unwrap_or_default()
        .iter()
        .map(|tool| McpToolOverride {
            name: tool.wire_name().to_owned(),
            enabled: tool.wire_enabled(),
            description: tool.wire_description().map(str::to_owned),
        })
        .collect()
}

/// 契约里的配置对象，用于响应。环境变量和请求头的值可能带有凭据，只保留名字。
fn masked_config(transport: &McpTransportConfig) -> BTreeMap<String, serde_json::Value> {
    let mut value = serde_json::to_value(transport).unwrap_or(serde_json::Value::Null);
    for key in ["env", "headers"] {
        if let Some(entries) = value
            .get_mut(key)
            .and_then(serde_json::Value::as_object_mut)
        {
            for entry in entries.values_mut() {
                *entry = serde_json::Value::String("***".to_owned());
            }
        }
    }
    value
        .as_object()
        .map(|fields| {
            fields
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// `POST /api/v{1,2}/mcp`。`source="market"` 需要市场，目前没有提供。
pub(crate) async fn add(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(query): Query<McpAddQuery>,
    body: Bytes,
) -> Response {
    if require_write(&state, &headers).is_none() {
        return unauthorized();
    }
    if let Err(rejected) = check_directory(query.directory.as_deref(), query.workspace.as_deref()) {
        return *rejected;
    }
    let request = match parse_body::<McpAddBody>(&body) {
        Ok(request) => request,
        Err(rejected) => return *rejected,
    };
    let Some(service) = state.managed_mcp() else {
        return unavailable();
    };
    let request = match request {
        McpAddBody::Market(_) => {
            return mcp_error(McpError::Unsupported(
                "installing from the market is not available; pass the full configuration with source \"config\""
                    .to_owned(),
            ));
        }
        McpAddBody::Config(request) => request,
    };
    let (transport, tool_overrides) = transport_of(&request.config);
    let name = request.name.clone();
    let outcome = service
        .add(mcp_contracts::McpAddRequest {
            name,
            source: mcp_contracts::McpAddSource::Config {
                transport: transport.clone(),
                tool_overrides,
            },
            scope: Some(scope_of_config(request.scope)),
            overwrite: request.is_over_write.unwrap_or(true),
            persist: request.persist.unwrap_or(true),
            session_id: request.session_id,
        })
        .await;
    match outcome {
        Ok(outcome) => Json(McpAddResponse {
            success: true,
            mcp_id: outcome.status.name.clone(),
            version: None,
            name: outcome.status.name.clone(),
            config: masked_config(&transport),
            is_exist: outcome.existed,
            write_location: outcome.status.config_path.clone(),
        })
        .into_response(),
        Err(error) => mcp_error(error),
    }
}

/// `DELETE /api/v{1,2}/mcp/{name}`。
pub(crate) async fn remove(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(path): Path<McpRemovePath>,
    Query(query): Query<McpRemoveQuery>,
) -> Response {
    if require_write(&state, &headers).is_none() {
        return unauthorized();
    }
    if let Err(rejected) = check_directory(query.directory.as_deref(), query.workspace.as_deref()) {
        return *rejected;
    }
    let Some(service) = state.managed_mcp() else {
        return unavailable();
    };
    let scope = query.scope.map(|scope| match scope {
        McpRemoveQueryScope::Local => McpScope::Local,
        McpRemoveQueryScope::Project => McpScope::Project,
        McpRemoveQueryScope::User => McpScope::User,
    });
    match service.remove(&path.name, scope).await {
        Ok(_) => Json(DeleteResponse {
            deleted: core_wire::LiteralBool::<true>,
        })
        .into_response(),
        Err(error) => mcp_error(error),
    }
}

fn check_connect_directory(query: &McpConnectQuery) -> HttpResult<()> {
    check_directory(query.directory.as_deref(), query.workspace.as_deref())
}

fn check_disconnect_directory(query: &McpDisconnectQuery) -> HttpResult<()> {
    check_directory(query.directory.as_deref(), query.workspace.as_deref())
}

macro_rules! connection_handlers {
    ($connect_v1:ident, $connect_v2:ident, $disconnect_v1:ident, $disconnect_v2:ident) => {
        /// `POST /api/v1/mcp/{name}/connect`：契约在 v1 下把结果降级成布尔值。
        pub(crate) async fn $connect_v1(
            State(state): State<ServerState>,
            headers: HeaderMap,
            Path(path): Path<McpConnectPath>,
            Query(query): Query<McpConnectQuery>,
        ) -> Response {
            match connect(&state, &headers, &path, &query).await {
                Outcome::Response(response) => response,
                Outcome::Status(status) => {
                    Json(status.state == McpServerState::Connected).into_response()
                }
            }
        }

        /// `POST /api/v2/mcp/{name}/connect`：返回完整状态。
        pub(crate) async fn $connect_v2(
            State(state): State<ServerState>,
            headers: HeaderMap,
            Path(path): Path<McpConnectPath>,
            Query(query): Query<McpConnectQuery>,
        ) -> Response {
            match connect(&state, &headers, &path, &query).await {
                Outcome::Response(response) => response,
                Outcome::Status(status) => Json(McpConnectResponse {
                    name: status.name.clone(),
                    status: response_state(status.state),
                    error: status.error.clone(),
                    tool_count: Some(status.tools.len() as f64),
                    success: Some(status.state == McpServerState::Connected),
                })
                .into_response(),
            }
        }

        /// `POST /api/v1/mcp/{name}/disconnect`：契约在 v1 下把结果降级成布尔值。
        pub(crate) async fn $disconnect_v1(
            State(state): State<ServerState>,
            headers: HeaderMap,
            Path(path): Path<McpDisconnectPath>,
            Query(query): Query<McpDisconnectQuery>,
        ) -> Response {
            match disconnect(&state, &headers, &path, &query).await {
                Outcome::Response(response) => response,
                Outcome::Status(status) => {
                    Json(status.state != McpServerState::Failed).into_response()
                }
            }
        }

        /// `POST /api/v2/mcp/{name}/disconnect`：返回完整状态。
        pub(crate) async fn $disconnect_v2(
            State(state): State<ServerState>,
            headers: HeaderMap,
            Path(path): Path<McpDisconnectPath>,
            Query(query): Query<McpDisconnectQuery>,
        ) -> Response {
            match disconnect(&state, &headers, &path, &query).await {
                Outcome::Response(response) => response,
                Outcome::Status(status) => Json(McpDisconnectResponse {
                    name: status.name.clone(),
                    status: disconnect_state(status.state),
                    error: status.error.clone(),
                    success: Some(status.state != McpServerState::Failed),
                })
                .into_response(),
            }
        }
    };
}

enum Outcome {
    Response(Response),
    Status(mcp_contracts::McpServerStatus),
}

async fn connect(
    state: &ServerState,
    headers: &HeaderMap,
    path: &McpConnectPath,
    query: &McpConnectQuery,
) -> Outcome {
    if require_write(state, headers).is_none() {
        return Outcome::Response(unauthorized());
    }
    if let Err(rejected) = check_connect_directory(query) {
        return Outcome::Response(*rejected);
    }
    let Some(service) = state.managed_mcp() else {
        return Outcome::Response(unavailable());
    };
    match service.connect(&path.name).await {
        Ok(status) => Outcome::Status(status),
        Err(error) => Outcome::Response(mcp_error(error)),
    }
}

async fn disconnect(
    state: &ServerState,
    headers: &HeaderMap,
    path: &McpDisconnectPath,
    query: &McpDisconnectQuery,
) -> Outcome {
    if require_write(state, headers).is_none() {
        return Outcome::Response(unauthorized());
    }
    if let Err(rejected) = check_disconnect_directory(query) {
        return Outcome::Response(*rejected);
    }
    let Some(service) = state.managed_mcp() else {
        return Outcome::Response(unavailable());
    };
    match service.disconnect(&path.name).await {
        Ok(status) => Outcome::Status(status),
        Err(error) => Outcome::Response(mcp_error(error)),
    }
}

fn response_state(state: McpServerState) -> McpConnectResponseStatus {
    match state {
        McpServerState::Connected => McpConnectResponseStatus::Connected,
        McpServerState::Disabled => McpConnectResponseStatus::Disabled,
        McpServerState::Failed => McpConnectResponseStatus::Failed,
        McpServerState::NeedsAuth => McpConnectResponseStatus::NeedsAuth,
        McpServerState::Pending => McpConnectResponseStatus::Pending,
    }
}

fn disconnect_state(state: McpServerState) -> McpDisconnectResponseStatus {
    match state {
        McpServerState::Connected => McpDisconnectResponseStatus::Connected,
        McpServerState::Disabled => McpDisconnectResponseStatus::Disabled,
        McpServerState::Failed => McpDisconnectResponseStatus::Failed,
        McpServerState::NeedsAuth => McpDisconnectResponseStatus::NeedsAuth,
        McpServerState::Pending => McpDisconnectResponseStatus::Pending,
    }
}

connection_handlers!(connect_v1, connect_v2, disconnect_v1, disconnect_v2);

/// `POST /api/v2/mcp/kill`：断开全部已连接的服务器，不改动停用列表。
pub(crate) async fn kill(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if require_write(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_mcp() else {
        return unavailable();
    };
    match service.disconnect_all().await {
        Ok(killed) => Json(McpKillResponse {
            success: true,
            killed: killed as f64,
        })
        .into_response(),
        Err(error) => mcp_error(error),
    }
}

/// `POST /api/v2/mcp/{name}/elicitation/reply`。没有匹配的问询时成功标志为假，
/// 这不是请求错误。
pub(crate) async fn elicitation_reply(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(path): Path<core_wire::requests::mcp::McpElicitationReplyPath>,
    body: Bytes,
) -> Response {
    if require_write(&state, &headers).is_none() {
        return unauthorized();
    }
    let request = match parse_body::<core_wire::requests::mcp::McpElicitationReplyBody>(&body) {
        Ok(request) => request,
        Err(rejected) => return *rejected,
    };
    let Some(service) = state.managed_mcp() else {
        return unavailable();
    };
    let action = match request.action {
        core_wire::requests::mcp::McpElicitationReplyRequestAction::Accept => {
            ElicitationAction::Accept
        }
        core_wire::requests::mcp::McpElicitationReplyRequestAction::Decline => {
            ElicitationAction::Decline
        }
        core_wire::requests::mcp::McpElicitationReplyRequestAction::Cancel => {
            ElicitationAction::Cancel
        }
    };
    let content = request
        .content
        .map(|content| serde_json::to_value(content).unwrap_or(serde_json::Value::Null));
    let found = service
        .reply_elicitation(
            &path.name,
            request.elicitation_id.as_deref(),
            action,
            content,
        )
        .await;
    let (success, message) = match found {
        Ok(()) => (true, None),
        Err(McpError::NotFound(reason)) => (false, Some(reason)),
        Err(error) => return mcp_error(error),
    };
    Json(core_wire::responses::mcp::McpElicitationReplyResponse { success, message })
        .into_response()
}
