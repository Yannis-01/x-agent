//! 权限通知事件测试：permission.asked / replied / timeout / mode_changed / rules_updated 的名称、内容和微秒时间戳。
pub mod support;
use codeagent_plugin_permission::contracts::services::permission::events::*;
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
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

/// 挂载一个把事件内容记录下来的监听插件。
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

// 时间戳是从 Unix 纪元起的微秒数，远大于同样秒数的毫秒值。
fn assert_microsecond_timestamp(timestamp: u64) {
    assert!(timestamp > 1_000_000_000_000_000, "{timestamp}");
}

/// SDV for permission.asked and the reply events.
/// # Brief
/// Creating a request emits permission.asked; replying emits permission.replied with the reply names.
#[tokio::test]
async fn sdv_permission_asked_and_replied() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (asked_log, asked_sink) = log::<PermissionAskedProperties>();
    let (replied_log, replied_sink) = log::<PermissionRepliedProperties>();
    listen::<_, PermissionAsked>(&root, "log-asked", asked_sink).await;
    listen::<_, PermissionReplied>(&root, "log-replied", replied_sink).await;
    let (owner, m) = support::permission_approval::mount(
        &root,
        Arc::new(TestClock::default()),
        codeagent_plugin_permission_approval::ApprovalLimits::default(),
    )
    .await;
    let mut r = request("k");
    r.presentation.details = json!({ "tool": "Bash", "arguments": { "command": "git push" }, "tool_call": { "callID": "call-1" }, "patterns": [], "always": [] });
    let id = m.create_permission_ask(r).await.unwrap().request.id;
    let asked = take(&asked_log);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].id, id);
    assert_eq!(asked[0].session_id, "s");
    assert_eq!(asked[0].permission, "Bash");
    assert_eq!(
        asked[0].tool.as_ref().and_then(|t| t["callID"].as_str()),
        Some("call-1")
    );
    assert_eq!(asked[0].metadata["is_danger"], json!(false));
    assert_microsecond_timestamp(asked[0].timestamp);
    m.reply_permission_approval(reply(&id, "r1", ReplyChoice::Once))
        .await
        .unwrap();
    let replied = take(&replied_log);
    assert_eq!(replied.len(), 1);
    assert_eq!(replied[0].request_id, id);
    assert_eq!(replied[0].reply, "once");
    assert_eq!(replied[0].effective_reply, "once");
    assert_microsecond_timestamp(replied[0].timestamp);
    owner.dispose().await.unwrap();
}

/// SDV for the inheritance-tree routing fact.
/// # Brief
/// An ask created for a subagent keeps the tree on the internal event so the SSE layer can route it
/// to the root session, while the serialized public payload does not expose the tree.
#[tokio::test]
async fn sdv_permission_asked_keeps_the_inheritance_tree_internal() {
    use core_contracts::{AgentId, InheritanceTree};

    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (asked_log, asked_sink) = log::<PermissionAskedProperties>();
    listen::<_, PermissionAsked>(&root, "log-asked-tree", asked_sink).await;
    let (_owner, m) = support::permission_approval::mount(
        &root,
        Arc::new(TestClock::default()),
        codeagent_plugin_permission_approval::ApprovalLimits::default(),
    )
    .await;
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
        .inheritance_tree
        .as_ref()
        .expect("the tree is kept");
    assert_eq!(tree.agent_id.as_str(), "root");
    let payload = serde_json::to_value(&asked[0]).unwrap();
    assert!(
        payload.get("inheritanceTree").is_none(),
        "the tree stays internal: {payload}"
    );
}

