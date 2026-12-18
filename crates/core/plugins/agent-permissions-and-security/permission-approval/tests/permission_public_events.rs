//! 审批插件登记公开事件映射后，经事件总线发布与迁移前形状一致的权限通知。

use codeagent_plugin_permission_approval::{
    ApprovalConfig, ApprovalLimits, PermissionApprovalPlugin,
};
use codeagent_plugin_sdk_integration::plugin::public_events::{
    PublicEventAdapterConfig, PublicEventAdaptersPlugin,
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use core_contracts::AgentIdentity;
use core_runtime_services::event_scopes::{EventScopesService, normalize_workspace};
use cordis_plugin_sdk::Runtime;
use permission_contracts::events::{
    EventEnvelope, PermissionEffectOutcome, PermissionReply, PermissionRequestAsked,
    PermissionRequestAskedProperties, PermissionRequestEffectResolved,
    PermissionRequestEffectResolvedProperties, PermissionRequestOutcome, PermissionRequestResolved,
    PermissionRequestResolvedProperties, PermissionRequestTimedOut,
    PermissionRequestTimedOutProperties, PublicEvent,
};
#[allow(dead_code)]
mod support;

use std::{sync::Arc, time::Duration};

/// 挂载事件作用域、事件总线、公开事件适配器和审批插件，返回总线订阅口。
async fn mount_approval_events() -> (
    Runtime,
    EventScopesService,
    tokio::sync::broadcast::Receiver<core_contracts::sse_event::ServerEvent>,
) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let scopes_plugin = context
        .plugin(codeagent_plugin_plugin_framework::EventScopesPlugin, ())
        .await
        .unwrap();
    scopes_plugin.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let bus_plugin = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: PublicEventCatalog::default(),
                options: EventBusOptions::default(),
                scopes: Some(Arc::new(scopes.clone())),
                output: None,
            },
        )
        .await
        .unwrap();
    bus_plugin.ready().await.unwrap();
    let adapter = context
        .plugin(
            PublicEventAdaptersPlugin,
            PublicEventAdapterConfig::default(),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    crate::support::session::mount(&context).await;
    let approval = context
        .plugin(
            PermissionApprovalPlugin,
            ApprovalConfig {
                limits: ApprovalLimits::default(),
                register_builtin_effects: false,
                ..ApprovalConfig::default()
            },
        )
        .await
        .unwrap();
    approval.ready().await.unwrap();
    let bus = context
        .get::<SseEventBusService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    (runtime, scopes, bus.subscribe())
}

/// 一个子代理的身份：自己的会话是 `child`，主会话是 `root`。
fn child_identity() -> AgentIdentity {
    AgentIdentity {
        agent_id: "child".into(),
        main_agent_id: "root".into(),
        main_session_id: "root".into(),
        session_id: "child".into(),
        parent_agent_id: Some("root".into()),
        parent_session_id: Some("root".into()),
        ..AgentIdentity::default()
    }
}

/// 一个主代理的身份：主会话就是它自己的会话。
fn root_identity() -> AgentIdentity {
    AgentIdentity {
        agent_id: "root".into(),
        main_agent_id: "root".into(),
        main_session_id: "root".into(),
        session_id: "root".into(),
        ..AgentIdentity::default()
    }
}

fn asked(
    id: &str,
    session_id: &str,
    call_id: Option<&str>,
    message_id: Option<&str>,
    identity: Option<AgentIdentity>,
) -> EventEnvelope<PermissionRequestAskedProperties> {
    PermissionRequestAsked::envelope(
        id.into(),
        "2026-12-08T02:08:00.407Z".into(),
        Some(session_id),
        None,
        PermissionRequestAskedProperties {
            request_id: id.into(),
            extras: Default::default(),
            tool: "Bash".into(),
            input: Default::default(),
            patterns: Vec::new(),
            always: Vec::new(),
            call_id: call_id.map(str::to_owned),
            message_id: message_id.map(str::to_owned),
            identity,
        },
    )
}

async fn next_event(
    events: &mut tokio::sync::broadcast::Receiver<core_contracts::sse_event::ServerEvent>,
) -> core_contracts::sse_event::ServerEvent {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap()
}

