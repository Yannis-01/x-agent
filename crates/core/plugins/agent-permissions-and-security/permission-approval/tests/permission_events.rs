//! 权限通知事件测试：事件外层，审批请求的提出、到期和结束，以及模式切换与规则变更。
//! 长期授权结果事件的验证在 permission_approval_effects.rs 中，与授权处理器一起覆盖。
pub mod support;

use codeagent_plugin_permission_approval::ApprovalLimits;
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use permission_contracts::events::*;
use serde_json::json;
use std::sync::{Arc, Mutex};
use support::permission_approval::{TestClock, reply, request};

type Log<T> = Arc<Mutex<Vec<T>>>;

fn log<T: Send + 'static>() -> (Log<T>, Arc<dyn Fn(T) + Send + Sync>) {
    let log: Log<T> = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    (
        log.clone(),
        Arc::new(move |payload: T| sink.lock().unwrap().push(payload)),
    )
}

/// 挂载一个把事件记录下来的监听插件。
async fn listen<
    T: Clone + Send + Sync + 'static,
    E: cordis_plugin_sdk::Event<Args = T, Output = ()>,
>(
    root: &cordis_plugin_sdk::Context,
    name: &'static str,
    sink: Arc<dyn Fn(T) + Send + Sync>,
) -> cordis_plugin_sdk::FiberHandle {
    use cordis_plugin_sdk::{
        Listener, ListenerOptions, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin,
    };
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(name, move |ctx: PluginRunContext, _: Arc<()>| {
                let sink = sink.clone();
                async move {
                    ctx.on::<E>(
                        Listener::observer_sync(move |_, payload: T| {
                            sink(payload);
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                    Ok::<_, std::io::Error>(())
                }
            }),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap()
}

fn take<T>(log: &Log<T>) -> Vec<T> {
    std::mem::take(&mut log.lock().unwrap())
}

/// SDV for the envelope of a published permission event.
/// # Brief
/// Every published event carries the unified envelope: the spec event name, public visibility, the
/// publishing plugin as source, the session, a time-ordered id and an RFC 3339 timestamp.
fn assert_envelope<P>(event: &EventEnvelope<P>, name: &str, source: &str, session: Option<&str>) {
    assert_eq!(event.r#type, name);
    assert_eq!(event.visibility, EventVisibility::Public);
    assert_eq!(event.source.as_deref(), Some(source));
    assert_eq!(event.session_id.as_deref(), session);
    assert_eq!(event.version, "v1");
    let id = event.uuid.as_bytes();
    assert_eq!(id.len(), 36, "{}", event.uuid);
    assert_eq!(id[14], b'7', "{}", event.uuid);
    assert!(
        matches!(id[19], b'8' | b'9' | b'a' | b'b'),
        "{}",
        event.uuid
    );
    assert_eq!(event.timestamp.len(), 24, "{}", event.timestamp);
    assert!(event.timestamp.ends_with('Z'), "{}", event.timestamp);
}

async fn mount(
    root: &cordis_plugin_sdk::Context,
    limits: ApprovalLimits,
) -> (
    cordis_plugin_sdk::FiberHandle,
    support::permission_approval::TestManager,
) {
    support::permission_approval::mount(root, Arc::new(TestClock::default()), limits).await
}

fn asked_request(key: &str) -> CreateAskRequest {
    let mut r = request(key);
    r.presentation.details = json!({
        "tool": "Bash",
        "arguments": { "command": "git push" },
        "tool_call": { "callID": "call-1" },
        "patterns": [],
        "always": []
    });
    r
}

/// SDV for permission-approval/request.asked.
/// # Brief
/// Creating a request emits the event with the unified envelope and snake_case properties; the
/// session is on the envelope and the properties carry no SDK-shaped fields.
#[tokio::test]
async fn sdv_permission_asked_event() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (log, sink) = log::<EventEnvelope<PermissionRequestAskedProperties>>();
    listen::<_, PermissionRequestAsked>(&root, "log-asked", sink).await;
    let (owner, m) = mount(&root, ApprovalLimits::default()).await;
    let id = m
        .create_permission_ask(asked_request("k"))
        .await
        .unwrap()
        .request
        .id;
    let asked = take(&log);
    assert_eq!(asked.len(), 1);
    assert_envelope(
        &asked[0],
        "permission-approval/request.asked",
        "permission-approval",
        Some("s"),
    );
    let properties = &asked[0].properties;
    assert_eq!(properties.request_id, id);
    assert_eq!(properties.tool, "Bash");
    assert_eq!(properties.input["command"], "git push");
    assert_eq!(properties.call_id.as_deref(), Some("call-1"));
    assert_eq!(properties.message_id, None);
    assert!(properties.patterns.is_empty());
    assert!(properties.always.is_empty());
    let value = serde_json::to_value(properties).unwrap();
    assert_eq!(
        value,
        json!({
            "request_id": id,
            "tool": "Bash",
            "input": { "command": "git push" },
            "patterns": [],
            "always": [],
            "call_id": "call-1"
        })
    );
    owner.dispose().await.unwrap();
}

/// SDV for permission-approval/request.resolved.
/// # Brief
/// A user reply emits one resolved event whose outcome and reply tell approval, rejection and
/// cancellation apart; the session is read from the envelope.
#[tokio::test]
async fn sdv_permission_resolved_events() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (log, sink) = log::<EventEnvelope<PermissionRequestResolvedProperties>>();
    listen::<_, PermissionRequestResolved>(&root, "log-resolved", sink).await;
    let (owner, m) = mount(&root, ApprovalLimits::default()).await;
    let approved = m
        .create_permission_ask(asked_request("once"))
        .await
        .unwrap()
        .request
        .id;
    m.reply_permission_approval(reply(&approved, "r1", ReplyChoice::Once))
        .await
        .unwrap();
    let rejected = m
        .create_permission_ask(asked_request("reject"))
        .await
        .unwrap()
        .request
        .id;
    m.reply_permission_approval(reply(&rejected, "r2", ReplyChoice::Reject))
        .await
        .unwrap();
    let cancelled = m
        .create_permission_ask(asked_request("cancel"))
        .await
        .unwrap()
        .request
        .id;
    m.cancel_permission_ask(CancelAsk {
        request_id: cancelled.clone(),
        command_id: "c1".into(),
    })
    .await
    .unwrap();
    let resolved = take(&log);
    assert_eq!(resolved.len(), 3);
    for event in &resolved {
        assert_envelope(
            event,
            "permission-approval/request.resolved",
            "permission-approval",
            Some("s"),
        );
        assert!(event.properties.revision >= 1);
    }
    let by_id = |id: &str| {
        resolved
            .iter()
            .find(|event| event.properties.request_id == id)
            .unwrap_or_else(|| panic!("no resolved event for {id}"))
            .properties
            .clone()
    };
    let once = by_id(&approved);
    assert_eq!(once.outcome, PermissionRequestOutcome::Approved);
    assert_eq!(once.reply, Some(PermissionReply::Once));
    let reject = by_id(&rejected);
    assert_eq!(reject.outcome, PermissionRequestOutcome::Rejected);
    assert_eq!(reject.reply, Some(PermissionReply::Reject));
    let cancel = by_id(&cancelled);
    assert_eq!(cancel.outcome, PermissionRequestOutcome::Cancelled);
    assert_eq!(cancel.reply, None);
    // 没有用户回复的结束事件不输出 reply 字段。
    assert!(
        serde_json::to_value(&cancel)
            .unwrap()
            .get("reply")
            .is_none()
    );
    owner.dispose().await.unwrap();
}

/// SDV for the timeout event sequence.
/// # Brief
/// An expired request emits permission-approval/request.timed_out followed by a resolved event
/// whose outcome is expired.
#[tokio::test]
async fn sdv_permission_timeout_events() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (timeout_log, timeout_sink) = log::<EventEnvelope<PermissionRequestTimedOutProperties>>();
    let (resolved_log, resolved_sink) = log::<EventEnvelope<PermissionRequestResolvedProperties>>();
    listen::<_, PermissionRequestTimedOut>(&root, "log-timeout", timeout_sink).await;
    listen::<_, PermissionRequestResolved>(&root, "log-resolved", resolved_sink).await;
    let limits = ApprovalLimits {
        default_timeout: Some(std::time::Duration::from_secs(5)),
        ..Default::default()
    };
    let clock = Arc::new(TestClock::default());
    let (owner, m) = support::permission_approval::mount(&root, clock.clone(), limits).await;
    let id = m
        .create_permission_ask(request("k"))
        .await
        .unwrap()
        .request
        .id;
    clock.advance(5_000);
    let waited = m.wait_permission_approval(id.clone()).await.unwrap();
    assert_eq!(waited.state, AskState::Expired);
    let timeouts = take(&timeout_log);
    let resolved = take(&resolved_log);
    assert_eq!(timeouts.len(), 1);
    assert_envelope(
        &timeouts[0],
        "permission-approval/request.timed_out",
        "permission-approval",
        Some("s"),
    );
    assert_eq!(timeouts[0].properties.request_id, id);
    assert!(!timeouts[0].properties.reason.is_empty());
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].properties.request_id, id);
    assert_eq!(
        resolved[0].properties.outcome,
        PermissionRequestOutcome::Expired
    );
    assert_eq!(resolved[0].properties.reply, None);
    owner.dispose().await.unwrap();
}

