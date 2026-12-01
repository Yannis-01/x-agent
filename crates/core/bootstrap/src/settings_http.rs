//! Compatibility endpoints translate SDK patches into a conditional write on exactly one layer.
mod host;
pub(crate) use host::HostSettings;

use crate::{RequestIdentity, ServerState, device_credentials::TokenScope};
use axum::{
    Extension, Json, Router,
    extract::{
        Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, Method, StatusCode},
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
        (
            &Method::GET | &Method::HEAD,
            "/api/v1/global/config" | "/api/v2/global/config" | DIAGNOSTICS,
        ) => Some(TokenScope::ConfigRead),
        (
            &Method::PATCH,
            "/api/v1/config" | "/api/v2/config" | "/api/v1/global/config" | "/api/v2/global/config",
        ) => Some(TokenScope::ConfigWrite),
        _ => None,
    }
}

pub(crate) async fn authenticate(
    state: ServerState,
    headers: HeaderMap,
    required: TokenScope,
    diagnostics: bool,
) -> Result<(RequestIdentity, ConfigPrincipal), RequestError> {
    use TokenScope::*;
    let authenticated = tokio::task::spawn_blocking(move || {
        let (identity, granted) = state.authenticated_scopes(
            &headers,
            &[
                ConfigRead,
                ConfigWrite,
                Read,
                Write,
                Approve,
                PluginManage,
                ProfileManage,
                Bootstrap,
            ],
        )?;
        let root = matches!(identity, RequestIdentity::Launcher) && state.auth_token.is_some();
        let missing = if diagnostics && !root {
            Some("root")
        } else if required == ConfigWrite && !granted.contains(&ConfigWrite) {
            Some("config:write")
        } else if !granted.contains(&ConfigRead) {
            // Both SDK PATCH responses contain a public configuration view.
            Some("config:read")
        } else {
            None
        };
        Some((identity, root, missing))
    })
    .await
    .ok()
    .flatten();
    let (identity, root, missing) = authenticated.ok_or(RequestError::Unauthorized)?;
    if let Some(scope) = missing {
        return Err(RequestError::ScopeRequired(scope));
    }
    let owner = identity.session_owner().unwrap_or("local-user").to_owned();
    Ok((identity, ConfigPrincipal { owner, root }))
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

pub(crate) enum RequestError {
    Unauthorized,
    ScopeRequired(&'static str),
    Settings(SettingsError),
}

impl From<SettingsError> for RequestError {
    fn from(error: SettingsError) -> Self {
        Self::Settings(error)
    }
}

impl IntoResponse for RequestError {
    fn into_response(self) -> Response {
        match self {
            Self::Unauthorized => unauthorized(),
            Self::ScopeRequired(scope) => forbidden(scope),
            Self::Settings(err) => settings_error_response(err),
        }
    }
}

fn principal(caller: Option<Extension<ConfigPrincipal>>) -> Result<ConfigPrincipal, RequestError> {
    caller.map(|e| e.0).ok_or(RequestError::Unauthorized)
}

pub(crate) fn unauthorized() -> Response {
    let mut response = problem(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "auth.invalid_request",
        "Missing or invalid authentication token",
        json!({}),
    );
    response.headers_mut().insert(
        axum::http::header::WWW_AUTHENTICATE,
        axum::http::HeaderValue::from_static("Bearer"),
    );
    response
}

fn configured(state: &ServerState) -> Result<Arc<HostSettings>, SettingsError> {
    state
        .settings
        .clone()
        .ok_or_else(|| SettingsError::Unavailable("workspace settings unavailable".into()))
}

async fn resolve(
    state: ServerState,
    host: Arc<HostSettings>,
    owner: String,
    query: Selector,
) -> Result<host::WorkspaceLease, SettingsError> {
    tokio::task::spawn_blocking(move || host.locate(&state, &owner, query))
        .await
        .map_err(|_| SettingsError::Unavailable("workspace discovery unavailable".into()))?
}

type Reply = Result<Json<Value>, RequestError>;

async fn update_project(
    State(state): State<ServerState>,
    caller: Option<Extension<ConfigPrincipal>>,
    query: Result<Query<Selector>, QueryRejection>,
    input: Result<Json<Document>, JsonRejection>,
) -> Reply {
    let owner = principal(caller)?.owner;
    let host = configured(&state)?;
    let query = query
        .map_err(|_| SettingsError::InvalidRequest("expected workspace or directory".into()))?
        .0;
    let body = patch_document(input)?;
    let workspace = resolve(state, host.clone(), owner, query).await?;
    let ConfigRead::Layer(view) = host
        .reader
        .read_config(&workspace, Some(ConfigSource::Project))
        .await?
    else {
        return Err(invalid_response());
    };
    let hash = view
        .layer
        .hash
        .ok_or_else(|| SettingsError::InvalidTarget("project layer is unavailable".into()))?;
    let change = WriteFields::patch(WritableSource::Project, hash, body);
    host.engine.validate_change(&workspace, &change).await?;
    host.writer.write_fields(&workspace, change).await?;
    let ConfigRead::Workspace(view) = host.reader.read_config(&workspace, None).await? else {
        return Err(invalid_response());
    };
    Ok(Json(Value::Object(view.effective)))
}

fn patch_document(input: Result<Json<Document>, JsonRejection>) -> Result<Document, SettingsError> {
    input
        .map(|Json(document)| document)
        .map_err(|_| SettingsError::InvalidRequest("expected a JSON object".into()))
}

async fn global(
    State(state): State<ServerState>,
    caller: Option<Extension<ConfigPrincipal>>,
) -> Reply {
    principal(caller)?;
    let host = configured(&state)?;
    let handle = host.global_handle().await?;
    Ok(Json(Value::Object(host.engine.read_global(&handle).await?)))
}

async fn update_global(
    State(state): State<ServerState>,
    caller: Option<Extension<ConfigPrincipal>>,
    input: Result<Json<Document>, JsonRejection>,
) -> Reply {
    principal(caller)?;
    let host = configured(&state)?;
    let body = patch_document(input)?;
    let handle = host.global_handle().await?;
    Ok(Json(Value::Object(
        host.engine.update_global(&handle, body).await?,
    )))
}

async fn diagnostics(
    State(state): State<ServerState>,
    caller: Option<Extension<ConfigPrincipal>>,
) -> Reply {
    let principal = principal(caller)?;
    if !principal.root {
        return Err(RequestError::ScopeRequired("root"));
    }
    let host = configured(&state)?;
    let mut handles = host.handles(&principal.owner)?;
    if handles.is_empty() {
        handles.push(
            resolve(
                state,
                host.clone(),
                principal.owner.clone(),
                Selector::default(),
            )
            .await?,
        );
    }
    let mut issues = std::collections::BTreeSet::new();
    for workspace in handles {
        let ConfigRead::Workspace(view) = host.reader.read_config(&workspace, None).await? else {
            return Err(invalid_response());
        };
        for issue in view.diagnostics {
            let file = issue
                .source
                .map(|source| host.engine.source_path(&workspace, source))
                .transpose()?
                .flatten()
                .map(|p| p.display().to_string());
            let path = if issue.path.is_empty() {
                file.clone().unwrap_or_else(|| "$".to_owned())
            } else {
                issue.path
            };
            issues.insert((path, issue.message, file));
        }
    }
    let errors: Vec<_> = issues
        .into_iter()
        .map(|(path, message, file)| {
            let mut issue = json!({"path":path,"message":message});
            if let Some(file) = file {
                issue["file"] = json!(file);
            }
            issue
        })
        .collect();
    Ok(Json(
        json!({"hasErrors":!errors.is_empty(),"errors":errors}),
    ))
}

fn invalid_response() -> RequestError {
    SettingsError::Unavailable("unexpected settings response".into()).into()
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

fn settings_error_response(err: SettingsError) -> Response {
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
