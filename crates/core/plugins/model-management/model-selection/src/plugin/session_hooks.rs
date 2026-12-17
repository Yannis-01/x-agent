//! 创建事件负责按请求初始化选模。单会话 GET 在返回前补齐 SDK 的 SessionModel。

use super::Selection;
use context_management_contracts::session::{
    service::{
        MessageCreatedEvent, SessionClosedEvent, SessionDeletedEvent, SessionInfoGetEvent,
        session_meta::{SessionMetaChangePostEvent, SessionMetaCreateEvent},
    },
    session::{MessageCreatedPayload, SessionClosedPayload, SessionDeletedPayload},
    session_meta::{MetaChangeAppliedPayload, MetaCreatePayload},
};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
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
    selection: &Arc<Selection>,
    models: &crate::TranscriptModelStore,
) -> Result<(), ResourceError> {
    let creator = selection.clone();
    context.on(Listener::<SessionMetaCreateEvent>::new(
        move |_, envelope: EventEnvelope<MetaCreatePayload>| {
            let creator = creator.clone();
            async move {
                // HTTP 入口已按调用方权限校验结构化 model。无显式选模时由入口按身份选默认值。
                let session_id = envelope.session_id();
                let payload = envelope.properties;
                if let Some(model) = payload.params.get("model").and_then(request_model) {
                    creator
                        .initialize(&session_id, &model)
                        .await
                        .map_err(|_| CallbackError::new("failed to initialize session model"))?;
                }
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))?;

    // A title or another durable metadata change can materialize the transcript
    // before the first message. Never cause another write for our own update.
    let store = models.clone();
    context.on(Listener::<SessionMetaChangePostEvent>::new(
        move |_, envelope: EventEnvelope<MetaChangeAppliedPayload>| {
            let store = store.clone();
            async move {
                let session_id = envelope.session_id();
                if envelope.properties.plugin_name != crate::PLUGIN_ID {
                    store
                        .materialized(&session_id)
                        .await
                        .map_err(|_| CallbackError::new("failed to persist initial model"))?;
                }
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))?;
    let store = models.clone();
    context.on(Listener::<MessageCreatedEvent>::new(
        move |_, envelope: EventEnvelope<MessageCreatedPayload>| {
            let store = store.clone();
            async move {
                store
                    .materialized(&envelope.session_id())
                    .await
                    .map_err(|_| CallbackError::new("failed to persist initial model"))
            }
        },
    )
    .options(ListenerOptions::global()))?;
    let store = models.clone();
    context.on(Listener::<SessionClosedEvent>::observer(
        move |_, envelope: EventEnvelope<SessionClosedPayload>| {
            store.forget(&envelope.session_id());
            async { Ok(()) }
        },
    )
    .options(ListenerOptions::global()))?;
    let store = models.clone();
    context.on(Listener::<SessionDeletedEvent>::observer(
        move |_, envelope: EventEnvelope<SessionDeletedPayload>| {
            store.forget(&envelope.session_id());
            async { Ok(()) }
        },
    )
    .options(ListenerOptions::global()))?;

    let reader = selection.clone();
    context.on(
        Listener::<SessionInfoGetEvent>::around(move |_, mut body: Value, next| {
            let reader = reader.clone();
            Box::pin(async move {
                if let Some(model) = response_model(&reader, &mut body).await {
                    let resolved = match (&model.provider_id, &reader.config.model_resolver) {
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

// Use the existing snapshot when present. On a first read, let the selector
// confirm the session and persist the current default.
async fn response_model(reader: &Selection, body: &mut Value) -> Option<ModelRef> {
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
    let session = reader.transcript().ok()?.session(&id).await.ok()?;
    let value = session.value().await.ok()??;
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
