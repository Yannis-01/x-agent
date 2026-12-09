//! `/workspaces` 的 HTTP 接口，对应契约 `workspaces.create`、`workspaces.list` 与
//! `workspaces.get`；V1 与 V2 路径相同处理。
//!
//! 协议逻辑全部在 [`WorkspaceService`] 中实现，这里只做协议转换：入参和出参直接使用契约
//! 类型，并把服务错误映射为带状态码和错误码的响应。

use crate::workspace::{WorkspaceError, WorkspaceService};
use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path, Query};
use cordis_plugin_sdk::PluginRunContext;
use core_wire::requests::workspace::{
    WorkspacesCreateBody, WorkspacesGetPath, WorkspacesListQuery,
};
use core_wire::responses::workspace::{Workspace, WorkspacePage};
use std::io;

/// 协议版本前缀。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// 为当前代次登记三个接口，V1 与 V2 各一份。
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
            ApiError::invalid_request(
                "workspace.invalid_directory",
                "Workspace directory is not an existing directory",
            )
        }
        WorkspaceError::InvalidQuery => invalid("limit must be a positive integer"),
        WorkspaceError::InvalidId => invalid("invalid workspace id"),
        WorkspaceError::NotFound => {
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
