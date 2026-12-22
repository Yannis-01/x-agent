//! 工具定义与执行体：`Agent`（派发）与 `SendMessage`（给既有子代理投递）的 schema、注册名、
//! 成功载荷与拒绝文案。
//!
//! 用例把工具装到真实的协调器上（`Harness::coordinator`），只把上游服务换成 `tests/support`
//! 里的内存替身；断言落在“工具返回了什么载荷”与“替身记录了什么调用”上，不依赖实现内部结构。
//!
//! 拆分备注（2026-12-16）：原合并工具的团队分支用例（成员派生、TeamCreate/TeamDelete、
//! `SendMessage` 的团队邮箱路径）随 `agent_team` 插件迁移；本文件只保留子代理路径。
//!
//! 调用上下文按真实形状构造：调用方标识由 `ToolAuthority` 铸造，请求里的会话必须与调用方一致，
//! 因此工具拿到的身份与 `support::harness::caller()` 指向同一个父会话与父代理。

mod support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::AgentError;
use core_contracts::{AgentId, CallContext, RequestId, SessionId, SubjectId, ToolCallId, TraceId};
use serde_json::{Value, json};
use subagent_contracts::ports::TaskId;
use subagent_contracts::subagent::SubagentStatus;
use support::harness::{Harness, caller, input};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolBodyOutput, ToolCall, ToolCallContext, ToolDefinition,
    ToolEffect, ToolExecution, ToolExecutionFeedback, ToolExecutionMode, ToolInfo, ToolName,
    ToolPreparedData, ToolRegistrationOwner, ToolRuntimeError, ToolSchema, ToolSourceId,
};

use codeagent_plugin_subagent::subagent::result::SubagentResults;
use codeagent_plugin_subagent::subagent::types::DispatchPlan;
use codeagent_plugin_subagent::tools::{agent_tool, message_tool};

/// 工具调用方的父会话标识；与 `support::harness::caller()` 的父会话一致。
const PARENT_SESSION: &str = "parent-session";

/// 构造一次已准备的调用：调用方身份由真实授权域铸造，会话与派发用的父会话一致。
fn named_execution(name: &str, arguments: Value) -> ToolExecution {
    let authority = ToolAuthority::new();
    let trusted = authority
        .caller(
            AgentId::from("lead"),
            SessionId::from(PARENT_SESSION),
            Vec::new(),
        )
        .expect("minted caller");
    let policy = ToolAccessPolicy::new(
        trusted,
        authority.root_scope(),
        None::<BTreeSet<ToolName>>,
        BTreeSet::new(),
    )
    .expect("access policy in the same authority domain");
    let mut request = CallContext::new(
        RequestId::new("request"),
        TraceId::new("trace"),
        Instant::now() + Duration::from_secs(60),
        SubjectId::from("test"),
    );
    // 请求上下文里的会话必须与调用方的会话一致，否则上下文构造直接失败。
    request.session_id = Some(SessionId::from(PARENT_SESSION));
    let context =
        ToolCallContext::new(request, policy).expect("request and caller agree on the session");
    let name = ToolName::new(name).expect("constant tool name");
    let call = ToolCall {
        call_id: ToolCallId::new("call-1"),
        name: name.clone(),
        arguments: arguments.clone(),
    };
    let registration = ToolInfo {
        scope: authority.root_scope(),
        schema: ToolSchema {
            name,
            description: "test registration".to_owned(),
            input_schema: json!({"type": "object"}),
        },
        aliases: Vec::new(),
        source: ToolSourceId::new("test").expect("a source identifier"),
        owner: ToolRegistrationOwner::new(),
        generation: 0,
        display_order: 0,
        required_capabilities: Vec::new(),
        effect: ToolEffect::Mutating,
        subject_path: None,
    };
    ToolExecution::new(
        ToolPreparedData::new(
            Arc::new(call),
            Arc::new(arguments),
            context,
            Arc::new(registration),
            ToolExecutionMode::Parallel,
        ),
        ToolExecutionFeedback::new(|_| Ok(())),
    )
}

/// 构造一次已准备的 `Agent` 调用。
fn execution(arguments: Value) -> ToolExecution {
    named_execution("Agent", arguments)
}

/// 装一次 `Agent` 工具：派发端口来自子代理装配。工具恒注册、不读任何特性开关。
fn agent_definition(dispatch: &Harness) -> ToolDefinition {
    agent_tool::definition(Arc::new(dispatch.coordinator())).expect("a valid tool definition")
}

