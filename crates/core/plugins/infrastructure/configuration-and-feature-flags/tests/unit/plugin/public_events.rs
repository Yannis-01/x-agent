//! 配置公开事件登记的单元验证：注册器声明（全局发、目录可见性）、信封直通，
//! 以及非公开信封的静默跳过。
//!
//! 这些用例不启动真实总线：发布口换成记录替身，钉住「登记声明了什么」与「信封
//! 原样到达发布口」——把对外格式塞回映射、把进程级事件降级成实例级发、或漏掉
//! 可见性补齐，都会在这里失败。落账与 wire 翻译由 `tests/global_config_http.rs`
//! 的总线用例与 sdk-integration 的读侧翻译单测覆盖。

use super::*;
use crate::plugin::config_envelope;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::sse_event::EventAppendError;
use core_domain_events::{EventEnvelope, EventVisibility as EnvelopeVisibility};
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventVisibility, Notification, PublicEventPublisher,
};
use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// 把两种发布口的调用分开记账：信封路径与旧通知路径互不掩盖。
#[derive(Default)]
struct Recording {
    envelopes: Mutex<Vec<(EventEnvelope<serde_json::Value>, EventDelivery)>>,
    notifications: Mutex<Vec<Notification>>,
}

impl PublicEventPublisher for Recording {
    fn publish<'a>(
        &'a self,
        notification: Notification,
        _visibility: EventVisibility,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        self.notifications
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(notification);
        Box::pin(std::future::ready(Ok(())))
    }

    fn publish_envelope<'a>(
        &'a self,
        envelope: EventEnvelope<serde_json::Value>,
        delivery: EventDelivery,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        self.envelopes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((envelope, delivery));
        Box::pin(std::future::ready(Ok(())))
    }
}

/// 挂载映射并返回发布记录与插件上下文（发射出口）。
async fn mounted() -> (cordis_plugin_sdk::Context, Arc<Recording>, PluginRunContext) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let recording = Arc::new(Recording::default());
    let publisher: Arc<dyn PublicEventPublisher> = recording.clone();
    let ctx_slot = Arc::new(Mutex::new(None));
    let slot = ctx_slot.clone();
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "record-config-public-events",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let publisher = publisher.clone();
                    let slot = slot.clone();
                    async move {
                        let mapping: ErasedMapping = mapping().into();
                        mapping.subscribe(&ctx, &publisher)?;
                        *slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
                        Ok::<(), std::io::Error>(())
                    }
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let ctx = ctx_slot
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        .expect("the context is stored inside the plugin");
    (root, recording, ctx)
}

/// 注册器形态的登记：映射只声明事件自己的名字，全局发折算为工作区或进程可见。
#[test]
fn mapping_declares_global_config_updated_as_global_delivery() {
    let mapping: ErasedMapping = mapping().into();
    assert_eq!(
        mapping.outputs(),
        &["global.config.updated"],
        "the catalog key is the event's own name"
    );
    assert_eq!(mapping.visibility(), EventVisibility::WorkspaceOrProcess);
}

/// 全局配置更新以信封原样到达发布口：全局发、外层不带会话与工作区、载荷直通，
/// 映射不做任何整形（可见性由发射出口补齐为公开）。
#[tokio::test]
async fn updates_reach_the_publisher_as_global_envelopes() {
    let (_root, recording, ctx) = mounted().await;
    let properties = Properties {
        info: Fields::from([("verbose".into(), json!(true))]),
        patch: Fields::from([("verbose".into(), json!(true))]),
    };
    ctx.notify_serial::<GlobalConfigUpdated>(
        EventRouting::GlobalOnly,
        config_envelope::envelope(GlobalConfigUpdated::NAME, properties),
    )
    .await
    .unwrap();
    let envelopes = recording
        .envelopes
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(envelopes.len(), 1);
    let (envelope, delivery) = &envelopes[0];
    assert_eq!(*delivery, EventDelivery::Global);
    assert_eq!(envelope.r#type, "global.config.updated");
    assert_eq!(envelope.visibility, EnvelopeVisibility::Public);
    assert!(envelope.session_id.is_none());
    assert!(envelope.workspace.is_none());
    assert_eq!(
        envelope.source.as_deref(),
        Some(config_envelope::SOURCE),
        "the envelope records its publisher"
    );
    assert_eq!(
        envelope.properties,
        json!({"info":{"verbose":true},"patch":{"verbose":true}})
    );
    assert!(
        recording
            .notifications
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty(),
        "the mapping no longer projects notifications"
    );
}

/// 非公开信封不是对外事件：映射静默跳过，不发布也不报错。
#[tokio::test]
async fn internal_envelopes_stay_silent() {
    let (_root, recording, ctx) = mounted().await;
    let properties = Properties {
        info: Fields::new(),
        patch: Fields::new(),
    };
    ctx.notify_serial::<GlobalConfigUpdated>(
        EventRouting::GlobalOnly,
        EventEnvelope::new(
            "00000000-0000-7000-8000-000000000001",
            GlobalConfigUpdated::NAME,
            "2026-12-17T00:00:00.000Z",
            properties,
        )
        .with_visibility(EnvelopeVisibility::Internal),
    )
    .await
    .unwrap();
    assert!(
        recording
            .envelopes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty(),
        "an internal envelope must not reach the publisher"
    );
    assert!(
        recording
            .notifications
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    );
}
