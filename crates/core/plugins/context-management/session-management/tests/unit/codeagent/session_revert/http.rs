use super::*;
use context_management_contracts::session::MessageId;
use serde_json::json;

#[test]
fn revert_keeps_optional_part_and_string_diff() {
    let info = RevertInfo {
        message_id: MessageId("m".into()),
        operation: RevertOperation::Code,
        removed_message_ids: vec![],
        diff: Some(DiffStats {
            files_changed: vec!["file".into()],
            insertions: 3,
            deletions: 1,
        }),
    };
    let value = json!(revert_info_response(info, Some("part".into())));
    assert_eq!(
        value,
        json!({
            "messageID":"m", "partID":"part", "operation":"code", "removedMessageIds":[],
            "diff": json!({"filesChanged":["file"],"insertions":3,"deletions":1}).to_string(),
        })
    );
}
