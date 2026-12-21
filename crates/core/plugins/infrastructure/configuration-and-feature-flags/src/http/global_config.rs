//! v1 和 v2 共用全局配置适配器。普通设置由 Settings 引擎写入，默认模型由
//! 模型选择器按调用身份保存。两者没有共同的事务，不能在一个请求中混写。

use crate::{UserGlobalSettings, settings::document};
use agent_plugin_http::{ApiError, ApiErrorCode, DeclaredRoute, HttpRegistrar, Method};
use agent_runtime_contracts::TurnAdmissionScope;
use axum::{
    Json,
    body::Body,
    extract::Extension,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::ModelRef;
use core_runtime_services::http_server::{NativeResidentClient, RequestPrincipal};
use core_wire::{requests::config::ConfigPatch, responses::config::ConfigInfo};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError};
use serde_json::{Map, Value};
use std::{io, sync::Arc};

pub(crate) const PATH: &str = "/api/v2/global/config";
const V1_PATH: &str = "/api/v1/global/config";

const fn route(method: Method, path: &'static str) -> DeclaredRoute {
    DeclaredRoute {
        method,
        path,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "model service is unavailable",
    }
}

/// 未挂载插件时，宿主也用同一份声明返回 503。
pub(super) const GET_V2: DeclaredRoute = route(Method::GET, PATH);
pub(super) const PATCH_V2: DeclaredRoute = route(Method::PATCH, PATH);
pub(super) const GET_V1: DeclaredRoute = route(Method::GET, V1_PATH);
pub(super) const PATCH_V1: DeclaredRoute = route(Method::PATCH, V1_PATH);

enum Preference {
    Read,
    Set(Option<ModelRef>),
}

struct GlobalConfig {
    settings: Arc<UserGlobalSettings>,
}

pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    settings: Arc<UserGlobalSettings>,
) -> io::Result<()> {
    let state = Arc::new(GlobalConfig { settings });
    for route in [GET_V1, PATCH_V1, GET_V2, PATCH_V2] {
        let state = Arc::clone(&state);
        let writing = route.method == Method::PATCH;
        registrar.register(
            ctx,
            route.method,
            route.path,
            move |principal: Option<Extension<RequestPrincipal>>,
                  resident: Option<Extension<NativeResidentClient>>,
                  headers: HeaderMap,
                  body: Body| {
                let state = Arc::clone(&state);
                async move {
                    state
                        .respond(
                            principal.map(|Extension(principal)| principal),
                            resident.is_some(),
                            headers,
                            writing.then_some(body),
                        )
                        .await
                }
            },
        )?;
    }
    Ok(())
}

impl GlobalConfig {
    async fn respond(
        &self,
        principal: Option<RequestPrincipal>,
        resident: bool,
        headers: HeaderMap,
        body: Option<Body>,
    ) -> Result<Response, Response> {
        let principal = authorize(principal, resident)?;
        let mut preference = Preference::Read;
        let mut settings_patch = None;
        if let Some(body) = body {
            let patch = read_config_patch(&headers, body).await?;
            if let Some(model) = patch.get("model") {
                if patch.len() != 1 {
                    return Err(invalid_request());
                }
                preference =
                    Preference::Set(parse_model(model.as_str().ok_or_else(invalid_request)?)?);
            } else {
                if !matches!(principal, RequestPrincipal::Launcher) {
                    return Err(scope_insufficient());
                }
                if patch.contains_key("provider") {
                    return Err(invalid_request());
                }
                settings_patch = Some(patch);
            }
        }

        let model_receipt = matches!(preference, Preference::Set(_));
        let (mut view, model) = if let Some(patch) = settings_patch {
            // 在提交前完成可能失败的偏好查询，避免写成功后因选模服务不可用返回错误。
            let model = self.model_preference(principal, preference).await?;
            let document = self
                .settings
                .patch_global(patch)
                .await
                .map_err(settings_error)?;
            (project_document(document)?, model)
        } else {
            let view = project_document(self.settings.read().await.map_err(settings_error)?)?;
            let model = self.model_preference(principal, preference).await?;
            (view, model)
        };
        if let Some(model) = model {
            // 桌面选模器把写入回执解码为 provider/model，普通读写分别返回这两个字段。
            if model_receipt {
                view.model = Some(match model.provider_id {
                    Some(provider_id) => format!("{provider_id}/{}", model.model_id),
                    None => model.model_id,
                });
            } else {
                view.provider = Some(model.provider_id.unwrap_or_default());
                view.model = Some(model.model_id);
            }
        }
        Ok(([(header::CACHE_CONTROL, "no-store")], Json(view)).into_response())
    }

