//! `context-persist` 替换状态的单元测试：成对原子更新、mustReapply 零 I/O 重放、
//! `<persisted-output>` 排除、转录记录重建与 subagent 父级间隙填充。

use context_management_contracts::ToolCallId as ToolUseId;
use context_management_contracts::context::context_persist::ContentReplacementRecord;

use super::*;

fn id(value: &str) -> ToolUseId {
    ToolUseId::new(value.to_owned())
}

fn record(kind: &str, tool_use_id: &str, replacement: &str) -> ContentReplacementRecord {
    ContentReplacementRecord {
        kind: kind.to_owned(),
        tool_use_id: id(tool_use_id),
        replacement: replacement.to_owned(),
    }
}

#[test]
fn record_replacement_updates_seen_and_replacements_together() {
    let mut state = ContentReplacementState::new("session-1");
    assert!(!state.is_seen(&id("tool-1")));
    state.record_replacement(id("tool-1"), "<persisted-output>preview".to_owned());
    assert!(state.is_seen(&id("tool-1")));
    assert_eq!(
        state.must_reapply(&id("tool-1")),
        Some("<persisted-output>preview")
    );
}

#[test]
fn freeze_marks_seen_without_recording_a_replacement() {
    let mut state = ContentReplacementState::new("session-1");
    state.freeze(id("tool-read"));
    assert!(state.is_seen(&id("tool-read")));
    assert!(state.must_reapply(&id("tool-read")).is_none());
}

#[test]
fn content_already_compacted_is_detected_by_prefix() {
    assert!(ContentReplacementState::is_content_already_compacted(
        "<persisted-output>\nOutput too large"
    ));
    assert!(ContentReplacementState::is_content_already_compacted(
        "  <persisted-output>"
    ));
    assert!(!ContentReplacementState::is_content_already_compacted(
        "plain tool output"
    ));
}

#[test]
fn cleared_placeholder_is_recognised() {
    let state = ContentReplacementState::new("session-1");
    assert!(state.is_cleared_placeholder(CLEARED_MESSAGE_SENTINEL));
    assert!(!state.is_cleared_placeholder("<persisted-output>preview"));
}

#[test]
fn reconstruct_freezes_every_candidate_when_records_are_missing() {
    let candidates = vec![id("tool-1"), id("tool-2")];
    let state = ContentReplacementState::reconstruct("session-1", &candidates, &[], None);
    assert!(state.is_seen(&id("tool-1")));
    assert!(state.is_seen(&id("tool-2")));
    assert!(state.must_reapply(&id("tool-1")).is_none());
}

#[test]
fn reconstruct_replays_records_for_candidates_only() {
    let candidates = vec![id("tool-1"), id("tool-2")];
    let records = vec![
        record("persisted", "tool-1", "<persisted-output>one"),
        record("persisted", "tool-9", "<persisted-output>nine"),
    ];
    let state = ContentReplacementState::reconstruct("session-1", &candidates, &records, None);
    assert_eq!(
        state.must_reapply(&id("tool-1")),
        Some("<persisted-output>one")
    );
    assert!(state.must_reapply(&id("tool-2")).is_none());
    // 不在候选集合里的记录不写入替换表。
    assert!(state.must_reapply(&id("tool-9")).is_none());
    assert_eq!(state.session_id, "session-1");
}

#[test]
fn reconstruct_fills_gaps_from_parent_replacements() {
    let mut parent = ContentReplacementState::new("parent");
    parent.record_replacement(id("tool-1"), "<persisted-output>parent-one".to_owned());
    parent.record_replacement(id("tool-2"), "<persisted-output>parent-two".to_owned());
    let candidates = vec![id("tool-1"), id("tool-2"), id("tool-3")];
    let records = vec![record("persisted", "tool-1", "<persisted-output>child-one")];

    let state = ContentReplacementState::reconstruct("child", &candidates, &records, Some(&parent));
    // 子侧链记录优先，父级只填子记录没覆盖的候选。
    assert_eq!(
        state.must_reapply(&id("tool-1")),
        Some("<persisted-output>child-one")
    );
    assert_eq!(
        state.must_reapply(&id("tool-2")),
        Some("<persisted-output>parent-two")
    );
    assert!(state.must_reapply(&id("tool-3")).is_none());
}

#[test]
fn subagent_resume_without_parent_state_is_absent() {
    let candidates = vec![id("tool-1")];
    assert!(
        ContentReplacementState::reconstruct_for_subagent_resume(None, "child", &candidates, &[])
            .is_none()
    );
    let parent = ContentReplacementState::new("parent");
    let rebuilt = ContentReplacementState::reconstruct_for_subagent_resume(
        Some(&parent),
        "child",
        &candidates,
        &[],
    )
    .expect("parent state present");
    assert!(rebuilt.is_seen(&id("tool-1")));
}