/// SDV for serialized event field names.
/// # Brief
/// The serialized payload uses the names from the event specification, including `timestamp`.
#[tokio::test]
async fn sdv_permission_event_field_names() {
    let asked = PermissionAskedProperties {
        timestamp: 1_700_000_000_000_000,
        id: "p".into(),
        session_id: "s".into(),
        permission: "Bash".into(),
        patterns: vec![],
        permission_suggestions: vec![],
        metadata: json!({}),
        always: vec![],
        tool: None,
        agent_id: None,
        agent_name: None,
        agent_color: None,
        inheritance_tree: None,
    };
    let value = serde_json::to_value(&asked).unwrap();
    for key in [
        "timestamp",
        "id",
        "sessionID",
        "permission",
        "patterns",
        "permissionSuggestions",
        "metadata",
        "always",
    ] {
        assert!(value.get(key).is_some(), "{key}");
    }
    let mode = PermissionModeChangedProperties {
        timestamp: 1,
        session_id: "s".into(),
        mode: "plan".into(),
        available: true,
        unavailable_reason: None,
    };
    let value = serde_json::to_value(&mode).unwrap();
    for key in [
        "timestamp",
        "sessionID",
        "mode",
        "available",
        "unavailableReason",
    ] {
        assert!(value.get(key).is_some(), "{key}");
    }
    let rules = PermissionRulesUpdatedProperties {
        timestamp: 1,
        // 工作区级的规则没有会话。
        session_id: String::new(),
        allow_rules: Default::default(),
        deny_rules: Default::default(),
        ask_rules: Default::default(),
    };
    let value = serde_json::to_value(&rules).unwrap();
    for key in ["timestamp", "allowRules", "denyRules", "askRules"] {
        assert!(value.get(key).is_some(), "{key}");
    }
    assert!(value.get("sessionID").is_none(), "{value}");
    let rules = PermissionRulesUpdatedProperties {
        session_id: "s".into(),
        ..rules
    };
    let value = serde_json::to_value(&rules).unwrap();
    assert_eq!(value["sessionID"], "s", "{value}");
    let timeout = PermissionTimeoutProperties {
        timestamp: 1,
        session_id: "s".into(),
        request_id: "p".into(),
        reason: "r".into(),
    };
    let value = serde_json::to_value(&timeout).unwrap();
    for key in ["timestamp", "sessionID", "requestID", "reason"] {
        assert!(value.get(key).is_some(), "{key}");
    }
}

/// SDV for the timeout event sequence.
/// # Brief
/// An expired request emits permission.timeout followed by permission.replied with reject.
#[tokio::test]
async fn sdv_permission_timeout_events() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (timeout_log, timeout_sink) = log::<PermissionTimeoutProperties>();
    let (replied_log, replied_sink) = log::<PermissionRepliedProperties>();
    listen::<_, PermissionTimeout>(&root, "log-timeout", timeout_sink).await;
    listen::<_, PermissionReplied>(&root, "log-replied", replied_sink).await;
    let limits = codeagent_plugin_permission_approval::ApprovalLimits {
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
    let replied = take(&replied_log);
    assert_eq!(timeouts.len(), 1);
    assert_eq!(timeouts[0].request_id, id);
    assert_microsecond_timestamp(timeouts[0].timestamp);
    assert_eq!(replied.len(), 1);
    assert_eq!(replied[0].reply, "reject");
    assert_microsecond_timestamp(replied[0].timestamp);
    assert!(replied[0].timestamp >= timeouts[0].timestamp);
    owner.dispose().await.unwrap();
}

/// SDV for permission.mode_changed.
/// # Brief
/// Switching a session's mode emits the event with the new mode.
#[tokio::test]
async fn sdv_permission_mode_changed_event() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (log, sink) = log::<PermissionModeChangedProperties>();
    listen::<_, PermissionModeChanged>(&root, "log-mode", sink).await;
    let permission = support::permission_evaluate::mount_permission(&root, vec![]).await;
    support::permission_evaluate::open(&root, "default").await;
    assert!(take(&log).is_empty());
    support::permission_evaluate::set_mode(&root, "plan").await;
    let events = take(&log);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].mode, "plan");
    assert_eq!(events[0].session_id, "s");
    assert!(events[0].available);
    assert_microsecond_timestamp(events[0].timestamp);
    permission.dispose().await.unwrap();
}

/// SDV for permission.rules_updated.
/// # Brief
/// Adding a rule emits the event with rules grouped by source.
#[tokio::test]
async fn sdv_permission_rules_updated_event() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (log, sink) = log::<PermissionRulesUpdatedProperties>();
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
    let last = events.last().expect("rules_updated event");
    assert_microsecond_timestamp(last.timestamp);
    // 配置里的规则属于工作区，不属于某个会话。
    assert!(last.session_id.is_empty());
    assert!(
        serde_json::to_value(&*last)
            .unwrap()
            .get("sessionID")
            .is_none()
    );
    assert_eq!(
        last.allow_rules.get("localSettings").map(|r| r.as_slice()),
        Some(&["Bash(git status)".to_owned()][..])
    );
    permission.dispose().await.unwrap();
}