    async fn model_preference(
        &self,
        principal: RequestPrincipal,
        operation: Preference,
    ) -> Result<Option<ModelRef>, Response> {
        let owner_id = match principal {
            RequestPrincipal::Launcher => None,
            RequestPrincipal::Device { owner_id } => Some(owner_id),
        };
        let Some(selector) = self.settings.model_selector() else {
            return match operation {
                Preference::Set(_) => Err(unavailable()),
                Preference::Read => Ok(None),
            };
        };
        let settings = Arc::clone(&self.settings);
        tokio::task::spawn_blocking(move || {
            let scope = owner_id
                .as_deref()
                .map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner);
            selector
                .call(|selector, _| {
                    let Preference::Set(requested) = operation else {
                        return selector.default_preference(scope);
                    };
                    settings.update_default_model(selector, scope, requested.as_ref())?;
                    // 客户端沿用请求中的裸 ID，事件比较和广播使用已解析的持久化值。
                    Ok(requested)
                })
                .map_err(|_| ModelSelectionError::Unavailable)?
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(selection_error)
    }
}

pub(crate) fn authorize(
    principal: Option<RequestPrincipal>,
    resident: bool,
) -> Result<RequestPrincipal, Response> {
    match principal {
        Some(principal @ RequestPrincipal::Launcher) => Ok(principal),
        Some(principal @ RequestPrincipal::Device { .. }) if resident => Ok(principal),
        Some(RequestPrincipal::Device { .. }) => Err(scope_insufficient()),
        None => Err(api_error(
            StatusCode::UNAUTHORIZED,
            ApiErrorCode::Unauthorized,
            "auth.unauthorized",
            "Bearer token required",
        )),
    }
}

// 与 Axum JSON 提取器默认上限一致；仅选模的请求保留原先的 4 KiB 上限。
const PATCH_LIMIT: usize = 2 * 1024 * 1024;
const MODEL_LIMIT: usize = 4096;

pub(crate) async fn read_config_patch(
    headers: &HeaderMap,
    body: Body,
) -> Result<Document, Response> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    let json = content_type.is_some_and(|value| {
        let essence = value.split(';').next().unwrap_or("").trim();
        match essence.split_once('/') {
            Some((kind, subtype)) => {
                kind.eq_ignore_ascii_case("application")
                    && (subtype.eq_ignore_ascii_case("json")
                        || subtype.to_ascii_lowercase().ends_with("+json"))
            }
            None => false,
        }
    });
    if !json {
        return Err(api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ApiErrorCode::InvalidRequest,
            "config.invalid_request",
            "Expected JSON content type",
        ));
    }
    let bytes = axum::body::to_bytes(body, PATCH_LIMIT)
        .await
        .map_err(|_| patch_too_large())?;
    // SDK 类型校验已声明字段。设置解析器另行检查重复键并保留原始数字及插件扩展。
    agent_plugin_http::Json::<ConfigPatch>::decode(&bytes, "config.invalid_request")
        .map_err(IntoResponse::into_response)?;
    let document =
        document::parse_flag(std::str::from_utf8(&bytes).map_err(|_| invalid_request())?)
            .map_err(|_| invalid_request())?;
    if document.is_empty()
        || document.keys().any(|key| {
            matches!(
                key.as_str(),
                "scope"
                    | "patch"
                    | "directory"
                    | "workspace"
                    | "sessionID"
                    | "sessionId"
                    | "session_id"
            )
        })
    {
        return Err(invalid_request());
    }
    if bytes.len() > MODEL_LIMIT && document.contains_key("model") {
        return Err(patch_too_large());
    }
    Ok(document)
}

fn parse_model(model: &str) -> Result<Option<ModelRef>, Response> {
    if model.is_empty() {
        return Ok(None);
    }
    if let Some((provider, model)) = model.split_once('/')
        && !provider.is_empty()
        && !model.is_empty()
    {
        return Ok(Some(ModelRef {
            provider_id: Some(provider.to_owned()),
            model_id: model.to_owned(),
        }));
    }
    // 省略接入标识时接受裸模型 ID，由模型域在使用路由前解析接入。
    if !model.trim().is_empty() {
        return Ok(Some(ModelRef {
            provider_id: None,
            model_id: model.to_owned(),
        }));
    }
    Err(invalid_request())
}

