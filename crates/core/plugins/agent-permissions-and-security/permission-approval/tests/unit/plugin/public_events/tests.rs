//! 审批事件映射的注册器声明与信封直通。
//!
//! 四条事件都按注册器形态登记：登记即声明发送范围，路由由信封外层推导，载荷原样透传，
//! 对外的字段整形与事件名翻译全部在读侧的 conversions 表完成。

use super::*;
use cordis_plugin_sdk::{
    Event as _, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use core_contracts::sse_event::EventAppendError;
use core_runtime_services::public_events::{
    EventDelivery, EventVisibility, Notification, PublicEventPublisher,
};
use permission_contracts::events::{
    EventEnvelope, PermissionEffectOutcome, PermissionReply, PermissionRequestAsked,
    PermissionRequestAskedProperties, PermissionRequestEffectResolved,
    PermissionRequestEffectResolvedProperties, PermissionRequestOutcome,
    PermissionRequestResolved, PermissionRequestResolvedProperties, PermissionRequestTimedOut,
    PermissionRequestTimedOutProperties, PublicEvent,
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
            .unwrap()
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
            .unwrap()
            .push((envelope, delivery));
        Box::pin(std::future::ready(Ok(())))
    }
}

/// 挂载审批事件的全部映射并返回发布记录。
async fn mounted() -> (cordis_plugin_sdk::Context, Arc<Recording>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let recording = Arc::new(Recording::default());
    let publisher: Arc<dyn PublicEventPublisher> = recording.clone();
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "record-approval-public-events",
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

/// 四条映射都按注册器形态声明：进程事件名（领域名）即唯一输出口，实例级折算为工作区可见。
#[test]
fn mappings_declare_domain_event_names_at_instance_level() {
    let mappings = mappings();
    assert_eq!(mappings.len(), 4);
    for (mapping, name) in [
        (&mappings[0], PermissionRequestAsked::NAME),
        (&mappings[1], PermissionRequestTimedOut::NAME),
        (&mappings[2], PermissionRequestResolved::NAME),
        (&mappings[3], PermissionRequestEffectResolved::NAME),
    ] {
        assert_eq!(mapping.outputs(), &[name]);
        assert_eq!(mapping.visibility(), EventVisibility::Workspace);
    }
}

/// asked 的信封原样到达信封发布口：载荷保持业务字段，继承树不进入序列化结果。
#[tokio::test]
async fn asked_envelope_reaches_the_publisher_without_shaping() {
    let (root, recording) = mounted().await;
    let properties = PermissionRequestAskedProperties {
            extras: Default::default(),
        request_id: "perm-1".into(),
        tool: "Bash".into(),
        input: serde_json::Map::from_iter([(
            "command".to_owned(),
            json!("git status"),
        )]),
        patterns: vec!["Bash(git status)".into()],
        always: Vec::new(),
        call_id: Some("call-1".into()),
        message_id: Some("msg-1".into()),
        identity: None,
    };
    root.parallel::<PermissionRequestAsked>(PermissionRequestAsked::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21".into(),
        "2026-12-08T02:08:00.407Z".into(),
        Some("root"),
        None,
        properties,
    ))
    .await
    .unwrap();
    let envelopes = take(&recording.envelopes);
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0].1, EventDelivery::Instance);
    let published = &envelopes[0].0;
    assert_eq!(published.r#type, PermissionRequestAsked::NAME);
    assert_eq!(published.session_id.as_deref(), Some("root"));
    assert_eq!(
        published.properties,
        json!({
            "request_id": "perm-1",
            "tool": "Bash",
            "input": { "command": "git status" },
            "patterns": ["Bash(git status)"],
            "always": [],
            "call_id": "call-1",
            "message_id": "msg-1"
        })
    );
    assert!(
        take(&recording.notifications).is_empty(),
        "the mapping no longer projects notifications"
    );
}

/// 到期、终态与长期授权结果的信封原样到达信封发布口：载荷保持业务字段，映射不做对外整形。
#[tokio::test]
async fn terminal_envelopes_reach_the_publisher_without_shaping() {
    let (root, recording) = mounted().await;
    root.parallel::<PermissionRequestTimedOut>(PermissionRequestTimedOut::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e22".into(),
        "2026-12-08T02:08:01.407Z".into(),
        Some("root"),
        None,
        PermissionRequestTimedOutProperties {
            extras: Default::default(),
            request_id: "perm-1".into(),
            reason: "permission wait timed out".into(),
            identity: None,
        },
    ))
    .await
    .unwrap();
    root.parallel::<PermissionRequestResolved>(PermissionRequestResolved::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e23".into(),
        "2026-12-08T02:08:02.407Z".into(),
        Some("root"),
        None,
        PermissionRequestResolvedProperties {
            extras: Default::default(),
            request_id: "perm-1".into(),
            outcome: PermissionRequestOutcome::Approved,
            reply: Some(PermissionReply::Once),
            revision: 1,
            identity: None,
        },
    ))
    .await
    .unwrap();
    root.parallel::<PermissionRequestEffectResolved>(
        PermissionRequestEffectResolved::envelope(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e24".into(),
            "2026-12-08T02:08:03.407Z".into(),
            Some("root"),
            None,
            PermissionRequestEffectResolvedProperties {
            extras: Default::default(),
                request_id: "perm-1".into(),
                outcome: PermissionEffectOutcome::Applied,
                effective_reply: Some(PermissionReply::Always),
                reason: None,
                revision: 2,
                identity: None,
            },
        ),
    )
    .await
    .unwrap();
    let envelopes = take(&recording.envelopes);
    assert_eq!(envelopes.len(), 3);
    for (envelope, delivery) in &envelopes {
        assert_eq!(*delivery, EventDelivery::Instance);
        assert_eq!(envelope.session_id.as_deref(), Some("root"));
    }
    assert_eq!(envelopes[0].0.r#type, PermissionRequestTimedOut::NAME);
    assert_eq!(
        envelopes[0].0.properties,
        json!({ "request_id": "perm-1", "reason": "permission wait timed out" })
    );
    assert_eq!(envelopes[1].0.r#type, PermissionRequestResolved::NAME);
    assert_eq!(
        envelopes[1].0.properties,
        json!({
            "request_id": "perm-1",
            "outcome": "approved",
            "reply": "once",
            "revision": 1
        })
    );
    assert_eq!(envelopes[2].0.r#type, PermissionRequestEffectResolved::NAME);
    assert_eq!(
        envelopes[2].0.properties,
        json!({
            "request_id": "perm-1",
            "outcome": "applied",
            "effective_reply": "always",
            "revision": 2
        })
    );
    assert!(
        take(&recording.notifications).is_empty(),
        "the mapping no longer projects notifications"
    );
}

/// 取出记录的发布调用。
fn take<T>(recorded: &Mutex<Vec<T>>) -> Vec<T> {
    std::mem::take(&mut recorded.lock().unwrap())
}
