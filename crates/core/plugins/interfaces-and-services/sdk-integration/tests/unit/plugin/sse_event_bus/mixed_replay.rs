//! 混合账本回放兼容的守护测试；由 `src/plugin/sse_event_bus.rs` 经 `#[path]` 挂入。
//!
//! 旧式记录（信封由账本读侧合成）与新信封记录读出来的对外形状一致：事件名与
//! 载荷完全相同，只有事实号与信封编号允许不同。后面每批迁移靠它兜底。

use super::*;
use agent_event_journal::{EventJournal, EventView};
use core_contracts::sse_event::{EnvelopeVisibility, EventAppendInput, PublicEventEnvelope};
use sdk_integration_contracts::services::sse_output::{SseOutputFrame, SseWireFrame};
use serde_json::json;
use std::sync::Arc;

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64
}

#[test]
fn mixed_journal_replays_consistently() {
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let backend = EventBus::new(EventBusOptions {
        journal: Some(journal.clone()),
        ..Default::default()
    })
    .unwrap();
    let service = SseEventBusService::new(backend).with_catalog(PublicEventCatalog::default());
    service
        .register_catalog("todo.updated", EventVisibility::Workspace)
        .unwrap();
    // 旧式记录：不带信封，账本读侧合成规范外层。
    service
        .accept_sync(
            Some("/w".into()),
            "legacy:1".into(),
            now(),
            EventAppendInput::new("todo.updated", Some("s1".into()), json!({"todos": []})),
        )
        .unwrap();
    // 新信封记录：同一事件、同一会话、同一载荷。
    let envelope = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "todo.updated",
        "2026-12-17T00:00:00.000Z",
        json!({"todos": []}),
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s1");
    service
        .accept_sync(
            Some("/w".into()),
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21".into(),
            now(),
            EventAppendInput::from_envelope(envelope),
        )
        .unwrap();
    let records = journal
        .read(&EventView::workspace("/w".into()), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 2);
    assert!(records[0].envelope.is_some());
    assert!(records[1].envelope.is_some());
    assert!(!records[0].global_delivery);
    assert!(!records[1].global_delivery);
    let frames: Vec<SseWireFrame> = records
        .iter()
        .map(|record| {
            service
                .convert_output(&SseOutputFrame::Data {
                    event: record.public_event().unwrap(),
                    fact_id: record.event.id.clone(),
                    parent_session_id: record.event.parent_session_id.clone(),
                    global: false,
                })
                .unwrap()
        })
        .collect();
    // 事件名与载荷完全一致；事实号与信封编号允许不同。
    assert_eq!(frames[0].event, frames[1].event);
    assert_eq!(frames[0].data["type"], frames[1].data["type"]);
    assert_eq!(frames[0].data["properties"], frames[1].data["properties"]);
    assert_eq!(frames[0].data["properties"], json!({"todos": []}));
}
