//! 工具定义与执行体：`Agent`（派发与团队派生两条分支）、`TeamCreate`、`TeamDelete` 与
//! `SendMessage` 的 schema、注册名、成功载荷与拒绝文案。
//!
//! 用例把工具装到真实的协调器上（`Harness::coordinator` 与 `CoordinatorHarness::team_port`），只把
//! 上游服务换成 `tests/support` 里的内存替身；断言落在“工具返回了什么载荷”与“替身记录了什么调用”
//! 上，不依赖实现内部结构。
//!
//! 调用上下文按真实形状构造：调用方标识由 `ToolAuthority` 铸造，请求里的会话必须与调用方一致，
//! 因此工具拿到的身份与 `support::harness::caller()` / `CoordinatorHarness` 的 leader 指向同一个
//! 父会话与父代理。

mod support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_coordination_contracts::ports::TaskId;
use agent_coordination_contracts::subagent::{Subagent, SubagentStatus};
use agent_coordination_contracts::team::MemberStatus;
use agent_runtime_contracts::execution_and_scheduling::AgentError;
use core_contracts::{AgentId, CallContext, RequestId, SessionId, SubjectId, ToolCallId, TraceId};
use serde_json::{Value, json};
use support::coordinator::{CoordinatorHarness, TEAM};
use support::harness::{Harness, caller, input};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolBodyOutput, ToolCall, ToolCallContext, ToolDefinition,
    ToolEffect, ToolExecution, ToolExecutionFeedback, ToolExecutionMode, ToolInfo, ToolName,
    ToolPreparedData, ToolRegistrationOwner, ToolRuntimeError, ToolSchema, ToolSourceId,
};

use codeagent_plugin_agent_coordination::subagent::result::SubagentResults;
use codeagent_plugin_agent_coordination::subagent::types::DispatchPlan;
use codeagent_plugin_agent_coordination::tools::{agent_tool, message_tool, team_tools};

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

/// 装一次 `Agent` 工具：派发端口来自子代理装配，团队端口来自协调器装配，团队特性按打开处理。
fn agent_definition(dispatch: &Harness, teams: &CoordinatorHarness) -> ToolDefinition {
    agent_tool::definition(Arc::new(dispatch.coordinator()), teams.team_port(), true)
        .expect("a valid tool definition")
}

/// 装一次团队特性**关闭**的 `Agent` 工具：团队分支应当固定拒绝。
fn agent_definition_without_the_team_feature(
    dispatch: &Harness,
    teams: &CoordinatorHarness,
) -> ToolDefinition {
    agent_tool::definition(Arc::new(dispatch.coordinator()), teams.team_port(), false)
        .expect("a valid tool definition")
}

/// 装三个团队工具：同一个协调器端口服务这三个定义，投递工具另接子代理端口。
///
/// `SendMessage` 的两条路径（团队邮箱 / 既有子代理）共用一个定义，因此两个端口都要交给它。
fn team_definitions(teams: &CoordinatorHarness, dispatch: &Harness) -> [ToolDefinition; 3] {
    let port = teams.team_port();
    let subagent: Arc<dyn Subagent> = Arc::new(dispatch.coordinator());
    [
        team_tools::create_definition(Arc::clone(&port)).expect("a valid create definition"),
        team_tools::delete_definition(Arc::clone(&port)).expect("a valid delete definition"),
        message_tool::send_message_definition(port, subagent).expect("a valid send definition"),
    ]
}

#[test]
fn the_agent_schema_rejects_unknown_fields_and_a_missing_prompt() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    let definition = agent_definition(&harness, &teams);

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
                "inherit_context": false,
                "name": "reviewer-1",
                "team_name": "reviewers",
                "member_name": "alice"
            }))
            .is_ok(),
        "every optional field is accepted with its declared type"
    );
}