/// SDV for subagent terminal permission events.
/// # Brief
/// Timeout and resolved events preserve the ask's inheritance tree for host routing while keeping
/// it out of the serialized public payload.
#[tokio::test]
async fn sdv_subagent_terminal_permission_events_carry_the_routing_tree() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (timeout_log, timeout_sink) = log::<EventEnvelope<PermissionRequestTimedOutProperties>>();
    let (resolved_log, resolved_sink) = log::<EventEnvelope<PermissionRequestResolvedProperties>>();
    listen::<_, PermissionRequestTimedOut>(&root, "log-subagent-timeout", timeout_sink).await;
    listen::<_, PermissionRequestResolved>(&root, "log-subagent-resolved", resolved_sink).await;
    let limits = ApprovalLimits {
        default_timeout: Some(std::time::Duration::from_secs(5)),
        ..Default::default()
    };
    let clock = Arc::new(TestClock::default());
    let (owner, m) = support::permission_approval::mount(&root, clock.clone(), limits).await;
    let id = m
        .create_permission_ask(support::permission_approval::subagent_request("k"))
        .await
        .unwrap()
        .request
        .id;
    clock.advance(5_000);
    m.wait_permission_approval(id.clone()).await.unwrap();
    let timeouts = take(&timeout_log);
    let resolved = take(&resolved_log);
    assert_eq!(timeouts.len(), 1);
    assert_eq!(resolved.len(), 1);
    assert_eq!(timeouts[0].properties.request_id, id);
    assert_eq!(resolved[0].properties.request_id, id);
    for event in [
        timeouts[0].properties.inheritance_tree.clone(),
        resolved[0].properties.inheritance_tree.clone(),
    ] {
        let tree = event.expect("the routing tree is preserved");
        assert_eq!(tree.agent_id, core_contracts::AgentId::from("root"));
    }
    for payload in [
        serde_json::to_value(&timeouts[0].properties).unwrap(),
        serde_json::to_value(&resolved[0].properties).unwrap(),
    ] {
        assert!(
            payload.get("inheritance_tree").is_none(),
            "the tree stays internal: {payload}"
        );
    }
    owner.dispose().await.unwrap();
}

