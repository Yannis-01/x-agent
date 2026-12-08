//! 工具结果的文本投影。

use super::{McpContent, McpToolResult};
use serde_json::json;

#[test]
fn text_joins_text_blocks_with_newlines() {
    let result = McpToolResult {
        content: vec![
            McpContent::Text {
                text: "first".to_owned(),
            },
            McpContent::Image {
                data: "AAAA".to_owned(),
                mime_type: "image/png".to_owned(),
            },
            McpContent::Text {
                text: "second".to_owned(),
            },
        ],
        structured: None,
        is_error: false,
    };
    assert_eq!(result.text(), "first\nsecond");
}

#[test]
fn text_is_empty_without_text_blocks() {
    let result = McpToolResult {
        content: vec![McpContent::Other(json!({ "type": "new" }))],
        structured: Some(json!({ "answer": 42_i32 })),
        is_error: true,
    };
    assert_eq!(result.text(), "");
    assert_eq!(result.structured, Some(json!({ "answer": 42_i32 })));
    assert!(result.is_error);
}