/// 装一次 `SendMessage` 工具：端口来自子代理装配，恒注册。
fn send_definition(dispatch: &Harness) -> ToolDefinition {
    message_tool::send_message_definition(Arc::new(dispatch.coordinator()))
        .expect("a valid send definition")
}

#[test]
fn the_agent_schema_rejects_unknown_fields_and_a_missing_prompt() {
    let harness = Harness::new();
    let definition = agent_definition(&harness);

    assert!(
        definition
            .validate_input(&json!({ "description": "x" }))
            .is_err(),
        "prompt is required"
    );
    assert!(
        definition
            .validate_input(&json!({ "description": "x", "prompt": "y", "surprise": 1 }))
            .is_err(),
        "unknown fields are rejected instead of silently ignored"
    );
    assert!(
        definition
            .validate_input(&json!({ "description": "x", "prompt": "y" }))
            .is_ok(),
        "the two required fields are enough"
    );
    // 全部可选路由字段按声明的类型接受；`run_in_background` 与 `inherit_context` 是布尔值。
    assert!(
        definition
            .validate_input(&json!({
                "description": "x",
                "prompt": "y",
                "subagent_type": "reviewer",
                "run_in_background": true,
                "inherit_context": false
            }))
            .is_ok(),
        "every optional field is accepted with its declared type"
    );
    // 已删除的展示名参数不再是入参：它从来没有读者，留着只会让模型以为能给它起名字。
    assert!(
        definition
            .validate_input(&json!({
                "description": "x",
                "prompt": "y",
                "name": "reviewer-1"
            }))
            .is_err(),
        "the removed display-name field is rejected as an unknown field"
    );
    // 拆分（2026-12-16）：团队字段不再属于本工具，旧式团队调用在 schema 校验即被拒。
    assert!(
        definition
            .validate_input(&json!({
                "description": "x",
                "prompt": "y",
                "team_name": "reviewers",
                "member_name": "alice"
            }))
            .is_err(),
        "the former team routing fields are rejected as unknown fields"
    );
}

#[test]
fn the_agent_schema_document_pins_the_required_fields() {
    let harness = Harness::new();
    let definition = agent_definition(&harness);
    let schema = &definition.input_schema;

    // schema 是注册给模型的唯一契约：额外的属性必须被拒，必填项只有两个。
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"], json!(["description", "prompt"]));

    let properties = schema["properties"]
        .as_object()
        .expect("the schema declares properties");
    let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "description",
            "inherit_context",
            "prompt",
            "run_in_background",
            "subagent_type",
        ],
        "every routable field is declared, and nothing else is"
    );
    assert_eq!(properties["run_in_background"]["type"], "boolean");
    assert_eq!(properties["inherit_context"]["type"], "boolean");
    assert_eq!(properties["prompt"]["type"], "string");
}

#[test]
fn the_agent_tool_is_registered_under_its_contract_name() {
    let harness = Harness::new();
    let definition = agent_definition(&harness);

    assert_eq!(definition.name.as_str(), "Agent");
    // 一次派发会建会话、提交运行：效果是 mutating。
    assert_eq!(definition.effect(), ToolEffect::Mutating);
    // 解析器不按入参分支：子代理之间的运行彼此独立。
    assert_eq!(
        definition.execution_mode(&json!({ "description": "x", "prompt": "y" })),
        ToolExecutionMode::Parallel
    );
}

#[tokio::test]
async fn executing_the_tool_dispatches_a_sync_subagent() {
    let harness = Harness::new();
    let definition = agent_definition(&harness);

    let output = definition
        .execute(execution(json!({
            "description": "review",
            "prompt": "say hi",
            "subagent_type": "reviewer"
        })))
        .await
        .expect("the tool body itself never fails");
    let ToolBodyOutput::Produced(raw) = output else {
        panic!("a successful dispatch produces a value");
    };
    let value = raw.value();
    assert_eq!(value["form"], "sync");
    assert_eq!(value["content"], "done");
    assert!(
        value["task_id"].is_null(),
        "a synchronous subagent never registers a task"
    );
    let agent_id = value["agent_id"]
        .as_str()
        .expect("the payload carries the subagent identity");

    // 台账里正好一条记录：标识与载荷一致，并且同步形态已经收场。
    let listed = harness
        .results()
        .list(&caller().session_id)
        .await
        .expect("a list of the parent session");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].agent_id.as_str(), agent_id);
    assert_eq!(listed[0].status, SubagentStatus::Completed);

    // 工具把 `prompt` 原样作为任务说明提交，并请求了调用方给出的代理类型。
    let requests = harness.runtime.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].prompt.text, "say hi");
    assert_eq!(requests[0].agent_options.agent_type, "reviewer");
}

