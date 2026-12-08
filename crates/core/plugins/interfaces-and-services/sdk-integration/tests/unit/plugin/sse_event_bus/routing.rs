//! 全局直通白名单锁死：v1 出口兼容全集不可收缩。

use super::GLOBAL_EVENT_TYPES;

/// 实例销毁通知无目录也无会话，但它是实例级生命周期信号：目录过滤不得把它挡在
/// 已建立的实例流连接之外。
#[test]
fn instance_disposed_reaches_directory_filtered_instance_streams() {
    use super::{EventRouting, matches_instance};
    use core_contracts::sse_event::ServerEvent;
    let disposed = ServerEvent {
        id: "evt_1".into(),
        sequence: 1,
        event_type: "server.instance.disposed".into(),
        session_id: None,
        parent_session_id: None,
        payload: serde_json::json!({}),
        created_at: String::new(),
    };
    let filtered = EventRouting {
        directory: Some("/repo".into()),
        ..Default::default()
    };
    assert!(matches_instance(&disposed, &filtered));
    assert!(matches_instance(&disposed, &EventRouting::default()));

    // 临时放行：无目录、无会话的其他事件也进入实例流（业务侧接入 directory 后
    // 恢复"缺目录只走全局流"）。
    let mut other = disposed;
    other.event_type = "installation.updated".into();
    assert!(matches_instance(&other, &filtered));
    assert!(matches_instance(&other, &EventRouting::default()));

    // 带会话的实例销毁名不符实：按普通业务事件处理（同样吃临时放行）。
    let mut with_session = other;
    with_session.event_type = "server.instance.disposed".into();
    with_session.session_id = Some("s1".into());
    assert!(matches_instance(&with_session, &filtered));
}

#[test]
fn directory_controls_global_fallback_without_owner() {
    use super::{EventRouting, matches_global, matches_instance};
    use core_contracts::sse_event::ServerEvent;
    let mut event = ServerEvent {
        id: "evt_1".into(),
        sequence: 1,
        event_type: "message.compact.delta".into(),
        session_id: Some("s1".into()),
        parent_session_id: None,
        payload: serde_json::json!({"text": "a"}),
        created_at: String::new(),
    };
    let routing = EventRouting {
        directory: Some("/repo".into()),
        ..Default::default()
    };
    // 无目录（缺失或空白）的事件仍进全局流；实例流临时放行（见 matches_instance）。
    for directory in [
        serde_json::Value::Null,
        serde_json::json!(""),
        serde_json::json!("  "),
    ] {
        event.payload["directory"] = directory;
        assert!(matches_global(&event));
        assert!(matches_instance(&event, &routing));
    }
    event.payload["directory"] = serde_json::json!("/repo");
    assert!(!matches_global(&event));
    assert!(matches_instance(&event, &routing));
    event.payload["directory"] = serde_json::json!("/other");
    assert!(!matches_instance(&event, &routing));
}

#[test]
fn provider_catalog_refresh_stays_on_its_directory_stream() {
    use super::{EventRouting, matches_global, matches_instance};
    use core_contracts::sse_event::ServerEvent;

    let event = ServerEvent {
        id: "evt_1".into(),
        sequence: 1,
        event_type: "providers.refreshed".into(),
        session_id: None,
        parent_session_id: None,
        payload: serde_json::json!({"directory": "/repo"}),
        created_at: String::new(),
    };
    assert!(!matches_global(&event));
    assert!(!matches_instance(&event, &EventRouting::default()));
    assert!(matches_instance(
        &event,
        &EventRouting {
            directory: Some("/repo".into()),
            ..Default::default()
        }
    ));
    assert!(!matches_instance(
        &event,
        &EventRouting {
            directory: Some("/other".into()),
            ..Default::default()
        }
    ));
    assert_eq!(
        super::super::transform::event_properties(&event),
        serde_json::json!({})
    );
}

#[test]
fn global_event_types_keep_v1_egress_contract() {
    const V1_EGRESS: [&str; 20] = [
        "team.member.status.changed",
        "team.member.mode.changed",
        "team.member.terminated",
        "team.deleted",
        "installation.updated",
        "plugin.list.changed",
        "plugin.added",
        "plugin.removed",
        "mcp.tools.changed",
        "global.config.updated",
        "server.instance.disposed",
        "server.reloaded",
        "tui.prompt.inject_request",
        "tui.prompt.append_request",
        "session.aborted_silent",
        "lsp.updated",
        "component.status.updated",
        "permission.asked",
        "question.asked",
        "permission.timeout",
    ];
    let head: Vec<&str> = GLOBAL_EVENT_TYPES.iter().copied().take(20).collect();
    assert_eq!(head, V1_EGRESS, "v1 出口兼容全集不可收缩");
    let lifecycle: Vec<&str> = GLOBAL_EVENT_TYPES.iter().copied().skip(20).collect();
    assert_eq!(
        lifecycle,
        [
            "session.created",
            "session.updated",
            "session.archived",
            "session.restored",
            "session.deleted",
            "session.next.deleted",
            "permission.replied",
            "permission.mode_changed",
            "permission.rules_updated",
        ],
        "本系统新增的类型只增不减"
    );
}
