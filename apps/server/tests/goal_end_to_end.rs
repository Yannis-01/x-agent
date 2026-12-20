//! Goal 的完整 HTTP → 真实 Agent Runtime → 真实 update_goal 工具 → 真实模型评估器 →
//! Goal 状态与 SSE 事件的端到端测试。

#[path = "support/e2e.rs"]
mod e2e;

use e2e::{
    DEADLINE, FakeResponse, MODEL, PROVIDER, SERIAL, TestHost, is_auxiliary_request, message_parts,
    primary_requests, properties, request_count_with_tool,
};
use serde_json::json;
use std::time::Duration;
use tokio::time::timeout;

/// Goal 模型回调：主运行先调用 update_goal，收到工具结果后给出普通回复；
/// 不带工具的评估请求返回可由 Goal 评估器解析的 JSON。
fn goal_model(input: &serde_json::Value) -> FakeResponse {
    if is_auxiliary_request(input) {
        return FakeResponse::Text("auxiliary".into());
    }
    let has_update_goal = input["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool["function"]["name"] == "update_goal")
    });
    let has_tool_result = input["messages"]
        .as_array()
        .is_some_and(|messages| messages.iter().any(|message| message["role"] == "tool"));
    if has_update_goal && !has_tool_result {
        return FakeResponse::ToolCall {
            id: "call-complete-goal".into(),
            name: "update_goal".into(),
            arguments: json!({"status": "complete"}).to_string(),
        };
    }
    if has_update_goal {
        return FakeResponse::Text("done".into());
    }
    let content = input["messages"].to_string();
    if content.contains("评估器")
        || content.contains("请判断目标是否已经达成")
        || content.contains("目标达成情况的评估器")
    {
        FakeResponse::Text(r#"{"verdict":"satisfied","reason":"fixture complete"}"#.into())
    } else {
        FakeResponse::Text("auxiliary".into())
    }
}

/// 通过公开 Goal 接口创建目标并启动真实运行：模型调用 update_goal 后，Goal 续推监听器
/// 触发真实模型评估，评估通过后目标完成；同时验证 SSE 的忙闲状态和 Goal 更新事件。
#[tokio::test]
async fn goal_set_runs_real_model_evaluation_and_publishes_updates() {
    let _serial = SERIAL.lock().expect("serial test lock");
    let host = TestHost::start(goal_model).await;

    const SESSION: &str = "00000000-0000-4000-8000-00000000e202";
    let created = host
        .create_session(SESSION, "bypassPermissions", Some((PROVIDER, MODEL)))
        .await;
    assert_eq!(created["id"], SESSION, "{created}");

    let mut events = host.open_events().await;
    let goal_path_body = json!({
        "action": "set",
        "objective": "Finish the fixture goal"
    });
    let created_goal = host.goal_action(SESSION, goal_path_body).await;
    assert_eq!(created_goal["status"], "active", "{created_goal}");
    assert_eq!(created_goal["objective"], "Finish the fixture goal");

    let mut saw_busy = false;
    let mut saw_idle = false;
    let mut completed_goal_event = None;
    timeout(DEADLINE, async {
        while !(saw_busy && saw_idle) || completed_goal_event.is_none() {
            let frame = events.next().await;
            let props = properties(&frame);
            if props["sessionID"] != SESSION {
                continue;
            }
            match frame.event.as_str() {
                "session.status" => match props["status"]["type"].as_str() {
                    Some("busy") => saw_busy = true,
                    Some("idle") => saw_idle = true,
                    _ => {}
                },
                "session.goal.updated" if props["goal"]["status"] == "complete" => {
                    completed_goal_event = Some(frame);
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the goal run must publish busy/idle status and a complete goal event");
    assert!(
        saw_busy && saw_idle,
        "both session status transitions are required"
    );
    let completed_goal_event = completed_goal_event.expect("complete goal update");
    assert_eq!(
        completed_goal_event.body["properties"]["goal"]["objective"], "Finish the fixture goal",
        "{completed_goal_event:?}"
    );
    assert_eq!(
        completed_goal_event.body["properties"]["sessionID"], SESSION,
        "{completed_goal_event:?}"
    );

    let goal = host.goal_action(SESSION, json!({"action": "show"})).await;
    assert_eq!(goal["status"], "complete", "{goal}");
    assert_eq!(goal["turnsEvaluated"], 1.0, "{goal}");
    assert_eq!(goal["latestEvaluation"]["result"], "satisfied", "{goal}");
    assert_eq!(
        goal["latestEvaluation"]["reason"], "fixture complete",
        "{goal}"
    );

    let history = timeout(DEADLINE, async {
        loop {
            let history = host.messages(SESSION).await;
            let parts = message_parts(&history);
            if parts.iter().any(|part| {
                part["type"] == "tool"
                    && part["tool"] == "update_goal"
                    && part["state"]["status"] == "completed"
            }) {
                return history;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the completed update_goal tool call must be in session history");
    assert!(
        message_parts(&history).iter().any(|part| {
            part["type"] == "tool"
                && part["tool"] == "update_goal"
                && part["state"]["status"] == "completed"
        }),
        "completed update_goal tool part missing: {history}"
    );

    let requests = host.model.requests();
    let primary = primary_requests(&requests);
    assert_eq!(
        request_count_with_tool(&requests, "update_goal"),
        2,
        "the main run must make two model requests carrying update_goal: {requests:?}"
    );
    let evaluation_requests = primary
        .iter()
        .filter(|request| {
            !request["tools"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty())
        })
        .count();
    assert_eq!(
        evaluation_requests, 1,
        "exactly one no-tool goal evaluation request is expected: {primary:?}"
    );

    drop(events);
    host.shutdown().await;
}
