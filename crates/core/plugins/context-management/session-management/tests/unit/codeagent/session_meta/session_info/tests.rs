//! `post/session/get` 上补齐元数据支撑字段的单元测试：取值形态按契约区分，脏元数据不落进响应。

use serde_json::{Value, json};
use std::collections::HashMap;

use super::fill_session_info;

/// 最小会话响应体（其余字段与本投影无关）。
fn body() -> Value {
    json!({
        "id": "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
        "title": "",
        "metadata": {},
    })
}

fn metadata(value: Value) -> HashMap<String, Value> {
    value
        .as_object()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// SDV for the metadata-backed fields of a session object.
/// # Brief
/// `firstPrompt` is a plain optional string, `customTitle` and `gitBranch` are nullable strings:
/// a value is copied into the response, an explicit `null` stays `null` ("checked, nothing there"),
/// a blank or a value of another type leaves the key absent ("never written").
#[test]
fn fills_the_metadata_backed_fields() {
    let mut filled = body();
    let fields = metadata(json!({
        "first_prompt": "帮我看看这个报错",
        "custom_title": "压缩失败排查",
        "git_branch": "feature/x",
    }));
    fill_session_info(&mut filled, &fields);
    assert_eq!(filled["firstPrompt"], json!("帮我看看这个报错"));
    assert_eq!(filled["customTitle"], json!("压缩失败排查"));
    assert_eq!(filled["gitBranch"], json!("feature/x"));
    // 响应 metadata 只承载用户 metadata，内部字段不写回这里。
    assert_eq!(filled["metadata"], json!({}));

    let mut cleared = body();
    let fields = metadata(json!({
        "first_prompt": "   ",
        "custom_title": null,
        "git_branch": null,
    }));
    fill_session_info(&mut cleared, &fields);
    assert!(cleared.get("firstPrompt").is_none());
    assert_eq!(cleared["customTitle"], Value::Null);
    assert_eq!(cleared["gitBranch"], Value::Null);

    let mut unknown = body();
    fill_session_info(&mut unknown, &metadata(json!({ "other": 1 })));
    assert!(unknown.get("firstPrompt").is_none());
    assert!(unknown.get("customTitle").is_none());
    assert!(unknown.get("gitBranch").is_none());

    let mut dirty = body();
    let fields = metadata(json!({
        "first_prompt": 7,
        "custom_title": 7,
        "git_branch": ["main"],
    }));
    fill_session_info(&mut dirty, &fields);
    assert!(dirty.get("firstPrompt").is_none());
    assert!(dirty.get("customTitle").is_none());
    assert!(dirty.get("gitBranch").is_none());
}

/// SDV for a session without internal metadata.
/// # Brief
/// An empty metadata map leaves the response untouched instead of gaining empty fields.
#[test]
fn leaves_a_body_without_internal_metadata_untouched() {
    let mut bare = body();
    let before = bare.clone();
    fill_session_info(&mut bare, &HashMap::new());
    assert_eq!(bare, before);
}
