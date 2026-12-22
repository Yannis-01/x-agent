//! 团队协调器的契约级行为：建队与命名、派生成员与颜色轮转、解散等待、列表计数、模式批量切换、
//! 消息投递、身份解析与恢复、存活巡检、孤儿回收，以及"协议消息不压住之后的空闲汇报"这条唤醒规则。
//!
//! 用例把协调器装到真实的临时目录上（档案 / 邮箱 / 指针都是真的），只把运行时、会话、任务运行时
//! 与静态段求值换成 `tests/support` 里的替身；断言落在"磁盘上的档案与分片"、"返回的错误变体"与
//! "替身记录了什么调用"上，不依赖实现内部结构。

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentStatus, VisibilityStatus,
};
use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{
    AgentTeam, AllowedPath, CompletionStatus, CreateTeamRequest, Identity, IdleReason,
    MemberModeChange, MemberModel, MemberStatus, PathCapability, RuntimeLocation,
    SetMemberModesRequest, StructuredMessage, TeamBackend, TeamRole,
};
use codeagent_plugin_agent_team::team::MemberLifecycle;
use context_management_contracts::context::PermissionMode;
use core_contracts::{AgentId, SessionId};
use fs_contracts::FsErrorCode;
use permission_contracts::{
    AddPermissionRuleReceipt, AddPermissionRuleRequest, BoxFuture as PermissionBoxFuture,
    DeletePermissionRuleRequest, EditPermissionRules, ListPermissionRulesQuery, PermissionError,
    PermissionFuture, PermissionRuleItem, QuerySessionPermissionMode, RuleBehavior,
    SessionModeQueryError, SessionModeSwitch, SessionModeSwitchError, SwitchSessionPermissionMode,
};
use subagent_contracts::CallerContext;
use subagent_contracts::ports::TaskId;
use support::coordinator::{CoordinatorHarness, LEADER_AGENT, LEADER_SESSION, OTHER_SESSION, TEAM};
use support::fake_services::FAKE_TASK_ID;
use support::member::{MEMBER, MemberHarness};

/// 第一个成员的识别色：色板按派生顺序轮转。
const FIRST_COLOR: &str = "#ef4444";
/// 第二个成员的识别色。
const SECOND_COLOR: &str = "#f97316";

/// 记录团队写入了哪些会话规则。
struct RecordingRules {
    /// 已写入的新增请求，按调用顺序保存。
    rules: Arc<Mutex<Vec<AddPermissionRuleRequest>>>,
}

impl EditPermissionRules for RecordingRules {
    fn add_permission_rule(
        &self,
        request: AddPermissionRuleRequest,
    ) -> PermissionFuture<'_, AddPermissionRuleReceipt> {
        let rule = PermissionRuleItem {
            source: "session".to_owned(),
            rule_behavior: RuleBehavior::Allow,
            rule_value: request.rule_value.clone(),
            raw_rule_string: request.rule_value.raw_rule(),
            editable: true,
        };
        self.rules.lock().unwrap().push(request);
        Box::pin(async move {
            Ok(AddPermissionRuleReceipt {
                success: true,
                rule,
            })
        })
    }

    fn delete_permission_rule(
        &self,
        _request: DeletePermissionRuleRequest,
    ) -> PermissionFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }

    fn list_permission_rules(
        &self,
        _query: ListPermissionRulesQuery,
    ) -> PermissionFuture<'_, Vec<PermissionRuleItem>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// 拒绝所有会话规则写入的替身。
struct RejectingRules;

impl EditPermissionRules for RejectingRules {
    fn add_permission_rule(
        &self,
        _request: AddPermissionRuleRequest,
    ) -> PermissionFuture<'_, AddPermissionRuleReceipt> {
        Box::pin(async { Err(PermissionError::InvalidRequest("rejected".to_owned())) })
    }

    fn delete_permission_rule(
        &self,
        _request: DeletePermissionRuleRequest,
    ) -> PermissionFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }

    fn list_permission_rules(
        &self,
        _query: ListPermissionRulesQuery,
    ) -> PermissionFuture<'_, Vec<PermissionRuleItem>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// 记录计划模式查询，返回脚本化的当前模式。
struct RecordingModeQuery {
    /// 被查询的会话，按调用顺序。
    queries: Arc<Mutex<Vec<String>>>,
    /// 查询结果。
    mode: String,
}

impl QuerySessionPermissionMode for RecordingModeQuery {
    fn get_session_permission_mode<'a>(
        &'a self,
        session_id: String,
    ) -> PermissionBoxFuture<'a, Result<String, SessionModeQueryError>> {
        self.queries.lock().unwrap().push(session_id);
        let mode = self.mode.clone();
        Box::pin(async move { Ok(mode) })
    }
}

/// 记录计划模式切换。
struct RecordingModeSwitch {
    /// 被切换的会话与目标模式，按调用顺序。
    switches: Arc<Mutex<Vec<(String, String)>>>,
}

impl SwitchSessionPermissionMode for RecordingModeSwitch {
    fn switch_session_permission_mode<'a>(
        &'a self,
        switch: SessionModeSwitch,
    ) -> PermissionBoxFuture<'a, Result<String, SessionModeSwitchError>> {
        self.switches
            .lock()
            .unwrap()
            .push((switch.session, switch.mode.clone()));
        Box::pin(async move { Ok(switch.mode) })
    }
}

/// 一条绝对目录在规则里的模式。
fn glob(path: &std::path::Path) -> String {
    format!("{}/**", path.to_string_lossy().replace('\\', "/"))
}

