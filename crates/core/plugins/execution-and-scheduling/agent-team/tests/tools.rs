//! 工具定义与执行体：`TeamCreate`、`TeamDelete`、`Teammate` 与 `TeamMessage` 的 schema、注册名、
//! 成功载荷与拒绝文案。
//!
//! 用例把工具装到真实的协调器上（`CoordinatorHarness::team_port`），只把上游服务换成
//! `tests/support` 里的内存替身；断言落在“工具返回了什么载荷”与“替身记录了什么调用”上，
//! 不依赖实现内部结构。
//!
//! 拆分备注（2026-12-16）：原合并工具的子代理用例（`Agent` 派发、`SendMessage` 的子代理路径）
//! 随 `subagent` 插件迁移；`Teammate` 继承原 `Agent` 团队分支的入参与载荷，`TeamMessage`
//! 继承原 `SendMessage` 的团队路径。团队特性关闭时四个工具**不注册**——「关闭即拒绝」的
//! 旧行为不存在了，装配级行为由 `tests/plugin.rs` 的开关用例钉住。
//!
//! 调用上下文按真实形状构造：调用方标识由 `ToolAuthority` 铸造，请求里的会话必须与调用方一致，
//! 因此工具拿到的身份与 `CoordinatorHarness` 的 leader 指向同一个父会话与父代理。

mod support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_team_contracts::team::{MemberStatus, PathCapability};
use core_contracts::{AgentId, CallContext, RequestId, SessionId, SubjectId, ToolCallId, TraceId};
use serde_json::{Value, json};
use support::coordinator::{CoordinatorHarness, TEAM};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolBodyOutput, ToolCall, ToolCallContext, ToolDefinition,
    ToolEffect, ToolExecution, ToolExecutionFeedback, ToolExecutionMode, ToolInfo, ToolName,
    ToolPreparedData, ToolRegistrationOwner, ToolRuntimeError, ToolSchema, ToolSourceId,
};

use codeagent_plugin_agent_team::tools::{team_message_tool, team_tools, teammate_tool};