/// SDV for permission/session.mode_changed.
/// # Brief
/// Switching a session's mode emits the event with the new mode and the session revision; opening
/// the session does not count as a switch.
#[tokio::test]
async fn sdv_permission_mode_changed_event() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (log, sink) = log::<EventEnvelope<PermissionSessionModeChangedProperties>>();
    listen::<_, PermissionSessionModeChanged>(&root, "log-mode", sink).await;
    let permission = support::permission_evaluate::mount_permission(&root, vec![]).await;
    support::permission_evaluate::open(&root, "default").await;
    assert!(take(&log).is_empty());
    support::permission_evaluate::set_mode(&root, "plan").await;
    let events = take(&log);
    assert_eq!(events.len(), 1);
    assert_envelope(
        &events[0],
        "permission/session.mode_changed",
        "permission",
        Some("s"),
    );
    assert_eq!(events[0].properties.mode, "plan");
    assert!(events[0].properties.revision >= 1);
    permission.dispose().await.unwrap();
}

/// SDV for permission/rules.updated.
/// # Brief
/// Adding a rule emits the event with the rules grouped by source and the rule set revision;
/// a directory-scoped rule set has no session and reports its directory instead.
#[tokio::test]
async fn sdv_permission_rules_updated_event() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (log, sink) = log::<EventEnvelope<PermissionRulesUpdatedProperties>>();
    listen::<_, PermissionRulesUpdated>(&root, "log-rules", sink).await;
    let permission = support::permission_evaluate::mount_permission(&root, vec![]).await;
    take(&log);
    let rule = codeagent_plugin_permission::contracts::permission_rules::RuleSpec {
        id: "allow-git".into(),
        matcher_id: "command_content".into(),
        behavior: codeagent_plugin_permission::contracts::permission::DecisionVote::Allow,
        parameters: json!({ "tool": "Bash", "pattern": "git status" }),
        source:
            codeagent_plugin_permission::contracts::permission_rules::PermissionRuleSource::LocalSettings,
    };
    support::permission_evaluate::add_rules(&root, "/work/project", vec![rule]).await;
    let events = take(&log);
    let last = events.last().expect("rules updated event");
    assert_envelope(last, "permission/rules.updated", "permission", None);
    assert!(last.properties.revision >= 1);
    assert_eq!(
        last.properties
            .allow_rules
            .get("localSettings")
            .map(|r| r.as_slice()),
        Some(&["Bash(git status)".to_owned()][..])
    );
    assert!(last.properties.deny_rules.is_empty());
    permission.dispose().await.unwrap();
}

