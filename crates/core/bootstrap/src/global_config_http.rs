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
use serde::Deserialize;
use serde_json::Value;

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
    let mut view = serde_json::to_value(public).map_err(|_| ModelHttpError::Unavailable)?;
    // Only the model selector owns these values. Old settings files can still contain both keys.
    if let Value::Object(fields) = &mut view {
        fields.remove("model");
        fields.remove("provider");
        normalize_permission_mode_alias(fields);
    }
    let mut view: ConfigInfo =
        serde_json::from_value(view).map_err(|_| ModelHttpError::Unavailable)?;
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