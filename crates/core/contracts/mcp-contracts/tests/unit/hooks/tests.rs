//! 契约里的 Hook 挂点：事件名、类型的序列化形式和错误的文字。

use super::*;
use cordis_rs::{Event, Service};

#[test]
fn the_two_waterfalls_are_published_under_their_hook_names() {
    assert_eq!(ElicitationWaterfall::NAME, "mcp.elicitation");
    assert_eq!(ElicitationResultWaterfall::NAME, "mcp.elicitation_result");
    assert_eq!(McpToolHookExecutorService::NAME, "codeagent.mcp.hooks");
}

#[test]
fn the_mode_is_serialised_in_lower_case() {
    assert_eq!(
        serde_json::to_string(&ElicitationMode::Form).unwrap(),
        "\"form\""
    );
    assert_eq!(
        serde_json::to_string(&ElicitationMode::Url).unwrap(),
        "\"url\""
    );
    assert_eq!(
        serde_json::from_str::<ElicitationMode>("\"url\"").unwrap(),
        ElicitationMode::Url
    );
}

#[test]
fn a_decision_carries_an_action_and_optional_content() {
    let declined = ElicitationDecision {
        action: ElicitationAction::Decline,
        content: None,
    };
    assert_eq!(declined.action, ElicitationAction::Decline);
    assert!(declined.content.is_none());
}

#[test]
fn an_unconnected_server_is_reported_by_name() {
    let error = McpToolHookError::ServerNotConnected("files".to_owned());
    assert_eq!(error.to_string(), "MCP server files is not connected");
    let error = McpToolHookError::ToolNotFound("files".to_owned(), "read".to_owned());
    assert_eq!(
        error.to_string(),
        "MCP server files does not offer the tool read"
    );
}
