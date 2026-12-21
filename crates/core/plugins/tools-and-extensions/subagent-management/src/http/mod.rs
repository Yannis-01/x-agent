//! 子代理定义的 HTTP 边界，与 `core-openapi` 中的 OpenAPI 契约对齐：
//!
//! GET  /api/v{1,2}/agent                列表（`app.agents`）
//! GET  /api/v2/agent/{agentId}/detail   详情（`agent.detail`）
//! POST /api/v2/agent/create             新建本地定义文件（`agent.create`）
//! POST /api/v2/agent/update             修改本地定义文件（`agent.update`）
//! POST /api/v2/agent/delete             删除本地定义文件（`agent.delete`）
//!
//! 写操作只作用于用户级和项目级两个目录。项目级目录取自请求里的 `directory`
//! （见 `RequestDirectory`）；没有给出时是服务的工作目录。`workspace` 无法
//! 解析成目录，只给出它而没有给出 `directory` 时返回 400；请求 `local` 或
//! `additional` 作用域时也返回 400。`agent.add`（从市场安装）没有提供，请求
//! 它得到 404。派发和执行子代理不属于定义目录，也不经过这些路由。
//!
//! 宿主访问中间件先于插件路由执行：GET 要求 read 作用域，POST 要求 write
//! 作用域，通过后请求扩展里带有 [`RequestPrincipal`]。处理器只读取身份，
//! 不重复校验令牌；缺少身份时保持原有的 401 响应。

use agent_plugin_http::{
    ApiError, ApiErrorCode, DeclaredRoute, HttpRegistrar, Method, RequestDirectory,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Extension, Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::{Context, PluginRunContext};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::agent::{
    AgentCreateRequest, AgentCreateRequestScope, AgentDeleteQuery, AgentDeleteRequest,
    AgentDeleteRequestSource, AgentDetailPath, AgentDetailQuery, AgentUpdateRequest,
    AgentUpdateRequestSource,
};
use core_wire::requests::app::AppAgentsQuery;
use core_wire::responses::agent::{
    AgentCreateResponse, AgentDeleteResponse, AgentDeleteResponseScope, AgentDeleteResponseSource,
    AgentDetailData, AgentDetailDataMemory, AgentDetailDataMode, AgentDetailDataModel,
    AgentDetailDataSource, AgentDetailResponse, AgentUpdateResponse, ResolvedAgentTools,
};
use core_wire::responses::app::{
    AgentInfo, AgentInfoMemory, AgentInfoMode, AgentInfoModel, AgentInfoSource,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use subagent_management_contracts::{
    AgentCatalogError, AgentDefinition, AgentFields, AgentMcpServer, AgentMode, AgentSource,
    SubagentCatalogService,
};

const LIST_V1_PATH: &str = "/api/v1/agent";
const LIST_V2_PATH: &str = "/api/v2/agent";
const DETAIL_V2_PATH: &str = "/api/v2/agent/{agentId}/detail";
const CREATE_V2_PATH: &str = "/api/v2/agent/create";
const UPDATE_V2_PATH: &str = "/api/v2/agent/update";
const DELETE_V2_PATH: &str = "/api/v2/agent/delete";

/// 子代理定义接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: LIST_V1_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "subagent catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: LIST_V2_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "subagent catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: DETAIL_V2_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "subagent catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: CREATE_V2_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "subagent catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: UPDATE_V2_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "subagent catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: DELETE_V2_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "subagent catalogue is not mounted",
    },
];

fn registration_error(error: std::io::Error) -> AgentCatalogError {
    AgentCatalogError::Unavailable(error.to_string())
}