#[tokio::test]
async fn creating_a_team_writes_an_archive_and_refuses_a_second_team() {
    let harness = CoordinatorHarness::new();
    let session = SessionId::from(LEADER_SESSION);
    // 静态段求值的替身按 leader 会话说"这支团队的名册"，协调器刷新缓存时应当把它收下。
    harness.context.script(&session, TEAM);

    let info = harness
        .create_team(TEAM, Some("a parallel refactor team"))
        .await
        .expect("the first team of the session is accepted");

    assert_eq!(info.name, TEAM);
    assert_eq!(
        info.revision, 0,
        "the first write keeps the requested revision"
    );
    assert_eq!(info.member_count, 0);
    assert_eq!(info.leader_session_id, session);
    assert_eq!(info.leader_agent_id.as_str(), "lead");
    assert_eq!(
        info.description.as_deref(),
        Some("a parallel refactor team")
    );

    // 档案真的在磁盘上：版本、归属与空名册都按契约写。
    let manifest = harness.manifest(TEAM).await;
    assert_eq!(manifest.revision, 0);
    assert_eq!(manifest.leader_session, Some(session.clone()));
    assert_eq!(
        manifest.teammate_backend,
        TeamBackend::InProcess,
        "the hostless auto mode snapshots in-process"
    );
    assert_eq!(manifest.teammate_default_model, None);
    assert!(manifest.members.is_empty());
    assert!(
        harness.paths().manifest_path(TEAM).exists(),
        "the manifest is written under the team directory"
    );
    assert_eq!(
        harness
            .coordinator()
            .context_cache()
            .get(&session)
            .map(|attachment| attachment.team_name),
        Some(TEAM.to_owned()),
        "creating a team refreshes the static-section cache"
    );

    // 一个会话至多一支团队：第二次建队报既有团队名，而不是覆盖。
    let error = harness
        .create_team("another-team", None)
        .await
        .expect_err("a session may lead at most one team");
    assert!(
        matches!(error, AgentTeamError::TeamExists { ref team_name } if team_name == TEAM),
        "the existing team is named in the error: {error:?}"
    );
}

/// 强制计划的成员：会话模式先记 `plan`，请求的模式存放在 `pre_plan_mode`，批准后才有机会切回。
#[tokio::test]
async fn a_force_plan_member_snapshots_the_requested_mode_as_pre_plan_mode() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");

    let mut request = harness.member_request("planner", "draft a plan first");
    request.force_plan = true;
    request.permission_mode = Some("acceptEdits".to_owned());
    harness
        .bound()
        .create_member(request)
        .await
        .expect("a force-plan member is spawned");

    let member = harness.member("planner").await;
    assert!(member.force_plan);
    assert_eq!(member.permission_mode.as_deref(), Some("plan"));
    assert_eq!(member.pre_plan_mode.as_deref(), Some("acceptEdits"));
}

/// 强制计划先以请求模式建会话，再查询并切到 plan，使权限插件保存进入前的模式。
#[tokio::test]
async fn a_force_plan_member_enters_plan_through_the_permission_services() {
    let harness = CoordinatorHarness::new();
    let queries = Arc::new(Mutex::new(Vec::new()));
    let switches = Arc::new(Mutex::new(Vec::new()));
    harness.set_permission_modes(
        Arc::new(RecordingModeQuery {
            queries: Arc::clone(&queries),
            mode: "acceptEdits".to_owned(),
        }),
        Arc::new(RecordingModeSwitch {
            switches: Arc::clone(&switches),
        }),
    );
    harness.create_team(TEAM, None).await.expect("a team");

    let mut request = harness.member_request("planner", "draft a plan first");
    request.force_plan = true;
    request.permission_mode = Some("acceptEdits".to_owned());
    harness
        .bound()
        .create_member(request)
        .await
        .expect("a force-plan member is spawned");

    assert_eq!(
        harness.session.created_sessions()[0].permission_mode,
        Some(PermissionMode::AcceptEdits),
        "the session starts in the pre-plan mode"
    );
    assert_eq!(
        *queries.lock().unwrap(),
        vec![
            harness
                .member("planner")
                .await
                .member_agent_id
                .as_str()
                .to_owned()
        ]
    );
    assert_eq!(
        *switches.lock().unwrap(),
        vec![(
            harness
                .member("planner")
                .await
                .member_agent_id
                .as_str()
                .to_owned(),
            "plan".to_owned()
        )]
    );
}

/// 不强制计划的成员不占 `pre_plan_mode`，请求的模式直接生效。
#[tokio::test]
async fn a_member_without_force_plan_keeps_the_requested_mode() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");

    let mut request = harness.member_request("explorer", "map the crate");
    request.permission_mode = Some("acceptEdits".to_owned());
    harness
        .bound()
        .create_member(request)
        .await
        .expect("a member is spawned");

    let member = harness.member("explorer").await;
    assert!(!member.force_plan);
    assert_eq!(member.permission_mode.as_deref(), Some("acceptEdits"));
    assert_eq!(member.pre_plan_mode, None);
}

