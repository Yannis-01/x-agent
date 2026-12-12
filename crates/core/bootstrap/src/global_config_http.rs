//! Global settings projection for the local desktop client.

use crate::{
    ErrorResponse, RequestIdentity, ServerState,
    device_credentials::TokenScope,
    model_http::{ModelHttpError, identify_other_scope},
    write_json::WriteJson,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use core_contracts::ModelRef;
use core_wire::responses::config::ConfigInfo;
use model_access_contracts::ModelSelectionBackend;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value};

pub(crate) const PATH: &str = "/api/v2/global/config";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelPatch {
    model: String,
}

pub(crate) async fn get(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    respond(state, &headers, TokenScope::Read, None).await
}

pub(crate) async fn patch(
    State(state): State<ServerState>,
    headers: HeaderMap,
    WriteJson(patch): WriteJson<ModelPatch>,
) -> Response {
    respond(state, &headers, TokenScope::Write, Some(patch)).await
}

async fn respond(
    state: ServerState,
    headers: &HeaderMap,
    scope: TokenScope,
    patch: Option<ModelPatch>,
) -> Response {
    let identity = state.identify(headers, scope).filter(|identity| {
        (state.auth_token.is_some() && matches!(identity, RequestIdentity::Launcher))
            || state.is_native_resident_client(identity, headers)
    });
    let Some(identity) = identity else {
        if identify_other_scope(&state, headers).is_some()
            && (state.devices.is_some() || state.auth_token.is_some())
        {
            return (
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
                .into_response();
        }
        return ModelHttpError::Unauthorized.into_response();
    };

    match config(state, identity, patch).await {
        Ok(config) => ([(header::CACHE_CONTROL, "no-store")], Json(config)).into_response(),
        Err(error) => error.into_response(),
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
fn take_policy<T: DeserializeOwned>(fields: &mut Map<String, Value>, key: &str) -> Option<Vec<T>> {
    serde_json::from_value(fields.remove(key)?).ok()
}

fn project_config(mut view: Value) -> Result<ConfigInfo, ModelHttpError> {
    omit_masked_fields(&mut view);
    let fields = view.as_object_mut().ok_or(ModelHttpError::Unavailable)?;
    // Only the model selector owns these values. Old settings files can still contain both keys.
    fields.remove("model");
    fields.remove("provider");
    normalize_permission_mode_alias(fields);
    normalize_mcp_servers(fields);
    let allowed = take_policy(fields, "allowedMcpServers");
    let denied = take_policy(fields, "deniedMcpServers");
    let strict = take_policy(fields, "strictKnownMarketplaces");
    let blocked = take_policy(fields, "blockedMarketplaces");
    let mut config: ConfigInfo =
        serde_json::from_value(view).map_err(|_| ModelHttpError::Unavailable)?;
    config.allowed_mcp_servers = allowed;
    config.denied_mcp_servers = denied;
    config.strict_known_marketplaces = strict;
    config.blocked_marketplaces = blocked;
    Ok(config)
}

async fn config(
    state: ServerState,
    identity: RequestIdentity,
    patch: Option<ModelPatch>,
) -> Result<ConfigInfo, ModelHttpError> {
    let write_receipt = patch.is_some();
    let patch = patch.map(parse_patch).transpose()?;
    let settings = state
        .global_settings
        .as_ref()
        .ok_or(ModelHttpError::Unavailable)?;
    let public = settings
        .call_async(|service, _| async move { service.read().await })
        .await
        .map_err(|_| ModelHttpError::Unavailable)?
        .map_err(|_| ModelHttpError::Unavailable)?;
    let mut view =
        project_config(serde_json::to_value(public).map_err(|_| ModelHttpError::Unavailable)?)?;
    let preference = tokio::task::spawn_blocking(move || match (patch, state.model_selector()) {
        (Some(model), Some(selector)) => {
            selector.set_default(identity.admission_scope(), model.as_ref())?;
            Ok::<_, ModelHttpError>(model)
        }
        (Some(_), None) => Err(ModelHttpError::Unavailable),
        (None, Some(selector)) => Ok(selector.default_preference(identity.admission_scope())?),
        (None, None) => Ok(None),
    })
    .await
    .map_err(|_| ModelHttpError::Unavailable)??;
    if let Some(model) = preference {
        // The desktop picker decodes the write receipt as provider/model. Its read path also
        // accepts distinct fields, which carry the unmodified model ID.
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

fn parse_patch(patch: ModelPatch) -> Result<Option<ModelRef>, ModelHttpError> {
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
    Err(ModelHttpError::InvalidModelReference)
}

/// 设置里的权限模式 `bypass` 与 `bypassPermissions` 等价，但契约只声明后者。
///
/// 旧版客户端写回的是 `bypass`；原样返回会让整份配置无法按契约解码，客户端因此读不到任何设置。
fn normalize_permission_mode_alias(fields: &mut serde_json::Map<String, Value>) {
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
#[path = "../tests/unit/global_config_http/tests.rs"]
mod tests;