fn api_error(
    status: StatusCode,
    code: ApiErrorCode,
    reason: &'static str,
    message: &'static str,
) -> Response {
    ApiError::new(status, code, message)
        .map(|error| error.with_error_code(reason))
        .unwrap_or_else(|_| ApiError::internal("Invalid configuration error mapping"))
        .into_response()
}

fn scope_insufficient() -> Response {
    api_error(
        StatusCode::FORBIDDEN,
        ApiErrorCode::Forbidden,
        "auth.scope_insufficient",
        "Insufficient access to the requested configuration",
    )
}

pub(crate) fn unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        ApiErrorCode::ServiceUnavailable,
        "config.service_unavailable",
        "Configuration service is unavailable",
    )
}

fn patch_too_large() -> Response {
    api_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        ApiErrorCode::InvalidRequest,
        "config.invalid_request",
        "Configuration patch is too large",
    )
}

pub(crate) fn invalid_request() -> Response {
    ApiError::invalid_request("config.invalid_request", "Invalid configuration request")
        .into_response()
}

pub(crate) fn settings_error(error: SettingsError) -> Response {
    use SettingsError::*;
    match error {
        Validation(_) | InvalidRequest(_) | InvalidTarget(_) => invalid_request(),
        SourceDisabled { .. } => api_error(
            StatusCode::FORBIDDEN,
            ApiErrorCode::Forbidden,
            "config.source_disabled",
            "Configuration source is disabled",
        ),
        UnknownWorkspace => {
            ApiError::not_found("config.not_found", "Workspace not found").into_response()
        }
        LayerHashConflict { .. }
        | FieldOwnershipConflict { .. }
        | SourceBusy(_)
        | LockTimeout { .. }
        | SourceSyntax(_) => api_error(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            "config.conflict",
            "Configuration source is unavailable for this change",
        ),
        CommitUnconfirmed { .. } | PostCommit { .. } | PartialGlobal { .. } => api_error(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            "config.commit_unconfirmed",
            "Configuration may have changed. Read it again before retrying",
        ),
        Unavailable(_) | Storage(_) => unavailable(),
    }
}

fn selection_error(error: ModelSelectionError) -> Response {
    match error {
        ModelSelectionError::ModelUnavailable => ApiError::invalid_request(
            "config.invalid_request",
            "Model is not available in the catalog",
        )
        .into_response(),
        ModelSelectionError::Unavailable => unavailable(),
        ModelSelectionError::SessionNotFound => {
            ApiError::not_found("session.not_found", "Session not found").into_response()
        }
        ModelSelectionError::Conflict => api_error(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            "config.conflict",
            "Session does not accept model changes",
        ),
        ModelSelectionError::RecoveryRequired => api_error(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            "session.recovery_required",
            "Session requires recovery",
        ),
    }
}

// 用户层保留显式 null 来屏蔽继承值。桌面端读取的是配置结果，ConfigInfo
// 用字段缺省表示没有值。数组是完整值，保留其中的顺序、重复项和 null。
fn omit_masked_fields(value: &mut Value) {
    if let Value::Object(fields) = value {
        fields.retain(|_, child| {
            omit_masked_fields(child);
            !child.is_null()
        });
    }
}

// ConfigInfo 的 MCP 条目只描述传输。运行参数留在原配置中，环境变量和请求头
// 的数字、布尔值按 MCP 插件读取配置时的规则转换成文本。
fn normalize_mcp_servers(fields: &mut Map<String, Value>) {
    let Some(Value::Object(servers)) = fields.get_mut("mcpServers") else {
        return;
    };
    for server in servers.values_mut().filter_map(Value::as_object_mut) {
        for key in ["enabled", "timeout", "tools", "oauth"] {
            server.remove(key);
        }
        for key in ["env", "headers"] {
            if let Some(Value::Object(entries)) = server.get_mut(key) {
                for value in entries.values_mut() {
                    if value.is_number() || value.is_boolean() {
                        *value = Value::String(value.to_string());
                    }
                }
            }
        }
    }
}