/// 为当前代次登记子代理定义的全部读写接口。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    context: Context,
) -> Result<(), AgentCatalogError> {
    let routes = Arc::new(AgentRoutes { context });
    registrar
        .register(ctx, Method::GET, LIST_V1_PATH, {
            let routes = Arc::clone(&routes);
            move |principal: Option<Extension<RequestPrincipal>>,
                  request: RequestDirectory,
                  query: Query<AppAgentsQuery>| {
                let routes = Arc::clone(&routes);
                async move { routes.list(principal, request, query).await }
            }
        })
        .map_err(registration_error)?;
    registrar
        .register(ctx, Method::GET, LIST_V2_PATH, {
            let routes = Arc::clone(&routes);
            move |principal: Option<Extension<RequestPrincipal>>,
                  request: RequestDirectory,
                  query: Query<AppAgentsQuery>| {
                let routes = Arc::clone(&routes);
                async move { routes.list(principal, request, query).await }
            }
        })
        .map_err(registration_error)?;
    registrar
        .register(ctx, Method::GET, DETAIL_V2_PATH, {
            let routes = Arc::clone(&routes);
            move |principal: Option<Extension<RequestPrincipal>>,
                  request: RequestDirectory,
                  path: Path<AgentDetailPath>,
                  query: Query<AgentDetailQuery>| {
                let routes = Arc::clone(&routes);
                async move { routes.detail_v2(principal, request, path, query).await }
            }
        })
        .map_err(registration_error)?;
    registrar
        .register(ctx, Method::POST, CREATE_V2_PATH, {
            let routes = Arc::clone(&routes);
            move |principal: Option<Extension<RequestPrincipal>>,
                  request_dir: RequestDirectory,
                  body: Bytes| {
                let routes = Arc::clone(&routes);
                async move { routes.create_v2(principal, request_dir, body).await }
            }
        })
        .map_err(registration_error)?;
    registrar
        .register(ctx, Method::POST, UPDATE_V2_PATH, {
            let routes = Arc::clone(&routes);
            move |principal: Option<Extension<RequestPrincipal>>,
                  request_dir: RequestDirectory,
                  body: Bytes| {
                let routes = Arc::clone(&routes);
                async move { routes.update_v2(principal, request_dir, body).await }
            }
        })
        .map_err(registration_error)?;
    registrar
        .register(ctx, Method::POST, DELETE_V2_PATH, {
            let routes = Arc::clone(&routes);
            move |principal: Option<Extension<RequestPrincipal>>,
                  request_dir: RequestDirectory,
                  query: Query<AgentDeleteQuery>,
                  body: Bytes| {
                let routes = Arc::clone(&routes);
                async move { routes.delete_v2(principal, request_dir, query, body).await }
            }
        })
        .map_err(registration_error)?;
    Ok(())
}

struct AgentRoutes {
    context: Context,
}

impl AgentRoutes {
    /// 每次请求从本代次的上下文解析目录服务。服务已随代次退役时返回 `None`，
    /// 与组合根过去持有句柄时的“目录未挂载”响应保持一致。
    fn catalog(&self) -> Option<SubagentCatalogService> {
        self.context
            .get::<SubagentCatalogService>()
            .ok()
            .and_then(|catalog| catalog.call(|service, _| service.clone()).ok())
    }

    /// `GET /api/v{1,2}/agent`。
    ///
    /// 项目级定义取自请求里的 `directory`（见 [`resolve_directory`]）；没有给出时
    /// 取服务的工作目录。内置、插件和用户级的定义与这个目录无关，始终列出。
    /// 查询参数 `include_all` 在契约里没有说明含义，这里不使用它。
    async fn list(
        &self,
        principal: Option<Extension<RequestPrincipal>>,
        request: RequestDirectory,
        Query(params): Query<AppAgentsQuery>,
    ) -> Response {
        if principal.is_none() {
            return unauthorized();
        }
        let Some(service) = self.catalog() else {
            return unavailable();
        };
        let directory = match resolve_directory(
            params.directory.as_deref(),
            params.workspace.as_deref(),
            &request,
        ) {
            Ok(directory) => directory,
            Err(rejected) => return rejected.into_response(),
        };
        let agents = match query(service, move |service| service.list_at(Some(&directory))).await {
            Ok(agents) => agents,
            Err(failure) => return failure.into_response(),
        };
        Json(agents.iter().map(info).collect::<Vec<_>>()).into_response()
    }

