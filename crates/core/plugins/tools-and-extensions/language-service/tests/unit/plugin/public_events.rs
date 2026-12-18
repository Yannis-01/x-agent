//! `lsp.updated` 映射的注册器声明与信封直通。
//!
//! 映射按注册器形态登记：登记即声明发送范围，路由由信封外层推导，载荷原样透传，
//! 对外的事件名与字段整形全部在读侧的 conversions 表完成。

use super::mappings;
use cordis_plugin_sdk::{
    Event as _, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use core_contracts::sse_event::EventAppendError;
use core_domain_events::EventEnvelope;
use core_runtime_services::public_events::{
    EventDelivery, EventVisibility, Notification, PublicEventPublisher,
};
use language_service_contracts::{LspStatus, LspUpdatedEvent, LspUpdatedProperties};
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

/// 挂载语言服务事件的全部映射并返回发布记录。
async fn mounted() -> (cordis_plugin_sdk::Context, Arc<Recording>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let recording = Arc::new(Recording::default());
    let publisher: Arc<dyn PublicEventPublisher> = recording.clone();
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "record-language-service-public-events",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let publisher = publisher.clone();
                    async move {
                        for mapping in mappings() {
                            mapping.subscribe(&ctx, &publisher)?;
                        }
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
    (root, recording)
}

/// 映射按注册器形态声明：领域事件名即唯一输出口，实例级折算为工作区可见。
#[test]
fn mappings_declare_the_domain_event_name_at_instance_level() {
    let mappings = mappings();
    assert_eq!(mappings.len(), 1);
    assert_eq!(mappings[0].outputs(), &[LspUpdatedEvent::NAME]);
    assert_eq!(mappings[0].outputs(), &["lsp.updated"]);
    assert_eq!(mappings[0].visibility(), EventVisibility::Workspace);
}

/// 状态信封原样到达信封发布口：工作区级事实带目录不带会话，载荷保持业务字段，
/// 映射不做对外整形。
#[tokio::test]
async fn envelopes_reach_the_publisher_without_shaping() {
    let (root, recording) = mounted().await;
    let event = LspUpdatedEvent::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e31".into(),
        "2026-12-17T00:00:00.010Z".into(),
        "/w",
        LspUpdatedProperties {
            workspace: "/w".into(),
            status: LspStatus::Reinitializing,
            error: None,
        },
    );
    root.parallel::<LspUpdatedEvent>(event).await.unwrap();
    let envelopes = take(&recording.envelopes);
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0].1, EventDelivery::Instance);
    let published = &envelopes[0].0;
    assert_eq!(published.r#type, LspUpdatedEvent::NAME);
    assert_eq!(published.session_id, None);
    assert_eq!(published.workspace.as_deref(), Some("/w"));
    assert_eq!(
        published.properties,
        json!({"workspace": "/w", "status": "reinitializing", "error": null})
    );
    assert!(
        take(&recording.notifications).is_empty(),
        "the mapping no longer projects notifications"
    );
}

/// 取出记录的发布调用。
fn take<T>(recorded: &Mutex<Vec<T>>) -> Vec<T> {
    std::mem::take(&mut recorded.lock().unwrap_or_else(|error| error.into_inner()))
}