/// 构造一次已准备的调用：调用方身份由真实授权域铸造，会话与团队用的 leader 会话一致。
fn named_execution(name: &str, arguments: Value) -> ToolExecution {
    let authority = ToolAuthority::new();
    let trusted = authority
        .caller(
            AgentId::from("lead"),
            SessionId::from(support::coordinator::LEADER_SESSION),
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
    request.session_id = Some(SessionId::from(support::coordinator::LEADER_SESSION));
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

/// 构造一次已准备的 `Teammate` 调用。
fn teammate_execution(arguments: Value) -> ToolExecution {
    named_execution("Teammate", arguments)
}

/// 装四个团队工具：同一个协调器端口服务四个定义。
fn team_definitions(teams: &CoordinatorHarness) -> [ToolDefinition; 4] {
    let port = teams.team_port();
    [
        team_tools::create_definition(Arc::clone(&port)).expect("a valid create definition"),
        team_tools::delete_definition(Arc::clone(&port)).expect("a valid delete definition"),
        teammate_tool::teammate_definition(Arc::clone(&port)).expect("a valid teammate definition"),
        team_message_tool::team_message_definition(port).expect("a valid team message definition"),
    ]
}

/// 装一次 `Teammate` 工具：端口来自协调器装配。
fn teammate_definition(teams: &CoordinatorHarness) -> ToolDefinition {
    teammate_tool::teammate_definition(teams.team_port()).expect("a valid tool definition")
}

#[tokio::test]
async fn the_teammate_tool_creates_a_member() {
    let teams = CoordinatorHarness::new();
    teams.create_team(TEAM, None).await.expect("a team");
    // 挂住在途轮次：成员派生返回的是受理，成员停在 Running。
    teams.runtime.hold_waits();
    let definition = teammate_definition(&teams);

    let output = definition
        .execute(teammate_execution(json!({
            "team_name": TEAM,
            "member_name": "explorer",
            "prompt": "explore the repository"
        })))
        .await
        .expect("the member spawn is a body result");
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

    // 成员真的在册，身份与载荷一致。
    let member = teams.member("explorer").await;
    assert_eq!(member.status, MemberStatus::Running);
    assert_eq!(
        value["member_agent_id"].as_str(),
        Some(member.member_agent_id.as_str())
    );
}

#[tokio::test]
async fn a_teammate_request_missing_a_field_is_an_input_error_before_any_member_is_created() {
    let teams = CoordinatorHarness::new();
    teams.create_team(TEAM, None).await.expect("a team");
    let definition = teammate_definition(&teams);

    // 拆分（2026-12-16）：三个字段都必填——缺任何一个都是入参错误（schema 校验期拒绝），
    // 不再是「团队分支内的结构化拒绝」。
    for arguments in [
        json!({ "member_name": "explorer", "prompt": "explore the repository" }),
        json!({ "team_name": TEAM, "prompt": "explore the repository" }),
        json!({ "team_name": TEAM, "member_name": "explorer" }),
    ] {
        let error = definition
            .execute(teammate_execution(arguments))
            .await
            .expect_err("an incomplete teammate request is an input error");
        assert!(
            matches!(error, ToolRuntimeError::InvalidInput { .. }),
            "{error:?}"
        );
    }

    assert!(
        teams.manifest(TEAM).await.members.is_empty(),
        "no member is created for an incomplete request"
    );
}

#[test]
fn every_team_tool_has_a_strict_schema() {
    let teams = CoordinatorHarness::new();
    for definition in team_definitions(&teams) {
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

    let [create, delete, teammate, message] = team_definitions(&teams);
    assert_eq!(create.name.as_str(), "TeamCreate");
    assert_eq!(delete.name.as_str(), "TeamDelete");
    assert_eq!(teammate.name.as_str(), "Teammate");
    assert_eq!(message.name.as_str(), "TeamMessage");
    assert_eq!(create.input_schema["required"], json!(["name"]));
    assert_eq!(delete.input_schema["required"], json!(["team_name"]));
    assert_eq!(
        teammate.input_schema["required"],
        json!(["team_name", "member_name", "prompt"])
    );
    assert_eq!(
        message.input_schema["required"],
        json!(["team_name", "recipient", "message"])
    );
    // 成员运行模式是可选入参：四个取值都要出现在 schema 里，模型才知道能请求分屏。
    assert_eq!(
        create.input_schema["properties"]["teammate_mode"]["enum"],
        json!(["auto", "in-process", "tmux", "iterm2"])
    );
    // 建队要写"一个会话至多一支团队"这条唯一性不变量：两个并行调用会同时读到"没有团队"。
    assert_eq!(
        create.execution_mode(&json!({ "name": TEAM })),
        ToolExecutionMode::Exclusive,
        "creating a team must not run in parallel with another create"
    );
    // 投递的 `seq` 是"分片已有最大序号 + 1"：两个并发投递会拿到同一个序号，因此必须独占执行。
    assert_eq!(
        message.execution_mode(&json!({
            "team_name": TEAM,
            "recipient": "explorer",
            "message": "hello"
        })),
        ToolExecutionMode::Exclusive,
        "the mailbox sequence needs a single writer"
    );
    // 成员派生与解散没有共享写者：并行执行。
    assert_eq!(
        teammate.execution_mode(&json!({
            "team_name": TEAM,
            "member_name": "explorer",
            "prompt": "explore the repository"
        })),
        ToolExecutionMode::Parallel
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

#[test]
fn allowed_paths_accept_strings_and_capability_objects() {
    let input = team_tools::parse_create(&json!({
        "name": TEAM,
        "allowed_paths": [
            "/work/docs",
            {"path": "/work/src", "capabilities": ["edit"]}
        ]
    }))
    .expect("both allowed-path shapes are accepted");

    assert_eq!(input.allowed_paths.len(), 2);
    assert_eq!(
        input.allowed_paths[0].capabilities,
        vec![
            PathCapability::Read,
            PathCapability::Edit,
            PathCapability::Write
        ]
    );
    assert_eq!(
        input.allowed_paths[1].capabilities,
        vec![PathCapability::Edit]
    );
}

#[tokio::test]
async fn creating_a_team_with_an_explicit_split_mode_is_rejected() {
    let teams = CoordinatorHarness::new();
    let [create, _delete, _teammate, _message] = team_definitions(&teams);

    // 成员宿主未接通：建队时就给出可操作拒绝，不能先写一份 `tmux` 档案。
    let output = create
        .execute(named_execution(
            "TeamCreate",
            json!({ "name": TEAM, "teammate_mode": "tmux" }),
        ))
        .await
        .expect("a denied tool call still returns a body result");
    let ToolBodyOutput::Denied {
        code: Some(code), ..
    } = output
    else {
        panic!("a split-pane team is denied: {output:?}");
    };
    assert_eq!(code, "unsupported_runtime");
    assert!(
        !teams.paths().manifest_path(TEAM).exists(),
        "the refused team must not leave an archive behind"
    );
}

#[tokio::test]
async fn the_team_create_tool_writes_a_team_and_denies_a_second_one() {
    let teams = CoordinatorHarness::new();
    let [create, _delete, _teammate, _message] = team_definitions(&teams);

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
    let teams = CoordinatorHarness::new();
    teams.create_team(TEAM, None).await.expect("a team");
    let [_create, delete, _teammate, _message] = team_definitions(&teams);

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
async fn the_team_message_tool_delivers_to_a_roster_member_and_denies_an_unknown_one() {
    let teams = CoordinatorHarness::new();
    teams.create_team(TEAM, None).await.expect("a team");
    teams.runtime.hold_waits();
    teams
        .create_member("explorer", "explore the repository")
        .await
        .expect("a member");
    let [_create, _delete, _teammate, message] = team_definitions(&teams);

    let output = message
        .execute(named_execution(
            "TeamMessage",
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
    let output = message
        .execute(named_execution(
            "TeamMessage",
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
async fn a_teammate_request_on_a_team_that_does_not_exist_is_denied_with_the_team_code() {
    // 会话没有团队时，成员派生按 team_not_found 拒绝（档案读取先于 leader 校验）。
    let teams = CoordinatorHarness::new();
    let definition = teammate_definition(&teams);

    let output = definition
        .execute(teammate_execution(json!({
            "team_name": TEAM,
            "member_name": "explorer",
            "prompt": "explore the repository"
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
    let teams = CoordinatorHarness::new();
    let [_create, delete, _teammate, message] = team_definitions(&teams);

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

    let output = message
        .execute(named_execution(
            "TeamMessage",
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
async fn the_team_message_tool_passes_the_caller_to_the_port() {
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
    let [_create, _delete, _teammate, message] = team_definitions(&teams);

    let output = message
        .execute(named_execution(
            "TeamMessage",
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
