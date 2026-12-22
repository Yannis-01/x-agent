//! Unit coverage for extraction-fork markers and policy state.
use codeagent_plugin_memory_management::memory_extraction::{
    EXTRACTION_MARKER_PREFIX, ExtractionForkGuard, ExtractionForkPolicy, ExtractionKind,
    append_extraction_marker, extraction_marker, message_has_marker, parse_extraction_marker,
};
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock,
};

#[test]
fn marker_roundtrips_paths_with_spaces_and_non_ascii() {
    let marker = extraction_marker(
        ExtractionKind::Experience,
        r"C:\Users\测试 user\.cac\projects\p\memory",
        r"D:\work tree\project",
    );
    assert!(marker.starts_with(EXTRACTION_MARKER_PREFIX));
    let prompt = append_extraction_marker("extract", &marker);
    assert!(prompt.ends_with(&marker));
    let parsed = parse_extraction_marker(&prompt).unwrap();
    assert_eq!(
        parsed,
        ExtractionForkPolicy {
            kind: ExtractionKind::Experience,
            memory_dir: r"C:\Users\测试 user\.cac\projects\p\memory".to_owned(),
            workspace_dir: r"D:\work tree\project".to_owned(),
        }
    );
}

#[test]
fn marker_requires_prefix_and_known_kind() {
    assert!(parse_extraction_marker("ordinary prompt").is_none());
    assert!(
        parse_extraction_marker(
            "<!-- codeagent-memory-extraction:v1 kind=other memory_dir= workspace_dir= -->"
        )
        .is_none()
    );
}

#[test]
fn task_message_detection_requires_user_text_marker() {
    let marker = extraction_marker(ExtractionKind::Workspace, "/tmp/memory", "/tmp/work");
    let user = Message::User(ConversationMessage::new(vec![MessageBlock::Text {
        text: format!("task\n{marker}"),
    }]));
    let assistant = Message::Assistant(ConversationMessage::new(vec![MessageBlock::Text {
        text: format!("assistant\n{marker}"),
    }]));
    assert!(message_has_marker(&user, &marker));
    assert!(!message_has_marker(&assistant, &marker));
}

#[test]
fn guard_tracks_policy_cleanup_and_session_removal() {
    let guard = ExtractionForkGuard::new();
    let policy = ExtractionForkPolicy {
        kind: ExtractionKind::Dream,
        memory_dir: "/tmp/memory".to_owned(),
        workspace_dir: "/tmp/work".to_owned(),
    };
    guard.register("child-session", policy.clone());
    assert_eq!(guard.policy_for_session("child-session"), Some(policy));
    assert!(guard.cleanup_pending("child-session"));
    guard.mark_cleaned("child-session");
    assert!(!guard.cleanup_pending("child-session"));
    guard.remove_session("child-session");
    assert_eq!(guard.policy_for_session("child-session"), None);
    assert!(guard.cleanup_pending("child-session"));
}
