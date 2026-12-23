//! `/workspaces` 与 `/find/file` 的 HTTP 接口，对应契约 `workspaces.create`、
//! `workspaces.list`、`workspaces.get` 与 `find.files`；V1 与 V2 路径相同处理。工作目录信任的四个接口（按目录的 `workspaces.trust.query`、`workspaces.trust.update`，按标识的 `workspaces.trust.get`、`workspaces.trust.set`）只在 V2 路径上提供。
//!
//! 协议逻辑全部在 [`WorkspaceService`] 中实现，这里只做协议转换：入参和出参直接使用契约
//! 类型，校验契约未表达的字段约束，并把服务错误映射为带状态码和错误码的响应。

use crate::{
    find::{DEFAULT_LIMIT, FindGuard, FindRequest, MAX_LIMIT},
    workspace::{WorkspaceError, WorkspaceService},
};
use agent_plugin_http::{
    ApiError, HttpRegistrar, Json, Method, OriginalUri, Path, Query, RequestDirectory,
};
use cordis_plugin_sdk::PluginRunContext;
use core_wire::requests::find::{FindFilesQuery, FindFilesQueryType};
use core_wire::requests::workspace::{
    WorkspacesCreateBody, WorkspacesGetPath, WorkspacesListQuery, WorkspacesTrustGetPath,
    WorkspacesTrustQuery, WorkspacesTrustSetBody, WorkspacesTrustSetPath,
    WorkspacesTrustUpdateBody,
};
use core_wire::responses::find::FindFilesResponse200;
use core_wire::responses::workspace::{Workspace, WorkspacePage};
use std::io;

/// `find.files` 的路径，不含版本前缀。
const FIND_FILES_PATH: &str = "/find/file";

/// 请求的 URI 类型。`OriginalUri` 解引用到它；本 crate 不直接依赖 axum。
type Uri = <OriginalUri as std::ops::Deref>::Target;

/// 协议版本前缀。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// 为当前代次登记 Workspace 的三个接口（V1 与 V2 各一份）和信任的四个接口（仅 V2）。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    service: WorkspaceService,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let collection = format!("{prefix}/workspaces");
        let item = format!("{prefix}/workspaces/{{workspaceId}}");

        let creating = service.clone();
        registrar.register(
            ctx,
            Method::POST,
            &collection,
            move |Json(body): Json<WorkspacesCreateBody>| {
                let creating = creating.clone();
                async move { create(&creating, body).await }
            },
        )?;

        let listing = service.clone();
        registrar.register(
            ctx,
            Method::GET,
            &collection,
            move |Query(query): Query<WorkspacesListQuery>| {
                let listing = listing.clone();
                async move { list(&listing, query).await }
            },
        )?;

        let reading = service.clone();
        registrar.register(
            ctx,
            Method::GET,
            &item,
            move |Path(path): Path<WorkspacesGetPath>| {
                let reading = reading.clone();
                async move { get(&reading, path).await }
            },
        )?;
    }
    // 信任接口按目录操作（公开契约），以及按 Workspace 标识操作（内部契约）。
    let trust = "/api/v2/workspaces/trust";
    let workspace_trust = "/api/v2/workspaces/{workspaceId}/trust";

    let querying = service.clone();
    registrar.register(
        ctx,
        Method::GET,
        trust,
        move |Query(query): Query<WorkspacesTrustQuery>| {
            let querying = querying.clone();
            async move {
                querying
                    .get_trust(&query.directory)
                    .await
                    .map(Json)
                    .map_err(map_error)
            }
        },
    )?;

    let updating = service.clone();
    registrar.register(
        ctx,
        Method::POST,
        trust,
        move |Json(body): Json<WorkspacesTrustUpdateBody>| {
            let updating = updating.clone();
            async move {
                updating
                    .set_trust(&body.directory, body.trusted)
                    .await
                    .map(Json)
                    .map_err(map_error)
            }
        },
    )?;

    let reading_trust = service.clone();
    registrar.register(
        ctx,
        Method::GET,
        workspace_trust,
        move |Path(path): Path<WorkspacesTrustGetPath>| {
            let reading_trust = reading_trust.clone();
            async move {
                reading_trust
                    .get_workspace_trust(&path.workspace_id)
                    .await
                    .map(Json)
                    .map_err(map_error)
            }
        },
    )?;

    let setting_trust = service.clone();
    registrar.register(
        ctx,
        Method::POST,
        workspace_trust,
        move |Path(path): Path<WorkspacesTrustSetPath>,
              Json(body): Json<WorkspacesTrustSetBody>| {
            let setting_trust = setting_trust.clone();
            async move {
                setting_trust
                    .set_workspace_trust(&path.workspace_id, body.trusted)
                    .await
                    .map(Json)
                    .map_err(map_error)
            }
        },
    )?;
    Ok(())
}
/// `POST /workspaces`。
async fn create(
    service: &WorkspaceService,
    body: WorkspacesCreateBody,
) -> Result<Json<Workspace>, ApiError> {
    Ok(Json(
        service.create_workspace(&body).await.map_err(map_error)?,
    ))
}

/// `GET /workspaces`。
async fn list(
    service: &WorkspaceService,
    query: WorkspacesListQuery,
) -> Result<Json<WorkspacePage>, ApiError> {
    Ok(Json(
        service
            .list_workspaces(Some(&query))
            .await
            .map_err(map_error)?,
    ))
}

