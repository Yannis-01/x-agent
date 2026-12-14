//! `GET/PATCH /api/v2/global/config` 的协议适配。
//!
//! 配置读取与模型选择通过本插件和 Cordis 服务完成；这里只负责身份判定、
//! 请求体解码和桌面响应投影。

use crate::UserGlobalSettings;
use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use agent_runtime_contracts::TurnAdmissionScope;
use axum::{
    Json,
    body::Body,
    extract::Extension,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::{Context, PluginRunContext};
use core_contracts::ModelRef;
use core_runtime_services::http_server::{NativeResidentClient, RequestPrincipal};
use core_wire::ErrorResponse;
use core_wire::responses::config::ConfigInfo;
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError};
use model_selection_contracts::services::ModelSelector;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{io, sync::Arc};

pub(crate) const PATH: &str = "/api/v2/global/config";

/// 全局配置接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "model service is unavailable",
    },
    DeclaredRoute {
        method: Method::PATCH,
        path: PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "model service is unavailable",
    },
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelPatch {
    model: String,
}

struct GlobalConfig {
    settings: Arc<UserGlobalSettings>,
    context: Context,
}

/// 为当前代次登记全局配置的读、写两个接口。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    settings: Arc<UserGlobalSettings>,
    context: Context,
) -> io::Result<()> {
    let state = Arc::new(GlobalConfig { settings, context });
    let reading = Arc::clone(&state);
    registrar.register(
        ctx,
        Method::GET,
        PATH,
        move |principal: Option<Extension<RequestPrincipal>>,
              resident: Option<Extension<NativeResidentClient>>,
              headers: HeaderMap| {
            let reading = Arc::clone(&reading);
            async move {
                reading
                    .respond(
                        principal.map(|Extension(principal)| principal),
                        resident.is_some(),
                        headers,
                        None,
                    )
                    .await
            }
        },
    )?;
    let writing = Arc::clone(&state);
    registrar.register(
        ctx,
        Method::PATCH,
        PATH,
        move |principal: Option<Extension<RequestPrincipal>>,
              resident: Option<Extension<NativeResidentClient>>,
              headers: HeaderMap,
              body: Body| {
            let writing = Arc::clone(&writing);
            async move {
                writing
                    .respond(
                        principal.map(|Extension(principal)| principal),
                        resident.is_some(),
                        headers,
                        Some(body),
                    )
                    .await
            }
        },
    )?;
    Ok(())
}

impl GlobalConfig {
    async fn respond(
        &self,
        principal: Option<RequestPrincipal>,
        resident: bool,
        headers: HeaderMap,
        body: Option<Body>,
    ) -> Response {
        let principal = match authorize(principal, resident) {
            Ok(principal) => principal,
            Err(response) => return response,
        };
        let patch = match body {
            Some(body) => match read_patch(&headers, body).await {
                Ok(patch) => Some(patch),
                Err(response) => return response,
            },
            None => None,
        };
        match self.config(principal, patch).await {
            Ok(config) => ([(header::CACHE_CONTROL, "no-store")], Json(config)).into_response(),
            Err(response) => response,
        }
    }

    async fn config(
        &self,
        principal: RequestPrincipal,
        patch: Option<ModelPatch>,
    ) -> Result<ConfigInfo, Response> {
        let write_receipt = patch.is_some();
        let patch = match patch {
            Some(patch) => match parse_patch(patch) {
                Ok(patch) => patch,
                Err(response) => return Err(response),
            },
            None => None,
        };
        let clear_default = write_receipt && patch.is_none();
        let public = self.settings.read().await.map_err(|_| unavailable())?;
        let mut view = project_config(serde_json::to_value(public).map_err(|_| unavailable())?)
            .map_err(|_| unavailable())?;
        let preference = self
            .model_preference(principal, patch, clear_default)
            .await?;
        if let Some(model) = preference {
            // 桌面选模器把写入回执解码为 provider/model；读取路径则分别接受
            // 两个字段，其中 model_id 保留未修改的模型标识。
            if write_receipt {
                view.model = Some(match model.provider_id {
                    Some(provider_id) => format!("{provider_id}/{}", model.model_id),
                    // 省略接入标识时只输出模型 ID，与 parse_patch 接受的形态一致。
                    None => model.model_id.clone(),
                });
            } else {
                // 传输层的接入标识必填；省略时沿用空串占位。
                view.provider = Some(model.provider_id.unwrap_or_default());
                view.model = Some(model.model_id);
            }
        }
        Ok(view)
    }

