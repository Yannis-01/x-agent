//! 协调器装配：真实临时目录（档案 / 邮箱 / 指针）加运行时、会话与任务运行时替身，再装出生命周期
//! 层、关闭协调器、孤儿回收器与静态段求值替身。
//!
//! 团队协调器的每一种事实都必须是真的：名册在真实档案里、投递落在真实邮箱分片里、归属指针按会话
//! 存在真实元数据投影里。因此这里复用 [`TeamHarness`] 的临时目录；运行时、会话与任务运行时换成
//! [`fake_services`] 的替身——真实插件要经 Cordis 上下文装配，本 crate 的测试不依赖 `cordis-rs`。
//!
//! # 一份共享的成员台账
//!
//! 生命周期层与关闭协调器拿到的是**同一个** `Arc<Mutex<MemberLedger>>`（裁决 83）：终止成员时要
//! 取消的正是生命周期层派生出来的在途轮次。静态段求值在这里是替身（真实实现读档案与运行时），用来
//! 断言"协调器在建队/恢复之后刷新了缓存"。
//!
//! 用例通常只做四件事：`create_team` / `create_member` 布置前提，`manifest` / `member` 读名册，
//! `rounds` 看后台轮次，`disband` / `send_message` 走被测路径。

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{
    AgentTeam, CreateMemberRequest, CreateTeamRequest, Member, MemberInfo, MemberModeChange,
    MemberStatus, ModeChangeResult, SendMessageRequest, SendMessageResult, SetMemberModesRequest,
    TeamInfo, TeamManifest, TeamSummary,
};
use chrono::Utc;
use core_contracts::{AgentId, CancellationToken, SessionId};
use subagent_contracts::{BoxFuture, CallerContext};

use codeagent_plugin_agent_team::team::{
    AgentTeamForCaller, IdentityResolver, LifecycleLayer, MemberLedger, OrphanSweeper,
    ProbingLocation, ShutdownCoordinator, TaskHistoryLayer, TeamArchive, TeamContextAttachment,
    TeamContextSource, TeamCoordinator, TeamEventSink, TeamPaths, TeamPorts, TeamProgress,
};

use super::fake_services::{
    DiskFileStore, FakeAgentRuntime, FakeSession, FakeTaskRuntime, agent_runtime_service,
    session_service,
};
use super::team::TeamHarness;

/// 用例里的团队名。
pub const TEAM: &str = "refactor";
/// 用例里的 leader 会话：与 `tests/tools.rs` 的工具调用上下文一致。
pub const LEADER_SESSION: &str = "parent-session";
/// 用例里的 leader 代理标识：与 `tests/tools.rs` 的可信调用方一致。
pub const LEADER_AGENT: &str = "lead";
/// 另一支团队（另一会话）的 leader 会话：名字冲突的用例用它占住一个团队名。
pub const OTHER_SESSION: &str = "other-session";
/// 轮次/状态等待的上限：足够宽松，只用来在对实现不满意时报错而不是挂住。
const WAIT_TIMEOUT: Duration = Duration::from_secs(2);
/// 轮次/状态轮询间隔。
const WAIT_POLL: Duration = Duration::from_millis(2);

/// 一次协调器测试用的装配；替身句柄与服务句柄共享同一份状态。
pub struct CoordinatorHarness {
    /// 团队持久化装配：档案、邮箱与身份层都落在它的临时目录上。
    team: TeamHarness,
    /// 运行时替身：记录提交、脚本化终态与状态查询。
    pub runtime: FakeAgentRuntime,
    /// 会话替身：记录建会话参数、可脚本化"会话已存在"。
    pub session: FakeSession,
    /// 任务运行时替身：关闭协调器要求它，终止链路按它请求任务终态。
    pub tasks: FakeTaskRuntime,
    /// 静态段求值替身：协调器刷新缓存时调用它。
    pub context: FakeTeamContext,
    /// 生命周期层句柄；克隆共享同一份内部台账。
    lifecycle: LifecycleLayer,
    /// 被测协调器；与生命周期层、关闭协调器共用同一组上游句柄。
    coordinator: Arc<TeamCoordinator>,
    /// 域内取消信号：用例可以 `cancel` 它观察拒绝路径。
    signal: CancellationToken,
}

impl Default for CoordinatorHarness {
    /// 与 [`CoordinatorHarness::new`] 相同。
    fn default() -> Self {
        Self::new()
    }
}

impl CoordinatorHarness {
    /// 装配一份空的协调器工作区：团队尚未建出，用例先调 [`CoordinatorHarness::create_team`]。
    pub fn new() -> Self {
        Self::build(None)
    }

    /// 装配一个带会话规则写入替身的协调器；派生成员时团队会把允许路径写成规则。
    pub fn with_session_rules(writer: Arc<dyn permission_contracts::EditPermissionRules>) -> Self {
        Self::build(Some(Arc::new(
            permission_contracts::EditPermissionRulesService::new(writer),
        )))
    }