/// 建队时保存允许路径，派生成员时按能力写成该成员会话的 allow 规则。
#[tokio::test]
async fn allowed_paths_are_applied_as_member_session_rules() {
    let written = Arc::new(Mutex::new(Vec::new()));
    let harness = CoordinatorHarness::with_session_rules(Arc::new(RecordingRules {
        rules: Arc::clone(&written),
    }));
    harness.session.script_cwd(std::env::temp_dir());
    let docs = std::env::temp_dir().join("team-allowed-docs");
    let src = std::env::temp_dir().join("team-allowed-src");
    let mut request = harness.request(TEAM, None);
    request.allowed_paths = vec![
        AllowedPath {
            path: docs.to_string_lossy().into_owned(),
            capabilities: vec![PathCapability::Read],
            added_by: "client".to_owned(),
            added_at: None,
        },
        AllowedPath {
            path: src.to_string_lossy().into_owned(),
            capabilities: vec![PathCapability::Edit],
            added_by: "client".to_owned(),
            added_at: None,
        },
    ];
    harness
        .bound()
        .create_team(request)
        .await
        .expect("a team with allowed paths");

    let manifest = harness.manifest(TEAM).await;
    assert_eq!(manifest.allowed_paths.len(), 2);
    assert_eq!(manifest.allowed_paths[0].added_by, "lead");
    assert!(manifest.allowed_paths[0].added_at.is_some());

    harness
        .create_member("explorer", "map the allowed paths")
        .await
        .expect("a member is spawned");
    let member = harness.member("explorer").await;
    let rules = written.lock().unwrap();
    assert_eq!(rules.len(), 3, "Read + Edit + Write");
    assert!(
        rules
            .iter()
            .all(|rule| rule.session_id.as_deref() == Some(member.member_agent_id.as_str()))
    );
    let pairs: Vec<(&str, &str)> = rules
        .iter()
        .filter_map(|rule| {
            Some((
                rule.rule_value.tool_name.as_str(),
                rule.rule_value.rule_content.as_deref()?,
            ))
        })
        .collect();
    let docs_rule = glob(&docs);
    let src_rule = glob(&src);
    assert!(pairs.contains(&("Read", docs_rule.as_str())));
    assert!(pairs.contains(&("Edit", src_rule.as_str())));
    assert!(pairs.contains(&("Write", src_rule.as_str())));
}

/// 单条规则写入失败只记 WARN，成员照常派生。
#[tokio::test]
async fn a_failed_allowed_path_rule_does_not_block_member_creation() {
    let harness = CoordinatorHarness::with_session_rules(Arc::new(RejectingRules));
    harness.session.script_cwd(std::env::temp_dir());
    let mut request = harness.request(TEAM, None);
    request.allowed_paths = vec![AllowedPath {
        path: std::env::temp_dir()
            .join("team-rejected-docs")
            .to_string_lossy()
            .into_owned(),
        capabilities: vec![PathCapability::Read],
        added_by: "client".to_owned(),
        added_at: None,
    }];
    harness
        .bound()
        .create_team(request)
        .await
        .expect("a team with allowed paths");

    harness
        .create_member("explorer", "map the crate anyway")
        .await
        .expect("a refused rule does not block the member");
    assert_eq!(harness.member("explorer").await.name, "explorer");
}

/// 进度超过阶段阈值 + 缓冲后，存活巡检终止该成员并移出名册。
#[tokio::test]
async fn a_member_without_progress_is_terminated_by_the_liveness_sweep() {
    let harness = CoordinatorHarness::new();
    harness.runtime.script_agent_status(AgentStatus::Running);
    harness.create_team(TEAM, None).await.expect("a team");
    harness
        .create_member("explorer", "map the crate")
        .await
        .expect("a member is spawned");

    let member = harness.member("explorer").await;
    let session = SessionId::from(member.member_agent_id.as_str());
    harness
        .coordinator()
        .progress()
        .backdate(&session, Duration::from_secs(400));
    harness
        .coordinator()
        .reap_stale_members_as()
        .await
        .expect("the liveness sweep succeeds");

    assert!(
        harness.member_opt("explorer").await.is_none(),
        "the stale member is removed from the roster"
    );
}

/// 派生模型优先级：调用参数覆盖团队快照，两者都没有时为 `None`。
#[tokio::test]
async fn an_explicit_member_model_overrides_the_team_snapshot() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");

    let mut manifest = harness.manifest(TEAM).await;
    manifest.teammate_default_model = Some(MemberModel::Inherit);
    harness
        .archive()
        .save(manifest, 0)
        .await
        .expect("the team snapshot is updated");

    harness
        .create_member("from-snapshot", "use the team default")
        .await
        .expect("a member is spawned");
    let snapshot_member = harness.member("from-snapshot").await;
    assert_eq!(snapshot_member.model, Some(MemberModel::Inherit));

    let explicit = MemberModel::Specific {
        provider: "openai".to_owned(),
        model: "gpt-5".to_owned(),
        reasoning_effort: Some("high".to_owned()),
    };
    let mut request = harness.member_request("explicit", "use the request model");
    request.model = Some(explicit.clone());
    harness
        .bound()
        .create_member(request)
        .await
        .expect("a member is spawned");
    assert_eq!(harness.member("explicit").await.model, Some(explicit));
}

#[tokio::test]
async fn a_team_name_that_is_already_on_disk_gets_a_suffix() {
    let harness = CoordinatorHarness::new();
    // 另一支会话先占住这个名字：名字冲突不是错误，实现生成唯一名。
    harness.seed_team(TEAM, OTHER_SESSION).await;

    let info = harness
        .create_team(TEAM, None)
        .await
        .expect("a name clash is renamed instead of failing");

    assert_eq!(info.name, format!("{TEAM}-2"));
    assert!(harness.paths().manifest_path(&info.name).exists());
    assert_eq!(
        harness.manifest(&info.name).await.leader_session,
        Some(SessionId::from(LEADER_SESSION)),
        "the renamed team still belongs to the creating session"
    );
}

#[tokio::test]
async fn a_team_name_that_is_not_one_path_segment_is_refused() {
    let harness = CoordinatorHarness::new();

    let error = harness
        .create_team("refactor/../../escape", None)
        .await
        .expect_err("a name outside the teams root is refused");
    assert!(
        matches!(error, AgentTeamError::Internal { ref detail } if detail == "invalid team name"),
        "the fixed sentence names the invalid field: {error:?}"
    );
    assert!(
        !harness.paths().manifest_path("refactor").exists(),
        "a refused name writes nothing"
    );
}

