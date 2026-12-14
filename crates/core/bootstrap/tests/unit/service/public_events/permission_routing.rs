//! 子代理询问的对外路由：审批事件按继承树根节点进入父会话事件流。
use super::super::permission_event_mappings;
use crate::service::public_events::catalog;
use agent_event_journal::{EventJournal, EventView};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, SseEventBusConfig, SseEventBusPlugin,
};
use core_contracts::{AgentId, InheritanceTree};
use core_runtime_services::event_scopes::{EventScopesService, normalize_workspace};
use permission_contracts::events::{
    EventEnvelope, PermissionRequestAsked, PermissionRequestAskedProperties,
    PermissionRequestOutcome, PermissionRequestResolved, PermissionRequestResolvedProperties,
    PermissionRequestTimedOut, PermissionRequestTimedOutProperties, PublicEvent,
};
use serde_json::json;
use std::sync::Arc;

/// 一跳继承树：根 `root`，当前节点 `child`。
fn two_level_tree() -> InheritanceTree {
    InheritanceTree {
        agent_id: AgentId::from("root"),
        children: vec![InheritanceTree {
            agent_id: AgentId::from("child"),
            children: Vec::new(),
            is_current: true,
        }],
        is_current: false,
    }
}

fn timed_out(
    session_id: &str,
    inheritance_tree: Option<InheritanceTree>,
) -> EventEnvelope<PermissionRequestTimedOutProperties> {
    PermissionRequestTimedOut::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e22".into(),
        "2026-12-08T02:08:00.407Z".into(),
        Some(session_id),
        None,
        PermissionRequestTimedOutProperties {
            request_id: "perm-1".into(),
            reason: "permission wait timed out".into(),
            inheritance_tree,
        },
    )
}

fn resolved(
    session_id: &str,
    inheritance_tree: Option<InheritanceTree>,
) -> EventEnvelope<PermissionRequestResolvedProperties> {
    PermissionRequestResolved::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e23".into(),
        "2026-12-08T02:08:00.407Z".into(),
        Some(session_id),
        None,
        PermissionRequestResolvedProperties {
            request_id: "perm-1".into(),
            outcome: PermissionRequestOutcome::Expired,
            reply: None,
            revision: 1,
            inheritance_tree,
        },
    )
}

/// 只有当前节点的树：根节点自己发起询问。
fn single_node_tree() -> InheritanceTree {
    InheritanceTree {
        agent_id: AgentId::from("root"),
        children: Vec::new(),
        is_current: true,
    }
}

fn asked(
    session_id: &str,
    inheritance_tree: Option<InheritanceTree>,
) -> EventEnvelope<PermissionRequestAskedProperties> {
    PermissionRequestAsked::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21".into(),
        "2026-12-08T02:08:00.407Z".into(),
        Some(session_id),
        None,
        PermissionRequestAskedProperties {
            request_id: "perm-1".into(),
            tool: "Bash".into(),
            input: Default::default(),
            patterns: Vec::new(),
            always: Vec::new(),
            call_id: None,
            message_id: None,
            inheritance_tree,
        },
    )
}
/// SDV for the permission ask route.
/// # Brief
/// A subagent's ask enters the root session's event stream and its `sessionID` is the root; a root
/// agent's own ask keeps its own session. The inheritance tree stays internal and is not exposed.
#[tokio::test]
async fn a_subagent_permission_ask_is_published_to_the_root_session() {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let owner = context
        .plugin(crate::service::event_scopes::EventScopesPlugin, ())
        .await
        .unwrap();
    owner.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let bridge = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: catalog().unwrap(),
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let adapter = context
        .plugin(
            super::super::PublicEventAdaptersPlugin,
            codeagent_plugin_sdk_integration::plugin::public_events::PublicEventAdapterConfig {
                mappings: permission_event_mappings(Arc::new(Default::default())),
                runtime: None,
            },
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("sse-permission-root")
            .to_string_lossy(),
    )
    .unwrap();
    let _root = scopes.0.bind_session("root", &workspace, 1).unwrap();
    let _child = scopes.0.bind_session("child", &workspace, 2).unwrap();

    context
        .parallel::<PermissionRequestAsked>(asked("child", Some(two_level_tree())))
        .await
        .unwrap();
    context
        .parallel::<PermissionRequestAsked>(asked("root", Some(single_node_tree())))
        .await
        .unwrap();
    context
        .parallel::<PermissionRequestTimedOut>(timed_out("child", Some(two_level_tree())))
        .await
        .unwrap();
    context
        .parallel::<PermissionRequestResolved>(resolved("child", Some(two_level_tree())))
        .await
        .unwrap();

    let records = journal
        .read(&EventView::workspace(workspace), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 4);
    let subagent = &records[0].event;
    assert_eq!(subagent.event_type, "permission.asked");
    assert_eq!(
        subagent.session_id.as_deref(),
        Some("root"),
        "a subagent ask is routed to the inheritance tree root"
    );
    assert!(
        subagent.payload.get("inheritance_tree").is_none(),
        "the tree stays internal: {}",
        subagent.payload
    );
    let root = &records[1].event;
    assert_eq!(
        root.session_id.as_deref(),
        Some("root"),
        "a root agent keeps its own session"
    );
    let timed_out = &records[2].event;
    assert_eq!(timed_out.event_type, "permission.timeout");
    assert_eq!(
        timed_out.session_id.as_deref(),
        Some("root"),
        "a subagent timeout is routed to the inheritance tree root"
    );
    assert!(
        timed_out.payload.get("inheritance_tree").is_none(),
        "the tree stays internal: {}",
        timed_out.payload
    );
    let resolved = &records[3].event;
    assert_eq!(resolved.event_type, "permission.replied");
    assert_eq!(
        resolved.session_id.as_deref(),
        Some("root"),
        "a subagent terminal state is routed to the inheritance tree root"
    );
    assert!(
        resolved.payload.get("inheritance_tree").is_none(),
        "the tree stays internal: {}",
        resolved.payload
    );
}