    /// 按可选会话规则服务装配。
    fn build(
        permission_rules: Option<Arc<permission_contracts::EditPermissionRulesService>>,
    ) -> Self {
        let team = TeamHarness::new();
        let runtime = FakeAgentRuntime::new();
        let session = FakeSession::new();
        let tasks = FakeTaskRuntime::available();
        let signal = CancellationToken::new();
        let runtime_service = Arc::new(agent_runtime_service(runtime.clone()));
        let session_service = Arc::new(session_service(session.clone()));
        let archive = team.archive_service();
        let mailbox = team.mailbox_service();
        let history = Arc::new(TaskHistoryLayer::new(
            team.fs_service(),
            team.paths().clone(),
            signal.clone(),
        ));
        let identity: Arc<dyn IdentityResolver> = Arc::new(team.identity());
        // 生命周期层与关闭协调器共用同一份台账：终止成员会取消本层派生出来的在途轮次。
        let ledger = Arc::new(Mutex::new(MemberLedger::new(
            signal.clone(),
            Arc::new(tasks.clone()),
        )));
        let lifecycle = LifecycleLayer::new(
            runtime_service.clone(),
            session_service.clone(),
            archive.clone(),
            mailbox.clone(),
            identity.clone(),
            ledger.clone(),
            Arc::new(tasks.clone()),
            TeamEventSink::disabled(),
            Arc::clone(&history),
        );
        let shutdown = Arc::new(ShutdownCoordinator::new(
            runtime_service.clone(),
            session_service.clone(),
            archive.clone(),
            mailbox.clone(),
            identity.clone(),
            ledger,
            Arc::new(tasks.clone()),
            signal.clone(),
            TeamEventSink::disabled(),
        ));
        let sweeper = Arc::new(OrphanSweeper::new(
            archive.clone(),
            team.paths().clone(),
            runtime_service.clone(),
            0,
        ));
        let context = FakeTeamContext::new();
        let coordinator = Arc::new(TeamCoordinator::new(TeamPorts {
            archive,
            mailbox,
            identity,
            location: Arc::new(ProbingLocation::conservative()),
            lifecycle: Arc::new(lifecycle.clone()),
            shutdown,
            sweeper,
            events: TeamEventSink::disabled(),
            attachments: None,
            team_context: Arc::new(context.clone()),
            runtime: runtime_service,
            session: session_service,
            settings: None,
            permission_rules,
            progress: Arc::new(TeamProgress::new()),
            history,
            paths: team.paths().clone(),
        }));
        Self {
            team,
            runtime,
            session,
            tasks,
            context,
            lifecycle,
            coordinator,
            signal,
        }
    }

    /// 被测协调器（无绑定形态）。
    pub fn coordinator(&self) -> &TeamCoordinator {
        &self.coordinator
    }

    /// 工具登记用的团队端口：无绑定形态的协调器。
    pub fn team_port(&self) -> Arc<dyn AgentTeam> {
        Arc::clone(&self.coordinator) as Arc<dyn AgentTeam>
    }