#[tokio::test]
async fn an_explicit_split_mode_is_refused_before_the_team_is_written() {
    let harness = CoordinatorHarness::new();
    // 建队时请求 tmux 分屏；这一版没有成员宿主，建队必须给出可操作的拒绝，不能先写一份
    // `tmux` 档案、等到派生成员时才失败。
    let error = harness
        .bound()
        .create_team(CreateTeamRequest {
            teammate_mode: Some(RuntimeLocation::Tmux),
            ..harness.request(TEAM, None)
        })
        .await
        .expect_err("a split-pane backend cannot be hosted in this build");

    match &error {
        AgentTeamError::UnsupportedRuntime { location, hint } => {
            assert_eq!(location, "tmux");
            assert!(
                hint.as_deref()
                    .is_some_and(|hint| hint.contains("in-process")),
                "{hint:?}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(
        !harness.paths().manifest_path(TEAM).exists(),
        "the refused team must not leave an archive behind"
    );
}

#[tokio::test]
async fn creating_a_member_writes_a_running_row_and_starts_one_round() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    // 挂住在途轮次：派生返回的是"受理"，轮次仍在后台推进。
    harness.runtime.hold_waits();

    let explorer = harness
        .create_member("explorer", "explore the repository")
        .await
        .expect("the leader may spawn a member");
    assert_eq!(explorer.name, "explorer");
    assert_eq!(explorer.color.as_deref(), Some(FIRST_COLOR));
    assert_eq!(
        explorer.task_id,
        Some(TaskId::new(FAKE_TASK_ID)),
        "the member's first round is registered as a task"
    );

    let member = harness.member("explorer").await;
    assert_eq!(member.status, MemberStatus::Running);
    assert_eq!(
        member.member_agent_id.as_str(),
        explorer.member_agent_id.as_str()
    );
    assert_eq!(member.color.as_deref(), Some(FIRST_COLOR));
    assert_eq!(
        harness.rounds("explorer").await,
        1,
        "spawning starts exactly one background round"
    );
    assert_eq!(
        harness.session.created_sessions().len(),
        1,
        "one member session is created"
    );
    assert_eq!(
        harness.session.created_sessions()[0].agent.as_deref(),
        Some("teammate")
    );

    // 颜色按派生顺序轮转：第二个成员取下一个色。
    let reviewer = harness
        .create_member("reviewer", "review the change")
        .await
        .expect("the leader may spawn a second member");
    assert_eq!(reviewer.color.as_deref(), Some(SECOND_COLOR));

    // 重名失败：团队内成员名唯一，且不静默改名。
    let error = harness
        .create_member("explorer", "again")
        .await
        .expect_err("a duplicate member name is refused");
    assert!(
        matches!(error, AgentTeamError::MemberExists { ref member_name } if member_name == "explorer"),
        "{error:?}"
    );
    assert_eq!(
        harness.manifest(TEAM).await.members.len(),
        2,
        "the refused spawn leaves the roster untouched"
    );
}

#[tokio::test]
async fn a_failed_spawn_removes_the_roster_row() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    // 建会话撞上 AlreadyExists：成员行先写进名册，spawn 失败后必须被撤掉。
    harness.session.script_already_exists();

    let error = harness
        .create_member("explorer", "explore the repository")
        .await
        .expect_err("the member session cannot be created");
    assert_eq!(
        error.code(),
        "runtime",
        "the session failure is mapped: {error:?}"
    );
    assert!(
        harness.member_opt("explorer").await.is_none(),
        "a member that never started is not left on the roster"
    );
    assert_eq!(harness.manifest(TEAM).await.members.len(), 0);
    assert_eq!(harness.rounds("explorer").await, 0);
}

#[tokio::test(start_paused = true)]
async fn disbanding_waits_for_active_members_then_deletes_the_directory() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    // 建队之后协调器就登记了 leader 的冻结选项：成员轮次结算会走到唤醒判定，先脚本化 leader
    // 的对外状态（真宿主里这一步由运行时回答）。
    harness.script_leader_status(VisibilityStatus::Idle);
    harness.runtime.hold_waits();
    harness
        .create_member("explorer", "explore the repository")
        .await
        .expect("a member");

    // 活跃成员挡住解散：等待 10s 之后如实列出未收场的成员，目录保持原样。
    let error = harness
        .disband(TEAM)
        .await
        .expect_err("an active member blocks disbanding");
    assert!(
        matches!(
            error,
            AgentTeamError::MembersStillActive {
                ref team_name,
                ref active_members,
            } if team_name == TEAM && active_members == &vec!["explorer".to_owned()]
        ),
        "the refusal names the member that is still active: {error:?}"
    );
    assert!(
        harness.paths().team_dir(TEAM).exists(),
        "a refused disband deletes nothing"
    );

    // 成员收场之后解散成功：整目录（档案与邮箱）一起消失。
    harness.runtime.release_waits();
    harness.wait_rounds("explorer", 0).await;
    harness.wait_status("explorer", MemberStatus::Idle).await;

    harness
        .disband(TEAM)
        .await
        .expect("a settled team disbands");
    assert!(
        !harness.paths().team_dir(TEAM).exists(),
        "the directory is gone"
    );
    assert_eq!(
        harness
            .archive()
            .load(TEAM)
            .await
            .expect_err("no archive")
            .code(),
        "team_not_found"
    );
    assert!(
        harness
            .coordinator()
            .context_cache()
            .get(&SessionId::from(LEADER_SESSION))
            .is_none(),
        "disbanding clears the static-section cache entry"
    );
}

