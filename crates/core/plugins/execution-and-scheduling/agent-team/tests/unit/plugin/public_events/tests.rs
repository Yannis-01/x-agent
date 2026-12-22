//! 团队事件公开登记的单元验证：注册器声明（发送范围与目录可见性）、信封直通，
//! 以及发射出口对无路由会话事件的静默守卫。
//!
//! 这些用例不启动真实总线：发布口换成记录替身，钉住「登记声明了什么」与「信封
//! 原样到达发布口」——把对外格式塞回映射、把无会话的会话级事件降级成全局发、或
//! 漏掉可见性补齐，都会在这里失败。落账与 wire 翻译由 `tests/plugin.rs` 的总线用例
//! 与 sdk-integration 的读侧翻译单测覆盖。

use super::*;
use crate::team::TeamEventSink;
use agent_team_contracts::team::MemberStatus;
use agent_team_contracts::team::events::LIVE_TEAM_EVENT_NAMES;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{PluginRunContext, PreparedPlugin, Runtime};
use core_contracts::sse_event::EventAppendError;
use core_domain_events::{EventEnvelope, EventVisibility as EnvelopeVisibility};
use core_runtime_services::public_events::{EventDelivery, EventVisibility, PublicEventPublisher};
use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 用例里的 leader 会话标识（也是信封的路由事实）。
const LEADER_SESSION: &str = "parent-session";

/// 记录信封发布口的调用。
#[derive(Default)]
struct Recording {
    envelopes: Mutex<Vec<(EventEnvelope<serde_json::Value>, EventDelivery)>>,
}

