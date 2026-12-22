//! MCP 管理的 HTTP 边界，与 `core-openapi` 中的 OpenAPI 契约对齐：
//!
//! GET    /api/v{1,2}/mcp                        状态（`mcp.status`）
//! POST   /api/v{1,2}/mcp                        添加（`mcp.add`）
//! DELETE /api/v{1,2}/mcp/{name}                 移除（`mcp.remove`）
//! POST   /api/v{1,2}/mcp/{name}/connect         连接（`mcp.connect`；v1 返回布尔值）
//! POST   /api/v{1,2}/mcp/{name}/disconnect      断开（`mcp.disconnect`；v1 返回布尔值）
//! POST   /api/v2/mcp/kill                       断开全部（`mcp.kill`）
//! POST   /api/v2/mcp/{name}/elicitation/reply   答复问询（`mcp.elicitation.reply`）
//!
//! 调用者的身份由宿主的访问中间件鉴别并放进请求扩展：GET 要求 read 作用域，
//! POST 和 DELETE 要求 write 作用域。作用域不足的令牌在中间件里就被拒绝，不会
//! 到达这里；处理器只读取 `RequestPrincipal`，不重复校验令牌。
//! MCP 服务与本模块的路由随同一个插件代次登记：插件未挂载时这些路由也不存在，
//! 登记表停止后服务句柄返回的 `Unavailable` 仍映射为 503。
//!
//! MCP 服务器配置取自服务的工作目录。请求里的 `directory` 只在指向这个目录时
//! 接受；`workspace` 无法解析成目录，带了就拒绝。按客户端给出的其他目录读写
//! 配置不在本次交付内。

use agent_plugin_http::{
    ApiError, ApiErrorCode, DeclaredRoute, HttpRegistrar, Json, Method, Path, Query,
};

/// MCP 接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/mcp",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/mcp",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/mcp",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/mcp",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v1/mcp/{name}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v2/mcp/{name}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/mcp/{name}/connect",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/mcp/{name}/connect",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/mcp/{name}/disconnect",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/mcp/{name}/disconnect",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/mcp/kill",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/mcp/{name}/elicitation/reply",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "the MCP service is not mounted",
    },
];
use axum::{
    body::Bytes,
    extract::Extension,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use core_runtime_services::http_server::RequestPrincipal;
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
    ElicitationAction, McpError, McpErrorKind, McpScope, McpServerState, McpService,
    McpToolOverride, McpTransportConfig,
};
use std::{collections::BTreeMap, io};

/// 未经授权的响应。`ApiError` 转换为响应时自带 `WWW-Authenticate` 头。
fn unauthorized() -> Response {
    ApiError::bearer_required().into_response()
}

/// 读端点接受任何已鉴别的调用者：启动器，或者带 read 作用域的设备令牌。
fn require_read(principal: Option<RequestPrincipal>) -> Result<(), Response> {
    principal.map(|_| ()).ok_or_else(unauthorized)
}

/// 写端点要求 write 作用域；令牌的作用域由宿主中间件校验，这里只确认身份存在。
fn require_write(principal: Option<RequestPrincipal>) -> Result<(), Response> {
    principal.map(|_| ()).ok_or_else(unauthorized)
}

fn mcp_error(error: McpError) -> Response {
    if let McpError::NotFound(name) = &error {
        return ApiError::not_found("mcp.not_found", format!("MCP server {name} not found"))
            .into_response();
    }
    // 已有同名服务器而不允许覆盖：与其他的冲突区分开，调用方据此判断是否要先删除
    // 或者改为覆盖。
    if let McpError::AlreadyExists(message) = &error {
        return ApiError::new(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            message.clone(),
        )
        .unwrap_or_else(|invalid| ApiError::internal(invalid.to_string()))
        .with_error_code("mcp.already_exists")
        .into_response();
    }
    let (status, code) = match error.kind() {
        McpErrorKind::Invalid => (StatusCode::BAD_REQUEST, ApiErrorCode::InvalidRequest),
        McpErrorKind::NotFound => (StatusCode::NOT_FOUND, ApiErrorCode::NotFound),
        McpErrorKind::Conflict => (StatusCode::CONFLICT, ApiErrorCode::Conflict),
        McpErrorKind::Unsupported => (StatusCode::BAD_REQUEST, ApiErrorCode::UnsupportedFeature),
        McpErrorKind::PermissionDenied => (StatusCode::FORBIDDEN, ApiErrorCode::Forbidden),
        McpErrorKind::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            ApiErrorCode::ServiceUnavailable,
        ),
        McpErrorKind::Internal => (StatusCode::INTERNAL_SERVER_ERROR, ApiErrorCode::ServerError),
        McpErrorKind::Timeout => (StatusCode::GATEWAY_TIMEOUT, ApiErrorCode::GatewayTimeout),
        McpErrorKind::Cancelled => (
            StatusCode::from_u16(499).expect("valid cancellation status"),
            ApiErrorCode::ClientClosed,
        ),
    };
    ApiError::new(status, code, error.to_string())
        .unwrap_or_else(|invalid| ApiError::internal(invalid.to_string()))
        .with_error_code(format!("mcp.{}", code.as_str()))
        .into_response()
}