#[tokio::test]
async fn disbanding_is_refused_for_a_session_that_does_not_lead_the_team() {
    let harness = CoordinatorHarness::new();
    harness.seed_team(TEAM, OTHER_SESSION).await;

    let error = harness
        .disband(TEAM)
        .await
        .expect_err("only the leader may disband the team");
    assert!(
        matches!(error, AgentTeamError::Internal { ref detail } if detail == "only the team leader may disband the team"),
        "{error:?}"
    );
    assert!(harness.paths().team_dir(TEAM).exists());
}

#[tokio::test]
async fn list_teams_counts_members_without_the_leader_and_tracks_running_and_idle() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness
        .create_member("explorer", "explore")
        .await
        .expect("a member");
    harness
        .create_member("reviewer", "review")
        .await
        .expect("a member");
    harness.wait_rounds("explorer", 0).await;
    harness.wait_rounds("reviewer", 0).await;
    harness.wait_status("explorer", MemberStatus::Idle).await;
    harness.wait_status("reviewer", MemberStatus::Idle).await;

    let summaries = harness.list_teams().await.expect("the team list");
    assert_eq!(summaries.len(), 1, "the session leads one team");
    assert_eq!(summaries[0].name, TEAM);
    assert_eq!(
        summaries[0].member_count, 2,
        "the leader is not on the roster"
    );
    assert_eq!(summaries[0].idle_count, 2);
    assert_eq!(summaries[0].running_count, 0);

    // 把其中一个成员摆回运行中：计数随档案走。
    harness
        .lifecycle()
        .mark_status(TEAM, "explorer", MemberStatus::Running)
        .await
        .expect("the roster status moves");
    let summaries = harness.list_teams().await.expect("the team list");
    assert_eq!(summaries[0].running_count, 1);
    assert_eq!(summaries[0].idle_count, 1);
    assert_eq!(summaries[0].member_count, 2);

    // 没有团队的会话得到空列表，不是错误。
    assert!(
        harness
            .bound()
            .list_teams(Some(&SessionId::from(OTHER_SESSION)))
            .await
            .expect("a session without a team lists nothing")
            .is_empty()
    );
}

#[tokio::test]
async fn set_member_modes_is_all_or_nothing_and_counts_real_changes() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness
        .create_member("explorer", "explore")
        .await
        .expect("a member");
    harness
        .create_member("reviewer", "review")
        .await
        .expect("a member");

    // 全有或全无：一个名字不在册，整批失败，另一个成员的模式不变。
    let error = harness
        .set_modes(&[("explorer", "plan"), ("ghost", "plan")])
        .await
        .expect_err("an unknown member fails the whole batch");
    assert!(
        matches!(error, AgentTeamError::MemberNotFound { ref member_name, .. } if member_name == "ghost"),
        "{error:?}"
    );
    assert_eq!(
        harness.member("explorer").await.permission_mode,
        None,
        "a failed batch changes no member"
    );

    // 只有真正变化的条目计入更新数。
    let result = harness
        .set_modes(&[("explorer", "plan"), ("reviewer", "plan")])
        .await
        .expect("both members move");
    assert_eq!(result.updated_count, 2);
    assert_eq!(result.changes.len(), 2);
    assert_eq!(
        harness.member("explorer").await.permission_mode.as_deref(),
        Some("plan")
    );

    let again = harness
        .set_modes(&[("explorer", "plan"), ("reviewer", "plan")])
        .await
        .expect("setting the same modes is a no-op success");
    assert_eq!(again.updated_count, 0);
    assert!(again.changes.is_empty());

    let partial = harness
        .set_modes(&[("explorer", "acceptEdits"), ("reviewer", "plan")])
        .await
        .expect("one real change");
    assert_eq!(partial.updated_count, 1);
    assert_eq!(partial.changes.len(), 1);
    assert_eq!(
        harness.member("explorer").await.permission_mode.as_deref(),
        Some("acceptEdits")
    );

    // 模式名不被接受：整批失败，不写任何成员。
    let error = harness
        .set_modes(&[("reviewer", "teleport")])
        .await
        .expect_err("an unknown mode is refused");
    assert!(
        matches!(error, AgentTeamError::InvalidMode { ref mode } if mode == "teleport"),
        "{error:?}"
    );
    assert_eq!(
        harness.member("reviewer").await.permission_mode.as_deref(),
        Some("plan")
    );
}

#[tokio::test]
async fn member_mutations_refuse_a_caller_outside_the_leader_session() {
    // 归属校验在端口里：关闭、终止与改档位都只接受本团队 leader 会话。判据是档案的
    // `leader_session`，与调用方自称的身份无关；失败用固定说明，不点名任何成员。
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness.runtime.hold_waits();
    harness
        .create_member("explorer", "explore")
        .await
        .expect("a member");
    let port = harness.team_port();
    let foreign = CallerContext {
        session_id: SessionId::from(OTHER_SESSION),
        agent_id: AgentId::from("intruder"),
        agent_type: None,
    };
    let changes = SetMemberModesRequest {
        team_name: TEAM.to_owned(),
        changes: vec![MemberModeChange {
            member_name: "explorer".to_owned(),
            mode: "bypassPermissions".to_owned(),
        }],
    };

    let refused = [
        port.shutdown_member(&foreign, TEAM, "explorer")
            .await
            .map(|_| ()),
        port.terminate_member(&foreign, TEAM, "explorer")
            .await
            .map(|_| ()),
        port.set_member_modes(&foreign, changes).await.map(|_| ()),
    ];
    for result in refused {
        assert!(
            matches!(
                result,
                Err(AgentTeamError::Internal { ref detail })
                    if detail == "only the team leader may perform this operation"
            ),
            "a foreign caller is refused with the fixed detail: {result:?}"
        );
    }

    // 名册没有被改动：成员还在，档位没变（终止没有发生，提权也没有发生）。
    let member = harness.member("explorer").await;
    assert_eq!(member.name, "explorer");
    assert_eq!(
        member.permission_mode, None,
        "a refused batch changes no member"
    );

    // 同一批操作换 leader 调用方就通过：校验的是身份，不是"禁止操作"。
    let leader = CallerContext {
        session_id: SessionId::from(LEADER_SESSION),
        agent_id: AgentId::from(LEADER_AGENT),
        agent_type: None,
    };
    let switched = port
        .set_member_modes(
            &leader,
            SetMemberModesRequest {
                team_name: TEAM.to_owned(),
                changes: vec![MemberModeChange {
                    member_name: "explorer".to_owned(),
                    mode: "plan".to_owned(),
                }],
            },
        )
        .await
        .expect("the leader may change modes");
    assert_eq!(switched.updated_count, 1);
}