/// SDV for the agent fields and the request id format of permission.asked.
/// # Brief
/// Agent fields are emitted when the request carries an agent and omitted otherwise; ids follow perm-<millis>-<random>.
#[tokio::test]
async fn sdv_permission_asked_agent_fields() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (asked_log, asked_sink) = log::<PermissionAskedProperties>();
    listen::<_, PermissionAsked>(&root, "log-asked-agent", asked_sink).await;
    let (owner, m) = support::permission_approval::mount(
        &root,
        Arc::new(TestClock::default()),
        codeagent_plugin_permission_approval::ApprovalLimits::default(),
    )
    .await;
    let mut plain = request("plain");
    plain.presentation.details = json!({ "tool": "Bash" });
    let mut with_agent = request("agent");
    with_agent.presentation.details = json!({ "tool": "Bash", "agent": { "id": "worker@team", "name": "Worker", "color": "#ff0000" } });
    let plain_id = m.create_permission_ask(plain).await.unwrap().request.id;
    let agent_id = m
        .create_permission_ask(with_agent)
        .await
        .unwrap()
        .request
        .id;
    let asked = take(&asked_log);
    let plain = asked.iter().find(|e| e.id == plain_id).unwrap();
    let agent = asked.iter().find(|e| e.id == agent_id).unwrap();
    assert_eq!(agent.agent_id.as_deref(), Some("worker@team"));
    assert_eq!(agent.agent_name.as_deref(), Some("Worker"));
    assert_eq!(agent.agent_color.as_deref(), Some("#ff0000"));
    assert_eq!(plain.agent_id, None);
    let plain_json = serde_json::to_value(plain).unwrap();
    let agent_json = serde_json::to_value(agent).unwrap();
    for key in ["agent_id", "agent_name", "agent_color"] {
        assert!(plain_json.get(key).is_none(), "{key}");
        assert!(agent_json.get(key).is_some(), "{key}");
    }
    for id in [&plain_id, &agent_id] {
        let mut parts = id.splitn(3, '-');
        assert_eq!(parts.next(), Some("perm"));
        assert!(
            parts
                .next()
                .is_some_and(|millis| millis.parse::<u64>().is_ok())
        );
        assert!(parts.next().is_some_and(
            |random| random.len() == 64 && random.chars().all(|c| c.is_ascii_hexdigit())
        ));
    }
    owner.dispose().await.unwrap();
}

/// SDV for the SDK field shapes of permission.asked.
/// # Brief
/// metadata is always an object and carries the agreed danger fields; tool only carries messageID and
/// callID, and is absent when the request has neither.
#[tokio::test]
async fn sdv_permission_asked_uses_sdk_field_shapes() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let (asked_log, asked_sink) = log::<PermissionAskedProperties>();
    listen::<_, PermissionAsked>(&root, "log-asked-shapes", asked_sink).await;
    let (_owner, m) = support::permission_approval::mount(
        &root,
        Arc::new(TestClock::default()),
        codeagent_plugin_permission_approval::ApprovalLimits::default(),
    )
    .await;
    // 展示详情不是对象：metadata 仍然是对象。
    let mut r = request("shape");
    r.presentation.details = json!("not an object");
    m.create_permission_ask(r).await.unwrap();
    let asked = take(&asked_log);
    assert_eq!(asked[0].tool, None);
    let metadata = asked[0]
        .metadata
        .as_object()
        .expect("metadata is an object");
    assert_eq!(metadata.get("is_danger"), Some(&json!(false)));
    // 有工具调用信息时，tool 只包含 messageID 和 callID。
    let mut r = request("shape-2");
    r.presentation.details = json!({
        "tool": "Bash",
        "call_id": "call-9",
        "tool_call": { "callID": "call-9", "messageID": "message-9", "extra": "dropped" },
    });
    m.create_permission_ask(r).await.unwrap();
    let asked = take(&asked_log);
    let tool = asked[0].tool.clone().expect("tool is present");
    assert_eq!(
        tool,
        json!({ "messageID": "message-9", "callID": "call-9" })
    );
}
