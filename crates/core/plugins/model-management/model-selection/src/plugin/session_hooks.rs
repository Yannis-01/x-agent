//! 创建事件负责按请求初始化选模。单会话 GET 在返回前补齐 SDK 的 SessionModel。

use super::TranscriptSelection;
use context_management_contracts::session::{
    service::{SessionInfoGetEvent, session_meta::SessionMetaCreateEvent},
    session_meta::MetaCreatePayload,
};
use cordis_plugin_sdk::{
    CallbackError, Listener, ListenerOptions, PluginRunContext, ResourceError,
};
use core_contracts::ModelRef;
use model_selection_contracts::TranscriptModelWrite;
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
                if let Some(model) = reader.store.for_response(&body).await {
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