    /// `GET /api/v2/agent/{agentId}/detail`：回执形状按 v2 契约，
    /// `{ success, message, data }`。定义不存在时返回 404。项目级定义的取法与
    /// [`Self::list`] 相同。
    async fn detail_v2(
        &self,
        principal: Option<Extension<RequestPrincipal>>,
        request: RequestDirectory,
        Path(path): Path<AgentDetailPath>,
        Query(params): Query<AgentDetailQuery>,
    ) -> Response {
        if principal.is_none() {
            return unauthorized();
        }
        let Some(service) = self.catalog() else {
            return unavailable();
        };
        let directory = match resolve_directory(
            params.directory.as_deref(),
            params.workspace.as_deref(),
            &request,
        ) {
            Ok(directory) => directory,
            Err(rejected) => return rejected.into_response(),
        };
        let name = path.agent_id.clone();
        let agent = match query(service, move |service| {
            service.get_at(&name, Some(&directory))
        })
        .await
        {
            Ok(agent) => agent,
            Err(failure) => return failure.into_response(),
        };
        Json(AgentDetailResponse {
            success: true,
            message: format!("agent {} detail", path.agent_id),
            data: detail(&agent),
        })
        .into_response()
    }

    /// `POST /api/v2/agent/create`：在用户级或项目级目录里新建一份定义文件。
    ///
    /// 名称不合法时返回 400；该目录里已经有同名定义或同名文件，或者名称与内置
    /// 定义相同时返回 409，已有的内容不会被覆盖。项目级目录取自请求里的
    /// `directory`，见 [`resolve_directory`]。
    async fn create_v2(
        &self,
        principal: Option<Extension<RequestPrincipal>>,
        request_dir: RequestDirectory,
        body: Bytes,
    ) -> Response {
        if principal.is_none() {
            return unauthorized();
        }
        let request = match parse_body::<AgentCreateRequest>(&body) {
            Ok(request) => request,
            Err(rejected) => return rejected.into_response(),
        };
        let Some(service) = self.catalog() else {
            return unavailable();
        };
        let source = match create_source(request.scope) {
            Ok(source) => source,
            Err(rejected) => return rejected.into_response(),
        };
        let directory = match project_directory(
            source,
            request.directory.as_deref(),
            request.workspace.as_deref(),
            &request_dir,
        ) {
            Ok(directory) => directory,
            Err(rejected) => return rejected.into_response(),
        };
        let AgentCreateRequest {
            agent_type,
            description,
            system_prompt,
            tools,
            model,
            color,
            ..
        } = request;
        let fields = AgentFields {
            description: Some(description),
            system_prompt: Some(system_prompt),
            tools,
            model,
            color,
        };
        match query(service, move |service| {
            service.create_at(source, &agent_type, &fields, directory.as_deref())
        })
        .await
        {
            Ok(definition) => Json(AgentCreateResponse {
                success: true,
                agent_type: definition.name,
                file_path: Some(definition.path),
                error: None,
            })
            .into_response(),
            Err(failure) => failure.into_response(),
        }
    }

    /// `POST /api/v2/agent/update`：只改写请求里给出的字段，文件里其余内容保持
    /// 原样。指定的目录里没有这份定义时返回 404。项目级目录取自请求里的
    /// `directory`，见 [`resolve_directory`]。
    async fn update_v2(
        &self,
        principal: Option<Extension<RequestPrincipal>>,
        request_dir: RequestDirectory,
        body: Bytes,
    ) -> Response {
        if principal.is_none() {
            return unauthorized();
        }
        let request = match parse_body::<AgentUpdateRequest>(&body) {
            Ok(request) => request,
            Err(rejected) => return rejected.into_response(),
        };
        let Some(service) = self.catalog() else {
            return unavailable();
        };
        let source = match update_source(request.source) {
            Ok(source) => source,
            Err(rejected) => return rejected.into_response(),
        };
        let directory = match project_directory(
            source,
            request.directory.as_deref(),
            request.workspace.as_deref(),
            &request_dir,
        ) {
            Ok(directory) => directory,
            Err(rejected) => return rejected.into_response(),
        };
        let AgentUpdateRequest {
            agent_type,
            description,
            system_prompt,
            tools,
            model,
            color,
            ..
        } = request;
        let fields = AgentFields {
            description,
            system_prompt,
            tools,
            model,
            color,
        };
        match query(service, move |service| {
            service.update_at(source, &agent_type, &fields, directory.as_deref())
        })
        .await
        {
            Ok(definition) => Json(AgentUpdateResponse {
                success: true,
                agent_type: definition.name,
                file_path: Some(definition.path),
                error: None,
            })
            .into_response(),
            Err(failure) => failure.into_response(),
        }
    }