/// `GET /workspaces/{workspaceId}`。
async fn get(
    service: &WorkspaceService,
    path: WorkspacesGetPath,
) -> Result<Json<Workspace>, ApiError> {
    Ok(Json(
        service
            .get_workspace(&path.workspace_id)
            .await
            .map_err(map_error)?,
    ))
}

fn map_error(error: WorkspaceError) -> ApiError {
    match error {
        WorkspaceError::NotDirectory | WorkspaceError::UnresolvablePath => {
            ApiError::validation_error(
                "workspace.invalid_directory",
                "cwd",
                "cwd must be an existing directory",
                &[],
            )
        }
        WorkspaceError::InvalidQuery => ApiError::validation_error(
            "workspace.invalid_request",
            "limit",
            "limit must be a positive integer",
            &[],
        ),
        WorkspaceError::LimitTooLarge => ApiError::validation_error(
            "workspace.limit_invalid",
            "limit",
            "limit must be between 1 and 1000",
            &[],
        ),
        WorkspaceError::InvalidCursor => ApiError::validation_error(
            "workspace.cursor_invalid",
            "cursor",
            "cursor must be a non-negative integer",
            &[],
        ),
        // 无法解析的标识与查不到的标识对客户端是同一件事：都指向一个不存在的工作区。
        WorkspaceError::InvalidId | WorkspaceError::NotFound => {
            ApiError::not_found("workspace.not_found", "Workspace not found")
        }
        WorkspaceError::Unavailable | WorkspaceError::Rejected => {
            ApiError::internal("Workspace service is unavailable")
        }
    }
}

fn invalid(message: &str) -> ApiError {
    ApiError::invalid_request("workspace.invalid_request", message)
}

/// 为当前代次登记 `find.files`，V1 与 V2 各一份。
pub(crate) fn register_find(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    service: WorkspaceService,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let finding = service.clone();
        registrar.register(
            ctx,
            Method::GET,
            &format!("{prefix}{FIND_FILES_PATH}"),
            move |uri: OriginalUri, directory: RequestDirectory| {
                let finding = finding.clone();
                async move { find(&finding, &uri, directory).await }
            },
        )?;
    }
    Ok(())
}

/// `GET /find/file`。未给出 `directory` 时，宿主解析出的请求工作目录作为默认目录。
async fn find(
    service: &WorkspaceService,
    uri: &OriginalUri,
    directory: RequestDirectory,
) -> Result<Json<FindFilesResponse200>, ApiError> {
    let (query, dirs) = parse(uri)?;
    // 目录搜索尚未实现，与参考实现一致：契约接受 `type=directory`，但不遍历，返回空结果。
    if matches!(query.field_type, Some(FindFilesQueryType::Directory)) {
        return Ok(Json(Vec::new()));
    }
    let limit = match query.limit {
        None => DEFAULT_LIMIT,
        Some(limit) if (1..=MAX_LIMIT as i64).contains(&limit) => limit as usize,
        Some(_) => return Err(invalid("limit must be between 1 and 200")),
    };
    // 请求在检索完成前结束时，守卫被丢弃，遍历随之停止。
    let (_guard, cancelled) = FindGuard::new();
    let paths = service
        .find_files(
            FindRequest {
                directory: query.directory,
                workspace: query.workspace,
                query: query.query,
                dirs,
                limit,
                default_directory: directory.as_path().to_path_buf(),
            },
            cancelled,
        )
        .await
        .map_err(map_find_error)?;
    Ok(Json(paths))
}

/// 解析查询参数并返回全部 `dirs` 的值。
///
/// 契约把 `dirs` 定义为字符串或字符串数组，但重复的查询参数无法经该类型解析。这里先
/// 取出全部 `dirs`，其余参数仍按契约类型解析，未知字段和类型错误照常被拒绝。
fn parse(uri: &OriginalUri) -> Result<(FindFilesQuery, Vec<String>), ApiError> {
    let (filters, rest): (Vec<&str>, Vec<&str>) = uri
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|pair| !pair.is_empty())
        .partition(|pair| parameter_name(pair) == "dirs");
    let dirs = filters
        .iter()
        .map(|filter| decode(filter.split_once('=').map_or("", |(_, value)| value)))
        .collect();
    // 保留其余参数的原始编码，交给契约类型解析。
    let rest = if rest.is_empty() {
        String::new()
    } else {
        format!("?{}", rest.join("&"))
    };
    let parsed = format!("http://host{FIND_FILES_PATH}{rest}")
        .parse::<Uri>()
        .ok()
        .and_then(|rest| Query::<FindFilesQuery>::try_from_uri(&rest).ok())
        .ok_or_else(|| invalid("Invalid query parameters"))?;
    Ok((parsed.0, dirs))
}

/// 参数的名字，即第一个 `=` 之前经过解码的部分。
fn parameter_name(pair: &str) -> String {
    decode(pair.split('=').next().unwrap_or(pair))
}

/// 查询参数值的解码：`+` 表示空格，`%XX` 表示一个字节；无法解码的内容原样保留。
fn decode(value: &str) -> String {
    percent_encoding::percent_decode_str(&value.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

fn map_find_error(error: crate::FindError) -> ApiError {
    use crate::FindError;
    match error {
        FindError::NotDirectory => invalid("directory must be an existing directory"),
        FindError::InvalidId => invalid("invalid workspace id"),
        FindError::WorkspaceNotFound => invalid("workspace not found"),
        FindError::Timeout => ApiError::internal("File search timed out"),
        FindError::Unavailable => ApiError::internal("Workspace service is unavailable"),
        FindError::WalkFailed => ApiError::internal("File search failed"),
    }
}