fn validation(message: impl Into<String>) -> Response {
    ApiError::invalid_request("mcp.invalid_request", message).into_response()
}

/// 添加结果里的写入位置（`writeLocation`）。
///
/// 项目本地级的服务器和用户级的服务器保存在同一个文件里，前者在
/// `projects["<目录键>"]` 之下。只报告文件路径时两者没有区别，所以项目本地级的位置
/// 写成 `<文件路径> -> projects["<目录键>"]`，与重构前的约定一致。调用方取
/// ` -> ` 之前的部分就是写入的文件。`local_key` 是这个目录键，其他级别为空。
fn write_location(config_path: Option<&str>, local_key: Option<String>) -> Option<String> {
    let path = config_path?;
    Some(match local_key {
        Some(key) => format!("{path} -> projects[\"{key}\"]"),
        None => path.to_owned(),
    })
}

// The untagged union cannot report which branch failed. Only inspect rejected
// bodies, and never include credentials or arbitrary input in the message.
fn add_validation(body: &[u8]) -> Response {
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_slice(body) else {
        return validation("Invalid JSON request body");
    };
    let required: &[&str] = match fields.get("source").and_then(serde_json::Value::as_str) {
        Some("market") => &["mcpId"],
        Some("config") => &["name", "config"],
        _ => {
            return ApiError::validation_error(
                "mcp.invalid_request",
                "source",
                "Invalid discriminator value",
                &["market", "config"],
            )
            .into_response();
        }
    };
    let missing: Vec<_> = required
        .iter()
        .copied()
        .filter(|name| !fields.contains_key(*name))
        .collect();
    if missing.is_empty() {
        return validation("Invalid MCP configuration");
    }
    let issues = missing
        .iter()
        .map(|name| serde_json::json!({"path": [name], "message": "Required"}))
        .collect();
    ApiError::invalid_request(
        "mcp.invalid_request",
        format!("Required: {}", missing.join(", ")),
    )
    .with_details(serde_json::Map::from_iter([(
        "validation_errors".into(),
        serde_json::Value::Array(issues),
    )]))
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

/// MCP 的配置按服务的工作目录读取。客户端会带上自己的目录（TUI 调用时自动附加
/// `directory`），它不必与服务的工作目录相同，所以不检查它的取值；返回的状态和
/// 配置文件的位置说明了配置来自哪里。`workspace` 无法解析成目录，带上时返回 400。
fn check_directory(workspace: Option<&str>) -> HttpResult<()> {
    if workspace.is_some() {
        return Err(Box::new(validation(
            "workspace cannot be resolved to a directory; pass the directory in \"directory\", \
             or omit both",
        )));
    }
    Ok(())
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
            mcp_contracts::McpTransport::Ws => McpStatusDetailTransport::Ws,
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
        // Do not include raw configuration: it can carry credentials.
        config: None,
        source: status.origin.map(|origin| origin.as_str().to_owned()),
        config_path: status.config_path.clone(),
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

/// 一个已激活代次的 MCP 服务，随路由闭包共享。
#[derive(Clone)]
struct HttpState {
    service: McpService,
}

impl HttpState {
    /// 请求里说明了客户端正在工作的目录时，让项目级的配置改从这个目录读取。
    ///
    /// 服务进程的工作目录不一定是项目目录：TUI 共用的常驻服务就在它自己的数据目录下
    /// 运行。所以由客户端在请求的 `directory` 里说明它正在哪个目录下工作，项目级的
    /// 配置（`.mcp.json` 和项目本地的设置）从那里读取。目录不是绝对路径或者不存在时
    /// 不改变配置目录。连接在后台建立，这次请求返回的状态里它们可能还在连接中。
    async fn follow_directory(&self, directory: Option<&str>) {
        let Some(directory) = directory else {
            return;
        };
        let path = std::path::Path::new(directory);
        if path.is_absolute()
            && path.is_dir()
            && let Err(error) = self.service.switch_directory(path.to_path_buf()).await
        {
            agent_telemetry::event!(
                Debug,
                "the MCP configuration directory could not be switched"
            );
            tracing::debug!(%error, "the MCP configuration directory could not be switched");
        }
    }

    /// `GET /api/v{1,2}/mcp`（`mcp.status`）。
    async fn status(&self, principal: Option<RequestPrincipal>, query: McpStatusQuery) -> Response {
        if let Err(response) = require_read(principal) {
            return response;
        }
        if let Err(rejected) = check_directory(query.workspace.as_deref()) {
            return *rejected;
        }
        self.follow_directory(query.directory.as_deref()).await;
        match self.service.servers().await {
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

    /// `POST /api/v{1,2}/mcp`（`mcp.add`）。`source="market"` 需要市场，目前没有提供。
    async fn add(
        &self,
        principal: Option<RequestPrincipal>,
        query: McpAddQuery,
        body: Bytes,
    ) -> Response {
        if let Err(response) = require_write(principal) {
            return response;
        }
        if let Err(rejected) = check_directory(query.workspace.as_deref()) {
            return *rejected;
        }
        self.follow_directory(query.directory.as_deref()).await;
        let request = match serde_json::from_slice::<McpAddBody>(&body) {
            Ok(request) => request,
            Err(_) => return add_validation(&body),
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
        let outcome = self
            .service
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
            Ok(outcome) => {
                let local_key = if outcome.status.scope == McpScope::Local {
                    self.service.local_project_key().await
                } else {
                    None
                };
                Json(McpAddResponse {
                    success: true,
                    mcp_id: outcome.status.name.clone(),
                    version: None,
                    name: outcome.status.name.clone(),
                    config: masked_config(&transport),
                    is_exist: outcome.existed,
                    write_location: write_location(
                        outcome.status.config_path.as_deref(),
                        local_key,
                    ),
                })
                .into_response()
            }
            Err(error) => mcp_error(error),
        }
    }

    /// `DELETE /api/v{1,2}/mcp/{name}`（`mcp.remove`）。
    async fn remove(
        &self,
        principal: Option<RequestPrincipal>,
        path: McpRemovePath,
        query: McpRemoveQuery,
    ) -> Response {
        if let Err(response) = require_write(principal) {
            return response;
        }
        if let Err(rejected) = check_directory(query.workspace.as_deref()) {
            return *rejected;
        }
        self.follow_directory(query.directory.as_deref()).await;
        let scope = query.scope.map(|scope| match scope {
            McpRemoveQueryScope::Local => McpScope::Local,
            McpRemoveQueryScope::Project => McpScope::Project,
            McpRemoveQueryScope::User => McpScope::User,
            McpRemoveQueryScope::OpenCode => McpScope::OpenCode,
        });
        match self.service.remove(&path.name, scope).await {
            Ok(_) => Json(DeleteResponse {
                deleted: core_wire::LiteralBool::<true>,
            })
            .into_response(),
            Err(error) => mcp_error(error),
        }
    }

    /// `POST /api/v1/mcp/{name}/connect`：契约在 v1 下把结果降级成布尔值。
    async fn connect_v1(
        &self,
        principal: Option<RequestPrincipal>,
        path: McpConnectPath,
        query: McpConnectQuery,
    ) -> Response {
        match self.connect(principal, &path, &query).await {
            Outcome::Response(response) => response,
            Outcome::Status(status) => {
                Json(status.state == McpServerState::Connected).into_response()
            }
        }
    }

    /// `POST /api/v2/mcp/{name}/connect`：返回完整状态。
    async fn connect_v2(
        &self,
        principal: Option<RequestPrincipal>,
        path: McpConnectPath,
        query: McpConnectQuery,
    ) -> Response {
        match self.connect(principal, &path, &query).await {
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
    async fn disconnect_v1(
        &self,
        principal: Option<RequestPrincipal>,
        path: McpDisconnectPath,
        query: McpDisconnectQuery,
    ) -> Response {
        match self.disconnect(principal, &path, &query).await {
            Outcome::Response(response) => response,
            Outcome::Status(status) => Json(status.state != McpServerState::Failed).into_response(),
        }
    }

    /// `POST /api/v2/mcp/{name}/disconnect`：返回完整状态。
    async fn disconnect_v2(
        &self,
        principal: Option<RequestPrincipal>,
        path: McpDisconnectPath,
        query: McpDisconnectQuery,
    ) -> Response {
        match self.disconnect(principal, &path, &query).await {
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

    async fn connect(
        &self,
        principal: Option<RequestPrincipal>,
        path: &McpConnectPath,
        query: &McpConnectQuery,
    ) -> Outcome {
        if let Err(response) = require_write(principal) {
            return Outcome::Response(response);
        }
        if let Err(rejected) = check_directory(query.workspace.as_deref()) {
            return Outcome::Response(*rejected);
        }
        self.follow_directory(query.directory.as_deref()).await;
        match self.service.connect(&path.name).await {
            Ok(status) => Outcome::Status(status),
            Err(error) => Outcome::Response(mcp_error(error)),
        }
    }

    async fn disconnect(
        &self,
        principal: Option<RequestPrincipal>,
        path: &McpDisconnectPath,
        query: &McpDisconnectQuery,
    ) -> Outcome {
        if let Err(response) = require_write(principal) {
            return Outcome::Response(response);
        }
        if let Err(rejected) = check_directory(query.workspace.as_deref()) {
            return Outcome::Response(*rejected);
        }
        self.follow_directory(query.directory.as_deref()).await;
        match self.service.disconnect(&path.name).await {
            Ok(status) => Outcome::Status(status),
            Err(error) => Outcome::Response(mcp_error(error)),
        }
    }

    /// `POST /api/v2/mcp/kill`：断开全部已连接的服务器，不改动停用列表。
    async fn kill(&self, principal: Option<RequestPrincipal>) -> Response {
        if let Err(response) = require_write(principal) {
            return response;
        }
        match self.service.disconnect_all().await {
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
    async fn elicitation_reply(
        &self,
        principal: Option<RequestPrincipal>,
        path: core_wire::requests::mcp::McpElicitationReplyPath,
        body: Bytes,
    ) -> Response {
        if let Err(response) = require_write(principal) {
            return response;
        }
        let request = match parse_body::<core_wire::requests::mcp::McpElicitationReplyBody>(&body) {
            Ok(request) => request,
            Err(rejected) => return *rejected,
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
        let found = self
            .service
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
}

enum Outcome {
    Response(Response),
    Status(mcp_contracts::McpServerStatus),
}

/// 为当前代次登记全部 MCP 管理路由。任何一条登记失败都会阻止插件激活。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    registrar: &HttpRegistrar,
    service: McpService,
) -> io::Result<()> {
    let state = HttpState { service };

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v1/mcp",
        move |principal: Option<Extension<RequestPrincipal>>,
              Query(query): Query<McpStatusQuery>| {
            let mcp = mcp.clone();
            async move {
                mcp.status(principal.map(|Extension(principal)| principal), query)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/mcp",
        move |principal: Option<Extension<RequestPrincipal>>,
              Query(query): Query<McpStatusQuery>| {
            let mcp = mcp.clone();
            async move {
                mcp.status(principal.map(|Extension(principal)| principal), query)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v1/mcp",
        move |principal: Option<Extension<RequestPrincipal>>,
              Query(query): Query<McpAddQuery>,
              body: Bytes| {
            let mcp = mcp.clone();
            async move {
                mcp.add(principal.map(|Extension(principal)| principal), query, body)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/mcp",
        move |principal: Option<Extension<RequestPrincipal>>,
              Query(query): Query<McpAddQuery>,
              body: Bytes| {
            let mcp = mcp.clone();
            async move {
                mcp.add(principal.map(|Extension(principal)| principal), query, body)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::DELETE,
        "/api/v1/mcp/{name}",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<McpRemovePath>,
              Query(query): Query<McpRemoveQuery>| {
            let mcp = mcp.clone();
            async move {
                mcp.remove(principal.map(|Extension(principal)| principal), path, query)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::DELETE,
        "/api/v2/mcp/{name}",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<McpRemovePath>,
              Query(query): Query<McpRemoveQuery>| {
            let mcp = mcp.clone();
            async move {
                mcp.remove(principal.map(|Extension(principal)| principal), path, query)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v1/mcp/{name}/connect",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<McpConnectPath>,
              Query(query): Query<McpConnectQuery>| {
            let mcp = mcp.clone();
            async move {
                mcp.connect_v1(principal.map(|Extension(principal)| principal), path, query)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/mcp/{name}/connect",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<McpConnectPath>,
              Query(query): Query<McpConnectQuery>| {
            let mcp = mcp.clone();
            async move {
                mcp.connect_v2(principal.map(|Extension(principal)| principal), path, query)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v1/mcp/{name}/disconnect",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<McpDisconnectPath>,
              Query(query): Query<McpDisconnectQuery>| {
            let mcp = mcp.clone();
            async move {
                mcp.disconnect_v1(principal.map(|Extension(principal)| principal), path, query)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/mcp/{name}/disconnect",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<McpDisconnectPath>,
              Query(query): Query<McpDisconnectQuery>| {
            let mcp = mcp.clone();
            async move {
                mcp.disconnect_v2(principal.map(|Extension(principal)| principal), path, query)
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/mcp/kill",
        move |principal: Option<Extension<RequestPrincipal>>| {
            let mcp = mcp.clone();
            async move {
                mcp.kill(principal.map(|Extension(principal)| principal))
                    .await
            }
        },
    )?;

    let mcp = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/mcp/{name}/elicitation/reply",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<core_wire::requests::mcp::McpElicitationReplyPath>,
              body: Bytes| {
            let mcp = mcp.clone();
            async move {
                mcp.elicitation_reply(principal.map(|Extension(principal)| principal), path, body)
                    .await
            }
        },
    )?;

    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/http/tests.rs"]
mod tests;