#[test]
fn the_agent_schema_document_pins_the_required_fields() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    let definition = agent_definition(&harness, &teams);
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
            "member_name",
            "name",
            "prompt",
            "run_in_background",
            "subagent_type",
            "team_name",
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
    let teams = CoordinatorHarness::new();
    let definition = agent_definition(&harness, &teams);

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
    let teams = CoordinatorHarness::new();
    let definition = agent_definition(&harness, &teams);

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
    let teams = CoordinatorHarness::new();
    let definition = agent_definition(&harness, &teams);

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
async fn a_failing_dispatch_is_denied_without_leaking_the_upstream_detail() {
    let harness = Harness::new();
    harness.runtime.fail_run(AgentError::WorkerFaulted);
    let teams = CoordinatorHarness::new();
    let definition = agent_definition(&harness, &teams);

    let output = definition
        .execute(execution(
            json!({ "description": "review", "prompt": "say hi" }),
        ))
        .await
        .expect("a denied dispatch is still a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("a failed dispatch is denied, not produced");
    };

    assert_eq!(code.as_deref(), Some("runtime"));
    assert_eq!(reason, "the agent run failed");
    // 上游原文（可能含本机路径）永远不进入工具载荷。
    assert!(
        !reason.contains("agent.runtime"),
        "the upstream code is not part of the payload: {reason}"
    );
    assert!(
        !reason.contains("worker_faulted"),
        "the upstream detail is not part of the payload: {reason}"
    );
}

#[tokio::test]
async fn the_agent_tool_creates_a_member_from_team_arguments() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    teams.create_team(TEAM, None).await.expect("a team");
    // 挂住在途轮次：成员派生返回的是受理，成员停在 Running。
    teams.runtime.hold_waits();
    let definition = agent_definition(&harness, &teams);

    let output = definition
        .execute(execution(json!({
            "description": "explore",
            "prompt": "explore the repository",
            "team_name": TEAM,
            "member_name": "explorer"
        })))
        .await
        .expect("the team branch is a body result");
    let ToolBodyOutput::Produced(raw) = output else {
        panic!("a created member is produced, not denied");
    };
    let value = raw.value();
    assert_eq!(value["form"], "member");
    assert!(
        value["member_id"].as_str().is_some_and(|id| !id.is_empty()),
        "the payload carries the member identity: {value}"
    );
    assert!(
        value["member_agent_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "the payload carries the member agent identity: {value}"
    );
    assert!(
        value["color"]
            .as_str()
            .is_some_and(|color| color.starts_with('#')),
        "the payload carries the assigned colour: {value}"
    );
    assert_eq!(
        value["task_id"], "task-1",
        "the payload carries the current round's task id: {value}"
    );

    // 成员真的在册，且没有走普通子代理派发。
    let member = teams.member("explorer").await;
    assert_eq!(member.status, MemberStatus::Running);
    assert_eq!(
        value["member_agent_id"].as_str(),
        Some(member.member_agent_id.as_str())
    );
    assert!(
        harness.runtime.requests().is_empty(),
        "a team member is not dispatched through the subagent port"
    );
    assert!(
        harness
            .results()
            .list(&caller().session_id)
            .await
            .expect("a list of the parent session")
            .is_empty(),
        "a team member is not registered in the subagent ledger"
    );
}

#[tokio::test]
async fn a_team_request_missing_a_name_is_denied_before_any_member_is_created() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    teams.create_team(TEAM, None).await.expect("a team");
    let definition = agent_definition(&harness, &teams);

    // 团队派生要求团队名与成员名同时给出：只给一个是调用方错误，不是团队降级。
    for arguments in [
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "team_name": TEAM
        }),
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "member_name": "explorer"
        }),
    ] {
        let output = definition
            .execute(execution(arguments))
            .await
            .expect("a denied team request is a body result");
        let ToolBodyOutput::Denied { reason, code } = output else {
            panic!("an incomplete team request is denied");
        };
        assert_eq!(code.as_deref(), Some("invalid_request"));
        assert_eq!(
            reason,
            "a team request needs both a team name and a member name"
        );
    }

    assert!(harness.session.created_sessions().is_empty());
    assert!(harness.runtime.requests().is_empty());
    assert!(teams.manifest(TEAM).await.members.is_empty());
}

