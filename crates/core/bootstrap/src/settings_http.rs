//! Compatibility endpoints translate SDK patches into a conditional write on exactly one layer.
mod host;
pub(crate) use host::HostSettings;
pub use host::builtin_settings_registrations;

use crate::{ServerState, device_credentials::TokenScope};
use axum::{
    Extension, Json, Router,
    extract::{
        Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch},
};
use core_contracts::settings::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const DIAGNOSTICS: &str = "/api/v2/config/validation";

#[derive(Clone)]
pub(crate) struct ConfigPrincipal {
    pub owner: String,
    pub root: bool,
}

pub(crate) fn route_scope(method: &Method, path: &str) -> Option<TokenScope> {
    match (method, path) {
        (&Method::GET, "/api/v1/global/config" | "/api/v2/global/config" | DIAGNOSTICS) => {
            Some(TokenScope::ConfigRead)
        }
        (
            &Method::PATCH,
            "/api/v1/config" | "/api/v2/config" | "/api/v1/global/config" | "/api/v2/global/config",
        ) => Some(TokenScope::ConfigWrite),
        _ => None,
    }
}

pub(crate) fn routes() -> Router<ServerState> {
    Router::new()
        .route("/api/v1/config", patch(update_project))
        .route("/api/v2/config", patch(update_project))
        .route("/api/v1/global/config", get(global).patch(update_global))
        .route("/api/v2/global/config", get(global).patch(update_global))
        .route(DIAGNOSTICS, get(diagnostics))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selector {
    workspace: Option<String>,
    directory: Option<String>,
}

fn principal(caller: Option<Extension<ConfigPrincipal>>) -> Result<ConfigPrincipal, Response> {
    caller.map(|e| e.0).ok_or_else(|| {
        problem(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "auth.required",
            "Bearer token required",
            json!({}),
        )
    })
}

fn configured(state: &ServerState) -> Result<Arc<HostSettings>, Response> {
    state.settings.clone().ok_or_else(|| {
        error(SettingsError::Unavailable(
            "workspace settings unavailable".into(),
        ))
    })
}

async fn resolve(
    state: ServerState,
    host: Arc<HostSettings>,
    owner: String,
    query: Selector,
) -> Result<WorkspaceHandle, Response> {
    tokio::task::spawn_blocking(move || host.locate(&state, &owner, query))
        .await
        .map_err(|_| {
            error(SettingsError::Unavailable(
                "workspace discovery unavailable".into(),
            ))
        })?
        .map_err(error)
}

type Reply = Result<Json<Value>, Response>;

async fn update_project(
    State(state): State<ServerState>,
    caller: Option<Extension<ConfigPrincipal>>,
    query: Result<Query<Selector>, QueryRejection>,
    input: Result<Json<Document>, JsonRejection>,
) -> Reply {
    let owner = principal(caller)?.owner;
    let host = configured(&state)?;
    let query = query
        .map_err(|_| {
            error(SettingsError::InvalidRequest(
                "expected workspace or directory".into(),
            ))
        })?
        .0;
    let body = patch_document(input)?;
    let workspace = resolve(state, host.clone(), owner, query).await?;
    let ConfigRead::Layer(view) = host
        .reader
        .read_config(&workspace, Some(ConfigSource::Project))
        .await
        .map_err(error)?
    else {
        return Err(invalid_response());
    };
    let hash = view.layer.hash.ok_or_else(|| {
        error(SettingsError::InvalidTarget(
            "project layer is unavailable".into(),
        ))
    })?;
    let change = WriteFields::patch(WritableSource::Project, hash, body);
    host.engine
        .validate_change(&workspace, &change)
        .await
        .map_err(error)?;
    host.writer
        .write_fields(&workspace, change)
        .await
        .map_err(error)?;
    let ConfigRead::Workspace(view) = host
        .reader
        .read_config(&workspace, None)
        .await
        .map_err(error)?
    else {
        return Err(invalid_response());
    };
    Ok(Json(Value::Object(view.effective)))
}

fn patch_document(input: Result<Json<Document>, JsonRejection>) -> Result<Document, Response> {
    let body = input
        .map_err(|_| {
            error(SettingsError::InvalidRequest(
                "expected a JSON object".into(),
            ))
        })?
        .0;
    Ok(body)
}

async fn global(
    State(state): State<ServerState>,
    caller: Option<Extension<ConfigPrincipal>>,
) -> Reply {
    principal(caller)?;
    let host = configured(&state)?;
    let handle = host.global_handle().map_err(error)?;
    Ok(Json(Value::Object(
        host.engine.read_global(&handle).await.map_err(error)?,
    )))
}

async fn update_global(
    State(state): State<ServerState>,
    caller: Option<Extension<ConfigPrincipal>>,
    input: Result<Json<Document>, JsonRejection>,
) -> Reply {
    principal(caller)?;
    let host = configured(&state)?;
    let body = patch_document(input)?;
    let handle = host.global_handle().map_err(error)?;
    Ok(Json(Value::Object(
        host.engine
            .update_global(&handle, body)
            .await
            .map_err(error)?,
    )))
}

async fn diagnostics(
    State(state): State<ServerState>,
    caller: Option<Extension<ConfigPrincipal>>,
) -> Reply {
    let principal = principal(caller)?;
    if !principal.root {
        return Err(forbidden("root"));
    }
    let host = configured(&state)?;
    resolve(
        state,
        host.clone(),
        principal.owner.clone(),
        Selector::default(),
    )
    .await?;
    let mut issues = std::collections::BTreeSet::new();
    for workspace in host.handles(&principal.owner).map_err(error)? {
        let ConfigRead::Workspace(view) = host
            .reader
            .read_config(&workspace, None)
            .await
            .map_err(error)?
        else {
            return Err(invalid_response());
        };
        for issue in view.diagnostics {
            issues.insert((issue.path, issue.message));
        }
    }
    let errors: Vec<_> = issues
        .into_iter()
        .map(|(path, message)| json!({"path":path,"message":message}))
        .collect();
    Ok(Json(
        json!({"hasErrors":!errors.is_empty(),"errors":errors}),
    ))
}

fn invalid_response() -> Response {
    error(SettingsError::Unavailable(
        "unexpected settings response".into(),
    ))
}

pub(crate) fn forbidden(scope: &str) -> Response {
    problem(
        StatusCode::FORBIDDEN,
        "forbidden",
        "auth.scope_insufficient",
        &format!("Token does not have {scope} scope"),
        json!({"scope":scope}),
    )
}

fn problem(status: StatusCode, code: &str, id: &str, message: &str, details: Value) -> Response {
    (
        status,
        Json(core_wire::ConfigErrorEnvelope {
            error: core_wire::ConfigFailure {
                code: code.into(),
                error_code: id.into(),
                message: message.into(),
                details,
            },
        }),
    )
        .into_response()
}

fn error(err: SettingsError) -> Response {
    match err {
        SettingsError::LayerHashConflict {
            source,
            expected_hash,
            current_hash,
        } => problem(
            StatusCode::CONFLICT,
            "conflict",
            "config.conflict",
            "Target settings changed. Read the layer again before writing.",
            json!({ "source":source,"expected_hash":expected_hash,"current_hash":current_hash }),
        ),
        SettingsError::UnknownWorkspace => problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "config.workspace_not_found",
            "Unknown workspace",
            json!({}),
        ),
        SettingsError::PartialGlobal {
            user_status,
            global_status,
            ..
        } => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "config.server_error",
            "Global settings were not fully saved",
            json!({"targets":[{"target":"userSettings","status":user_status},{"target":"GlobalStore","status":global_status}]}),
        ),
        SettingsError::Validation(issues) => {
            let errors: Vec<_> = issues
                .into_iter()
                .map(|issue| {
                    let path: Vec<_> = issue.path.split('.').collect();
                    let mut error = json!({"path":path,"message":issue.message});
                    if let Some(kind) = issue.message.strip_prefix("Expected ") {
                        error["expected"] = json!(kind);
                    }
                    error
                })
                .collect();
            problem(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "config.invalid_request",
                "Settings validation failed",
                json!({"validation_errors":errors}),
            )
        }
        SettingsError::LockTimeout { .. }
        | SettingsError::SourceBusy(_)
        | SettingsError::Unavailable(_) => problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "config.unavailable",
            "Settings unavailable",
            json!({}),
        ),
        SettingsError::CommitUnconfirmed { source, stage } => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "config.commit_unconfirmed",
            "Settings commit needs verification",
            json!({"source":source,"stage":stage}),
        ),
        SettingsError::Storage(_) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "config.server_error",
            "Settings storage unavailable",
            json!({}),
        ),
        other => problem(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "config.invalid_request",
            &other.to_string(),
            json!({}),
        ),
    }
}