    /// `POST /api/v2/agent/delete`：删除指定目录里的定义文件。
    ///
    /// 契约里的 `disabledWritten`、`gitRoot` 和 `installedFilePath` 关系到市场安装
    /// 的登记记录；这里删除的是本地文件，没有这些记录，固定报告为未写入。
    async fn delete_v2(
        &self,
        principal: Option<Extension<RequestPrincipal>>,
        request_dir: RequestDirectory,
        Query(params): Query<AgentDeleteQuery>,
        body: Bytes,
    ) -> Response {
        if principal.is_none() {
            return unauthorized();
        }
        let request = match parse_body::<AgentDeleteRequest>(&body) {
            Ok(request) => request,
            Err(rejected) => return rejected.into_response(),
        };
        let Some(service) = self.catalog() else {
            return unavailable();
        };
        let source = match delete_source(request.source) {
            Ok(source) => source,
            Err(rejected) => return rejected.into_response(),
        };
        let directory = match project_directory(
            source,
            params.directory.as_deref(),
            params.workspace.as_deref(),
            &request_dir,
        ) {
            Ok(directory) => directory,
            Err(rejected) => return rejected.into_response(),
        };
        match query(service, move |service| {
            service.remove_at(source, &request.agent_type, directory.as_deref())
        })
        .await
        {
            Ok(removed) => {
                let (receipt_source, scope) = match removed.source {
                    AgentSource::Project => (
                        AgentDeleteResponseSource::ProjectSettings,
                        AgentDeleteResponseScope::Project,
                    ),
                    _ => (
                        AgentDeleteResponseSource::UserSettings,
                        AgentDeleteResponseScope::User,
                    ),
                };
                Json(AgentDeleteResponse {
                    success: true,
                    agent_type: removed.name,
                    source: receipt_source,
                    file_path: Some(removed.path),
                    file_deleted: true,
                    disabled_written: false,
                    scope,
                    git_root: None,
                    installed_file_path: None,
                })
                .into_response()
            }
            Err(failure) => failure.into_response(),
        }
    }
}

/// 由类别和说明文字组成一个错误响应。`ApiError::new` 只在类别与状态码
/// 不匹配时返回错误，这里给出的组合都在允许的范围之内。
fn api_error(status: StatusCode, code: ApiErrorCode, message: impl Into<String>) -> Response {
    ApiError::new(status, code, message)
        .unwrap_or_else(|invalid| ApiError::internal(invalid.to_string()))
        .into_response()
}

fn unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        ApiErrorCode::ServiceUnavailable,
        "subagent catalogue is not mounted",
    )
}

fn unauthorized() -> Response {
    api_error(
        StatusCode::UNAUTHORIZED,
        ApiErrorCode::Unauthorized,
        "Bearer token required",
    )
}

fn validation(message: impl Into<String>) -> Response {
    ApiError::invalid_request("validation", message).into_response()
}

fn catalogue_error(error: AgentCatalogError) -> Response {
    let status = match &error {
        AgentCatalogError::NotFound(_) => StatusCode::NOT_FOUND,
        AgentCatalogError::Invalid(_, _) | AgentCatalogError::Unsupported(_) => {
            StatusCode::BAD_REQUEST
        }
        AgentCatalogError::Conflict(_) => StatusCode::CONFLICT,
        AgentCatalogError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    let error = error.to_string();
    match status {
        StatusCode::NOT_FOUND => ApiError::not_found("not_found", error).into_response(),
        StatusCode::CONFLICT => api_error(status, ApiErrorCode::Conflict, error),
        StatusCode::SERVICE_UNAVAILABLE => {
            api_error(status, ApiErrorCode::ServiceUnavailable, error)
        }
        _ => ApiError::invalid_request("validation", error).into_response(),
    }
}

/// 一次目录查询没有拿到结果的原因。
enum QueryFailure {
    Catalogue(AgentCatalogError),
    /// 阻塞任务 panic 或被取消。
    Task(tokio::task::JoinError),
}

impl QueryFailure {
    fn into_response(self) -> Response {
        match self {
            Self::Catalogue(error) => catalogue_error(error),
            // 查询任务没有正常结束：按内部错误处理，不把请求挂死。
            Self::Task(error) => ApiError::internal(error.to_string()).into_response(),
        }
    }
}

/// 在阻塞线程池上执行一次目录操作。目录每次操作都会扫描定义文件，同步
/// 扫描会占住处理请求的执行线程。
async fn query<T, F>(service: SubagentCatalogService, read: F) -> Result<T, QueryFailure>
where
    T: Send + 'static,
    F: FnOnce(&SubagentCatalogService) -> Result<T, AgentCatalogError> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || read(&service)).await {
        Ok(result) => result.map_err(QueryFailure::Catalogue),
        Err(error) => Err(QueryFailure::Task(error)),
    }
}

