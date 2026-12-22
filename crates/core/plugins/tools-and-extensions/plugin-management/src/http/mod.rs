//! 目录型 Agent 插件管理的 HTTP 边界，与 `core-openapi` 中的 OpenAPI 契约对齐：
//!
//! GET    /api/v2/plugin                                  已安装插件（`plugin.list`）
//! GET    /api/v2/plugin/{pluginId}                       插件详情（`plugin.detail`）
//! POST   /api/v2/plugin/add                              安装（`plugin.add`）
//! DELETE /api/v2/plugin/{pluginId}                       卸载（`plugin.remove`）
//! GET    /api/v2/marketplaces                            市场列表（`marketplace.list`）
//! POST   /api/v2/marketplaces                            登记市场（`marketplace.add`）
//! GET    /api/v2/marketplaces/{marketplaceName}          市场详情（`marketplace.detail`）
//! DELETE /api/v2/marketplaces/{marketplaceName}          移除市场（`marketplace.remove`）
//! GET    /api/v2/marketplaces/{marketplaceName}/plugins/{pluginName}
//!                                                      市场里的插件（`marketplace.plugin.detail`）
//! POST   /api/v2/marketplaces/{marketplaceName}/refresh  刷新市场（`marketplace.refresh`）
//!
//! 另有两条 TUI 的插件面板依赖、契约里没有定义的路由，请求和响应的形状取自
//! TUI 的设计：
//!
//! POST   /api/v2/plugin/enable                           启用或禁用（`plugin.enable`）
//! PATCH  /api/v2/marketplaces/{marketplaceName}/auto-update
//!                                                      自动更新的开关（`marketplace.auto_update`）
//!
//! 插件的标识是 `名称@市场`；路径里也可以只写名称，这时在已安装的插件里查找，
//! 结果唯一时才成功。请求里的 `directory` 是客户端的项目目录：项目级和项目
//! 本地的安装只对它所属的项目可见。`workspace` 参数没有对应的实现，带上它
//! 返回 400。v1 没有插件的操作。
//!
//! 名为 `add` 或 `enable` 的插件无法通过详情和卸载的路径访问，因为静态路径
//! 优先于路径参数。