/// SDV for the inheritance-tree routing fact.
/// # Brief
/// An ask created for a subagent keeps the tree on the internal event so the host can route the
/// public event to the root session, while the serialized properties do not expose the tree.
#[tokio::test]
async fn sdv_permission_asked_keeps_the_inheritance_tree_internal() {
    use core_contracts::{AgentId, InheritanceTree};

    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (asked_log, asked_sink) = log::<EventEnvelope<PermissionRequestAskedProperties>>();
    listen::<_, PermissionRequestAsked>(&root, "log-asked-tree", asked_sink).await;
    let (_owner, m) = mount(&root, ApprovalLimits::default()).await;
    let mut r = request("tree");
    r.inheritance_tree = Some(InheritanceTree {
        agent_id: AgentId::from("root"),
        children: vec![InheritanceTree {
            agent_id: AgentId::from("worker"),
            children: Vec::new(),
            is_current: true,
        }],
        is_current: false,
    });

    m.create_permission_ask(r).await.unwrap();
    let asked = take(&asked_log);
    assert_eq!(asked.len(), 1);
    let tree = asked[0]
        .properties
        .inheritance_tree
        .as_ref()
        .expect("the tree is kept");
    assert_eq!(tree.agent_id.as_str(), "root");
    let payload = serde_json::to_value(&asked[0].properties).unwrap();
    for key in ["inheritance_tree", "inheritanceTree"] {
        assert!(
            payload.get(key).is_none(),
            "the tree stays internal: {payload}"
        );
    }
}
