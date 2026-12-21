//! 模型插件只公开可交付的字段，SDK 在输出时转换成客户端协议。
use cac_llm_contracts::events::public_model_binding;
use configuration_and_feature_flags_contracts::{
    services::{ConfigChanged, ConfigSchemaRegistry, SettingsProvider},
    settings::{FieldSpec, Registration, SettingsValue},
};
use cordis_plugin_sdk::{
    CallbackError, Event, InjectSpec, Listener, ListenerOptions, PluginRunContext, ServiceRef,
};
use core_contracts::structured_model::{ContentBlock, StopReason};
use core_domain_events::EventEnvelope;
use core_runtime_services::{
    lifecycle::{LaunchContextService, launch_mode},
    public_events::{ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService},
};
use model_access_contracts::events as model;
use model_providers_contracts::events as providers;
use serde_json::{Value, json};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events.rs"]
mod tests;

pub(super) async fn register(context: &PluginRunContext) -> io::Result<()> {
    let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() else {
        return Ok(());
    };
    let enabled = result_delivery(context).await?;
    let mappings = mappings(context, enabled)?;
    registry.register(context, mappings)
}

// Cordis 的同名事件必须具有相同的 Rust 类型。原始载荷只供进程内使用，
// 过滤后用独立的公开类型交给统一信封映射，保留同一事实的 UUID 和时间。
fn project<E, P, Out>(
    context: &PluginRunContext,
    delivery: EventDelivery,
    select: impl Fn(&P) -> Option<Value> + Send + Sync + 'static,
) -> io::Result<ErasedMapping>
where
    E: Event<Args = EventEnvelope<P>, Output = ()>,
    Out: Event<Args = EventEnvelope<Value>, Output = ()>,
    P: 'static,
{
    let root = context.context().root();
    context
        .on(Listener::<E>::observer(move |_, event| {
            let allowed = match delivery {
                EventDelivery::Instance => public_model_binding(&root, &event).is_some(),
                EventDelivery::Global => public_deployment(&event),
            };
            let pending = if allowed && event.r#type == E::NAME {
                select(&event.properties).map(|properties| {
                    root.parallel::<Out>(EventEnvelope {
                        uuid: event.uuid,
                        r#type: Out::NAME.into(),
                        timestamp: event.timestamp,
                        source: event.source,
                        visibility: event.visibility,
                        workspace: event.workspace,
                        session_id: event.session_id,
                        meta: event.meta,
                        version: event.version,
                        properties,
                    })
                })
            } else {
                None
            };
            async move {
                if let Some(pending) = pending {
                    pending.await.map_err(CallbackError::with_source)?;
                }
                Ok(())
            }
        })
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    Ok(EventMapping::<Out>::envelope(delivery).into())
}

// 只有部署目录可进入进程级事件流。用户目录即使没有工作区，也不能广播。
fn public_deployment<P>(event: &EventEnvelope<P>) -> bool {
    event.visibility == core_domain_events::EventVisibility::Public
        && event.session_id.is_none()
        && event.workspace.is_none()
        && !event
            .meta
            .tags
            .as_ref()
            .is_some_and(|tags| tags.contains_key("owner_id"))
}

fn mappings(
    context: &PluginRunContext,
    enabled: Arc<AtomicBool>,
) -> io::Result<Vec<ErasedMapping>> {
    macro_rules! public {
        ($event:ty, $name:literal, $delivery:ident, $select:expr) => {{
            struct Public;
            impl Event for Public {
                const NAME: &'static str = concat!("cac-llm/public.", $name);
                type Args = EventEnvelope<Value>;
                type Output = ();
            }
            project::<$event, _, Public>(context, EventDelivery::$delivery, $select)?
        }};
    }
    Ok(vec![
        public!(
            providers::CatalogUpdatedEvent,
            "catalog.updated",
            Global,
            |_| Some(json!({}))
        ),
        public!(
            providers::CatalogModelUpdatedEvent,
            "catalog.model_updated",
            Global,
            |p| {
                let caps = p.capabilities.as_ref();
                Some(json!({
                    "revision": p.revision, "provider_id": p.provider_id, "model_id": p.model_id,
                    "enabled": caps.is_some(),
                    "context_window": caps.and_then(|c| c.context_window),
                    "max_input_tokens": caps.and_then(|c| c.max_input_tokens),
                    "max_output_tokens": caps.and_then(|c| c.max_output_tokens),
                }))
            }
        ),
        public!(
            providers::SessionModelPermissionLostEvent,
            "session.model_permission_lost",
            Instance,
            |p| {
                let reason = match p.reason {
                    providers::PermissionLossReason::PermissionLost => "permission_lost",
                    providers::PermissionLossReason::ModelNotInCatalog => "model_not_in_catalog",
                };
                Some(json!({"model": p.model, "reason": reason, "message": p.message}))
            }
        ),
        public!(
            providers::SessionModelPermissionRestoredEvent,
            "session.model_permission_restored",
            Instance,
            |p| Some(json!({"model": p.model}))
        ),
        public!(
            providers::CatalogEmptyEvent,
            "catalog.empty",
            Instance,
            |p| {
                let reason = match p.reason {
                    providers::CatalogEmptyReason::CatalogFetchFailed => "catalog_fetch_failed",
                };
                Some(json!({"reason": reason, "message": p.message}))
            }
        ),
        public!(
            model::StreamingFallbackEvent,
            "retry.streaming_fallback",
            Instance,
            |p| {
                let mode = match p.recovery_mode {
                    model::RecoveryMode::NonStreaming => "non_streaming",
                };
                Some(json!({"recovery_mode": mode}))
            }
        ),
        // 最终失败由运行时发布，模型域只报告已安排的重试。
        public!(
            model::SessionRetryScheduledEvent,
            "session.retry_scheduled",
            Instance,
            |p| {
                Some(json!({
                    "error_category": p.error_category.code(),
                    "retry_number": p.retry_number,
                    "max_retries": p.max_retries,
                    "delay_ms": p.delay_ms
                }))
            }
        ),
        public!(
            model::SessionModelResultReadyEvent,
            "session.model_result_ready",
            Instance,
            move |p| { enabled.load(Ordering::Acquire).then(|| public_result(p)) }
        ),
    ])
}