#[tokio::test]
async fn a_message_to_an_unknown_recipient_is_refused_without_writing() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness.runtime.hold_waits();
    harness
        .create_member("explorer", "explore")
        .await
        .expect("a member");

    // 不在册的收件人（含人类用户）一律拒绝，且不写任何分片。
    for recipient in ["ghost", "user"] {
        let error = harness
            .send_message(recipient, "hello", None)
            .await
            .expect_err("an unknown recipient is refused");
        assert!(
            matches!(error, AgentTeamError::MemberNotFound { ref member_name, .. } if member_name == recipient),
            "{error:?}"
        );
        assert!(
            !harness.paths().shard_path(TEAM, recipient, "user").exists(),
            "a refused delivery writes nothing"
        );
    }

    // 在册收件人：写入一条纯文本记录，发送者缺省为人类用户。
    let result = harness
        .send_message("explorer", "please start with the parser", None)
        .await
        .expect("a teammate accepts a message");
    assert!(result.success);
    assert_eq!(result.recipient_name, "explorer");

    let shard = harness.paths().shard_path(TEAM, "explorer", "user");
    let text = std::fs::read_to_string(&shard).expect("the shard is on disk");
    assert_eq!(text.lines().count(), 1, "exactly one record is appended");
    assert!(
        text.contains("please start with the parser"),
        "the body is the message as given: {text}"
    );

    // 显式发送者原样落进分片路径。
    harness
        .send_message("explorer", "and a heads-up", Some("reviewer"))
        .await
        .expect("a member may send too");
    assert!(
        harness
            .paths()
            .shard_path(TEAM, "explorer", "reviewer")
            .exists(),
        "the sender is part of the shard path"
    );
}

#[tokio::test]
async fn restoring_the_team_context_and_resolving_identity_read_the_archive() {
    let harness = CoordinatorHarness::new();
    let session = SessionId::from(LEADER_SESSION);
    harness.create_team(TEAM, None).await.expect("a team");
    harness.runtime.hold_waits();
    let explorer = harness
        .create_member("explorer", "explore")
        .await
        .expect("a member");

    // 恢复：按 leader 会话找到团队；别的会话没有团队。
    let restored = harness
        .bound()
        .restore_team_context(&session)
        .await
        .expect("the archive is readable")
        .expect("the leader session has a team");
    assert_eq!(restored.name, TEAM);
    assert_eq!(restored.member_count, 1);
    assert!(
        harness
            .bound()
            .restore_team_context(&SessionId::from(OTHER_SESSION))
            .await
            .expect("the archive is readable")
            .is_none(),
        "a session without a team restores nothing"
    );

    // leader 不写归属指针（裁决 96）：身份由档案的 `leader_session` 反查，成员名取邮箱收件人
    // "leader"——成员汇报写进这个目录，邮箱 Mapper 因此能按同一个名字读到它们。
    let leader_identity = harness
        .bound()
        .resolve_identity(&session)
        .await
        .expect("the archive is readable")
        .expect("the leader session leads a team");
    assert_eq!(leader_identity.team_name, TEAM);
    assert_eq!(leader_identity.role, TeamRole::Leader);
    assert_eq!(leader_identity.member_name, "leader");
    assert_eq!(
        leader_identity.member_agent_id.as_str(),
        LEADER_AGENT,
        "the leader agent id comes from the archive, not the session id"
    );
    assert!(
        harness
            .bound()
            .resolve_identity(&SessionId::from(OTHER_SESSION))
            .await
            .expect("the archive is readable")
            .is_none(),
        "a session that is neither a member nor a leader has no identity"
    );

    // 身份：成员会话的归属指针由生命周期层在派生时写好。
    let member_session = SessionId::from(explorer.member_agent_id.as_str());
    let identity = harness
        .bound()
        .resolve_identity(&member_session)
        .await
        .expect("the pointer is readable")
        .expect("the member session has an identity");
    assert_eq!(identity.team_name, TEAM);
    assert_eq!(identity.member_name, "explorer");
    assert_eq!(
        identity.member_agent_id.as_str(),
        explorer.member_agent_id.as_str()
    );

    // 成员详情：档案快照 + 观测状态 + 本次在册期内的轮次数。
    harness.script_leader_status(VisibilityStatus::Busy);
    let detail = harness
        .bound()
        .get_member_detail(TEAM, "explorer")
        .await
        .expect("the member is on the roster");
    assert_eq!(detail.member.name, "explorer");
    assert_eq!(detail.status, MemberStatus::Running);
    assert_eq!(detail.running_rounds, 1);

    // 存活巡检：成员一个、阶段按运行时事实推导。
    let reports = harness
        .bound()
        .check_heartbeat(TEAM)
        .await
        .expect("the roster is readable");
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].member_name, "explorer");
    assert!(
        reports[0].alive,
        "an idle instance is never dead: {reports:?}"
    );
}