#[tokio::test]
async fn executing_with_invalid_arguments_fails_before_any_dispatch() {
    let harness = Harness::new();
    let definition = agent_definition(&harness);

    let error = definition
        .execute(execution(json!({ "description": "review" })))
        .await
        .expect_err("a missing prompt is a tool input error");
    assert!(
        matches!(
            error,
            tool_execution_contracts::ToolRuntimeError::InvalidInput { .. }
        ),
        "the body rejects the arguments as input errors: {error}"
    );
    assert!(harness.session.created_sessions().is_empty());
    assert!(harness.runtime.requests().is_empty());
}

#[tokio::test]
async fn a_failing_dispatch_is_denied_with_the_stable_cause_and_without_the_detail() {
    let harness = Harness::new();
    harness.runtime.fail_run(AgentError::WorkerFaulted);
    let definition = agent_definition(&harness);

    let output = definition
        .execute(execution(
            json!({ "description": "review", "prompt": "say hi" }),
        ))
        .await
        .expect("a denied dispatch is still a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("a failed dispatch is denied, not produced");
    };

    // 类别码保持稳定，原因码说明具体是哪一步：`AgentError::code` 是上游承诺的稳定标识。
    assert_eq!(code.as_deref(), Some("runtime"));
    assert_eq!(
        reason,
        "the agent run failed (agent.runtime.worker_faulted)"
    );
    // 上游原文（可能含本机路径、提示词）仍然不进入工具载荷。
    assert!(
        !reason.contains("detail") && !reason.contains("WorkerFaulted"),
        "the free-form upstream text is not part of the payload: {reason}"
    );
}

#[tokio::test]
async fn a_capacity_rejection_tells_the_model_to_stop_retrying() {
    // 现场：模型在实例上限下连续派发 374 次，每次只看到「the agent run failed」，无法判断
    // 重试是否还有意义。容量拒绝必须有独立的码和一句可执行的说明。
    let harness = Harness::new();
    harness.runtime.fail_run(AgentError::InstanceLimit);
    let definition = agent_definition(&harness);

    let output = definition
        .execute(execution(
            json!({ "description": "review", "prompt": "say hi" }),
        ))
        .await
        .expect("a denied dispatch is still a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("a capacity rejection is denied, not produced");
    };

    assert_eq!(code.as_deref(), Some("instance_limit"));
    assert_eq!(
        reason,
        "the agent runtime is at its instance limit, so another agent cannot start now; \
         do not keep retrying, finish the task yourself or report the limit to the caller"
    );
    // 说明仍然是固定句子：上游原文（可能含本机路径）不进入工具载荷。
    assert!(!reason.contains("agent.runtime"), "{reason}");
}

/// 布置一条**已收场**的子代理记录：派发过一次同步子代理。
///
/// 台账只由协调器登记，而本文件的装配直接走执行层，因此这里显式补登记与终态通知——与生产
/// 链路里协调器的两次写入等价。
async fn finished_subagent(harness: &Harness) -> DispatchPlan {
    harness
        .dispatch_sync(input("review the parser"), caller())
        .await
        .expect("the fake runtime completes the run");
    let plan = harness.last_plan().expect("a dispatch produces a plan");
    let results = harness.results();
    results
        .register(plan.clone())
        .await
        .expect("the ledger accepts the plan");
    results
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some("done"))
        .await
        .expect("a terminal record");
    plan
}