/// SDV for approval public events.
/// # Brief
/// After the approval plugin registers its mappings, asked, timeout, replied and effect-resolved
/// events reach the bus with the pre-migration names, session scope and snake_case payloads.
#[tokio::test]
async fn approval_events_reach_the_bus_with_the_public_shape() {
    let (_runtime, scopes, mut events) = mount_approval_events().await;
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("permission-approval-public-events")
            .to_string_lossy(),
    )
    .unwrap();
    let _root = scopes.0.bind_session("root", &workspace, 1).unwrap();
    let _child = scopes.0.bind_session("child", &workspace, 2).unwrap();
    let context = _runtime.context();

    let asked_properties = PermissionRequestAskedProperties {
        request_id: "perm-1".into(),
        extras: Default::default(),
        tool: "Bash".into(),
        input: Default::default(),
        patterns: Vec::new(),
        always: Vec::new(),
        call_id: None,
        message_id: None,
        identity: Some(child_identity()),
    };
    context
        .emit::<PermissionRequestAsked>(PermissionRequestAsked::envelope(
            "perm-1".into(),
            "2026-12-08T02:08:00.407Z".into(),
            Some("child"),
            None,
            asked_properties.clone(),
        ))
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission.asked");
    assert_eq!(
        event.session_id.as_deref(),
        Some("root"),
        "a subagent ask is routed to the main session"
    );
    assert_eq!(event.parent_session_id, None);
    assert_eq!(
        event.payload,
        serde_json::to_value(&asked_properties).unwrap()
    );

    let timeout = PermissionRequestTimedOutProperties {
        request_id: "perm-1".into(),
        extras: Default::default(),
        reason: "permission wait timed out".into(),
        identity: None,
    };
    context
        .emit::<PermissionRequestTimedOut>(PermissionRequestTimedOut::envelope(
            "perm-1-timeout".into(),
            "2026-12-08T02:08:01.407Z".into(),
            Some("root"),
            None,
            timeout.clone(),
        ))
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission.timeout");
    assert_eq!(event.session_id.as_deref(), Some("root"));
    assert_eq!(event.payload, serde_json::to_value(&timeout).unwrap());

    let resolved = PermissionRequestResolvedProperties {
        request_id: "perm-1".into(),
        extras: Default::default(),
        outcome: PermissionRequestOutcome::Approved,
        reply: Some(PermissionReply::Once),
        revision: 1,
        identity: None,
    };
    context
        .emit::<PermissionRequestResolved>(PermissionRequestResolved::envelope(
            "perm-1-resolved".into(),
            "2026-12-08T02:08:02.407Z".into(),
            Some("root"),
            None,
            resolved.clone(),
        ))
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission.replied");
    assert_eq!(event.payload, serde_json::to_value(&resolved).unwrap());

    let effect = PermissionRequestEffectResolvedProperties {
        request_id: "perm-1".into(),
        extras: Default::default(),
        outcome: PermissionEffectOutcome::Applied,
        effective_reply: Some(PermissionReply::Always),
        reason: None,
        revision: 2,
        identity: None,
    };
    context
        .emit::<PermissionRequestEffectResolved>(PermissionRequestEffectResolved::envelope(
            "perm-1-effect".into(),
            "2026-12-08T02:08:03.407Z".into(),
            Some("root"),
            None,
            effect.clone(),
        ))
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission.replied");
    assert_eq!(event.payload, serde_json::to_value(&effect).unwrap());
}

/// SDV for root-owned asks and message attribution.
/// # Brief
/// A root agent's own ask keeps its own session, and a missing `message_id` is completed from the
/// session message that owns the tool call.
#[tokio::test]
async fn root_asks_keep_their_session_and_complete_the_message_id() {
    let (runtime, scopes, mut events) = mount_approval_events().await;
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("permission-approval-root-asks")
            .to_string_lossy(),
    )
    .unwrap();
    let _root = scopes.0.bind_session("root", &workspace, 1).unwrap();
    let context = runtime.context();

    context
        .emit::<PermissionRequestAsked>(asked(
            "perm-root",
            "root",
            Some("c-1"),
            None,
            Some(root_identity()),
        ))
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission.asked");
    assert_eq!(event.session_id.as_deref(), Some("root"));
    assert_eq!(event.payload["message_id"], "m-2");

    context
        .emit::<PermissionRequestAsked>(asked("perm-kept", "root", Some("c-1"), Some("m-9"), None))
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.payload["message_id"], "m-9");

    context
        .emit::<PermissionRequestAsked>(asked(
            "perm-unknown",
            "root",
            Some("c-unknown"),
            None,
            None,
        ))
        .unwrap();
    let event = next_event(&mut events).await;
    assert!(event.payload.get("message_id").is_none());
}

/// SDV for terminal-event routing.
/// # Brief
/// A subagent's timeout and terminal state are routed to the inheritance tree root, and the tree
/// stays out of the public payload.
#[tokio::test]
async fn subagent_terminal_events_reach_the_root_session_without_the_tree() {
    let (runtime, scopes, mut events) = mount_approval_events().await;
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("permission-approval-terminal-events")
            .to_string_lossy(),
    )
    .unwrap();
    let _root = scopes.0.bind_session("root", &workspace, 1).unwrap();
    let _child = scopes.0.bind_session("child", &workspace, 2).unwrap();
    let context = runtime.context();

    let timeout = PermissionRequestTimedOutProperties {
        request_id: "perm-1".into(),
        extras: Default::default(),
        reason: "permission wait timed out".into(),
        identity: Some(child_identity()),
    };
    context
        .emit::<PermissionRequestTimedOut>(PermissionRequestTimedOut::envelope(
            "perm-1-timeout".into(),
            "2026-12-08T02:08:01.407Z".into(),
            Some("child"),
            None,
            timeout,
        ))
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission.timeout");
    assert_eq!(
        event.session_id.as_deref(),
        Some("root"),
        "a subagent timeout is routed to the main session"
    );
    assert!(
        event.payload.get("identity").is_none(),
        "the tree stays internal: {}",
        event.payload
    );

    let resolved = PermissionRequestResolvedProperties {
        request_id: "perm-1".into(),
        extras: Default::default(),
        outcome: PermissionRequestOutcome::Expired,
        reply: None,
        revision: 1,
        identity: Some(child_identity()),
    };
    context
        .emit::<PermissionRequestResolved>(PermissionRequestResolved::envelope(
            "perm-1-resolved".into(),
            "2026-12-08T02:08:02.407Z".into(),
            Some("child"),
            None,
            resolved,
        ))
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission.replied");
    assert_eq!(
        event.session_id.as_deref(),
        Some("root"),
        "a subagent terminal state is routed to the main session"
    );
    assert!(
        event.payload.get("identity").is_none(),
        "the tree stays internal: {}",
        event.payload
    );
}