#[tokio::test]
async fn the_leader_identity_lookup_is_cached_and_invalidated_by_archive_writes() {
    let harness = CoordinatorHarness::new();
    let session = SessionId::from(LEADER_SESSION);
    let cache = harness.coordinator().context_cache();

    // 建队前：否定答案也进缓存（普通会话每轮都会反查，不缓存就会反复枚举档案）。
    assert!(
        harness
            .bound()
            .resolve_identity(&session)
            .await
            .expect("the archive is readable")
            .is_none()
    );
    assert_eq!(
        cache.cached_leader_identity(&session),
        Some(None),
        "a non-team session caches its negative answer"
    );

    // 命中缓存直接回答：这份身份不在任何档案里，只有读缓存才可能返回它。
    let synthetic = Identity {
        team_id: "cached-team".to_owned(),
        team_name: "cached".to_owned(),
        member_id: "cached-lead".to_owned(),
        member_name: "leader".to_owned(),
        color: None,
        role: TeamRole::Leader,
        member_agent_id: AgentId::from(LEADER_AGENT),
    };
    cache.set_leader_identity(session.clone(), Some(synthetic.clone()));
    assert_eq!(
        harness
            .bound()
            .resolve_identity(&session)
            .await
            .expect("the cache answers"),
        Some(synthetic),
        "a cache hit answers without rescanning the archive"
    );

    // 建队是一次档案写入：缓存必须失效，下一次反查才能看到真实团队。
    harness.create_team(TEAM, None).await.expect("a team");
    assert_eq!(
        cache.cached_leader_identity(&session),
        None,
        "creating a team invalidates the cached leader answer"
    );
    let identity = harness
        .bound()
        .resolve_identity(&session)
        .await
        .expect("the archive is readable")
        .expect("the leader session leads a team");
    assert_eq!(identity.team_name, TEAM);
    assert_eq!(identity.role, TeamRole::Leader);

    // 解散也是一次档案写入：缓存再次失效，反查回到 `None`。
    harness.disband(TEAM).await.expect("the team disbands");
    assert_eq!(
        cache.cached_leader_identity(&session),
        None,
        "disbanding a team invalidates the cached leader answer"
    );
    assert!(
        harness
            .bound()
            .resolve_identity(&session)
            .await
            .expect("the archive is readable")
            .is_none()
    );
}

#[tokio::test]
async fn cleanup_orphan_teams_sweeps_teams_of_other_sessions() {
    let harness = CoordinatorHarness::new();
    // 另一支会话留下的团队：没有成员、没有保留期门槛，满足回收条件。
    harness.seed_team(TEAM, OTHER_SESSION).await;
    let other = SessionId::from(OTHER_SESSION);
    // 回收前反查一次，把"另一会话领队"记进缓存。
    assert!(
        harness
            .bound()
            .resolve_identity(&other)
            .await
            .expect("the archive is readable")
            .is_some()
    );

    let deleted = harness
        .bound()
        .cleanup_orphan_teams(&SessionId::from(LEADER_SESSION))
        .await
        .expect("the teams root is readable");
    assert_eq!(deleted, vec![TEAM.to_owned()]);
    assert!(!harness.paths().team_dir(TEAM).exists());
    // 回收删的是别的会话的团队：leader 身份缓存不能继续指向已删除的档案。
    assert_eq!(
        harness
            .coordinator()
            .context_cache()
            .cached_leader_identity(&other),
        None,
        "the leader identity cache is dropped after an orphan sweep"
    );
    assert!(
        harness
            .bound()
            .resolve_identity(&other)
            .await
            .expect("the archive is readable")
            .is_none()
    );
}

#[tokio::test]
async fn a_protocol_message_before_an_idle_report_does_not_suppress_the_wake_up() {
    // 唤醒只需要档案（裁决 96）：leader 会话从团队档案读，不依赖任何归属指针。
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.script_leader_status(VisibilityStatus::Idle);
    // 先一条协议消息（不可唤醒），再一条空闲汇报（可唤醒）：更早的协议消息不能压住后面的汇报。
    harness
        .write_protocol_message(
            MEMBER,
            StructuredMessage::CloseRequest {
                request_id: "request-1".to_owned(),
                expires_at: None,
            },
        )
        .await;
    harness
        .write_protocol_message(
            MEMBER,
            StructuredMessage::IdleReport {
                reason: IdleReason::TurnFinished,
                completion: CompletionStatus::Completed,
                failure_reason: None,
                task_id: None,
                last_turn_summary: Some("the parser compiles".to_owned()),
            },
        )
        .await;

    let woken = harness
        .layer()
        .wake_leader(TEAM, harness.leader_options(), "read your mailbox")
        .await
        .expect("the status check succeeds");

    assert!(
        woken,
        "an older protocol message must not suppress the later idle report"
    );
    assert_eq!(harness.leader_requests().len(), 1);
}

#[tokio::test]
async fn a_third_name_clash_keeps_counting_up() {
    let harness = CoordinatorHarness::new();
    harness.seed_team(TEAM, OTHER_SESSION).await;
    harness.seed_team(&format!("{TEAM}-2"), OTHER_SESSION).await;

    let info = harness
        .create_team(TEAM, None)
        .await
        .expect("a name clash is renamed instead of failing");
    assert_eq!(info.name, format!("{TEAM}-3"));
    assert!(harness.paths().manifest_path(&info.name).exists());
}

