use super::*;
use crate::DeferredToolsConfig;
use crate::plugin::register;

#[path = "../../support/fixture.rs"]
mod fixture;

use fixture::{DeferredTool, Fixture};
use std::sync::Arc;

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
        .call_with_id(
            "ExecuteTool",
            serde_json::json!({ "tool_name": "EchoTool", "params": { "text": "hi" } }),
            "session-a",
            "call-outer",
        )
        .await;
    assert_eq!(result["tool_name"], "EchoTool");
    assert_eq!(result["result"]["echo"]["text"], "hi");
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "EchoTool");
    assert_eq!(calls[0].1["text"], "hi");
    // The forwarded call is a second call through the guard chain and carries
    // its own id, derived from the outer call and the target.
    assert_eq!(
        *fixture.call_ids.lock().unwrap(),
        vec!["call-outer->EchoTool"]
    );
}

#[test]
fn the_forwarded_call_id_is_derived_from_the_outer_call_and_the_target() {
    let outer = "call-outer";
    let forwarded = forwarded_call_id(outer, "mcp__time__get_current_time");
    assert_eq!(
        forwarded.as_str(),
        "call-outer->mcp__time__get_current_time"
    );
    assert_ne!(
        forwarded.as_str(),
        outer,
        "the forwarded call must not reuse the id of the outer call"
    );
    assert_eq!(
        forwarded,
        forwarded_call_id(outer, "mcp__time__get_current_time"),
        "the same outer call and target give the same id"
    );
    assert_ne!(
        forwarded,
        forwarded_call_id(outer, "mcp__filesystem__read_file"),
        "another target under the same outer call gives another id"
    );
    assert_ne!(
        forwarded,
        forwarded_call_id("call-other", "mcp__time__get_current_time"),
        "another outer call gives another id"
    );
}

#[tokio::test]
async fn execute_tool_reports_a_failing_target_with_its_error_text() {
    let (fixture, _registrations) = loaded(vec![]).await;
    let executor: tool_execution_contracts::ToolExecutor = Arc::new(|_| {
        Box::pin(async move { Err(tool_execution_contracts::ToolRuntimeError::Cancelled) })
    });
    fixture
        .discovery
        .register(
            &fixture.authority.root_scope(),
            tool_execution_contracts::ToolDefinition::new(
                tool_execution_contracts::ToolName::new("FailingTool").unwrap(),
                "Always cancelled",
                serde_json::json!({ "type": "object" }),
                Vec::new(),
                None,
                executor,
                text_output_descriptor(),
            )
            .unwrap(),
            tool_execution_contracts::ToolRegistrationOptions::new(
                tool_execution_contracts::ToolRegistrationOwner::new(),
                tool_execution_contracts::ToolSourceId::new("test/deferred").unwrap(),
            ),
            codeagent_plugin_tool_runtime::ToolPresentation {
                search_hint: None,
                defer_loading: true,
            },
        )
        .unwrap();
    fixture
        .call(
            "ToolSearch",
            serde_json::json!({ "query": "FailingTool" }),
            "session-a",
        )
        .await;
    let result = fixture
        .call_with_id(
            "ExecuteTool",
            serde_json::json!({ "tool_name": "FailingTool", "params": {} }),
            "session-a",
            "call-outer",
        )
        .await;
    assert_eq!(result["tool_name"], "FailingTool");
    assert_eq!(result["result"], serde_json::Value::Null);
    assert!(
        result["errorText"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "the target's failure is reported in errorText: {result}"
    );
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
