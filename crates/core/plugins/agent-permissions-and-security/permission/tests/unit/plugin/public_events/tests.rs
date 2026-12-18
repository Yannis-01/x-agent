//! 权限事件映射的注册器声明与信封直通。
//!
//! 三条事件都按注册器形态登记：登记即声明发送范围，路由由信封外层推导，载荷原样透传，
//! 对外的字段整形与事件名翻译全部在读侧的 conversions 表完成。

use super::*;
use crate::contracts::services::permission::events::{
    PermissionRulesUpdatedProperties, PermissionSessionModeChangedProperties,
    WorkingDirectoriesUpdatedProperties,
};
use crate::event_envelope::envelope;
use cordis_plugin_sdk::{Event as _, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin};
use core_contracts::sse_event::EventAppendError;
use core_runtime_services::public_events::{
    EventDelivery, EventVisibility, Notification, PublicEventPublisher,
};
use permission_contracts::events::EventEnvelope;
use serde_json::json;
use std::collections::BTreeMap;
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

/// 挂载权限事件的全部映射并返回发布记录。
async fn mounted() -> (cordis_plugin_sdk::Context, Arc<Recording>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let recording = Arc::new(Recording::default());
    let publisher: Arc<dyn PublicEventPublisher> = recording.clone();
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "record-permission-public-events",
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

/// 三条映射都按注册器形态声明：进程事件名（领域名）即唯一输出口，实例级折算为工作区可见。
#[test]
fn mappings_declare_domain_event_names_at_instance_level() {
    let mappings = mappings();
    assert_eq!(mappings.len(), 3);
    for (mapping, name) in [
        (&mappings[0], PermissionSessionModeChanged::NAME),
        (&mappings[1], PermissionRulesUpdated::NAME),
        (&mappings[2], WorkingDirectoriesUpdated::NAME),
    ] {
        assert_eq!(mapping.outputs(), &[name]);
        assert_eq!(mapping.visibility(), EventVisibility::Workspace);
    }
}

/// 模式切换的信封原样到达信封发布口：载荷保持业务字段，映射不做对外整形。
#[tokio::test]
async fn mode_changed_envelope_reaches_the_publisher_without_shaping() {
    let (root, recording) = mounted().await;
    let event = envelope::<PermissionSessionModeChanged>(
        Some("s"),
        None,
        PermissionSessionModeChangedProperties {
            mode: "plan".into(),
            revision: 1,
        },
    );
    root.parallel::<PermissionSessionModeChanged>(event)
        .await
        .unwrap();
    let envelopes = take(&recording.envelopes);
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0].1, EventDelivery::Instance);
    let published = &envelopes[0].0;
    assert_eq!(published.r#type, PermissionSessionModeChanged::NAME);
    assert_eq!(published.session_id.as_deref(), Some("s"));
    assert_eq!(published.properties, json!({"mode": "plan", "revision": 1}));
    assert!(
        take(&recording.notifications).is_empty(),
        "the mapping no longer projects notifications"
    );
}

/// 规则变更的信封原样到达信封发布口：会话级带会话，工作区级带目录，载荷都保持业务字段。
#[tokio::test]
async fn rules_updated_envelopes_reach_the_publisher_without_shaping() {
    let (root, recording) = mounted().await;
    let properties = PermissionRulesUpdatedProperties {
        allow_rules: BTreeMap::from([("session".to_owned(), vec!["read".to_owned()])]),
        deny_rules: BTreeMap::new(),
        ask_rules: BTreeMap::new(),
        revision: 2,
    };
    let session_scoped = envelope::<PermissionRulesUpdated>(Some("s"), None, properties.clone());
    root.parallel::<PermissionRulesUpdated>(session_scoped)
        .await
        .unwrap();
    let workspace_scoped = envelope::<PermissionRulesUpdated>(None, Some("/w"), properties);
    root.parallel::<PermissionRulesUpdated>(workspace_scoped)
        .await
        .unwrap();
    let envelopes = take(&recording.envelopes);
    assert_eq!(envelopes.len(), 2);
    assert_eq!(envelopes[0].1, EventDelivery::Instance);
    assert_eq!(envelopes[0].0.r#type, PermissionRulesUpdated::NAME);
    assert_eq!(envelopes[0].0.session_id.as_deref(), Some("s"));
    assert_eq!(envelopes[0].0.properties, json!({
        "allow_rules": {"session": ["read"]},
        "deny_rules": {},
        "ask_rules": {},
        "revision": 2,
    }));
    assert_eq!(envelopes[1].0.session_id, None);
    assert_eq!(envelopes[1].0.workspace.as_deref(), Some("/w"));
    assert_eq!(envelopes[1].0.properties, envelopes[0].0.properties);
    assert!(
        take(&recording.notifications).is_empty(),
        "the mapping no longer projects notifications"
    );
}

/// 目录事件的信封原样到达信封发布口：载荷保持业务字段，不再由映射注入会话标识。
#[tokio::test]
async fn working_directories_envelope_reaches_the_publisher_without_shaping() {
    let (root, recording) = mounted().await;
    let event = envelope::<WorkingDirectoriesUpdated>(
        Some("s"),
        None,
        WorkingDirectoriesUpdatedProperties {
            directories: Vec::new(),
            persist: false,
        },
    );
    root.parallel::<WorkingDirectoriesUpdated>(event)
        .await
        .unwrap();
    let envelopes = take(&recording.envelopes);
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0].1, EventDelivery::Instance);
    let published = &envelopes[0].0;
    assert_eq!(published.r#type, WorkingDirectoriesUpdated::NAME);
    assert_eq!(published.session_id.as_deref(), Some("s"));
    assert_eq!(
        published.properties,
        json!({"directories": [], "persist": false})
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