    /// 绑定默认 leader 的调用方视图：用例按 leader 身份建队、派生与投递。
    pub fn bound(&self) -> AgentTeamForCaller<'_> {
        self.bound_as(LEADER_SESSION, LEADER_AGENT)
    }

    /// 绑定任意调用方的视图：投递归属校验的用例用它扮演成员或别的会话。
    pub fn bound_as(&self, session_id: &str, agent_id: &str) -> AgentTeamForCaller<'_> {
        self.coordinator
            .with_caller(SessionId::from(session_id), AgentId::from(agent_id))
    }

    /// 生命周期层句柄：用例用它直接迁移名册状态或等轮次收场。
    pub fn lifecycle(&self) -> LifecycleLayer {
        self.lifecycle.clone()
    }

    /// 团队目录布局（临时目录下的 `teams`）。
    pub fn paths(&self) -> &TeamPaths {
        self.team.paths()
    }

    /// 共享的档案层句柄。
    pub fn archive(&self) -> Arc<dyn TeamArchive> {
        self.team.archive_service()
    }

    /// 磁盘文件系统替身：用例用它脚本化写失败（收敛失败路径）。
    pub fn fs(&self) -> DiskFileStore {
        self.team.fs.clone()
    }

    /// 域内取消信号。
    pub fn signal(&self) -> CancellationToken {
        self.signal.clone()
    }

    /// 建队请求：调用方默认为 leader 会话本身。
    pub fn request(&self, name: &str, description: Option<&str>) -> CreateTeamRequest {
        CreateTeamRequest {
            name: name.to_owned(),
            description: description.map(str::to_owned),
            session_id: SessionId::from(LEADER_SESSION),
            leader_agent_id: AgentId::from(LEADER_AGENT),
            teammate_mode: None,
            allowed_paths: Vec::new(),
        }
    }

    /// 派生请求：调用方默认为 leader 会话本身。
    pub fn member_request(&self, member_name: &str, task_prompt: &str) -> CreateMemberRequest {
        self.member_request_in(TEAM, LEADER_SESSION, LEADER_AGENT, member_name, task_prompt)
    }

    /// 指定团队与调用方的派生请求：多团队与"别的会话"的用例用它。
    pub fn member_request_in(
        &self,
        team_name: &str,
        caller_session: &str,
        caller_agent: &str,
        member_name: &str,
        task_prompt: &str,
    ) -> CreateMemberRequest {
        CreateMemberRequest {
            team_name: team_name.to_owned(),
            member_name: member_name.to_owned(),
            task_prompt: task_prompt.to_owned(),
            model: None,
            cwd: None,
            force_plan: false,
            permission_mode: None,
            caller: CallerContext {
                session_id: SessionId::from(caller_session),
                agent_id: AgentId::from(caller_agent),
                agent_type: None,
            },
        }
    }

    /// 以默认 leader 身份建队。
    pub async fn create_team(
        &self,
        name: &str,
        description: Option<&str>,
    ) -> Result<TeamInfo, AgentTeamError> {
        self.bound()
            .create_team(self.request(name, description))
            .await
    }

    /// 以默认 leader 身份派生一个成员。
    pub async fn create_member(
        &self,
        member_name: &str,
        task_prompt: &str,
    ) -> Result<MemberInfo, AgentTeamError> {
        self.bound()
            .create_member(self.member_request(member_name, task_prompt))
            .await
    }

    /// 以指定调用方身份在指定团队里派生一个成员。
    pub async fn create_member_in(
        &self,
        team_name: &str,
        caller_session: &str,
        caller_agent: &str,
        member_name: &str,
        task_prompt: &str,
    ) -> Result<MemberInfo, AgentTeamError> {
        self.bound_as(caller_session, caller_agent)
            .create_member(self.member_request_in(
                team_name,
                caller_session,
                caller_agent,
                member_name,
                task_prompt,
            ))
            .await
    }

    /// 以默认 leader 身份解散团队。
    pub async fn disband(&self, team_name: &str) -> Result<(), AgentTeamError> {
        self.bound()
            .disband_team(team_name, &SessionId::from(LEADER_SESSION))
            .await
    }

    /// 默认 leader 会话可见的团队摘要。
    pub async fn list_teams(&self) -> Result<Vec<TeamSummary>, AgentTeamError> {
        self.bound()
            .list_teams(Some(&SessionId::from(LEADER_SESSION)))
            .await
    }

    /// 以默认 leader 身份投递一条纯文本消息。
    pub async fn send_message(
        &self,
        recipient: &str,
        message: &str,
        sender: Option<&str>,
    ) -> Result<SendMessageResult, AgentTeamError> {
        self.send_message_as(LEADER_SESSION, LEADER_AGENT, recipient, message, sender)
            .await
    }

    /// 以指定调用方身份投递一条纯文本消息。
    pub async fn send_message_as(
        &self,
        caller_session: &str,
        caller_agent: &str,
        recipient: &str,
        message: &str,
        sender: Option<&str>,
    ) -> Result<SendMessageResult, AgentTeamError> {
        self.bound_as(caller_session, caller_agent)
            .send_message(SendMessageRequest {
                team_name: TEAM.to_owned(),
                recipient_name: recipient.to_owned(),
                message: message.to_owned(),
                sender_name: sender.map(str::to_owned),
                caller: CallerContext {
                    session_id: SessionId::from(caller_session),
                    agent_id: AgentId::from(caller_agent),
                    agent_type: None,
                },
            })
            .await
    }

    /// 批量切换成员模式；入参是 `(成员名, 模式名)`。
    pub async fn set_modes(
        &self,
        changes: &[(&str, &str)],
    ) -> Result<ModeChangeResult, AgentTeamError> {
        self.bound()
            .set_member_modes(
                &CallerContext {
                    session_id: SessionId::from(LEADER_SESSION),
                    agent_id: AgentId::from(LEADER_AGENT),
                    agent_type: None,
                },
                SetMemberModesRequest {
                    team_name: TEAM.to_owned(),
                    changes: changes
                        .iter()
                        .map(|(member_name, mode)| MemberModeChange {
                            member_name: (*member_name).to_owned(),
                            mode: (*mode).to_owned(),
                        })
                        .collect(),
                },
            )
            .await
    }

    /// 落盘后的团队档案。
    pub async fn manifest(&self, team_name: &str) -> TeamManifest {
        self.archive()
            .load(team_name)
            .await
            .expect("the team archive is readable")
    }

    /// 档案里某个成员的行。
    pub async fn member(&self, member_name: &str) -> Member {
        self.member_opt(member_name)
            .await
            .expect("the member is on the roster")
    }

    /// 档案里某个成员的行；不在册时返回 `None`。
    pub async fn member_opt(&self, member_name: &str) -> Option<Member> {
        self.manifest(TEAM)
            .await
            .members
            .into_iter()
            .find(|member| member.name == member_name)
    }

    /// 提供计划模式所需的权限查询与切换替身。
    pub fn set_permission_modes(
        &self,
        query: Arc<dyn permission_contracts::QuerySessionPermissionMode>,
        switch: Arc<dyn permission_contracts::SwitchSessionPermissionMode>,
    ) {
        self.lifecycle.set_permission_modes(
            Some(Arc::new(
                permission_contracts::SessionPermissionModeQueryService::new(query),
            )),
            Some(Arc::new(
                permission_contracts::SessionPermissionModeSwitchService::new(switch),
            )),
        );
    }

    /// 一个成员当前活跃的轮次数。
    pub async fn rounds(&self, member_name: &str) -> u32 {
        self.lifecycle.running_rounds(TEAM, member_name).await
    }

    /// 等一个成员的活跃轮次数到达期望值；超时直接失败。
    pub async fn wait_rounds(&self, member_name: &str, expected: u32) {
        let mut waited = Duration::ZERO;
        while waited < WAIT_TIMEOUT {
            if self.rounds(member_name).await == expected {
                return;
            }
            tokio::time::sleep(WAIT_POLL).await;
            waited += WAIT_POLL;
        }
        panic!(
            "the member ledger of {member_name} did not reach {expected} running rounds in time"
        );
    }

    /// 等成员的档案状态到达期望值；超时直接失败。
    pub async fn wait_status(&self, member_name: &str, expected: MemberStatus) {
        let mut waited = Duration::ZERO;
        while waited < WAIT_TIMEOUT {
            if self
                .member_opt(member_name)
                .await
                .is_some_and(|member| member.status == expected)
            {
                return;
            }
            tokio::time::sleep(WAIT_POLL).await;
            waited += WAIT_POLL;
        }
        panic!("the roster status of {member_name} did not reach {expected:?} in time");
    }

    /// 脚本化 leader 的对外状态：解散团队与唤醒判定都会读它。
    pub fn script_leader_status(&self, status: VisibilityStatus) {
        self.runtime.script_status(status);
    }

    /// 在磁盘上直接布置一支属于 `leader_session` 的团队；返回落盘后的档案。
    ///
    /// 名字冲突与"同一会话至多一支团队"的用例用它先把名字/归属占住，不必走协调器。
    pub async fn seed_team(&self, team_name: &str, leader_session: &str) -> TeamManifest {
        let mut manifest = self.team.manifest(team_name, 0);
        manifest.leader_id = AgentId::from(LEADER_AGENT);
        manifest.leader_session = Some(SessionId::from(leader_session));
        manifest.created_at = Utc::now();
        self.archive()
            .save(manifest, 0)
            .await
            .expect("the temporary directory accepts the manifest")
    }
}

