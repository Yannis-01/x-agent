use super::*;
use serde_json::json;

#[test]
fn ut_replaces_chat_message_view() {
    let mut data = json!({"message": {"text": "before"}, "parts": [{"text": "before"}]});
    apply_patches(
        &mut data,
        "chat/message",
        HookPhase::Before,
        &[HookPatch {
            op: PatchOp::Replace,
            path: "/message".to_owned(),
            value: Some(json!({"text": "changed"})),
        }],
    )
    .unwrap();
    assert_eq!(data["message"]["text"], "changed");
}

#[test]
fn ut_array_add_is_append_only() {
    let mut data = json!({"parts": [{"text": "one"}]});
    apply_patches(
        &mut data,
        "chat/message",
        HookPhase::Before,
        &[HookPatch {
            op: PatchOp::Add,
            path: "/parts/1".to_owned(),
            value: Some(json!({"text": "two"})),
        }],
    )
    .unwrap();
    assert_eq!(data["parts"][1]["text"], "two");
    let error = apply_patches(
        &mut data,
        "chat/message",
        HookPhase::Before,
        &[HookPatch {
            op: PatchOp::Add,
            path: "/parts/0".to_owned(),
            value: Some(json!({"text": "skip"})),
        }],
    )
    .unwrap_err();
    assert_eq!(error.detail, "array add must append");
}

#[test]
fn ut_pinned_pointer_is_rejected() {
    let mut data = json!({"tool": "Bash"});
    let error = apply_patches(
        &mut data,
        "tools/call",
        HookPhase::Before,
        &[HookPatch {
            op: PatchOp::Replace,
            path: "/tool/name".to_owned(),
            value: Some(json!("changed")),
        }],
    )
    .unwrap_err();
    assert!(error.pinned_violation);
    assert_eq!(error.detail, "hook.pinned_violation");
}

#[test]
fn ut_patch_root_is_contract_limited() {
    let mut data = json!({"args": {}, "other": {}});
    let error = apply_patches(
        &mut data,
        "tools/call",
        HookPhase::Before,
        &[HookPatch {
            op: PatchOp::Add,
            path: "/other".to_owned(),
            value: Some(json!({})),
        }],
    )
    .unwrap_err();
    assert_eq!(error.detail, "patch root is not allowed");
}

#[test]
fn ut_json_pointer_escapes_special_keys() {
    let mut data = json!({"message": {"a/b": {"text": "before"}, "a~b": {"text": "tilde"}}});
    apply_patches(
        &mut data,
        "chat/message",
        HookPhase::Before,
        &[
            HookPatch {
                op: PatchOp::Replace,
                path: "/message/a~1b/text".to_owned(),
                value: Some(json!("slash")),
            },
            HookPatch {
                op: PatchOp::Replace,
                path: "/message/a~0b/text".to_owned(),
                value: Some(json!("tilde")),
            },
        ],
    )
    .unwrap();
    assert_eq!(data["message"]["a/b"]["text"], "slash");
    assert_eq!(data["message"]["a~b"]["text"], "tilde");
}

#[test]
fn ut_patch_batch_is_atomic() {
    let mut data = json!({"message": {"text": "before"}});
    let error = apply_patches(
        &mut data,
        "chat/message",
        HookPhase::Before,
        &[
            HookPatch {
                op: PatchOp::Replace,
                path: "/message/text".to_owned(),
                value: Some(json!("changed")),
            },
            HookPatch {
                op: PatchOp::Remove,
                path: "/message/missing".to_owned(),
                value: None,
            },
        ],
    )
    .unwrap_err();
    assert_eq!(error.detail, "remove target does not exist");
    assert_eq!(data["message"]["text"], "before");
}
