//! HTTP endpoints for `/api/v2/memory/files`.

use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use axum::{
    Json,
    body::Bytes,
    extract::{Extension, Query, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::memory::{
    MemoryError, MemoryFileInfo, MemoryFilesResult, MemoryType,
};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::ErrorResponse;
use core_wire::requests::memory::{MemoryFileDelete, MemoryFilesQuery};
use core_wire::responses::memory::{
    MemoryFile, MemoryFileArray, MemoryFileType, MemoryFilesDeleteResponse200,
};
use std::{io, sync::Arc};

use crate::memory_workspace::MemoryWorkspace;

const FILES_PATH: &str = "/api/v2/memory/files";
const MAX_LIMIT: i64 = 500;

/// HTTP routes advertised when the plugin is not mounted.
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: FILES_PATH,
        plugin_id: crate::memory_workspace::PLUGIN_ID,
        unavailable_message: "memory workspace is not mounted",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: FILES_PATH,
        plugin_id: crate::memory_workspace::PLUGIN_ID,
        unavailable_message: "memory workspace is not mounted",
    },
];

fn error_response(status: StatusCode, code: &str, detail: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorResponse::new(code, detail, false).with_status(status.as_u16())),
    )
        .into_response()
}

fn map_memory_error(error: MemoryError) -> Response {
    match error {
        MemoryError::PathForbidden(message) => {
            error_response(StatusCode::FORBIDDEN, "permission_denied", message)
        }
        MemoryError::Io(io_error) if io_error.kind == "notfound" => {
            error_response(StatusCode::NOT_FOUND, "not_found", io_error.message)
        }
        MemoryError::Io(io_error) if io_error.kind == "permissiondenied" => {
            error_response(StatusCode::FORBIDDEN, "permission_denied", io_error.message)
        }
        other => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            other.to_string(),
        ),
    }
}

fn memory_type_to_wire(value: MemoryType) -> MemoryFileType {
    match value {
        MemoryType::Managed => MemoryFileType::Managed,
        MemoryType::User => MemoryFileType::User,
        MemoryType::Additional => MemoryFileType::Additional,
        MemoryType::Project => MemoryFileType::Project,
        MemoryType::Local => MemoryFileType::Local,
        MemoryType::AutoMem => MemoryFileType::AutoMem,
        MemoryType::AgentMemory => MemoryFileType::AgentMemory,
    }
}

fn to_wire_file(file: MemoryFileInfo) -> MemoryFile {
    MemoryFile {
        path: file.path,
        field_type: memory_type_to_wire(file.r#type),
        content: file.content,
        parent: file.parent,
        globs: file.globs,
        content_differs_from_disk: file.content_differs_from_disk,
        raw_content: file.raw_content,
        mtime_ms: file.mtime_ms.map(|value| value as f64),
        recall_count: file.recall_count.map(|value| value as f64),
    }
}

fn to_wire_page(page: MemoryFilesResult) -> MemoryFileArray {
    MemoryFileArray {
        files: page.files.into_iter().map(to_wire_file).collect(),
        total: i64::from(page.total),
        offset: i64::from(page.offset),
        limit: page.limit.map(i64::from),
        has_more: page.has_more,
    }
}

fn validate_directory(directory: Option<&str>) -> Result<String, Box<Response>> {
    let directory = directory
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            Box::new(error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "directory is required",
            ))
        })?;
    let path = std::path::Path::new(directory);
    if !path.exists() {
        return Err(Box::new(error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "directory does not exist",
        )));
    }
    if !path.is_dir() {
        return Err(Box::new(error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "directory is not a directory",
        )));
    }
    Ok(directory.to_owned())
}

fn parse_page(query: &MemoryFilesQuery) -> Result<(Option<u32>, u32), Box<Response>> {
    let limit = match query.limit {
        Some(value) if value <= 0_i64 || value > MAX_LIMIT => {
            return Err(Box::new(error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "limit must be between 1 and 500",
            )));
        }
        Some(value) => Some(u32::try_from(value).map_err(|_| {
            Box::new(error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "limit is out of range",
            ))
        })?),
        None => None,
    };
    let offset = match query.offset {
        Some(value) if value < 0_i64 => {
            return Err(Box::new(error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "offset must be non-negative",
            )));
        }
        Some(value) => u32::try_from(value).map_err(|_| {
            Box::new(error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "offset is out of range",
            ))
        })?,
        None => 0_u32,
    };
    Ok((limit, offset))
}

async fn handle_get(
    workspace: Arc<MemoryWorkspace>,
    settings_provider: Option<Arc<SettingsProvider>>,
    principal: Option<Extension<RequestPrincipal>>,
    query: Result<Query<MemoryFilesQuery>, QueryRejection>,
) -> Response {
    if principal.is_none() {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "authentication required",
        );
    }
    let Ok(Query(query)) = query else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "invalid query parameters",
        );
    };
    let directory = match validate_directory(query.directory.as_deref()) {
        Ok(directory) => directory,
        Err(response) => return *response,
    };
    let (limit, offset) = match parse_page(&query) {
        Ok(page) => page,
        Err(response) => return *response,
    };
    workspace
        .resolve_directory_settings(settings_provider.as_deref(), &directory)
        .await;
    match workspace.list_memory_files(&directory, limit, Some(offset)) {
        Ok(page) => Json(to_wire_page(page)).into_response(),
        Err(error) => map_memory_error(error),
    }
}

async fn handle_delete(
    workspace: Arc<MemoryWorkspace>,
    settings_provider: Option<Arc<SettingsProvider>>,
    principal: Option<Extension<RequestPrincipal>>,
    query: Result<Query<MemoryFilesQuery>, QueryRejection>,
    body: Bytes,
) -> Response {
    if principal.is_none() {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "authentication required",
        );
    }
    let Ok(Query(query)) = query else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "invalid query parameters",
        );
    };
    let directory = match validate_directory(query.directory.as_deref()) {
        Ok(directory) => directory,
        Err(response) => return *response,
    };
    let request: MemoryFileDelete = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "invalid delete body",
            );
        }
    };
    if request.path.trim().is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "path is required",
        );
    }
    workspace
        .resolve_directory_settings(settings_provider.as_deref(), &directory)
        .await;
    match workspace.delete_memory_file(&directory, &request.path) {
        Ok(()) => Json(MemoryFilesDeleteResponse200 {
            ok: true,
            path: request.path,
        })
        .into_response(),
        Err(error) => map_memory_error(error),
    }
}

/// Register the memory file management routes for the current generation.
pub fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    workspace: Arc<MemoryWorkspace>,
    settings_provider: Option<Arc<SettingsProvider>>,
) -> io::Result<()> {
    registrar.register(ctx, Method::GET, FILES_PATH, {
        let workspace = Arc::clone(&workspace);
        let settings = settings_provider.clone();
        move |principal: Option<Extension<RequestPrincipal>>,
              query: Result<Query<MemoryFilesQuery>, QueryRejection>| {
            let workspace = Arc::clone(&workspace);
            let settings = settings.clone();
            async move { handle_get(workspace, settings, principal, query).await }
        }
    })?;
    registrar.register(ctx, Method::DELETE, FILES_PATH, {
        let settings = settings_provider;
        move |principal: Option<Extension<RequestPrincipal>>,
              query: Result<Query<MemoryFilesQuery>, QueryRejection>,
              body: Bytes| {
            let workspace = Arc::clone(&workspace);
            let settings = settings.clone();
            async move { handle_delete(workspace, settings, principal, query, body).await }
        }
    })?;
    Ok(())
}
