use super::*;
use crate::DeferredToolsConfig;
use crate::plugin::register;

#[path = "../../support/fixture.rs"]
mod fixture;

use fixture::{DeferredTool, Fixture};

async fn loaded(
    tools: Vec<DeferredTool>,
) -> (Fixture, Vec<tool_execution_contracts::ToolRegistration>) {
    let fixture = Fixture::new(tools).await;
    let config = DeferredToolsConfig::from_authority(&fixture.authority);
    let registrations = register(&fixture.discovery, &fixture.service, &config).unwrap();
    (fixture, registrations)
}

#[tokio::test]
async fn both_tools_are_always_visible_and_never_deferred() {
    let (fixture, _registrations) = loaded(vec![DeferredTool {
        name: "EchoTool",
        description: "Echo the text back",
        search_hint: "repeat text",
    }])
    .await;
    let visible = fixture.visible("session-a");
    assert!(visible.contains(&"ToolSearch".to_owned()));
    assert!(visible.contains(&"ExecuteTool".to_owned()));
    assert!(
        visible.contains(&"EchoTool".to_owned()),
        "a request that does not defer lists deferrable tools"
    );
    assert!(
        !fixture
            .visible_when_deferring("session-a")
            .contains(&"EchoTool".to_owned()),
        "deferred tools stay hidden before discovery when the request defers"
    );
    let deferred = fixture
        .discovery
        .deferred(&fixture.policy("session-a"))
        .unwrap();
    assert_eq!(deferred.len(), 1);
    assert_eq!(deferred[0].info.schema.name.as_str(), "EchoTool");
}

#[tokio::test]
async fn tool_search_returns_schemas_and_lights_the_session_projection() {
    let (fixture, _registrations) = loaded(vec![DeferredTool {
        name: "EchoTool",
        description: "Echo the text back",
        search_hint: "repeat text",
    }])
    .await;
    let result = fixture
        .call(
            "ToolSearch",
            serde_json::json!({ "query": "echo" }),
            "session-a",
        )
        .await;
    assert_eq!(result["matches"], serde_json::json!(["EchoTool"]));
    assert_eq!(result["total_deferred_tools"], 1);
    assert_eq!(result["discovery"][0]["name"], "EchoTool");
    assert_eq!(result["schemas"]["EchoTool"]["type"], "object");

    let visible = fixture.visible_when_deferring("session-a");
    assert!(
        visible.contains(&"EchoTool".to_owned()),
        "a ToolSearch hit lights the session projection: {visible:?}"
    );
    assert!(
        !fixture
            .visible_when_deferring("session-b")
            .contains(&"EchoTool".to_owned()),
        "another session stays untouched"
    );
}

#[tokio::test]
async fn execute_tool_forwards_only_after_a_ledger_hit_and_runs_the_target() {
    let (fixture, _registrations) = loaded(vec![DeferredTool {
        name: "EchoTool",
        description: "Echo the text back",
        search_hint: "repeat text",
    }])
    .await;
    let refused = fixture
        .call(
            "ExecuteTool",
            serde_json::json!({ "tool_name": "EchoTool", "params": { "text": "hi" } }),
            "session-a",
        )
        .await;
    assert_eq!(refused["result"], serde_json::Value::Null);
    assert_eq!(refused["message"], NOT_DISCOVERED_MESSAGE);
    assert!(
        fixture.calls.lock().unwrap().is_empty(),
        "no forwarding before discovery"
    );

    fixture
        .call(
            "ToolSearch",
            serde_json::json!({ "query": "EchoTool" }),
            "session-a",
        )
        .await;
    let result = fixture
        .call(
            "ExecuteTool",
            serde_json::json!({ "tool_name": "EchoTool", "params": { "text": "hi" } }),
            "session-a",
        )
        .await;
    assert_eq!(result["tool_name"], "EchoTool");
    assert_eq!(result["result"]["echo"]["text"], "hi");
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "EchoTool");
    assert_eq!(calls[0].1["text"], "hi");
}

#[tokio::test]
async fn execute_tool_rejects_itself_and_tool_search_as_a_message() {
    let (fixture, _registrations) = loaded(vec![]).await;
    let self_ref = fixture
        .call(
            "ExecuteTool",
            serde_json::json!({ "tool_name": "ExecuteTool", "params": {} }),
            "session-a",
        )
        .await;
    assert_eq!(self_ref["result"], serde_json::Value::Null);
    assert_eq!(self_ref["message"], SELF_EXECUTION_MESSAGE);

    let redirect = fixture
        .call(
            "ExecuteTool",
            serde_json::json!({ "tool_name": "ToolSearch", "params": {} }),
            "session-a",
        )
        .await;
    assert_eq!(redirect["result"], serde_json::Value::Null);
    assert_eq!(redirect["message"], TOOL_SEARCH_REDIRECT_MESSAGE);
}

#[tokio::test]
async fn execute_tool_reports_an_unknown_target_with_a_message() {
    let (fixture, _registrations) = loaded(vec![]).await;
    let result = fixture
        .call(
            "ExecuteTool",
            serde_json::json!({ "tool_name": "Missing", "params": {} }),
            "session-a",
        )
        .await;
    assert_eq!(result["result"], serde_json::Value::Null);
    assert_eq!(result["message"], NOT_DISCOVERED_MESSAGE);
}