// 本地策略还支持字符串规则，例如同一个值可以匹配 MCP 名称、命令或地址。
// 无法用契约无损表达时，在桌面响应中省略该字段，避免只显示部分规则。
// 插件仍然从原配置读取并执行完整策略。
fn take_policy<T: serde::de::DeserializeOwned>(
    fields: &mut Map<String, Value>,
    key: &str,
) -> Option<Vec<T>> {
    serde_json::from_value(fields.remove(key)?).ok()
}

fn project_document(document: Document) -> Result<ConfigInfo, Response> {
    project_config(serde_json::to_value(document).map_err(|_| unavailable())?)
}

pub(crate) fn project_config(mut view: Value) -> Result<ConfigInfo, Response> {
    omit_masked_fields(&mut view);
    let fields = view.as_object_mut().ok_or_else(unavailable)?;
    // 只有模型选择器拥有这两个值。旧设置文件仍可能同时包含两个键。
    fields.remove("model");
    fields.remove("provider");
    normalize_permission_mode_alias(fields);
    normalize_mcp_servers(fields);
    retain_contract_hook_fields(fields);
    let allowed = take_policy(fields, "allowedMcpServers");
    let denied = take_policy(fields, "deniedMcpServers");
    let strict = take_policy(fields, "strictKnownMarketplaces");
    let blocked = take_policy(fields, "blockedMarketplaces");
    // A projection that cannot decode is bad client-visible data, not an
    // outage: report 400 with the serde field path instead of a bare 503.
    let mut config: ConfigInfo = serde_path_to_error::deserialize(view).map_err(|error| {
        ApiError::invalid_request("config.invalid_request", error.to_string()).into_response()
    })?;
    config.allowed_mcp_servers = allowed;
    config.denied_mcp_servers = denied;
    config.strict_known_marketplaces = strict;
    config.blocked_marketplaces = blocked;
    Ok(config)
}

/// Hook execution reads the raw settings document, so internal handler fields
/// such as HTTP `method` or command `args` never need to cross the SDK border.
/// The public projection keeps only the fields the generated contract declares
/// for each handler type; otherwise `deny_unknown_fields` rejects the whole
/// configuration read.
fn retain_contract_hook_fields(fields: &mut Map<String, Value>) {
    let Some(Value::Object(hooks)) = fields.get_mut("hooks") else {
        return;
    };
    for groups in hooks.values_mut() {
        let Some(groups) = groups.as_array_mut() else {
            continue;
        };
        for group in groups {
            let Some(group) = group.as_object_mut() else {
                continue;
            };
            let Some(Value::Array(items)) = group.get_mut("hooks") else {
                continue;
            };
            for item in items {
                let Some(item) = item.as_object_mut() else {
                    continue;
                };
                let allowed: &[&str] = match item.get("type").and_then(Value::as_str) {
                    Some("command") => &[
                        "id",
                        "type",
                        "command",
                        "timeout",
                        "statusMessage",
                        "shell",
                        "commandPowershell",
                        "if",
                        "async",
                        "asyncRewake",
                        "once",
                    ],
                    Some("prompt" | "agent") => &[
                        "id",
                        "type",
                        "prompt",
                        "model",
                        "timeout",
                        "statusMessage",
                        "if",
                        "once",
                    ],
                    Some("http") => &[
                        "id",
                        "type",
                        "url",
                        "timeout",
                        "statusMessage",
                        "if",
                        "once",
                        "allowedEnvVars",
                        "headers",
                    ],
                    Some("mcp_tool") => &[
                        "id",
                        "type",
                        "server",
                        "tool",
                        "input",
                        "timeout",
                        "statusMessage",
                        "if",
                        "once",
                    ],
                    _ => continue,
                };
                item.retain(|key, _| allowed.contains(&key.as_str()));
            }
        }
    }
}

/// 设置里的权限模式 `bypass` 与 `bypassPermissions` 等价，但契约只声明后者。
///
/// 旧版客户端写回的是 `bypass`；原样返回会让整份配置无法按契约解码，
/// 客户端因此读不到任何设置。
fn normalize_permission_mode_alias(fields: &mut Map<String, Value>) {
    let Some(Value::Object(permissions)) = fields.get_mut("permissions") else {
        return;
    };
    if permissions.get("defaultMode").and_then(Value::as_str) == Some("bypass") {
        permissions.insert(
            "defaultMode".to_owned(),
            Value::String("bypassPermissions".to_owned()),
        );
    }
}

#[cfg(test)]
#[path = "../../tests/unit/http/global_config/tests.rs"]
mod tests;