fn source_of(source: AgentSource) -> AgentInfoSource {
    match source {
        AgentSource::Builtin => AgentInfoSource::BuiltIn,
        AgentSource::Plugin => AgentInfoSource::Plugin,
        AgentSource::Project => AgentInfoSource::ProjectSettings,
        AgentSource::Additional => AgentInfoSource::AdditionalSettings,
        AgentSource::User => AgentInfoSource::UserSettings,
        AgentSource::Local => AgentInfoSource::LocalSettings,
        AgentSource::OpenCodeProject | AgentSource::ClaudeProject | AgentSource::AgentsProject => {
            AgentInfoSource::ProjectSettings
        }
        AgentSource::OpenCodeUser | AgentSource::ClaudeUser | AgentSource::AgentsUser => {
            AgentInfoSource::UserSettings
        }
    }
}

fn detail_source_of(source: AgentSource) -> AgentDetailDataSource {
    match source {
        AgentSource::Builtin => AgentDetailDataSource::BuiltIn,
        AgentSource::Plugin => AgentDetailDataSource::Plugin,
        AgentSource::Project => AgentDetailDataSource::ProjectSettings,
        AgentSource::Additional => AgentDetailDataSource::AdditionalSettings,
        AgentSource::User => AgentDetailDataSource::UserSettings,
        AgentSource::Local => AgentDetailDataSource::LocalSettings,
        AgentSource::OpenCodeProject | AgentSource::ClaudeProject | AgentSource::AgentsProject => {
            AgentDetailDataSource::ProjectSettings
        }
        AgentSource::OpenCodeUser | AgentSource::ClaudeUser | AgentSource::AgentsUser => {
            AgentDetailDataSource::UserSettings
        }
    }
}

fn mode_of(mode: AgentMode) -> AgentInfoMode {
    match mode {
        AgentMode::Subagent => AgentInfoMode::Subagent,
        AgentMode::Primary => AgentInfoMode::Primary,
        AgentMode::All => AgentInfoMode::All,
    }
}

fn detail_mode_of(mode: AgentMode) -> AgentDetailDataMode {
    match mode {
        AgentMode::Subagent => AgentDetailDataMode::Subagent,
        AgentMode::Primary => AgentDetailDataMode::Primary,
        AgentMode::All => AgentDetailDataMode::All,
    }
}

fn memory_of(
    memory: Option<subagent_management_contracts::AgentMemory>,
) -> Option<AgentInfoMemory> {
    use subagent_management_contracts::AgentMemory;
    Some(match memory? {
        AgentMemory::User => AgentInfoMemory::User,
        AgentMemory::Project => AgentInfoMemory::Project,
        AgentMemory::Local => AgentInfoMemory::Local,
    })
}

fn detail_memory_of(
    memory: Option<subagent_management_contracts::AgentMemory>,
) -> Option<AgentDetailDataMemory> {
    use subagent_management_contracts::AgentMemory;
    Some(match memory? {
        AgentMemory::User => AgentDetailDataMemory::User,
        AgentMemory::Project => AgentDetailDataMemory::Project,
        AgentMemory::Local => AgentDetailDataMemory::Local,
    })
}

/// 定义里的模型是一个字符串。`provider/model` 形式拆成两个字段，其余情况
/// 整个字符串就是模型标识，提供方留空。返回（模型标识，提供方标识）。
fn model_of(model: Option<&str>) -> Option<(String, String)> {
    let model = model?;
    let (provider_id, model_id) = model.split_once('/').unwrap_or(("", model));
    Some((model_id.to_owned(), provider_id.to_owned()))
}

