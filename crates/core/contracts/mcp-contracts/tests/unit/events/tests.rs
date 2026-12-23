//! 契约里的问询通知事件：事件名、外层的序列化形式，以及转换成对外事件的属性。

use super::*;
use cordis_rs::Event;

fn requested() -> ElicitationRequested {
    ElicitationRequested {
        session_id: String::new(),
        server_name: "files".to_owned(),
        elicitation_id: "elicitation-1".to_owned(),
        mode: ElicitationMode::Form,
        message: "which file?".to_owned(),
        requested_schema: Some(serde_json::json!({ "type": "object" })),
        url: None,
    }
}

/// 编译期检查：事件的参数就是属性的外层，而不是裸的属性。
fn takes_the_envelope<E, P>()
where
    E: McpEvent<Properties = P> + Event<Output = ()>,
    E::Args: PartialEq<EventEnvelope<P>>,
{
}

#[test]
fn the_two_notifications_are_published_under_the_plugin_prefix() {
    assert_eq!(ElicitationRequestedEvent::NAME, "mcp/elicitation.requested");
    assert_eq!(ElicitationCompletedEvent::NAME, "mcp/elicitation.completed");
    takes_the_envelope::<ElicitationRequestedEvent, _>();
    takes_the_envelope::<ElicitationCompletedEvent, _>();
}

#[test]
fn both_notifications_are_public_and_come_from_the_mcp_client() {
    assert_eq!(
        ElicitationRequestedEvent::VISIBILITY,
        EventVisibility::Public
    );
    assert_eq!(
        ElicitationCompletedEvent::VISIBILITY,
        EventVisibility::Public
    );
    assert_eq!(EVENT_SOURCE, "mcp");
}

#[test]
fn the_event_argument_is_the_envelope_of_the_properties() {
    // 事件的参数就是带外层的属性：这里用类型检查确认，不能编译即失败。
    let event: EventEnvelope<ElicitationRequested> = ElicitationRequestedEvent::envelope(
        "id-1".to_owned(),
        "2026-12-12T08:00:00.000Z".to_owned(),
        Some("session-1"),
        Some("D:\\work"),
        requested(),
    );
    assert_eq!(event.properties, requested());
}

#[test]
fn an_event_that_belongs_to_a_session_carries_the_session_and_not_the_directory() {
    let event = ElicitationRequestedEvent::envelope(
        "id-1".to_owned(),
        "2026-12-12T08:00:00.000Z".to_owned(),
        Some("session-1"),
        Some("D:\\work"),
        requested(),
    );
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["type"], "mcp/elicitation.requested");
    assert_eq!(json["visibility"], "public");
    assert_eq!(json["source"], "mcp");
    assert_eq!(json["version"], "v1");
    assert_eq!(json["uuid"], "id-1");
    assert_eq!(json["timestamp"], "2026-12-12T08:00:00.000Z");
    assert_eq!(json["session_id"], "session-1");
    assert!(json.get("workspace").is_none());
    assert!(json.get("meta").is_none());
    // 业务数据只在 `properties` 里。
    assert_eq!(json["properties"]["server_name"], "files");
    assert!(json.get("server_name").is_none());
}

#[test]
fn an_event_without_a_session_carries_the_directory() {
    let event = ElicitationCompletedEvent::envelope(
        "id-2".to_owned(),
        "2026-12-12T08:00:00.000Z".to_owned(),
        Some(""),
        Some("D:\\work"),
        ElicitationCompleted {
            session_id: String::new(),
            server_name: "files".to_owned(),
            elicitation_id: "elicitation-1".to_owned(),
            outcome: ElicitationOutcome::Timeout,
            content: None,
        },
    );
    let json = serde_json::to_value(&event).unwrap();
    assert!(json.get("session_id").is_none());
    assert_eq!(json["workspace"], "D:\\work");
    assert_eq!(json["properties"]["outcome"], "timeout");
    assert!(json["properties"].get("content").is_none());
    assert!(json["properties"].get("session_id").is_none());
}

#[test]
fn the_outcome_is_serialised_in_snake_case_and_follows_the_action() {
    assert_eq!(
        serde_json::to_string(&ElicitationOutcome::Timeout).unwrap(),
        "\"timeout\""
    );
    assert_eq!(
        ElicitationOutcome::from(ElicitationAction::Accept),
        ElicitationOutcome::Accept
    );
    assert_eq!(
        ElicitationOutcome::from(ElicitationAction::Decline),
        ElicitationOutcome::Decline
    );
    assert_eq!(
        ElicitationOutcome::from(ElicitationAction::Cancel),
        ElicitationOutcome::Cancel
    );
}