// 在写入事件日志之前筛选内容。思考块、未知停止原因和上游错误原文均不对外发送。
fn public_result(payload: &model::SessionModelResultReady) -> Value {
    match &payload.result {
        model::ModelCallResult::Succeeded {
            message_id,
            content,
            usage,
            stop_reason,
        } => {
            let content: Vec<_> = content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(json!({"type": "text", "text": text})),
                    ContentBlock::ToolUse {
                        id, name, input, ..
                    } => Some(json!({
                        "type": "tool_use", "id": id, "name": name, "input": input
                    })),
                    _ => None,
                })
                .collect();
            let stop = match stop_reason {
                StopReason::EndTurn => "end_turn",
                StopReason::MaxTokens => "max_tokens",
                StopReason::StopSequence => "stop_sequence",
                StopReason::ToolUse => "tool_use",
                StopReason::PauseTurn => "pause_turn",
                StopReason::Compaction => "compaction",
                StopReason::Refusal => "refusal",
                StopReason::ContextWindowExceeded => "context_window_exceeded",
                _ => "unknown",
            };
            json!({
                "kind": "reply", "model_request_id": payload.model_request_id,
                "model_id": payload.model_id, "message_id": message_id,
                "content": content, "stop_reason": stop,
                "input_tokens": usage.input_tokens, "output_tokens": usage.output_tokens,
                "cached_input_tokens": usage.cached_input_tokens,
            })
        }
        model::ModelCallResult::Failed(error) => json!({
            "kind": "failed", "model_request_id": payload.model_request_id,
            "error_code": error.code, "message": error.message,
        }),
    }
}

const EMIT_SDK_MESSAGE: &str = "emitSdkMessage";

// Settings 可晚于推理服务就绪。只刷新开关，不重启推理服务，也不重复登记映射。
async fn result_delivery(context: &PluginRunContext) -> io::Result<Arc<AtomicBool>> {
    let enabled = Arc::new(AtomicBool::new(false));
    let flag = enabled.clone();
    context
        .inject(
            "cac-llm.result-delivery",
            InjectSpec::none()
                .optional::<ConfigSchemaRegistry>()
                .optional::<SettingsProvider>()
                .optional::<LaunchContextService>(),
            move |ctx| bind_delivery(ctx, flag.clone()),
        )
        .await
        .map_err(io::Error::other)?;
    Ok(enabled)
}

async fn bind_delivery(ctx: PluginRunContext, enabled: Arc<AtomicBool>) -> io::Result<()> {
    enabled.store(false, Ordering::Release);
    if let Ok(registry) = ctx.get::<ConfigSchemaRegistry>() {
        let field = FieldSpec::boolean(EMIT_SDK_MESSAGE).default_value(false);
        registry
            .call(|registry, _| {
                registry.register_fields(Registration::new(crate::PLUGIN_ID, [field]))
            })
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
    }
    let headless = launch_mode(&ctx).is_non_interactive();
    let settings = ctx.get::<SettingsProvider>().ok();
    enabled.store(
        sdk_messages_enabled(headless, settings.as_ref()).await,
        Ordering::Release,
    );
    if !headless && let Some(settings) = settings {
        ctx.on(Listener::<ConfigChanged>::observer(move |_, _| {
            let settings = settings.clone();
            let enabled = enabled.clone();
            async move {
                let value = sdk_messages_enabled(false, Some(&settings)).await;
                enabled.store(value, Ordering::Release);
                Ok(())
            }
        })
        .options(ListenerOptions::global()))
            .map_err(io::Error::other)?;
    }
    Ok(())
}

async fn sdk_messages_enabled(
    headless: bool,
    settings: Option<&ServiceRef<SettingsProvider>>,
) -> bool {
    if headless {
        return true;
    }
    let Some(settings) = settings else {
        return false;
    };
    settings
        .call_async(
            |service, _| async move { service.for_owner(crate::PLUGIN_ID).read_user().await },
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|layer| layer.values)
        .and_then(|values| {
            values
                .get(EMIT_SDK_MESSAGE)
                .and_then(SettingsValue::as_bool)
        })
        .unwrap_or(false)
}