/// 如实上报定义里声明的工具，不与运行中的工具目录比对。
///
/// 某个工具对子代理是否可用，取决于执行子代理时父级的权限和工具范围，由
/// 调用方判断。因此这里 `invalidTools` 始终为空，`validTools` 是除通配符
/// 之外的全部声明。
fn resolved_tools(tools: Option<&[String]>) -> ResolvedAgentTools {
    ResolvedAgentTools {
        has_wildcard: tools.is_none_or(|tools| tools.iter().any(|tool| tool == "*")),
        valid_tools: tools
            .unwrap_or_default()
            .iter()
            .filter(|tool| tool.as_str() != "*")
            .cloned()
            .collect(),
        invalid_tools: Vec::new(),
    }
}

/// `path` 是正斜杠形式的展示路径。返回（所在目录，文件名）；内置定义没有
/// 文件，两者都是空字符串。
fn location(agent: &AgentDefinition) -> (String, String) {
    match agent.path.rsplit_once('/') {
        Some((directory, file)) => (directory.to_owned(), file.to_owned()),
        None => (String::new(), agent.path.clone()),
    }
}

/// 把一份定义投影为列表项。列表里不携带系统提示。
fn info(agent: &AgentDefinition) -> AgentInfo {
    let tools = agent.config.tools.as_deref();
    AgentInfo {
        name: agent.name.clone(),
        description: Some(agent.description.clone()),
        mode: mode_of(agent.config.mode),
        native: None,
        hidden: None,
        top_p: None,
        temperature: None,
        color: agent.config.color.clone(),
        permission: None,
        model: model_of(agent.config.model.as_deref()).map(|(model_id, provider_id)| {
            AgentInfoModel {
                model_id,
                provider_id,
            }
        }),
        variant: None,
        prompt: None,
        options: BTreeMap::new(),
        steps: agent.config.max_turns.map(f64::from),
        source: Some(source_of(agent.source)),
        tools: tools.map(|tools| tools.to_vec()),
        skills: (!agent.config.skills.is_empty()).then(|| agent.config.skills.clone()),
        filename: None,
        version: None,
        permission_mode: agent
            .config
            .permission_mode
            .map(|mode| mode.as_str().to_owned()),
        memory: memory_of(agent.config.memory),
    }
}

/// 把一份定义投影为详情。与 [`info`] 相同的字段取值一致，另外带上系统提示
/// 和只在详情里出现的字段。
fn detail(agent: &AgentDefinition) -> AgentDetailData {
    let (base_dir, file) = location(agent);
    let tools = agent.config.tools.as_deref();
    let mcp_servers = agent
        .config
        .mcp_servers
        .iter()
        .map(|server| match server {
            // 契约里每一项都是对象；按名称引用时用 `name` 表达。
            AgentMcpServer::Named(name) => [("name".to_owned(), name.clone().into())]
                .into_iter()
                .collect(),
            AgentMcpServer::Inline(definition) => definition.clone(),
        })
        .collect();
    AgentDetailData {
        name: agent.name.clone(),
        description: Some(agent.description.clone()),
        mode: detail_mode_of(agent.config.mode),
        native: None,
        hidden: None,
        top_p: None,
        temperature: None,
        color: agent.config.color.clone(),
        permission: None,
        model: model_of(agent.config.model.as_deref()).map(|(model_id, provider_id)| {
            AgentDetailDataModel {
                model_id,
                provider_id,
            }
        }),
        variant: None,
        prompt: None,
        options: BTreeMap::new(),
        steps: agent.config.max_turns.map(f64::from),
        source: Some(detail_source_of(agent.source)),
        tools: tools.map(|tools| tools.to_vec()),
        skills: (!agent.config.skills.is_empty()).then(|| agent.config.skills.clone()),
        filename: None,
        version: None,
        permission_mode: agent
            .config
            .permission_mode
            .map(|mode| mode.as_str().to_owned()),
        memory: detail_memory_of(agent.config.memory),
        system_prompt: agent.system_prompt.clone(),
        // 契约为内置定义规定的展示文本。
        file_path: if agent.source == AgentSource::Builtin {
            "Built-in".to_owned()
        } else {
            file
        },
        hooks: agent.config.hooks.clone(),
        resolved_tools: resolved_tools(tools),
        disallowed_tools: agent.config.disallowed_tools.clone(),
        model_display: agent.config.model.clone().unwrap_or_default(),
        effort: agent
            .config
            .effort
            .map(|effort| effort.to_string())
            .unwrap_or_default(),
        isolation: agent
            .config
            .isolation
            .map(|isolation| isolation.as_str().to_owned())
            .unwrap_or_default(),
        initial_prompt: agent.config.initial_prompt.clone().unwrap_or_default(),
        base_dir,
        mcp_servers,
    }
}