#[test]
fn a_form_question_becomes_the_public_request_event() {
    let payload = requested().public_payload();
    assert_eq!(payload["serverName"], "files");
    assert_eq!(payload["mode"], "form");
    assert_eq!(payload["message"], "which file?");
    assert_eq!(payload["elicitationId"], "elicitation-1");
    assert_eq!(
        payload["requestedSchema"],
        serde_json::json!({ "type": "object" })
    );
    assert!(payload.get("url").is_none());
    // 对外事件的属性里没有会话和目录，它们由外层给出。
    assert!(payload.get("session_id").is_none());
    assert!(payload.get("server_name").is_none());
}

#[test]
fn a_url_question_becomes_the_public_request_event() {
    let payload = ElicitationRequested {
        mode: ElicitationMode::Url,
        elicitation_id: "id-7".to_owned(),
        requested_schema: None,
        url: Some("https://example.test".to_owned()),
        ..requested()
    }
    .public_payload();
    assert_eq!(payload["mode"], "url");
    assert_eq!(payload["elicitationId"], "id-7");
    assert_eq!(payload["url"], "https://example.test");
    assert!(payload.get("requestedSchema").is_none());
}

#[test]
fn a_finished_question_becomes_the_public_complete_event() {
    let payload = ElicitationCompleted {
        session_id: "session-1".to_owned(),
        server_name: "files".to_owned(),
        elicitation_id: "id-7".to_owned(),
        outcome: ElicitationOutcome::Accept,
        content: Some(serde_json::json!({ "ok": true })),
    }
    .public_payload();
    assert_eq!(payload["serverName"], "files");
    assert_eq!(payload["elicitationId"], "id-7");
    assert_eq!(payload.as_object().map(serde_json::Map::len), Some(2));
}

#[test]
fn the_tools_changed_notification_is_public_and_belongs_to_the_directory() {
    assert_eq!(ToolsChangedEvent::NAME, "mcp/tools.changed");
    assert_eq!(ToolsChangedEvent::VISIBILITY, EventVisibility::Public);
    takes_the_envelope::<ToolsChangedEvent, _>();
    let event = ToolsChangedEvent::envelope(
        "id-3".to_owned(),
        "2026-12-12T08:00:00.000Z".to_owned(),
        None,
        Some("D:\\work"),
        ToolsChanged {
            server_name: "files".to_owned(),
            tool_count: 0,
        },
    );
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["type"], "mcp/tools.changed");
    assert_eq!(json["visibility"], "public");
    assert_eq!(json["source"], "mcp");
    // 工具列表的变化不属于某个会话，事件归属服务的工作目录。
    assert!(json.get("session_id").is_none());
    assert_eq!(json["workspace"], "D:\\work");
    assert_eq!(json["properties"]["server_name"], "files");
    assert_eq!(json["properties"]["tool_count"], 0);
}

#[test]
fn a_changed_tool_list_becomes_the_public_tools_changed_event() {
    let payload = ToolsChanged {
        server_name: "files".to_owned(),
        tool_count: 3,
    }
    .public_payload();
    // 对外只有 `server` 一个字段，与重构前的约定一致。
    assert_eq!(payload, serde_json::json!({ "server": "files" }));
}

#[test]
fn a_changed_configuration_is_published_under_its_public_name() {
    // 事件名直接使用对外的名称，读取时不需要翻译。
    assert_eq!(ConfigChangedEvent::NAME, "mcp.config_changed");
    assert_eq!(ConfigChangedEvent::VISIBILITY, EventVisibility::Public);
    takes_the_envelope::<ConfigChangedEvent, _>();
    let event = ConfigChangedEvent::envelope(
        "id-4".to_owned(),
        "2026-12-12T08:00:00.000Z".to_owned(),
        None,
        Some("D:\\work"),
        ConfigChanged {
            action: ConfigChangeAction::Added,
            name: "files".to_owned(),
            scope: Some("project".to_owned()),
        },
    );
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["type"], "mcp.config_changed");
    assert_eq!(json["source"], "mcp");
    assert_eq!(json["workspace"], "D:\\work");
    assert_eq!(json["properties"]["action"], "added");
    assert_eq!(json["properties"]["name"], "files");
    assert_eq!(json["properties"]["scope"], "project");
}

#[test]
fn a_changed_configuration_becomes_the_public_config_changed_event() {
    let added = ConfigChanged {
        action: ConfigChangeAction::Added,
        name: "files".to_owned(),
        scope: Some("project".to_owned()),
    }
    .public_payload();
    assert_eq!(
        added,
        serde_json::json!({ "action": "added", "name": "files", "scope": "project" })
    );
    // 没有级别时不输出 `scope`。
    let removed = ConfigChanged {
        action: ConfigChangeAction::Removed,
        name: "files".to_owned(),
        scope: None,
    }
    .public_payload();
    assert_eq!(
        removed,
        serde_json::json!({ "action": "removed", "name": "files" })
    );
}