    async fn model_preference(
        &self,
        principal: RequestPrincipal,
        patch: Option<ModelRef>,
        clear_default: bool,
    ) -> Result<Option<ModelRef>, Response> {
        let owner_id = match principal {
            RequestPrincipal::Launcher => None,
            RequestPrincipal::Device { owner_id } => Some(owner_id),
        };
        let Some(selector) = self.context.get::<ModelSelector>().ok() else {
            return match (patch, clear_default) {
                (Some(_), _) | (None, true) => Err(unavailable()),
                (None, false) => Ok(None),
            };
        };
        tokio::task::spawn_blocking(move || {
            let scope = owner_id
                .as_deref()
                .map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner);
            let result = match patch {
                Some(model) => selector
                    .call(|selector, _| selector.set_default(scope, Some(&model)))
                    .map_err(|_| ModelSelectionError::Unavailable)
                    .and_then(|result| result)
                    .map(|()| Some(model)),
                None if clear_default => selector
                    .call(|selector, _| selector.set_default(scope, None))
                    .map_err(|_| ModelSelectionError::Unavailable)
                    .and_then(|result| result)
                    .map(|()| None),
                None => selector
                    .call(|selector, _| selector.default_preference(scope))
                    .map_err(|_| ModelSelectionError::Unavailable)
                    .and_then(|result| result),
            };
            result
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(selection_error)
    }
}

fn authorize(
    principal: Option<RequestPrincipal>,
    resident: bool,
) -> Result<RequestPrincipal, Response> {
    match principal {
        Some(principal @ RequestPrincipal::Launcher) => Ok(principal),
        Some(principal @ RequestPrincipal::Device { .. }) if resident => Ok(principal),
        Some(RequestPrincipal::Device { .. }) => Err(scope_insufficient()),
        None => Err(unauthorized()),
    }
}

async fn read_patch(headers: &HeaderMap, body: Body) -> Result<ModelPatch, Response> {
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
        return Err(validation_error(StatusCode::UNSUPPORTED_MEDIA_TYPE));
    }
    let bytes = axum::body::to_bytes(body, 4096)
        .await
        .map_err(|_| validation_error(StatusCode::PAYLOAD_TOO_LARGE))?;
    serde_json::from_slice(&bytes).map_err(|_| validation_error(StatusCode::BAD_REQUEST))
}

fn unauthorized() -> Response {
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(
            ErrorResponse::new("permission_denied", "Bearer token required", false)
                .with_status(StatusCode::UNAUTHORIZED),
        ),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

fn scope_insufficient() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(
            ErrorResponse::new(
                "auth.scope_insufficient",
                "local launcher or resident authorization is required",
                false,
            )
            .with_status(StatusCode::FORBIDDEN),
        ),
    )
        .into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(
            ErrorResponse::new("unavailable", "model service is unavailable", true)
                .with_status(StatusCode::SERVICE_UNAVAILABLE),
        ),
    )
        .into_response()
}

fn validation_error(status: StatusCode) -> Response {
    (
        status,
        Json(
            ErrorResponse::new("validation", "invalid JSON request body", false)
                .with_status(status),
        ),
    )
        .into_response()
}

fn invalid_model() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(
            ErrorResponse::new(
                "validation",
                "model must be a provider/model reference",
                false,
            )
            .with_status(StatusCode::BAD_REQUEST),
        ),
    )
        .into_response()
}

fn selection_error(error: ModelSelectionError) -> Response {
    let (status, code, detail) = match error {
        ModelSelectionError::ModelUnavailable => (
            StatusCode::BAD_REQUEST,
            "validation",
            "model is not available in the catalog",
        ),
        ModelSelectionError::Unavailable => {
            return unavailable();
        }
        ModelSelectionError::SessionNotFound => {
            (StatusCode::NOT_FOUND, "not_found", "session not found")
        }
        ModelSelectionError::Conflict => (
            StatusCode::CONFLICT,
            "conflict",
            "session does not accept model changes",
        ),
        ModelSelectionError::RecoveryRequired => (
            StatusCode::CONFLICT,
            "session_recovery_required",
            "session requires recovery",
        ),
    };
    (
        status,
        Json(ErrorResponse::new(code, detail, false).with_status(status)),
    )
        .into_response()
}

fn parse_patch(patch: ModelPatch) -> Result<Option<ModelRef>, Response> {
    if patch.model.is_empty() {
        return Ok(None);
    }
    if let Some((provider, model)) = patch.model.split_once('/')
        && !provider.is_empty()
        && !model.is_empty()
    {
        return Ok(Some(ModelRef {
            provider_id: Some(provider.to_owned()),
            model_id: model.to_owned(),
        }));
    }
    // 省略接入标识时接受裸模型 ID，由模型域在使用路由前解析接入。
    if !patch.model.trim().is_empty() {
        return Ok(Some(ModelRef {
            provider_id: None,
            model_id: patch.model,
        }));
    }
    Err(invalid_model())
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

fn project_config(mut view: Value) -> Result<ConfigInfo, Response> {
    omit_masked_fields(&mut view);
    let fields = view.as_object_mut().ok_or_else(unavailable)?;
    // 只有模型选择器拥有这两个值。旧设置文件仍可能同时包含两个键。
    fields.remove("model");
    fields.remove("provider");
    normalize_permission_mode_alias(fields);
    normalize_mcp_servers(fields);
    let allowed = take_policy(fields, "allowedMcpServers");
    let denied = take_policy(fields, "deniedMcpServers");
    let strict = take_policy(fields, "strictKnownMarketplaces");
    let blocked = take_policy(fields, "blockedMarketplaces");
    let mut config: ConfigInfo = serde_json::from_value(view).map_err(|_| unavailable())?;
    config.allowed_mcp_servers = allowed;
    config.denied_mcp_servers = denied;
    config.strict_known_marketplaces = strict;
    config.blocked_marketplaces = blocked;
    Ok(config)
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