use agent_plugin_http::{
    ApiError, ApiErrorCode, DeclaredRoute, HttpRegistrar, Json, Method, Path, Query,
};
use axum::{
    body::Bytes,
    extract::Extension,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::marketplace::{
    MarketplaceAddBody, MarketplaceAutoUpdateRequest, MarketplaceDetailPath,
    MarketplacePluginDetailPath, MarketplaceRefreshPath, MarketplaceRemovePath,
};
use core_wire::requests::plugin::PluginEnableRequest;
use core_wire::responses::marketplace::{
    MarketplaceAddResponse, MarketplaceAutoUpdateResponse, MarketplaceDetail,
    MarketplaceDetailResponse, MarketplaceListResponse, MarketplaceOwner, MarketplacePluginDetail,
    MarketplacePluginDetailAuthor, MarketplacePluginDetailResponse, MarketplacePluginSummary,
    MarketplaceRefreshResponse, MarketplaceRemoveResponse, MarketplaceSourceSummary,
    MarketplaceSummary, PluginSourceSummary,
};
use core_wire::responses::plugin::PluginEnableResponse;
use extension_management_contracts::requests::plugin::{
    PluginAddBody, PluginAddRequestScope, PluginDetailPath, PluginDetailQuery,
    PluginDetailQueryScope, PluginListQuery, PluginListQueryScope, PluginListQueryStatus,
    PluginRemovePath, PluginRemoveQuery, PluginRemoveQueryScope,
};
use extension_management_contracts::responses::plugin::{
    PluginAddResponse, PluginComponents, PluginDetailResponse, PluginDetailResponseAuthor,
    PluginDetailResponseAuthorVariant1, PluginListItem, PluginRemoveResponse,
};
use plugin_management_contracts::{
    AddMarketplaceRequest, EnabledReport, InstallRequest, MarketplaceSource, PluginAuthor,
    PluginDetail, PluginError, PluginListFilter, PluginManagementService, PluginScope,
    PluginStatus, RemoveRequest, SetEnabledRequest, TextOrStructure,
};
// 领域里的组件清单与接口的传输类型同名，这里给领域类型起一个别名。
use plugin_management_contracts::PluginComponents as PluginComponentList;
use std::{io, path::PathBuf};

/// 请求在到达插件管理之前被拒绝时的响应。
type Rejected = Box<Response>;

/// 插件管理接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/plugin",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/plugin/add",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/plugin/enable",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/plugin/{pluginId}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v2/plugin/{pluginId}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/marketplaces",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/marketplaces",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/marketplaces/{marketplaceName}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v2/marketplaces/{marketplaceName}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/marketplaces/{marketplaceName}/plugins/{pluginName}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/marketplaces/{marketplaceName}/refresh",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
    DeclaredRoute {
        method: Method::PATCH,
        path: "/api/v2/marketplaces/{marketplaceName}/auto-update",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
];

/// 一个已激活代次的插件管理服务，随路由闭包共享。
#[derive(Clone)]
struct HttpState {
    service: PluginManagementService,
}

/// 未经授权的响应。`ApiError` 转换为响应时自带 `WWW-Authenticate` 头。
fn unauthorized() -> Response {
    api_error(
        StatusCode::UNAUTHORIZED,
        ApiErrorCode::Unauthorized,
        "Bearer token required",
    )
}

/// 由类别和说明文字组成一个错误响应。`ApiError::new` 只在类别与状态码
/// 不匹配时返回错误，这里给出的组合都在允许的范围之内。
fn api_error(status: StatusCode, code: ApiErrorCode, message: impl Into<String>) -> Response {
    ApiError::new(status, code, message)
        .unwrap_or_else(|invalid| ApiError::internal(invalid.to_string()))
        .into_response()
}

/// `403`：契约要求根令牌的操作，只有本机启动器的身份可以调用。
fn root_token_required() -> Response {
    ApiError::new(
        StatusCode::FORBIDDEN,
        ApiErrorCode::Forbidden,
        "the local launcher token is required",
    )
    .expect("forbidden is a valid status and code")
    // 具体的原因放在 `error_code` 里，与改动前的错误码一致。
    .with_error_code("auth.root_token_required")
    .into_response()
}

/// 读端点接受任何已鉴别的调用者：启动器，或者带 read 作用域的设备令牌。
fn require_read(principal: Option<RequestPrincipal>) -> Result<(), Response> {
    principal.map(|_| ()).ok_or_else(unauthorized)
}

/// 契约要求根令牌的操作：只有本机启动器的身份可以调用，设备令牌返回 403。
fn require_root(principal: Option<RequestPrincipal>) -> Result<(), Response> {
    match principal {
        Some(RequestPrincipal::Launcher) => Ok(()),
        Some(RequestPrincipal::Device { .. }) => Err(root_token_required()),
        None => Err(unauthorized()),
    }
}

fn validation(message: impl Into<String>) -> Response {
    ApiError::invalid_request("validation", message).into_response()
}

fn marketplace_failure(error: PluginError) -> Response {
    match error {
        PluginError::NotFound(message) => {
            ApiError::not_found("marketplace.not_found", format!("{message} not found"))
                .into_response()
        }
        PluginError::Invalid(field, reason) => {
            ApiError::validation_error("marketplace.invalid_request", &field, &reason, &[])
                .into_response()
        }
        other => failure(other),
    }
}

/// 插件管理没有完成操作的原因对应的响应。
fn failure(error: PluginError) -> Response {
    // 先取出说明文字，再按错误的原因选择状态码和类别。
    let message = error.to_string();
    let (status, code, reason) = match &error {
        PluginError::NotFound(_) => (StatusCode::NOT_FOUND, ApiErrorCode::NotFound, "not_found"),
        PluginError::Invalid(_, _) => (
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidRequest,
            "validation",
        ),
        PluginError::Conflict(_) => (StatusCode::CONFLICT, ApiErrorCode::Conflict, "conflict"),
        PluginError::PermissionDenied(_) => (
            StatusCode::FORBIDDEN,
            ApiErrorCode::Forbidden,
            "permission_denied",
        ),
        PluginError::Unsupported(_) => (
            StatusCode::BAD_REQUEST,
            ApiErrorCode::UnsupportedFeature,
            "unsupported",
        ),
        PluginError::Unavailable(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            ApiErrorCode::ServiceUnavailable,
            "unavailable",
        ),
    };
    ApiError::new(status, code, message)
        .unwrap_or_else(|invalid| ApiError::internal(invalid.to_string()))
        // 具体的原因放在 `error_code` 里，客户端按它区分不同的情形。
        .with_error_code(reason)
        .into_response()
}

/// 按契约解析请求体。请求体缺失、不是 JSON 或者形状不符合契约时，统一返回
/// 带错误码的 400。
fn parse_body<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, Rejected> {
    serde_json::from_slice(body).map_err(|error| {
        Box::new(validation(format!(
            "the request body does not match the contract: {error}"
        )))
    })
}

/// 请求里的项目目录。空字符串等同于没有给出。`workspace` 没有对应的实现。
fn project_directory(
    directory: Option<&str>,
    workspace: bool,
) -> Result<Option<PathBuf>, Rejected> {
    if workspace {
        return Err(Box::new(validation(
            "workspace is not supported; pass the project directory in \"directory\"",
        )));
    }
    Ok(directory
        .map(str::trim)
        .filter(|directory| !directory.is_empty())
        .map(PathBuf::from))
}

/// 插件标识既可以写成 `名称@市场`也可以只写名称，但不能为空。
fn plugin_id(plugin_id: &str) -> Result<String, Rejected> {
    let trimmed = plugin_id.trim();
    if trimmed.is_empty() {
        Err(Box::new(validation("pluginId is required")))
    } else {
        Ok(trimmed.to_owned())
    }
}

fn display(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn item(plugin: &plugin_management_contracts::InstalledPlugin) -> PluginListItem {
    PluginListItem {
        id: plugin.id.clone(),
        name: Some(plugin.name.clone()),
        // 内置插件不属于任何市场。
        marketplace_name: (!plugin.is_builtin).then(|| plugin.marketplace.clone()),
        version: plugin.version.clone(),
        scope: plugin.scope.as_str().to_owned(),
        enabled: plugin.enabled,
        is_builtin: Some(plugin.is_builtin),
        install_path: display(&plugin.install_path),
        installed_at: plugin.installed_at.clone(),
        last_updated: plugin.last_updated.clone(),
        project_path: plugin.project_path.as_deref().map(display),
        mcp_servers: (!plugin.mcp_servers.is_empty()).then(|| plugin.mcp_servers.clone()),
        errors: (!plugin.errors.is_empty()).then(|| plugin.errors.clone()),
    }
}

fn components(components: &PluginComponentList) -> PluginComponents {
    PluginComponents {
        skills: components.skills.clone(),
        hooks: components.hooks.clone(),
        mcp_servers: components.mcp_servers.clone(),
        commands: components.commands.clone(),
        agents: components.agents.clone(),
        output_styles: components.output_styles.clone(),
        workflows: components.workflows.clone(),
    }
}

fn author(author: &PluginAuthor) -> PluginDetailResponseAuthor {
    match author {
        PluginAuthor::Person { name, email, url } => {
            PluginDetailResponseAuthor::Variant1(PluginDetailResponseAuthorVariant1 {
                name: name.clone(),
                email: email.clone(),
                url: url.clone(),
            })
        }
        PluginAuthor::Name(name) => PluginDetailResponseAuthor::Variant2(name.clone()),
    }
}

fn detail_of(detail: &PluginDetail) -> PluginDetailResponse {
    let installed = &detail.installed;
    PluginDetailResponse {
        id: installed.id.clone(),
        name: Some(installed.name.clone()),
        version: installed.version.clone(),
        description: detail.description.clone(),
        author: detail.author.as_ref().map(author),
        scope: installed.scope.as_str().to_owned(),
        enabled: installed.enabled,
        is_builtin: Some(installed.is_builtin),
        install_path: display(&installed.install_path),
        installed_at: installed.installed_at.clone(),
        last_updated: installed.last_updated.clone(),
        project_path: installed.project_path.as_deref().map(display),
        git_commit_sha: detail.git_commit_sha.clone(),
        mcp_servers: (!installed.mcp_servers.is_empty()).then(|| installed.mcp_servers.clone()),
        components: components(&detail.components),
        errors: (!installed.errors.is_empty()).then(|| installed.errors.clone()),
    }
}

fn enabled_message(report: &EnabledReport) -> String {
    let state = if report.enabled {
        "enabled"
    } else {
        "disabled"
    };
    if report.reverse_dependents.is_empty() {
        format!("{} {state} at {} scope", report.id, report.scope.as_str())
    } else {
        format!(
            "{} {state} at {} scope; these enabled plugins depend on it: {}",
            report.id,
            report.scope.as_str(),
            report.reverse_dependents.join(", ")
        )
    }
}

fn source_summary(source: &MarketplaceSource) -> MarketplaceSourceSummary {
    MarketplaceSourceSummary {
        source: source.source.clone(),
        url: source.url.clone(),
        repo: source.repo.clone(),
        field_ref: None,
        path: source.path.clone(),
        package: None,
        sparse_paths: None,
        host_pattern: None,
        path_pattern: None,
        name: None,
    }
}

fn owner(owner: &plugin_management_contracts::Owner) -> MarketplaceOwner {
    let (url, email) = match owner {
        plugin_management_contracts::Owner::Person { url, email, .. } => {
            (url.clone(), email.clone())
        }
        plugin_management_contracts::Owner::Name(_) => (None, None),
    };
    MarketplaceOwner {
        name: owner.name().to_owned(),
        url,
        email,
    }
}

/// 标签是字符串数组时原样返回，其他写法不返回。
fn tags(tags: &Option<serde_json::Value>) -> Option<Vec<String>> {
    tags.as_ref().and_then(|tags| {
        tags.as_array().map(|tags| {
            tags.iter()
                .filter_map(|tag| tag.as_str().map(str::to_owned))
                .collect()
        })
    })
}

fn repository(repository: &Option<TextOrStructure>) -> Option<String> {
    match repository {
        Some(TextOrStructure::Text(text)) => Some(text.clone()),
        Some(TextOrStructure::Structure(value)) => value
            .get("url")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        None => None,
    }
}

fn plugin_source(
    name: &str,
    source: &Option<plugin_management_contracts::PluginSource>,
) -> PluginSourceSummary {
    use plugin_management_contracts::PluginSource;
    let mut summary = PluginSourceSummary {
        source: String::new(),
        package: None,
        version: None,
        registry: None,
        url: None,
        repo: None,
        field_ref: None,
        sha: None,
        path: None,
    };
    match source {
        // 条目没有声明来源时，插件在市场目录的 `plugins/<名称>` 下。
        None => {
            summary.source = "directory".to_owned();
            summary.path = Some(format!("plugins/{name}"));
        }
        Some(PluginSource::Relative(path)) => {
            summary.source = "directory".to_owned();
            summary.path = Some(path.clone());
        }
        Some(PluginSource::Described {
            source: kind,
            path,
            url,
            repo,
            reference,
            sha,
            package,
            version,
            registry,
        }) => {
            summary.source = kind.clone();
            summary.path = path.clone();
            summary.url = url.clone();
            summary.repo = repo.clone();
            summary.field_ref = reference.clone();
            summary.sha = sha.clone();
            summary.package = package.clone();
            summary.version = version.clone();
            summary.registry = registry.clone();
        }
    }
    summary
}

impl HttpState {
    /// `GET /api/v2/plugin`（`plugin.list`）。
    async fn list(&self, principal: Option<RequestPrincipal>, query: PluginListQuery) -> Response {
        if let Err(response) = require_read(principal) {
            return response;
        }
        let directory =
            match project_directory(query.directory.as_deref(), query.workspace.is_some()) {
                Ok(directory) => directory,
                Err(response) => return *response,
            };
        // 目前没有安装到额外目录这一层的插件。
        if matches!(query.scope, Some(PluginListQueryScope::Additional)) {
            return Json(Vec::<PluginListItem>::new()).into_response();
        }
        let filter = PluginListFilter {
            search: query.search,
            scope: query.scope.map(|scope| match scope {
                PluginListQueryScope::User => PluginScope::User,
                PluginListQueryScope::Project => PluginScope::Project,
                PluginListQueryScope::Local => PluginScope::Local,
                PluginListQueryScope::Managed => PluginScope::Managed,
                PluginListQueryScope::Additional => PluginScope::User,
            }),
            status: query.status.map(|status| match status {
                PluginListQueryStatus::Enabled => PluginStatus::Enabled,
                PluginListQueryStatus::Disabled => PluginStatus::Disabled,
                PluginListQueryStatus::Failed => PluginStatus::Failed,
            }),
            builtin: query.builtin,
        };
        match self.service.list(directory.as_deref(), &filter).await {
            Ok(plugins) => Json(plugins.iter().map(item).collect::<Vec<_>>()).into_response(),
            Err(error) => failure(error),
        }
    }

    /// `GET /api/v2/plugin/{pluginId}`（`plugin.detail`）。
    async fn detail(
        &self,
        principal: Option<RequestPrincipal>,
        path: PluginDetailPath,
        query: PluginDetailQuery,
    ) -> Response {
        if let Err(response) = require_read(principal) {
            return response;
        }
        let directory =
            match project_directory(query.directory.as_deref(), query.workspace.is_some()) {
                Ok(directory) => directory,
                Err(response) => return *response,
            };
        let Ok(plugin_id) = plugin_id(&path.plugin_id) else {
            return validation("pluginId is required");
        };
        let scope = query.scope.map(|scope| match scope {
            PluginDetailQueryScope::User => PluginScope::User,
            PluginDetailQueryScope::Project => PluginScope::Project,
            PluginDetailQueryScope::Local => PluginScope::Local,
        });
        match self
            .service
            .detail(&plugin_id, scope, directory.as_deref())
            .await
        {
            Ok(detail) => Json(detail_of(&detail)).into_response(),
            Err(PluginError::NotFound(_)) => {
                ApiError::not_found("not_found", "Plugin not found").into_response()
            }
            Err(error) => failure(error),
        }
    }

    /// `POST /api/v2/plugin/add`（`plugin.add`）。
    async fn add(&self, principal: Option<RequestPrincipal>, body: Bytes) -> Response {
        if let Err(response) = require_root(principal) {
            return response;
        }
        let Ok(body) = parse_body::<PluginAddBody>(&body) else {
            return validation("the request body does not match the contract");
        };
        let directory = match project_directory(body.directory.as_deref(), body.workspace.is_some())
        {
            Ok(directory) => directory,
            Err(response) => return *response,
        };
        let Ok(plugin_id) = plugin_id(&body.plugin_id) else {
            return validation("pluginId is required");
        };
        let request = InstallRequest {
            plugin_id,
            marketplace: body.marketplace_id,
            version: body.version,
            scope: body
                .scope
                .map(|scope| match scope {
                    PluginAddRequestScope::User => PluginScope::User,
                    PluginAddRequestScope::Project => PluginScope::Project,
                    PluginAddRequestScope::Local => PluginScope::Local,
                })
                .unwrap_or(PluginScope::User),
            directory,
        };
        match self.service.install(&request).await {
            Ok(report) => {
                let action = match report.previous_version {
                    Some(previous) => format!("updated from {previous} to {}", report.version),
                    None => format!("version {} installed", report.version),
                };
                Json(PluginAddResponse {
                    success: true,
                    message: Some(format!(
                        "{} {action} at {} scope",
                        report.id,
                        report.scope.as_str()
                    )),
                    version: Some(report.version),
                })
                .into_response()
            }
            Err(error) => failure(error),
        }
    }

    /// `DELETE /api/v2/plugin/{pluginId}`（`plugin.remove`）。
    async fn remove(
        &self,
        principal: Option<RequestPrincipal>,
        path: PluginRemovePath,
        query: PluginRemoveQuery,
    ) -> Response {
        if let Err(response) = require_root(principal) {
            return response;
        }
        let directory =
            match project_directory(query.directory.as_deref(), query.workspace.is_some()) {
                Ok(directory) => directory,
                Err(response) => return *response,
            };
        let Ok(plugin_id) = plugin_id(&path.plugin_id) else {
            return validation("pluginId is required");
        };
        let request = RemoveRequest {
            plugin_id,
            scope: query.scope.map(|scope| match scope {
                PluginRemoveQueryScope::User => PluginScope::User,
                PluginRemoveQueryScope::Project => PluginScope::Project,
                PluginRemoveQueryScope::Local => PluginScope::Local,
            }),
            keep_data: query.keep_data.unwrap_or(false),
            directory,
        };
        match self.service.remove(&request).await {
            Ok(report) => {
                let data = if report.kept_data {
                    "; plugin data kept"
                } else {
                    ""
                };
                Json(PluginRemoveResponse {
                    success: true,
                    message: format!(
                        "{} uninstalled from {} scope{data}",
                        report.id,
                        report.scope.as_str()
                    ),
                })
                .into_response()
            }
            Err(error) => failure(error),
        }
    }

    /// `POST /api/v2/plugin/enable`：启用或禁用一个插件。
    async fn enable(&self, principal: Option<RequestPrincipal>, body: Bytes) -> Response {
        if let Err(response) = require_root(principal) {
            return response;
        }
        let Some(body) = enable_request(&body) else {
            return validation("the request body does not match the contract");
        };
        let Ok(plugin_id) = plugin_id(&body.plugin_id) else {
            return validation("pluginId is required");
        };
        let request = SetEnabledRequest {
            plugin_id,
            enabled: body.enabled,
            directory: body.directory.map(PathBuf::from),
        };
        match self.service.set_enabled(&request).await {
            Ok(report) => Json(PluginEnableResponse {
                success: true,
                message: enabled_message(&report),
                plugin_id: Some(report.id),
                scope: Some(report.scope.as_str().to_owned()),
                reverse_dependents: Some(report.reverse_dependents),
            })
            .into_response(),
            Err(error) => failure(error),
        }
    }

    /// `GET /api/v2/marketplaces`（`marketplace.list`）。
    async fn list_marketplaces(&self, principal: Option<RequestPrincipal>) -> Response {
        if let Err(response) = require_read(principal) {
            return response;
        }
        match self.service.marketplaces().await {
            Ok(marketplaces) => {
                let marketplaces: Vec<MarketplaceSummary> = marketplaces
                    .iter()
                    .map(|marketplace| MarketplaceSummary {
                        name: marketplace.name.clone(),
                        source: source_summary(&marketplace.source),
                        install_location: display(&marketplace.install_location),
                        last_updated: marketplace.last_updated.clone().unwrap_or_default(),
                        auto_update: Some(marketplace.auto_update),
                    })
                    .collect();
                let total = marketplaces.len() as f64;
                Json(MarketplaceListResponse {
                    success: true,
                    total,
                    marketplaces,
                })
                .into_response()
            }
            Err(error) => marketplace_failure(error),
        }
    }

    /// `GET /api/v2/marketplaces/{marketplaceName}`（`marketplace.detail`）。
    async fn marketplace_detail(
        &self,
        principal: Option<RequestPrincipal>,
        path: MarketplaceDetailPath,
    ) -> Response {
        if let Err(response) = require_read(principal) {
            return response;
        }
        match self.service.marketplace(&path.marketplace_name).await {
            Ok(detail) => Json(MarketplaceDetailResponse {
                success: true,
                marketplace: MarketplaceDetail {
                    name: detail.name.clone(),
                    owner: detail.owner.as_ref().map(owner),
                    description: detail.description.clone(),
                    version: detail.version.clone(),
                    auto_update: Some(detail.auto_update),
                    last_updated: detail.last_updated.clone().unwrap_or_default(),
                    plugins: detail
                        .plugins
                        .iter()
                        .map(|entry| MarketplacePluginSummary {
                            name: entry.name.clone(),
                            description: entry.description.clone(),
                            version: entry.version.clone(),
                            category: entry.category.clone(),
                            tags: tags(&entry.tags),
                        })
                        .collect(),
                },
            })
            .into_response(),
            Err(error) => marketplace_failure(error),
        }
    }

    /// `GET /api/v2/marketplaces/{marketplaceName}/plugins/{pluginName}`
    /// （`marketplace.plugin.detail`）。
    async fn marketplace_plugin(
        &self,
        principal: Option<RequestPrincipal>,
        path: MarketplacePluginDetailPath,
    ) -> Response {
        if let Err(response) = require_read(principal) {
            return response;
        }
        match self
            .service
            .marketplace_plugin(&path.marketplace_name, &path.plugin_name)
            .await
        {
            Ok(plugin) => {
                let entry = &plugin.entry;
                let dependencies: Vec<String> = entry
                    .dependencies
                    .iter()
                    .map(|dependency| match dependency.marketplace() {
                        Some(marketplace) => format!("{}@{marketplace}", dependency.name()),
                        None => dependency.name().to_owned(),
                    })
                    .collect();
                let (url, email) = match entry.author.as_ref() {
                    Some(PluginAuthor::Person { url, email, .. }) => (url.clone(), email.clone()),
                    _ => (None, None),
                };
                Json(MarketplacePluginDetailResponse {
                    success: true,
                    plugin: MarketplacePluginDetail {
                        name: entry.name.clone(),
                        description: entry.description.clone(),
                        version: entry.version.clone(),
                        category: entry.category.clone(),
                        tags: tags(&entry.tags),
                        source: plugin_source(&entry.name, &entry.source),
                        strict: entry.strict,
                        author: entry
                            .author
                            .as_ref()
                            .map(|author| MarketplacePluginDetailAuthor {
                                name: author.name().to_owned(),
                                url,
                                email,
                            }),
                        keywords: (!entry.keywords.is_empty()).then(|| entry.keywords.clone()),
                        dependencies: (!dependencies.is_empty()).then_some(dependencies),
                        homepage: entry.homepage.clone(),
                        repository: repository(&entry.repository),
                        license: entry.license.clone(),
                    },
                })
                .into_response()
            }
            Err(PluginError::NotFound(_)) => ApiError::not_found(
                "marketplace.not_found",
                format!(
                    "Plugin {} or marketplace {} not found",
                    path.plugin_name, path.marketplace_name
                ),
            )
            .into_response(),
            Err(error) => marketplace_failure(error),
        }
    }

    /// `POST /api/v2/marketplaces`（`marketplace.add`）。目前只支持指向本地目录
    /// 或者 `marketplace.json` 文件的来源。
    async fn add_marketplace(&self, principal: Option<RequestPrincipal>, body: Bytes) -> Response {
        if let Err(response) = require_root(principal) {
            return response;
        }
        let Ok(body) = parse_body::<MarketplaceAddBody>(&body) else {
            return ApiError::invalid_request(
                "marketplace.invalid_request",
                "the request body does not match the contract",
            )
            .into_response();
        };
        // 市场登记在用户级，与项目无关。相对路径按服务的工作目录解析。
        let request = AddMarketplaceRequest {
            source: body.source,
            directory: None,
        };
        match self.service.add_marketplace(&request).await {
            Ok(added) => Json(MarketplaceAddResponse {
                success: true,
                marketplace_name: added.name,
                already_materialized: added.already_materialized,
            })
            .into_response(),
            Err(error) => marketplace_failure(error),
        }
    }

    /// `DELETE /api/v2/marketplaces/{marketplaceName}`（`marketplace.remove`）。
    /// 从这个市场安装的插件随之卸载。
    async fn remove_marketplace(
        &self,
        principal: Option<RequestPrincipal>,
        path: MarketplaceRemovePath,
    ) -> Response {
        if let Err(response) = require_root(principal) {
            return response;
        }
        match self
            .service
            .remove_marketplace(&path.marketplace_name)
            .await
        {
            Ok(removed) => Json(MarketplaceRemoveResponse {
                success: true,
                message: format!(
                    "marketplace {} removed with {} installed plugin(s)",
                    removed.name,
                    removed.removed_plugins.len()
                ),
            })
            .into_response(),
            Err(error) => marketplace_failure(error),
        }
    }

    /// `POST /api/v2/marketplaces/{marketplaceName}/refresh`
    /// （`marketplace.refresh`）。
    async fn refresh_marketplace(
        &self,
        principal: Option<RequestPrincipal>,
        path: MarketplaceRefreshPath,
    ) -> Response {
        if let Err(response) = require_root(principal) {
            return response;
        }
        match self
            .service
            .refresh_marketplace(&path.marketplace_name)
            .await
        {
            Ok(refreshed) => Json(MarketplaceRefreshResponse {
                success: true,
                message: format!("marketplace {} refreshed", refreshed.name),
            })
            .into_response(),
            Err(error) => marketplace_failure(error),
        }
    }

    /// `PATCH /api/v2/marketplaces/{marketplaceName}/auto-update`：设置市场是否
    /// 自动更新。这里只保存开关，自动更新本身由升级模块负责。
    async fn marketplace_auto_update(
        &self,
        principal: Option<RequestPrincipal>,
        path: MarketplaceDetailPath,
        body: Bytes,
    ) -> Response {
        if let Err(response) = require_root(principal) {
            return response;
        }
        let Ok(body) = parse_body::<MarketplaceAutoUpdateRequest>(&body) else {
            return ApiError::invalid_request(
                "marketplace.invalid_request",
                "the request body does not match the contract",
            )
            .into_response();
        };
        match self
            .service
            .set_marketplace_auto_update(&path.marketplace_name, body.auto_update)
            .await
        {
            Ok(()) => {
                let state = if body.auto_update {
                    "enabled"
                } else {
                    "disabled"
                };
                Json(MarketplaceAutoUpdateResponse {
                    success: true,
                    message: format!(
                        "automatic updates {state} for marketplace {}",
                        path.marketplace_name
                    ),
                })
                .into_response()
            }
            Err(error) => marketplace_failure(error),
        }
    }
}

/// 旧客户端允许 directory 为 null，也可能附带未使用的 scope、workspace。
/// 只在标准请求解码失败时按旧规则读取三个业务字段。
fn enable_request(bytes: &[u8]) -> Option<PluginEnableRequest> {
    if let Ok(request) = serde_json::from_slice(bytes) {
        return Some(request);
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct LegacyEnable {
        plugin_id: String,
        enabled: bool,
        directory: Option<String>,
    }
    let legacy: LegacyEnable = serde_json::from_slice(bytes).ok()?;
    Some(PluginEnableRequest {
        plugin_id: legacy.plugin_id,
        enabled: legacy.enabled,
        directory: legacy.directory,
        scope: None,
        workspace: None,
        additional_properties: Default::default(),
    })
}

/// 为当前代次登记全部插件管理路由。任何一条登记失败都会阻止插件激活。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    service: PluginManagementService,
) -> io::Result<()> {
    let state = HttpState { service };

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/plugin",
        move |principal: Option<Extension<RequestPrincipal>>,
              Query(query): Query<PluginListQuery>| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .list(principal.map(|Extension(principal)| principal), query)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/plugin/add",
        move |principal: Option<Extension<RequestPrincipal>>, body: Bytes| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .add(principal.map(|Extension(principal)| principal), body)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/plugin/enable",
        move |principal: Option<Extension<RequestPrincipal>>, body: Bytes| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .enable(principal.map(|Extension(principal)| principal), body)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/plugin/{pluginId}",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<PluginDetailPath>,
              Query(query): Query<PluginDetailQuery>| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .detail(principal.map(|Extension(principal)| principal), path, query)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::DELETE,
        "/api/v2/plugin/{pluginId}",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<PluginRemovePath>,
              Query(query): Query<PluginRemoveQuery>| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .remove(principal.map(|Extension(principal)| principal), path, query)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/marketplaces",
        move |principal: Option<Extension<RequestPrincipal>>| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .list_marketplaces(principal.map(|Extension(principal)| principal))
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/marketplaces",
        move |principal: Option<Extension<RequestPrincipal>>, body: Bytes| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .add_marketplace(principal.map(|Extension(principal)| principal), body)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/marketplaces/{marketplaceName}",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<MarketplaceDetailPath>| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .marketplace_detail(principal.map(|Extension(principal)| principal), path)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::DELETE,
        "/api/v2/marketplaces/{marketplaceName}",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<MarketplaceRemovePath>| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .remove_marketplace(principal.map(|Extension(principal)| principal), path)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/marketplaces/{marketplaceName}/plugins/{pluginName}",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<MarketplacePluginDetailPath>| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .marketplace_plugin(principal.map(|Extension(principal)| principal), path)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/marketplaces/{marketplaceName}/refresh",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<MarketplaceRefreshPath>| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .refresh_marketplace(principal.map(|Extension(principal)| principal), path)
                    .await
            }
        },
    )?;

    let plugins = state.clone();
    registrar.register(
        ctx,
        Method::PATCH,
        "/api/v2/marketplaces/{marketplaceName}/auto-update",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(path): Path<MarketplaceDetailPath>,
              body: Bytes| {
            let plugins = plugins.clone();
            async move {
                plugins
                    .marketplace_auto_update(
                        principal.map(|Extension(principal)| principal),
                        path,
                        body,
                    )
                    .await
            }
        },
    )?;

    Ok(())
}