#[tokio::test]
async fn the_send_message_tool_resumes_a_finished_subagent_by_id() {
    let dispatch = Harness::new();
    let plan = finished_subagent(&dispatch).await;
    let session = SessionId::from(plan.agent_id.as_str());
    let send = send_definition(&dispatch);

    let output = send
        .execute(named_execution(
            "SendMessage",
            json!({ "recipient": plan.agent_id.as_str(), "message": "one more pass" }),
        ))
        .await
        .expect("a delivered message is a body result");
    let ToolBodyOutput::Produced(raw) = output else {
        panic!("a delivered message is produced");
    };
    assert_eq!(raw.value()["success"], true);
    assert_eq!(raw.value()["form"], "subagent");
    assert_eq!(
        raw.value()["queued"],
        false,
        "a finished subagent starts a new round instead of queueing"
    );
    // 载荷按标识回执：描述只用于展示，不是地址。
    assert_eq!(raw.value()["agent_id"], plan.agent_id.as_str());
    assert_eq!(raw.value()["description"], "review");
    assert_eq!(
        dispatch.runtime.requests_for(&session).len(),
        2,
        "the finished subagent runs again on the same session"
    );
}

#[tokio::test]
async fn the_send_message_tool_queues_for_a_running_subagent() {
    let dispatch = Harness::new();
    dispatch
        .dispatch_sync(input("review"), caller())
        .await
        .expect("the fake runtime completes the run");
    let plan = dispatch.last_plan().expect("a dispatch produces a plan");
    let results = dispatch.results();
    results.register(plan.clone()).await.expect("a record");
    // 后台受理会把记录推进到 `Running`：此时输入应当排队，而不是另开一轮。
    results
        .attach_task(&plan.agent_id, TaskId::from("task-1"))
        .await
        .expect("the task number is attached");
    let session = SessionId::from(plan.agent_id.as_str());
    let send = send_definition(&dispatch);

    let output = send
        .execute(named_execution(
            "SendMessage",
            json!({ "recipient": plan.agent_id.as_str(), "message": "look at the parser too" }),
        ))
        .await
        .expect("a delivered message is a body result");
    let ToolBodyOutput::Produced(raw) = output else {
        panic!("a queued message is produced");
    };
    assert_eq!(raw.value()["queued"], true);
    assert_eq!(
        dispatch.runtime.requests_for(&session).len(),
        2,
        "the running subagent accepts the input as a steer"
    );
}

#[tokio::test]
async fn the_send_message_tool_denies_a_subagent_that_has_not_started() {
    let dispatch = Harness::new();
    dispatch
        .dispatch_sync(input("review"), caller())
        .await
        .expect("the fake runtime completes the run");
    let plan = dispatch.last_plan().expect("a dispatch produces a plan");
    // 只登记、不推进状态：记录停在 `Pending`，还没有可以排队的 Run。
    dispatch
        .results()
        .register(plan.clone())
        .await
        .expect("a record");
    let send = send_definition(&dispatch);

    let output = send
        .execute(named_execution(
            "SendMessage",
            json!({ "recipient": plan.agent_id.as_str(), "message": "hello" }),
        ))
        .await
        .expect("a refused message is a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("a pending subagent cannot take input");
    };
    assert_eq!(code.as_deref(), Some("internal"));
    assert_eq!(reason, "the coordination layer failed");
}

#[tokio::test]
async fn the_send_message_tool_denies_an_unknown_subagent() {
    let dispatch = Harness::new();
    let send = send_definition(&dispatch);

    let output = send
        .execute(named_execution(
            "SendMessage",
            json!({ "recipient": "ghost", "message": "hello" }),
        ))
        .await
        .expect("a refused message is a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("a name that resolves to nothing is denied");
    };
    assert_eq!(code.as_deref(), Some("agent_not_found"));
    assert_eq!(
        reason,
        "the subagent was not found; recipient must be the agent_id returned by the Agent tool, \
         not a name or description"
    );
}

#[tokio::test]
async fn the_send_message_schema_rejects_the_former_team_fields() {
    let dispatch = Harness::new();
    let send = send_definition(&dispatch);

    // 拆分（2026-12-16）：团队路径归 `agent_team` 的 `TeamMessage`；本工具的入参不再接受
    // `team_name` 与 `sender`，旧式调用是入参错误而不是静默忽略。
    for arguments in [
        json!({ "team_name": "crew", "recipient": "reviewer", "message": "hello" }),
        json!({ "recipient": "reviewer", "message": "hello", "sender": "lead" }),
    ] {
        let error = send
            .execute(named_execution("SendMessage", arguments))
            .await
            .expect_err("the former team routing fields are unknown fields");
        assert!(
            matches!(error, ToolRuntimeError::InvalidInput { .. }),
            "a caller error is not a denial: {error:?}"
        );
    }
}
