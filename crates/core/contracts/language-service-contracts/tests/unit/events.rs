//! `lsp.updated` 外层的固定属性：来源、可见性与目录归属由事件类型决定，
//! 业务字段只出现在 `properties` 下。

use super::{EVENT_SOURCE, LspStatus, LspUpdatedEvent, LspUpdatedProperties};
use cordis_rs::Event;
use core_domain_events::{EventEnvelope, EventVisibility};

const EVENT_ID: &str = "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e31";
const TIMESTAMP: &str = "2026-12-16T02:08:00.401Z";

fn properties() -> LspUpdatedProperties {
    LspUpdatedProperties {
        workspace: "D:/work/project".into(),
        status: LspStatus::Reinitializing,
        error: None,
    }
}

#[test]
fn envelope_has_a_fixed_source_visibility_and_the_given_workspace() {
    let event = LspUpdatedEvent::envelope(
        EVENT_ID.into(),
        TIMESTAMP.into(),
        "D:/work/project",
        properties(),
    );
    assert_eq!(event.r#type, "lsp.updated");
    assert_eq!(event.source.as_deref(), Some(EVENT_SOURCE));
    assert_eq!(event.source.as_deref(), Some("language-service"));
    assert_eq!(event.visibility, EventVisibility::Public);
    assert_eq!(event.workspace.as_deref(), Some("D:/work/project"));
    assert!(
        event.session_id.is_none(),
        "the event belongs to a directory"
    );
    assert_eq!(event.uuid, EVENT_ID);
    assert_eq!(event.timestamp, TIMESTAMP);
}

#[test]
fn envelope_keeps_business_fields_under_properties() {
    let event = LspUpdatedEvent::envelope(
        EVENT_ID.into(),
        TIMESTAMP.into(),
        "D:/work/project",
        LspUpdatedProperties {
            workspace: "D:/work/project".into(),
            status: LspStatus::Failed,
            error: Some("server crashed".into()),
        },
    );
    assert_eq!(event.properties.workspace, "D:/work/project");
    assert_eq!(event.properties.status, LspStatus::Failed);
    assert_eq!(event.properties.error.as_deref(), Some("server crashed"));
    assert_eq!(event.r#type, "lsp.updated");
    assert_eq!(event.workspace.as_deref(), Some("D:/work/project"));
}
#[test]
fn the_event_declares_the_envelope_as_its_argument() {
    fn assert_envelope<E: Event<Output = ()>>(_: &E::Args) {}
    assert_envelope::<LspUpdatedEvent>(&EventEnvelope::new(
        EVENT_ID,
        "lsp.updated",
        TIMESTAMP,
        properties(),
    ));
}

/// 信封路径的记录按序列化后的领域属性落账：目录、状态与原因各占一个键，
/// 状态取值与读侧翻译词表一致，原因没有内容时保持 `null`。
#[test]
fn properties_serialize_with_the_wire_status_vocabulary() {
    for (status, wire) in [
        (LspStatus::Initialized, "initialized"),
        (LspStatus::Reinitializing, "reinitializing"),
        (LspStatus::Shutdown, "shutdown"),
        (LspStatus::Failed, "failed"),
    ] {
        let properties = LspUpdatedProperties {
            workspace: "D:/work/project".into(),
            status,
            error: None,
        };
        assert_eq!(
            serde_json::to_value(&properties).unwrap(),
            serde_json::json!({
                "workspace": "D:/work/project",
                "status": wire,
                "error": null,
            }),
            "{wire}"
        );
    }
    let failed = LspUpdatedProperties {
        workspace: "D:/work/project".into(),
        status: LspStatus::Failed,
        error: Some("server crashed".into()),
    };
    assert_eq!(
        serde_json::to_value(&failed).unwrap(),
        serde_json::json!({
            "workspace": "D:/work/project",
            "status": "failed",
            "error": "server crashed",
        })
    );
}