impl PublicEventPublisher for Recording {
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

/// 挂载 5 条团队事件映射并返回发布记录与发射出口。
async fn mounted() -> (cordis_plugin_sdk::Context, Arc<Recording>, TeamEventSink) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let recording = Arc::new(Recording::default());
    let publisher: Arc<dyn PublicEventPublisher> = recording.clone();
    let sink_slot = Arc::new(Mutex::new(None));
    let slot = sink_slot.clone();
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "record-agent-team-public-events",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let publisher = publisher.clone();
                    let slot = slot.clone();
                    async move {
                        for mapping in mappings() {
                            mapping.subscribe(&ctx, &publisher)?;
                        }
                        *slot.lock().unwrap_or_else(|error| error.into_inner()) =
                            Some(TeamEventSink::new(&ctx));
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
    let sink = sink_slot
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        .expect("the sink is created inside the plugin");
    (root, recording, sink)
}

/// 轮询直到发布口收到至少 `count` 条信封；发射是异步派发，这里只等它到达。
async fn wait_envelopes(
    recording: &Recording,
    count: usize,
) -> Vec<(EventEnvelope<serde_json::Value>, EventDelivery)> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let envelopes = recording
            .envelopes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if envelopes.len() >= count {
            return envelopes;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {count} envelopes, got {envelopes:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 注册器形态的登记：每条映射只声明事件自己的名字（领域名即输出口），顺序与
/// 契约的 [`LIVE_TEAM_EVENT_NAMES`] 一致；会话级三类实例级发（目录可见性折算为
/// 工作区），进程级两类全局发（折算为工作区或进程）。
#[test]
fn mappings_declare_the_live_team_events() {
    let mappings = mappings();
    assert_eq!(mappings.len(), LIVE_TEAM_EVENT_NAMES.len());
    for (mapping, name) in mappings.iter().zip(LIVE_TEAM_EVENT_NAMES) {
        assert_eq!(
            mapping.outputs(),
            &[name],
            "the catalog key is the event's own name"
        );
    }
    for mapping in &mappings[..3] {
        assert_eq!(mapping.visibility(), EventVisibility::Workspace);
    }
    for mapping in &mappings[3..] {
        assert_eq!(mapping.visibility(), EventVisibility::WorkspaceOrProcess);
    }
}

/// 会话级三条经发射出口原样到达信封发布口：实例级发，路由字段与载荷都在信封上，
/// 映射不做任何整形（可见性由发射出口补齐为公开）。
#[tokio::test]
async fn session_events_reach_the_publisher_routed_by_the_leader_session() {
    let (_root, recording, sink) = mounted().await;
    sink.member_status_changed(
        "refactor",
        "explorer",
        Some("agent-1"),
        Some(LEADER_SESSION),
        MemberStatus::Running,
    );
    sink.member_mode_changed(
        "refactor",
        "explorer",
        Some("agent-1"),
        Some(LEADER_SESSION),
        None,
        "acceptEdits",
        "lead",
    );
    sink.member_terminated("refactor", "explorer", Some(LEADER_SESSION), "terminated");
    let envelopes = wait_envelopes(&recording, 3).await;
    for (envelope, delivery) in &envelopes {
        assert_eq!(*delivery, EventDelivery::Instance);
        assert_eq!(envelope.session_id.as_deref(), Some(LEADER_SESSION));
        assert_eq!(envelope.source.as_deref(), Some("agent-team"));
        assert_eq!(envelope.visibility, EnvelopeVisibility::Public);
    }
    let (status, _) = &envelopes[0];
    assert_eq!(status.r#type, "team.member.status.changed");
    assert_eq!(
        status.properties,
        json!({
            "sessionID": LEADER_SESSION,
            "team_name": "refactor",
            "member_name": "explorer",
            "member_status": "running",
            "member_agent_id": "agent-1",
        })
    );
    let (mode, _) = &envelopes[1];
    assert_eq!(mode.r#type, "team.member.mode.changed");
    assert_eq!(
        mode.properties,
        json!({
            "sessionID": LEADER_SESSION,
            "team_name": "refactor",
            "member_name": "explorer",
            "member_agent_id": "agent-1",
            "current_mode": "acceptEdits",
            "changed_by": "lead",
        })
    );
    let (terminated, _) = &envelopes[2];
    assert_eq!(terminated.r#type, "team.member.terminated");
    assert_eq!(
        terminated.properties,
        json!({
            "sessionID": LEADER_SESSION,
            "team_name": "refactor",
            "member_name": "explorer",
            "reason": "terminated",
        })
    );
}

/// 进程级两条经发射出口原样到达信封发布口：全局发，信封不带会话，载荷直通
/// （`team.deleted` 的可缺省会话保持缺键）。
#[tokio::test]
async fn process_events_reach_the_publisher_as_global_delivery() {
    let (_root, recording, sink) = mounted().await;
    sink.inbox_message(
        "refactor",
        "explorer",
        "lead",
        "look at the parser",
        "2026-12-15T09:00:00Z",
    );
    sink.team_deleted(Some("refactor"));
    let envelopes = wait_envelopes(&recording, 2).await;
    for (envelope, delivery) in &envelopes {
        assert_eq!(*delivery, EventDelivery::Global);
        assert!(envelope.session_id.is_none());
        assert_eq!(envelope.source.as_deref(), Some("agent-team"));
        assert_eq!(envelope.visibility, EnvelopeVisibility::Public);
    }
    let (inbox, _) = &envelopes[0];
    assert_eq!(inbox.r#type, "team.inbox.message");
    assert_eq!(
        inbox.properties,
        json!({
            "team_name": "refactor",
            "recipient_name": "explorer",
            "sender_name": "lead",
            "message_text": "look at the parser",
            "timestamp": "2026-12-15T09:00:00Z",
        })
    );
    let (deleted, _) = &envelopes[1];
    assert_eq!(deleted.r#type, "team.deleted");
    assert_eq!(deleted.properties, json!({"team_name": "refactor"}));
}

/// 新增的 6 类团队事件按标准信封全局发布，不带会话路由字段。
#[tokio::test]
async fn extended_team_events_are_global_and_typed() {
    let (_root, recording, sink) = mounted().await;
    sink.plan_approval_request("refactor", "explorer", "plan-1", "do the work");
    sink.plan_approval_response("refactor", "lead", "plan-1", true);
    sink.permission_request(
        "refactor",
        "agent-1",
        "ask-1",
        "Bash",
        "call-1",
        Some("explorer"),
        Some("blue"),
        None,
    );
    sink.permission_response("refactor", "agent-1", "ask-1", "allow");
    let mut rules = std::collections::BTreeMap::new();
    rules.insert("content".to_owned(), json!("D:/work/**"));
    sink.permission_update("refactor", "Read", rules, "allow");
    sink.mode_set_request("refactor", "acceptEdits");

    let envelopes = wait_envelopes(&recording, 6).await;
    let types: Vec<&str> = envelopes.iter().map(|(e, _)| e.r#type.as_str()).collect();
    assert_eq!(
        types,
        vec![
            "team.plan_approval_request",
            "team.plan_approval_response",
            "team.permission_request",
            "team.permission_response",
            "team.permission_update",
            "team.mode_set_request",
        ]
    );
    for (envelope, delivery) in &envelopes {
        assert_eq!(*delivery, EventDelivery::Global);
        assert!(envelope.session_id.is_none());
        assert_eq!(envelope.source.as_deref(), Some("agent-team"));
        assert_eq!(envelope.visibility, EnvelopeVisibility::Public);
    }
}

/// 无路由会话的会话级事件在发射出口保持静默：不产生任何发布调用（不降级成
/// 全局发）。守卫在发射点，因此不会有迟到的信封。
#[tokio::test]
async fn session_events_without_a_routing_session_stay_silent() {
    let (_root, recording, sink) = mounted().await;
    sink.member_status_changed(
        "refactor",
        "explorer",
        Some("agent-1"),
        None,
        MemberStatus::Idle,
    );
    sink.member_mode_changed("refactor", "explorer", None, None, None, "plan", "lead");
    sink.member_terminated("refactor", "explorer", None, "disbanded");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        recording
            .envelopes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty(),
        "a session event without a session must stay silent, never downgraded to the process stream"
    );
}
