//! `post/session/get` 上补齐元数据支撑字段的单元测试：取值形态按契约区分，脏元数据不落进响应。

use serde_json::{Value, json};

use super::fill_session_info;

/// 只带元数据的会话响应体（其余字段与本投影无关）。
fn body(metadata: Value) -> Value {
    json!({
        "id": "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
        "title": "",
        "metadata": metadata,
    })
}

/// SDV for the metadata-backed fields of a session object.
/// # Brief
/// `firstPrompt` is a plain optional string, `customTitle` and `gitBranch` are nullable strings:
/// a value is copied into the response, an explicit `null` stays `null` ("checked, nothing there"),
/// a blank or a value of another type leaves the key absent ("never written").
#[test]
fn fills_the_metadata_backed_fields() {
    let mut filled = body(json!({
        "first_prompt": "帮我看看这个报错",
        "custom_title": "压缩失败排查",
        "git_branch": "feature/x",
    }));
    fill_session_info(&mut filled);
    assert_eq!(filled["firstPrompt"], json!("帮我看看这个报错"));
    assert_eq!(filled["customTitle"], json!("压缩失败排查"));
    assert_eq!(filled["gitBranch"], json!("feature/x"));
    // 元数据本身保持原样：这里只做投影，不改写事实。
    assert_eq!(
        filled["metadata"]["first_prompt"],
        json!("帮我看看这个报错")
    );

    let mut cleared = body(json!({
        "first_prompt": "   ",
        "custom_title": null,
        "git_branch": null,
    }));
    fill_session_info(&mut cleared);
    assert!(cleared.get("firstPrompt").is_none());
    assert_eq!(cleared["customTitle"], Value::Null);
    assert_eq!(cleared["gitBranch"], Value::Null);

    let mut unknown = body(json!({ "other": 1 }));
    fill_session_info(&mut unknown);
    assert!(unknown.get("firstPrompt").is_none());
    assert!(unknown.get("customTitle").is_none());
    assert!(unknown.get("gitBranch").is_none());

    let mut dirty = body(json!({
        "first_prompt": 7,
        "custom_title": 7,
        "git_branch": ["main"],
    }));
    fill_session_info(&mut dirty);
    assert!(dirty.get("firstPrompt").is_none());
    assert!(dirty.get("customTitle").is_none());
    assert!(dirty.get("gitBranch").is_none());
}

/// SDV for a response without a metadata object.
/// # Brief
/// A response that carries no metadata object (another projection, a hand-built body) is left
/// untouched instead of gaining empty fields.
#[test]
fn leaves_a_body_without_metadata_untouched() {
    let mut bare = json!({ "id": "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0" });
    let before = bare.clone();
    fill_session_info(&mut bare);
    assert_eq!(bare, before);

    let mut not_an_object = body(json!([1, 2, 3]));
    fill_session_info(&mut not_an_object);
    assert!(not_an_object.get("firstPrompt").is_none());
}