/// 静态段求值的替身：按会话脚本化一份名册快照，并记录求值次数。
///
/// 协调器只把求值结果放进自己的缓存（[`TeamCoordinator`] 作为 [`TeamContextSource`] 的
/// `snapshot` 读的就是它），因此用例可以借"缓存里有/没有条目"断言刷新是否发生过。
#[derive(Clone, Default)]
pub struct FakeTeamContext {
    /// 按会话脚本化的快照。
    entries: Arc<Mutex<HashMap<SessionId, TeamContextAttachment>>>,
    /// 求值次数：每次 `team_context` 加一。
    calls: Arc<AtomicUsize>,
}

impl FakeTeamContext {
    /// 构造一份没有脚本条目的替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 脚本化一个会话的名册快照。
    pub fn script(&self, session_id: &SessionId, team_name: &str) {
        self.entries.lock().unwrap().insert(
            session_id.clone(),
            TeamContextAttachment {
                team_name: team_name.to_owned(),
                member_lines: Vec::new(),
            },
        );
    }

    /// 求值次数。
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl TeamContextSource for FakeTeamContext {
    /// 见 [`TeamContextSource::team_context`]：只回答替身里脚本化的条目。
    fn team_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<TeamContextAttachment>, AgentTeamError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.entries.lock().unwrap().get(session_id).cloned())
        })
    }

    /// 见 [`TeamContextSource::snapshot`]：替身自己保存的就是同步快照。
    fn snapshot(&self, session_id: &SessionId) -> Option<TeamContextAttachment> {
        self.entries.lock().unwrap().get(session_id).cloned()
    }
}