#[tokio::test]
async fn a_team_request_is_denied_with_the_feature_code_when_the_feature_is_off() {
    // 团队特性关闭：团队分支在取身份、建会话、读档案之前固定拒绝，普通派发不受影响。
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    teams.create_team(TEAM, None).await.expect("a team");
    let disabled = agent_definition_without_the_team_feature(&harness, &teams);

    for arguments in [
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "team_name": TEAM,
            "member_name": "explorer"
        }),
        // 只给一个团队字段同样算团队分支：能力关闭时先报关闭，而不是"字段不全"。
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "team_name": TEAM
        }),
    ] {
        let output = disabled
            .execute(named_execution("Agent", arguments))
            .await
            .expect("a disabled team capability is still a body result");
        let ToolBodyOutput::Denied { reason, code } = output else {
            panic!("a disabled team request is denied, not produced");
        };
        assert_eq!(code.as_deref(), Some("feature_disabled"));
        assert_eq!(reason, "the team feature is disabled in this host");
    }

    assert!(
        teams.manifest(TEAM).await.members.is_empty(),
        "a denied request creates no member"
    );
    assert!(
        harness.session.created_sessions().is_empty(),
        "a denied request creates no session"
    );

    // 普通派发照常工作：关闭的只是团队能力，不是整个派发链路。
    let output = disabled
        .execute(execution(json!({
            "description": "review",
            "prompt": "say hi",
            "subagent_type": "reviewer"
        })))
        .await
        .expect("a plain dispatch is still a body result");
    let ToolBodyOutput::Produced(raw) = output else {
        panic!("a plain dispatch is produced");
    };
    assert_eq!(raw.value()["form"], "sync");
}

#[test]
fn every_team_tool_has_a_strict_schema() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    for definition in team_definitions(&teams, &harness) {
        assert!(
            definition
                .validate_input(&json!({ "unexpected": true }))
                .is_err(),
            "{} rejects unknown fields",
            definition.name.as_str()
        );
        assert_eq!(
            definition.input_schema["additionalProperties"],
            json!(false),
            "{} declares no extra properties",
            definition.name.as_str()
        );
    }

    let [create, delete, send] = team_definitions(&teams, &harness);
    assert_eq!(create.name.as_str(), "TeamCreate");
    assert_eq!(delete.name.as_str(), "TeamDelete");
    assert_eq!(send.name.as_str(), "SendMessage");
    assert_eq!(create.input_schema["required"], json!(["name"]));
    assert_eq!(delete.input_schema["required"], json!(["team_name"]));
    // 成员运行模式是可选入参：四个取值都要出现在 schema 里，模型才知道能请求分屏。
    assert_eq!(
        create.input_schema["properties"]["teammate_mode"]["enum"],
        json!(["auto", "in-process", "tmux", "iterm2"])
    );
    // 团队名可选：省略它时收件人按子代理的标识或注册名解析。
    assert_eq!(
        send.input_schema["required"],
        json!(["recipient", "message"])
    );
    // 建队要写"一个会话至多一支团队"这条唯一性不变量：两个并行调用会同时读到"没有团队"。
    assert_eq!(
        create.execution_mode(&json!({ "name": TEAM })),
        ToolExecutionMode::Exclusive,
        "creating a team must not run in parallel with another create"
    );
    // 投递的 `seq` 是"分片已有最大序号 + 1"：两个并发投递会拿到同一个序号，因此必须独占执行。
    assert_eq!(
        send.execution_mode(&json!({
            "team_name": TEAM,
            "recipient": "explorer",
            "message": "hello"
        })),
        ToolExecutionMode::Exclusive,
        "the mailbox sequence needs a single writer"
    );
    assert_eq!(
        delete.execution_mode(&json!({ "team_name": TEAM })),
        ToolExecutionMode::Parallel
    );
}