/// 请求在到达目录之前被拒绝的原因。这些都是请求本身的问题，对外的响应是
/// 带错误码的 400。
struct Rejected(String);

impl Rejected {
    fn into_response(self) -> Response {
        validation(self.0)
    }
}

/// 按契约解析请求体。
///
/// 请求体缺失、不是 JSON 或者形状不符合契约时，统一返回带错误码的 400。
/// 交给框架自带的提取器时，这三种情况会得到两种状态码和纯文本的正文，与
/// 处理函数里其他校验失败的响应不一致。
fn parse_body<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, Rejected> {
    serde_json::from_slice(body).map_err(|error| {
        Rejected(format!(
            "the request body does not match the contract: {error}"
        ))
    })
}

/// 这次请求对应的工作目录：请求里的 `directory` 优先，其次是宿主从请求头或
/// 查询参数中解析出的目录，最后是服务启动时的工作目录。
fn working_directory(explicit: Option<&str>, request: &RequestDirectory) -> PathBuf {
    match explicit.map(str::trim) {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => request.as_path().to_path_buf(),
    }
}

/// 解析这次请求的工作目录。
///
/// `workspace` 无法解析成目录：只给出它而没有给出 `directory` 时拒绝。契约
/// 规定 `directory` 优先，两者都给出时使用 `directory`。
fn resolve_directory(
    directory: Option<&str>,
    workspace: Option<&str>,
    request: &RequestDirectory,
) -> Result<PathBuf, Rejected> {
    if workspace.is_some() && directory.is_none() {
        return Err(Rejected(
            "workspace cannot be resolved to a directory; pass the working directory in \
             \"directory\", or omit both"
                .to_owned(),
        ));
    }
    Ok(working_directory(directory, request))
}

/// 项目级操作的目标目录。用户级与目录无关，返回 `None`。
fn project_directory(
    source: AgentSource,
    directory: Option<&str>,
    workspace: Option<&str>,
    request: &RequestDirectory,
) -> Result<Option<PathBuf>, Rejected> {
    if source != AgentSource::Project {
        return Ok(None);
    }
    resolve_directory(directory, workspace, request).map(Some)
}

/// 请求了一个没有对应目录的作用域。
fn unsupported_scope(scope: &str) -> Rejected {
    Rejected(format!(
        "scope \"{scope}\" is not supported; use \"user\" or \"project\""
    ))
}

/// 写操作的作用域：契约规定省略 `scope` 时写入用户级目录。`directory` 和
/// `workspace` 只对项目级有意义，由调用方在确定作用域是项目级之后用
/// [`resolve_directory`] 解析。
fn create_source(scope: Option<AgentCreateRequestScope>) -> Result<AgentSource, Rejected> {
    match scope.unwrap_or(AgentCreateRequestScope::User) {
        AgentCreateRequestScope::User => Ok(AgentSource::User),
        AgentCreateRequestScope::Project => Ok(AgentSource::Project),
        AgentCreateRequestScope::Local => Err(unsupported_scope("local")),
        AgentCreateRequestScope::Additional => Err(unsupported_scope("additional")),
    }
}

fn update_source(source: AgentUpdateRequestSource) -> Result<AgentSource, Rejected> {
    match source {
        AgentUpdateRequestSource::UserSettings => Ok(AgentSource::User),
        AgentUpdateRequestSource::ProjectSettings => Ok(AgentSource::Project),
        AgentUpdateRequestSource::LocalSettings => Err(unsupported_scope("localSettings")),
        AgentUpdateRequestSource::AdditionalSettings => {
            Err(unsupported_scope("additionalSettings"))
        }
    }
}

fn delete_source(source: AgentDeleteRequestSource) -> Result<AgentSource, Rejected> {
    match source {
        AgentDeleteRequestSource::UserSettings => Ok(AgentSource::User),
        AgentDeleteRequestSource::ProjectSettings => Ok(AgentSource::Project),
        AgentDeleteRequestSource::LocalSettings => Err(unsupported_scope("localSettings")),
        AgentDeleteRequestSource::AdditionalSettings => {
            Err(unsupported_scope("additionalSettings"))
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/http/tests.rs"]
mod tests;
