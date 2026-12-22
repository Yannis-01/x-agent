//! Publish only complete user views. Existing ConfigChanged notices remain per file
//! and may refer to a project .cac.json, so they cannot be forwarded to the global stream.
//!
//! `global.config.updated` 以注册器形态登记：映射只声明「这个事件发 SSE、全局发」，
//! 路由由信封外层推导（进程级事实不带会话与工作区），载荷原样透传，映射不投影、
//! 不整形。事件由 [`mount`] 的监听循环以统一信封发射，发布失败（例如合法编辑超过
//! 账本单条上限）时退回空补丁刷新通知，与旧路径同口径。
use crate::{
    UserGlobalSettings,
    http::global_config::project_config,
    plugin::config_envelope,
    settings::{
        SettingsEngine,
        global_changes::{GlobalChange, Projection},
    },
};
use agent_runtime_contracts::TurnAdmissionScope;
use configuration_and_feature_flags_contracts::settings::Document;
use cordis_plugin_sdk::{Event, EventRouting, PluginRunContext};
use core_contracts::ModelRef;
use core_domain_events::EventEnvelope;
use core_runtime_services::public_events::{EventDelivery, EventMapping, PublicEventMappingService};
use core_wire::events::global::EventGlobalConfigUpdatedProperties as Properties;
use model_access_contracts::ModelSelectionBackend;
use serde_json::Value;
use std::{collections::BTreeMap, io, sync::Arc};
use tokio::{sync::broadcast::error::RecvError, task::JoinHandle};

struct GlobalConfigUpdated;
impl Event for GlobalConfigUpdated {
    const NAME: &'static str = "global.config.updated";
    type Args = EventEnvelope<Properties>;
    type Output = ();
}

/// 注册器形态的登记：事件名就是对外名，全局发折算为工作区或进程可见。
fn mapping() -> EventMapping<GlobalConfigUpdated> {
    EventMapping::<GlobalConfigUpdated>::envelope_typed(EventDelivery::Global)
}

pub(super) fn mount(
    ctx: &PluginRunContext,
    engine: &Arc<SettingsEngine>,
    settings: Arc<UserGlobalSettings>,
) -> io::Result<Option<JoinHandle<()>>> {
    let Ok(registry) = ctx.service_snapshot::<PublicEventMappingService>() else {
        return Ok(None);
    };
    registry.register(ctx, vec![mapping().into()])?;
    let ctx = ctx.clone();
    let engine = engine.clone();
    let mut changes = engine.global_changes();
    Ok(Some(tokio::spawn(async move {
        loop {
            let change = tokio::select! {
                biased;
                _ = ctx.cancelled() => break,
                change = changes.recv() => match change {
                    Ok(change) => change,
                    Err(RecvError::Closed) => break,
                    Err(RecvError::Lagged(skipped)) => {
                        // Do not replay stale snapshots after asking the client to refresh.
                        changes = changes.resubscribe();
                        tracing::warn!(skipped, "Global configuration notification backlog");
                        request_refresh(&ctx).await;
                        continue;
                    }
                }
            };
            let record = engine.clone();
            let settings = settings.clone();
            // Keep projection and model storage off the settings lock and HTTP executor.
            let properties = match tokio::task::spawn_blocking(move || {
                project(&record, &settings, change)
            })
            .await
            {
                Ok(Ok(Some(properties))) => properties,
                Ok(Ok(None)) => continue,
                _ => {
                    agent_telemetry::event!(Warn, "Global configuration projection failed");
                    tracing::warn!("Global configuration projection failed");
                    request_refresh(&ctx).await;
                    continue;
                }
            };
            if ctx
                .notify_serial::<GlobalConfigUpdated>(
                    EventRouting::GlobalOnly,
                    config_envelope::envelope(GlobalConfigUpdated::NAME, properties),
                )
                .await
                .is_err()
            {
                // A valid edit may exceed the journal's record limit once it appears
                // in both info and patch. Do not truncate a value or retry the write.
                request_refresh(&ctx).await;
            }
        }
    })))
}

// A normal update always has a nonempty patch, including deletion of the last key.
// An empty pair tells the client to obtain a fresh snapshot from GET /global/config.
async fn request_refresh(ctx: &PluginRunContext) {
    let refresh = Properties {
        info: Fields::new(),
        patch: Fields::new(),
    };
    if ctx
        .notify_serial::<GlobalConfigUpdated>(
            EventRouting::GlobalOnly,
            config_envelope::envelope(GlobalConfigUpdated::NAME, refresh),
        )
        .await
        .is_err()
    {
        agent_telemetry::event!(Warn, "Global configuration refresh notification failed");
        tracing::warn!("Global configuration refresh notification failed");
    }
}

type Fields = BTreeMap<String, Value>;

fn fields(document: Document) -> Result<Fields, ()> {
    let view = project_config(serde_json::to_value(document).map_err(|_| ())?).map_err(|_| ())?;
    serde_json::from_value(serde_json::to_value(view).map_err(|_| ())?).map_err(|_| ())
}

fn difference(before: &Fields, after: &Fields) -> Fields {
    let mut patch: Fields = after
        .iter()
        .filter(|(key, value)| before.get(*key) != Some(*value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for key in before.keys().filter(|key| !after.contains_key(*key)) {
        patch.insert(key.clone(), Value::Null);
    }
    patch
}

fn project(
    engine: &SettingsEngine,
    settings: &UserGlobalSettings,
    change: GlobalChange,
) -> Result<Option<Properties>, ()> {
    let (mut info, patch, preference) = match engine.project_change(change).map_err(|_| ())? {
        Projection::Settings { before, after } => {
            let info = fields(after)?;
            let patch = difference(&fields(before)?, &info);
            if patch.is_empty() {
                return Ok(None);
            }
            let preference = match settings.model_selector() {
                Some(selector) => selector
                    .call(|selector, _| selector.default_preference(TurnAdmissionScope::Launcher))
                    .map_err(|_| ())?
                    .map_err(|_| ())?,
                None => None,
            };
            (info, patch, preference)
        }
        Projection::Model {
            settings,
            preference,
        } => {
            let value = preference.as_ref().map(model_reference).unwrap_or_default();
            (
                fields(settings)?,
                Fields::from([("model".into(), Value::String(value))]),
                preference,
            )
        }
    };
    if let Some(model) = preference {
        info.insert(
            "provider".into(),
            Value::String(model.provider_id.unwrap_or_default()),
        );
        info.insert("model".into(), Value::String(model.model_id));
    }
    Ok(Some(Properties { info, patch }))
}

fn model_reference(model: &ModelRef) -> String {
    match &model.provider_id {
        Some(provider) => format!("{provider}/{}", model.model_id),
        None => model.model_id.clone(),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events.rs"]
mod tests;