#[test]
fn an_unknown_teammate_mode_is_rejected_before_the_team_is_written() {
    // 命令行写法的 `in-process` 与契约写法的 `in_process` 都接受。
    for accepted in ["in-process", "in_process", "auto", "tmux", "iterm2"] {
        team_tools::parse_create(&json!({ "name": TEAM, "teammate_mode": accepted }))
            .unwrap_or_else(|error| panic!("{accepted} must be accepted: {error:?}"));
    }
    let error = team_tools::parse_create(&json!({ "name": TEAM, "teammate_mode": "pane" }))
        .expect_err("an unknown mode is refused");
    assert!(
        matches!(error, ToolRuntimeError::InvalidInput { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn creating_a_team_with_an_explicit_split_mode_denies_member_creation() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    let [create, _delete, _send] = team_definitions(&teams, &harness);

    create
        .execute(named_execution(
            "TeamCreate",
            json!({ "name": TEAM, "teammate_mode": "tmux" }),
        ))
        .await
        .expect("the team itself is created");
    // 成员宿主未接通：派生必须给出可操作拒绝，而不是把成员写成 tmux 却跑在进程内。
    let error = teams
        .create_member("explorer", "explore the repository")
        .await
        .expect_err("no split-pane member host in this build");
    assert_eq!(error.code(), "unsupported_runtime");
}

#[tokio::test]
async fn the_team_create_tool_writes_a_team_and_denies_a_second_one() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    let [create, _delete, _send] = team_definitions(&teams, &harness);

    let output = create
        .execute(named_execution(
            "TeamCreate",
            json!({ "name": TEAM, "description": "a parallel refactor team" }),
        ))
        .await
        .expect("a created team is a body result");
    let ToolBodyOutput::Produced(raw) = output else {
        panic!("a created team is produced");
    };
    assert_eq!(raw.value()["team_name"], TEAM);
    assert_eq!(raw.value()["revision"], 0);
    assert!(teams.paths().manifest_path(TEAM).exists());

    // 同一会话第二次建队：结构化拒绝，文案是固定句子，码是契约错误码。
    let output = create
        .execute(named_execution("TeamCreate", json!({ "name": "another" })))
        .await
        .expect("a refused create is a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("a second team in one session is denied");
    };
    assert_eq!(code.as_deref(), Some("team_exists"));
    assert_eq!(
        reason,
        "the session already leads a team; disband it before creating another"
    );
    assert!(
        !reason.contains(TEAM),
        "the reason is fixed and does not echo the archive: {reason}"
    );
}

#[tokio::test]
async fn the_team_delete_tool_deletes_a_settled_team_and_denies_an_unknown_one() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    teams.create_team(TEAM, None).await.expect("a team");
    let [_create, delete, _send] = team_definitions(&teams, &harness);

    let output = delete
        .execute(named_execution("TeamDelete", json!({ "team_name": TEAM })))
        .await
        .expect("a deleted team is a body result");
    let ToolBodyOutput::Produced(raw) = output else {
        panic!("a deleted team is produced");
    };
    assert_eq!(raw.value()["deleted"], true);
    assert!(!teams.paths().team_dir(TEAM).exists());

    // 已删除的团队：结构化拒绝，码是 team_not_found。
    let output = delete
        .execute(named_execution("TeamDelete", json!({ "team_name": TEAM })))
        .await
        .expect("a refused delete is a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("deleting a missing team is denied");
    };
    assert_eq!(code.as_deref(), Some("team_not_found"));
    assert_eq!(reason, "the team was not found");
}

#[tokio::test]
async fn the_send_message_tool_delivers_to_a_roster_member_and_denies_an_unknown_one() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    teams.create_team(TEAM, None).await.expect("a team");
    teams.runtime.hold_waits();
    teams
        .create_member("explorer", "explore the repository")
        .await
        .expect("a member");
    let [_create, _delete, send] = team_definitions(&teams, &harness);

    let output = send
        .execute(named_execution(
            "SendMessage",
            json!({ "team_name": TEAM, "recipient": "explorer", "message": "start with the parser" }),
        ))
        .await
        .expect("a delivered message is a body result");
    let ToolBodyOutput::Produced(raw) = output else {
        panic!("a delivered message is produced");
    };
    assert_eq!(raw.value()["success"], true);
    assert_eq!(raw.value()["recipient_name"], "explorer");
    assert!(teams.paths().shard_path(TEAM, "explorer", "user").exists());

    // 不在册的收件人：结构化拒绝，且不写分片。
    let output = send
        .execute(named_execution(
            "SendMessage",
            json!({ "team_name": TEAM, "recipient": "ghost", "message": "hello" }),
        ))
        .await
        .expect("a refused message is a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("an unknown recipient is denied");
    };
    assert_eq!(code.as_deref(), Some("member_not_found"));
    assert_eq!(reason, "the member is not on the team roster");
    assert!(!teams.paths().shard_path(TEAM, "ghost", "user").exists());
}

#[tokio::test]
async fn a_team_request_on_a_session_without_a_team_is_denied_with_the_team_code() {
    // 会话没有团队时，`Agent` 的团队派生按 not_owner 拒绝（leader 校验先于成员名查重）。
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    let definition = agent_definition(&harness, &teams);

    let output = definition
        .execute(execution(json!({
            "description": "explore",
            "prompt": "explore the repository",
            "team_name": TEAM,
            "member_name": "explorer"
        })))
        .await
        .expect("a refused spawn is a body result");
    let ToolBodyOutput::Denied { code, .. } = output else {
        panic!("a team that does not exist cannot accept a member");
    };
    assert_eq!(
        code.as_deref(),
        Some("team_not_found"),
        "the archive is read before the leader check"
    );
    assert!(!teams.paths().team_dir(TEAM).exists());
}