#[tokio::test]
async fn the_palette_wraps_after_eight_members_of_one_team() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");

    let mut colors = Vec::new();
    for index in 1..=9 {
        let member = format!("member-{index}");
        let info = harness
            .create_member(&member, "work")
            .await
            .expect("a member");
        colors.push(info.color.expect("a colour is assigned"));
    }

    assert_eq!(colors[0], FIRST_COLOR);
    assert_eq!(colors[1], SECOND_COLOR);
    assert_eq!(
        colors[7], "#ec4899",
        "the eighth member takes the eighth colour"
    );
    assert_eq!(
        colors[8], FIRST_COLOR,
        "the ninth member wraps back to the first colour"
    );
    let distinct: std::collections::BTreeSet<&String> = colors[..8].iter().collect();
    assert_eq!(distinct.len(), 8, "the first eight colours are distinct");
}

#[tokio::test]
async fn colours_are_counted_per_team() {
    let harness = CoordinatorHarness::new();
    // 另一支团队（另一个会话）先派一个成员：它也该从第一色开始。
    harness.seed_team(TEAM, OTHER_SESSION).await;
    harness.create_team("own-team", None).await.expect("a team");

    let other = harness
        .create_member_in(TEAM, OTHER_SESSION, "other-agent", "explorer", "work")
        .await
        .expect("a member of the other team");
    let own = harness
        .create_member_in("own-team", LEADER_SESSION, LEADER_AGENT, "explorer", "work")
        .await
        .expect("a member of this team");

    assert_eq!(other.color.as_deref(), Some(FIRST_COLOR));
    assert_eq!(
        own.color.as_deref(),
        Some(FIRST_COLOR),
        "each team has its own rotation"
    );
}

#[tokio::test]
async fn a_member_may_message_its_own_team_and_a_stranger_may_not() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness.runtime.hold_waits();
    let explorer = harness
        .create_member("explorer", "work")
        .await
        .expect("a member");
    let member_session = explorer.member_agent_id.as_str().to_owned();

    let delivered = harness
        .send_message_as(
            &member_session,
            &member_session,
            "explorer",
            "a teammate says hi",
            Some("explorer"),
        )
        .await
        .expect("a teammate may message its own team");
    assert!(delivered.success);

    // 陌生会话即使知道团队名也不能投递：否则 leader 会把注入的正文当作用户消息读。
    let refused = harness
        .send_message_as(OTHER_SESSION, "other-agent", "explorer", "injected", None)
        .await
        .expect_err("a stranger may not message this team");
    assert!(
        matches!(refused, AgentTeamError::Internal { ref detail } if detail == "only team members may message this team"),
        "{refused:?}"
    );
    assert!(
        !harness
            .paths()
            .shard_path(TEAM, "explorer", "user")
            .exists(),
        "a refused delivery writes nothing"
    );
}

#[tokio::test]
async fn a_sender_name_is_trimmed_and_a_blank_one_is_refused() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness.runtime.hold_waits();
    harness
        .create_member("explorer", "work")
        .await
        .expect("a member");

    harness
        .send_message("explorer", "hello", Some("  reviewer  "))
        .await
        .expect("the sender name is trimmed");
    assert!(
        harness
            .paths()
            .shard_path(TEAM, "explorer", "reviewer")
            .exists(),
        "the trimmed sender names the shard, not a whitespace variant"
    );

    let error = harness
        .send_message("explorer", "hello", Some("   "))
        .await
        .expect_err("a blank sender is refused");
    assert!(
        matches!(error, AgentTeamError::MissingField { ref field } if field == "sender_name"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_member_detail_falls_back_to_the_archived_status_when_the_instance_is_gone() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness.runtime.hold_waits();
    harness
        .create_member("explorer", "work")
        .await
        .expect("a member");
    // 进程重启后成员实例本就不在：观测状态退回档案状态，而不是报错。
    harness.runtime.fail_status(AgentError::NotFound);

    let detail = harness
        .bound()
        .get_member_detail(TEAM, "explorer")
        .await
        .expect("the roster is readable");
    assert_eq!(detail.status, MemberStatus::Running);
    assert_eq!(detail.running_rounds, 1);
}

#[tokio::test]
async fn a_heartbeat_reports_a_runtime_failure() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness.runtime.hold_waits();
    harness
        .create_member("explorer", "work")
        .await
        .expect("a member");
    harness.runtime.fail_status(AgentError::WorkerFaulted);

    let error = harness
        .bound()
        .check_heartbeat(TEAM)
        .await
        .expect_err("a failed status read is reported, not read as alive");
    assert_eq!(error.code(), "runtime");
}

#[tokio::test]
async fn disbanding_refuses_when_a_terminated_member_stays_on_the_roster() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    // 结算后的唤醒会读 leader 的对外状态：建队即登记 leader 选项，因此先脚本化它。
    harness.script_leader_status(VisibilityStatus::Idle);
    harness
        .create_member("explorer", "work")
        .await
        .expect("a member");
    harness.wait_rounds("explorer", 0).await;
    harness.wait_status("explorer", MemberStatus::Idle).await;
    // 名册写入持久失败：terminate 会返回 Ok，但成员仍在册（收敛失败）。
    harness.fs().fail_writes(FsErrorCode::IoError);

    let error = harness
        .disband(TEAM)
        .await
        .expect_err("a member that cannot be removed blocks disbanding");
    assert!(
        matches!(
            error,
            AgentTeamError::MembersStillActive {
                ref team_name,
                ref active_members,
            } if team_name == TEAM && active_members == &vec!["explorer".to_owned()]
        ),
        "{error:?}"
    );
    assert!(
        harness.paths().team_dir(TEAM).exists(),
        "a refused disband deletes nothing"
    );
}
