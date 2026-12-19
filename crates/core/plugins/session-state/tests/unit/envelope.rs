//! SDK 会过滤来源和可见性，两个条件都必须保留。
use super::*;
use agent_runtime_contracts::services::execution_and_scheduling::events::SOURCE;

/// 事件发布者迁移后仍能通过 SDK 的来源校验。
#[test]
fn public_envelopes_keep_runtime_source_for_sdk_conversions() {
    for name in [QueueSnapshotEvent::NAME, QueueConsumedEvent::NAME] {
        let event = envelope(name, "sid".into(), ());
        // EventJournal 只接收 UTC 毫秒格式；其他合法 RFC3339 字符串也会被拒绝。
        assert_eq!(event.timestamp.len(), 24, "{}", event.timestamp);
        assert!(event.timestamp.ends_with('Z'), "{}", event.timestamp);
        assert!(chrono::DateTime::parse_from_rfc3339(&event.timestamp).is_ok());
        assert_eq!(event.source.as_deref(), Some(SOURCE));
        assert_eq!(event.visibility, EventVisibility::Public);
    }
}
