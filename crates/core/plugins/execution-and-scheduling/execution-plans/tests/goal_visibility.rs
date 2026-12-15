//! goal 工具可见性的测试入口：三个纯函数，以及 `pre/context` 上的 mapper 监听器。
//!
//! 纯函数直接调用。mapper 监听器要经过 waterfall 分发才生效，所以用基座的运行时：监听器先登记，
//! 再登记一个记录载荷的下游监听器，断言下游看到的工具名单（设计 8.2 节）。

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_execution_plans::goal::visibility::{
    GOAL_TOOL_NAMES, goal_tools_visible, without_goal_tools,
};
use context_management_contracts::QuerySource;
use context_management_contracts::{SessionId, context::context::events::PreContextPayload};
use core_contracts::ModelRef;
use model_access_contracts::inference::ToolSchema;
use support::Harness;

// ---------------------------------------------------------------------------
// 纯函数（简报的测试）
// ---------------------------------------------------------------------------

/// 一个只有名字有意义的工具 schema，字段写法照 session-management 的 `tool_schemas`。
fn tool(name: &str) -> ToolSchema {
    ToolSchema {
        name: name.into(),
        description: None,
        input_schema: serde_json::json!({"type": "object"}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }
}

/// 工具名单里各个工具的名字，按名单里的顺序。
fn names(tools: &[ToolSchema]) -> Vec<String> {
    tools.iter().map(|tool| tool.name.clone()).collect()
}

#[test]
fn the_goal_tools_are_hidden_only_in_a_subagent_session() {
    assert!(!goal_tools_visible("subagent"));
    assert!(goal_tools_visible("main"));
    assert!(goal_tools_visible(""));
}

#[test]
fn hiding_removes_only_the_two_goal_tools_and_keeps_the_order() {
    let tools = vec![
        tool("Read"),
        tool("get_goal"),
        tool("Write"),
        tool("update_goal"),
    ];
    assert_eq!(names(&without_goal_tools(&tools)), ["Read", "Write"]);
}

#[test]
fn a_list_without_goal_tools_is_returned_unchanged() {
    let tools = vec![tool("Read"), tool("Write")];
    assert_eq!(names(&without_goal_tools(&tools)), ["Read", "Write"]);
}

/// 保留下来的工具原样复制，描述、schema 等字段与入参相同；入参不被修改。
#[test]
fn the_kept_tools_are_copied_as_they_are_and_the_input_is_not_modified() {
    let mut described = tool("Write");
    described.description = Some("written by another plugin".into());
    described.strict = Some(true);
    let tools = vec![described.clone(), tool("get_goal")];
    let kept = without_goal_tools(&tools);
    assert_eq!(kept, [described]);
    assert_eq!(
        names(&tools),
        ["Write", "get_goal"],
        "the input is unchanged"
    );
}

#[test]
fn the_tool_names_are_the_registered_ones() {
    assert_eq!(GOAL_TOOL_NAMES, ["get_goal", "update_goal"]);
}

// ---------------------------------------------------------------------------
// mapper 监听器（经 waterfall 分发）
// ---------------------------------------------------------------------------

/// 一次 `pre/context` 的载荷：`messages` 为空，`model` 与 `session_id` 用任意合法值。
fn payload(query_source: &str, tools: Vec<ToolSchema>) -> PreContextPayload {
    PreContextPayload {
        session_id: SessionId::from("s"),
        revision: None,
        model: ModelRef {
            provider_id: None,
            model_id: "model-x".into(),
        },
        query_source: QuerySource(query_source.into()),
        messages: Vec::new(),
        tools,
    }
}

#[tokio::test]
async fn the_mapper_removes_the_goal_tools_in_a_subagent_session() {
    let harness = Harness::new().await;
    let seen = harness
        .pre_context_tool_names(payload(
            "subagent",
            vec![tool("Read"), tool("update_goal"), tool("get_goal")],
        ))
        .await;
    assert_eq!(seen, ["Read"]);
}

#[tokio::test]
async fn the_mapper_keeps_the_goal_tools_in_an_interactive_session() {
    let harness = Harness::new().await;
    let seen = harness
        .pre_context_tool_names(payload("main", vec![tool("get_goal"), tool("Read")]))
        .await;
    assert_eq!(seen, ["get_goal", "Read"]);
}

/// mapper 只做删减：名单里其余工具的名字与顺序都不变。
#[tokio::test]
async fn the_mapper_keeps_the_other_tools_in_their_order() {
    let harness = Harness::new().await;
    let seen = harness
        .pre_context_tool_names(payload(
            "subagent",
            vec![
                tool("Write"),
                tool("get_goal"),
                tool("Read"),
                tool("update_goal"),
            ],
        ))
        .await;
    assert_eq!(seen, ["Write", "Read"]);
}

/// 连续两次发布互不影响：每次下游看到的都是那一次发布的载荷，不是上一次留下的名单。
#[tokio::test]
async fn each_publish_reports_its_own_tool_list() {
    let harness = Harness::new().await;
    let first = harness
        .pre_context_tool_names(payload("subagent", vec![tool("get_goal")]))
        .await;
    let second = harness
        .pre_context_tool_names(payload("main", vec![tool("get_goal")]))
        .await;
    assert_eq!(first, Vec::<String>::new());
    assert_eq!(second, ["get_goal"]);
}