#[tokio::test]
async fn a_team_name_that_escapes_the_root_is_denied_before_touching_the_disk() {
    // 团队名会拼进团队目录、档案路径与邮箱目录，而路径层在发布构建里不拒绝 `..`：两个接收团队名
    // 的工具必须在**任何磁盘动作之前**拒绝，否则一次投递就能在根目录之外写出分片。
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    let [_create, delete, send] = team_definitions(&teams, &harness);

    let output = delete
        .execute(named_execution(
            "TeamDelete",
            json!({ "team_name": "../escape" }),
        ))
        .await
        .expect("a refused delete is a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("a team name outside the root is denied");
    };
    assert_eq!(code.as_deref(), Some("internal"));
    assert_eq!(reason, "the coordination layer failed");

    let output = send
        .execute(named_execution(
            "SendMessage",
            json!({ "team_name": "..", "recipient": "explorer", "message": "hello" }),
        ))
        .await
        .expect("a refused message is a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("a team name that is a parent segment is denied");
    };
    assert_eq!(code.as_deref(), Some("internal"));
    assert_eq!(reason, "the coordination layer failed");

    // 两次调用都停在磁盘之前：团队根目录没有被建出来，也就没有任何分片；同时根目录的**上一级**
    // 也不得出现 `../escape` 或 `..` 落点（只看根目录会漏掉"写到根之外"的回归）。
    assert!(
        !teams.paths().root().exists(),
        "an invalid team name never creates the team root"
    );
    let outside_escape = teams
        .paths()
        .root()
        .parent()
        .map(|parent| parent.join("escape"));
    assert!(
        outside_escape.as_ref().is_none_or(|path| !path.exists()),
        "an escaping team name never writes outside the team root"
    );
    let outside_mailbox = teams.paths().root().join("..").join("explorer");
    assert!(
        !outside_mailbox.exists(),
        "a parent-segment team name never creates a mailbox outside the team root"
    );
}

#[tokio::test]
async fn the_send_message_tool_passes_the_caller_to_the_port() {
    let harness = Harness::new();
    let teams = CoordinatorHarness::new();
    // 团队属于另一个会话：当前工具调用方既不是它的 leader，也不属于这支团队。
    teams
        .seed_team(TEAM, support::coordinator::OTHER_SESSION)
        .await;
    teams
        .create_member_in(
            TEAM,
            support::coordinator::OTHER_SESSION,
            "other-agent",
            "explorer",
            "work",
        )
        .await
        .expect("a member of the other team");
    let [_create, _delete, send] = team_definitions(&teams, &harness);

    let output = send
        .execute(named_execution(
            "SendMessage",
            json!({ "team_name": TEAM, "recipient": "explorer", "message": "injected" }),
        ))
        .await
        .expect("a refused message is a body result");
    let ToolBodyOutput::Denied { reason, code } = output else {
        panic!("a stranger may not message another team");
    };
    assert_eq!(code.as_deref(), Some("internal"));
    assert_eq!(reason, "the coordination layer failed");
    assert!(
        !teams.paths().shard_path(TEAM, "explorer", "user").exists(),
        "a refused delivery writes nothing"
    );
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
    let teams = CoordinatorHarness::new();
    let plan = finished_subagent(&dispatch).await;
    let session = SessionId::from(plan.agent_id.as_str());
    let [_create, _delete, send] = team_definitions(&teams, &dispatch);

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
    let teams = CoordinatorHarness::new();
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
    let [_create, _delete, send] = team_definitions(&teams, &dispatch);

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
    let teams = CoordinatorHarness::new();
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
    let [_create, _delete, send] = team_definitions(&teams, &dispatch);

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
    let teams = CoordinatorHarness::new();
    let [_create, _delete, send] = team_definitions(&teams, &dispatch);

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
    assert_eq!(reason, "the subagent was not found");
}

#[tokio::test]
async fn a_sender_without_a_team_name_is_a_caller_error() {
    let dispatch = Harness::new();
    let teams = CoordinatorHarness::new();
    let [_create, _delete, send] = team_definitions(&teams, &dispatch);

    let error = send
        .execute(named_execution(
            "SendMessage",
            json!({ "recipient": "reviewer", "message": "hello", "sender": "lead" }),
        ))
        .await
        .expect_err("sender has no meaning on the subagent path");
    assert!(
        matches!(error, ToolRuntimeError::InvalidInput { .. }),
        "a caller error is not a denial: {error:?}"
    );
}
