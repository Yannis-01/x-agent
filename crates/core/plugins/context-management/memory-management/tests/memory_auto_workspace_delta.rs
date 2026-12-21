use codeagent_plugin_memory_management::memory_auto_workspace::{
    construct_eligible_delta, has_memory_writes_since, reconcile_covered_range,
    record_covered_range,
};
use context_management_contracts::memory::{
    CoveredRange, MemoryToolCall, MemoryTranscriptMessage, MessageRole,
};

fn msg(id: &str, role: MessageRole, text: &str) -> MemoryTranscriptMessage {
    MemoryTranscriptMessage {
        id: id.into(),
        role,
        text: text.into(),
        timestamp_ms: 1_i64,
        subtype: None,
        tool_calls: Vec::new(),
    }
}

#[test]
fn eligible_delta_filters_covered_wrapper_and_memory_saved() {
    let raw = vec![
        msg("u1", MessageRole::User, "a"),
        msg("a1", MessageRole::Assistant, "b"),
        msg("u2", MessageRole::User, "c"),
        msg("a2", MessageRole::Assistant, "d"),
        msg("u3", MessageRole::User, "e"),
        MemoryTranscriptMessage {
            subtype: Some("memory_saved".into()),
            ..msg("s1", MessageRole::System, "saved")
        },
        msg("t1", MessageRole::Tool, "tool"),
    ];
    let mut covered = CoveredRange::default();
    covered.ranges.push(("a1".into(), "u2".into()));
    let eligible = construct_eligible_delta(&raw, &covered);
    let ids: Vec<&str> = eligible.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["u1", "a2", "u3"]);
}

#[test]
fn covered_range_endpoint_degradation_is_conservative() {
    let raw = vec![
        msg("u1", MessageRole::User, "a"),
        msg("a1", MessageRole::Assistant, "b"),
        msg("u2", MessageRole::User, "c"),
    ];
    let mut covered = CoveredRange::default();
    covered.ranges.push(("missing-start".into(), "a1".into()));
    let eligible = construct_eligible_delta(&raw, &covered);
    let ids: Vec<&str> = eligible.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["u1", "u2"]);

    let mut covered = CoveredRange::default();
    covered.ranges.push(("u1".into(), "missing-end".into()));
    let eligible = construct_eligible_delta(&raw, &covered);
    let ids: Vec<&str> = eligible.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["a1", "u2"]);
}

#[test]
fn covered_ranges_are_appended_independently() {
    let mut covered = CoveredRange {
        cursor_uuid: Some("a1".into()),
        ranges: vec![("u1".into(), "a1".into())],
    };
    record_covered_range(&mut covered, "u2", "a2");
    record_covered_range(&mut covered, "u2", "a2");
    assert_eq!(covered.ranges.len(), 3_usize);
    assert_eq!(covered.ranges[0], ("u1".into(), "a1".into()));
}

#[test]
fn reconcile_cursor_calibrates_or_resets_and_cleans_ranges() {
    let mut covered = CoveredRange {
        cursor_uuid: Some("a2".into()),
        ranges: vec![("u1".into(), "a1".into()), ("a2".into(), "u3".into())],
    };
    covered = reconcile_covered_range(&covered, Some("u3"), &["a2".into(), "u3".into()]);
    assert_eq!(covered.cursor_uuid.as_deref(), Some("u3"));
    assert_eq!(covered.ranges, vec![("a2".into(), "u3".into())]);

    let reset = reconcile_covered_range(&covered, Some("missing"), &["u3".into()]);
    assert_eq!(reset.cursor_uuid, None);
    assert!(reset.ranges.is_empty());

    let reset_none = reconcile_covered_range(&covered, None, &[]);
    assert_eq!(reset_none.cursor_uuid, None);
    assert!(reset_none.ranges.is_empty());
}

#[test]
fn cursor_excludes_anchor_and_keeps_later_turn_increment() {
    let raw = vec![
        msg("u1", MessageRole::User, "old"),
        msg("a1", MessageRole::Assistant, "old-reply"),
        msg("u2", MessageRole::User, "new"),
        msg("a2", MessageRole::Assistant, "new-reply"),
    ];
    let covered = CoveredRange {
        cursor_uuid: Some("a1".into()),
        ranges: Vec::new(),
    };
    let eligible = construct_eligible_delta(&raw, &covered);
    let ids: Vec<&str> = eligible.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["u2", "a2"]);
}

#[test]
fn reconciled_compact_anchor_summary_is_excluded_from_next_delta() {
    let before = CoveredRange {
        cursor_uuid: Some("old-a".into()),
        ranges: vec![("old-u".into(), "old-a".into())],
    };
    let remaining = vec!["summary".to_owned()];
    let reconciled = reconcile_covered_range(&before, Some("summary"), &remaining);
    assert_eq!(reconciled.cursor_uuid.as_deref(), Some("summary"));
    let raw = vec![
        msg("summary", MessageRole::User, "Compact summary"),
        msg("u2", MessageRole::User, "next turn"),
        msg("a2", MessageRole::Assistant, "next reply"),
    ];
    let eligible = construct_eligible_delta(&raw, &reconciled);
    let ids: Vec<&str> = eligible.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["u2", "a2"]);
}

#[test]
fn memory_writes_detected_in_delta_for_memory_directory() {
    let dir = if cfg!(windows) {
        r"D:\work\project\.cac\projects\repo\memory"
    } else {
        "/work/project/.cac/projects/repo/memory"
    };
    let inside = if cfg!(windows) {
        r"D:\work\project\.cac\projects\repo\memory\topic.md"
    } else {
        "/work/project/.cac/projects/repo/memory/topic.md"
    };
    let outside = if cfg!(windows) {
        r"D:\work\project\src\main.rs"
    } else {
        "/work/project/src/main.rs"
    };
    let mut delta = vec![msg("u1", MessageRole::User, "remember")];
    assert!(!has_memory_writes_since(&delta, dir));
    delta[0].tool_calls.push(MemoryToolCall {
        name: "Write".into(),
        file_path: Some(outside.into()),
    });
    assert!(!has_memory_writes_since(&delta, dir));
    delta[0].tool_calls.push(MemoryToolCall {
        name: "Edit".into(),
        file_path: Some(inside.into()),
    });
    assert!(has_memory_writes_since(&delta, dir));
}
