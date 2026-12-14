//! 创建事件负责按请求初始化选模。单会话 GET 在返回前补齐 SDK 的 SessionModel。

use super::TranscriptSelection;
use context_management_contracts::session::{
    service::{SessionInfoGetEvent, session_meta::SessionMetaCreateEvent},
    session_meta::MetaCreatePayload,
};
use cordis_plugin_sdk::{
    CallbackError, Listener, ListenerOptions, PluginRunContext, ResourceError,
};
use core_contracts::{ModelRef, ModelRouteScope, SessionId};
use core_runtime_services::{http_server::RequestPrincipal, llm::model_route_principal};
use model_selection_contracts::{SessionModelRequest, TranscriptModelSelect, TranscriptModelWrite};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) fn mount(
    context: &PluginRunContext,
    selection: &Arc<TranscriptSelection>,
) -> Result<(), ResourceError> {
    let creator = selection.clone();
    context.on(
        Listener::<SessionMetaCreateEvent>::new(move |_, payload: MetaCreatePayload| {
            let creator = creator.clone();
            async move {
                // HTTP 入口已按调用方权限校验结构化 model。无显式选模时由入口按身份选默认值。
                if let Some(model) = payload.params.get("model").and_then(request_model) {
                    creator
                        .initialize(&payload.session_id, &model)
                        .await
                        .map_err(|_| CallbackError::new("failed to initialize session model"))?;
                } else {
                    // Make an empty projection distinguishable from an unknown session.
                    // The authenticated HTTP caller still owns scoped default selection.
                    creator
                        .store
                        .warm(&payload.session_id)
                        .await
                        .map_err(|_| CallbackError::new("failed to load session model"))?;
                }
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;

    let reader = selection.clone();
    context.on(
        Listener::<SessionInfoGetEvent>::around(move |_, mut body: Value, next| {
            let reader = reader.clone();
            Box::pin(async move {
                if let Some(model) = response_model(&reader, &mut body).await {
                    let resolved = match (&model.provider_id, &reader.model_resolver) {
                        (None, Some(resolve)) => resolve(None, model),
                        _ => Some(model),
                    };
                    if let Some(ModelRef {
                        provider_id: Some(provider),
                        model_id,
                    }) = resolved
                    {
                        body["model"] = json!({"providerID": provider, "id": model_id});
                    }
                }
                next.run(body).await
            })
        })
        .options(ListenerOptions::global()),
    )?;
    Ok(())
}

// Use the existing snapshot when present. On a first read, let the same
// authorized selector as GET /model confirm the session and persist the choice.
async fn response_model(reader: &TranscriptSelection, body: &mut Value) -> Option<ModelRef> {
    use crate::session_model_selection::decode_model;
    if let Some(value) = body.pointer("/metadata/current_model") {
        return decode_model(value.clone()).ok();
    }
    let routes = match model_route_principal()? {
        RequestPrincipal::Launcher => None,
        RequestPrincipal::Device { owner_id } => Some(ModelRouteScope::new(owner_id, None)),
    };
    let id = SessionId::from(body.get("id")?.as_str()?);
    reader
        .select(&id, routes, SessionModelRequest::Read)
        .await
        .ok()?;
    let value = reader.store.value(&id).await.ok()??;
    let model = decode_model(value.clone()).ok()?;
    body["metadata"]["current_model"] = value;
    Some(model)
}

fn request_model(value: &Value) -> Option<ModelRef> {
    let provider = value.get("providerID")?.as_str()?;
    let id = value.get("id")?.as_str()?;
    if provider.trim().is_empty() || id.trim().is_empty() {
        return None;
    }
    Some(ModelRef {
        provider_id: Some(provider.to_owned()),
        model_id: id.to_owned(),
    })
}
