//! 关闭收敛测试的装配：真实临时目录（档案 / 邮箱 / 指针）加运行时、会话与任务运行时替身。
//!
//! 关闭链路要的三处事实都必须是真的：名册在真实档案里，关闭请求落在真实邮箱分片里，身份指针
//! 按会话存在真实元数据投影里。因此这里复用 [`TeamHarness`] 的临时目录；运行时、会话与任务
//! 运行时换成 [`fake_services`] 的替身——真实插件要经 Cordis 上下文装配，本 crate 的测试不依赖
//! `cordis-rs`。
//!
//! 装配是"一支已建好的团队 + 一个在册成员 + 成员的归属指针"，另有一份**独立的**成员台账
//! （[`ShutdownCoordinator`] 要求 `Arc<Mutex<MemberLedger>>`）与一份跨替身的调用顺序记录
//! （[`CallLog`]）：终止路径的"中断 → 释放 → 停止"顺序靠它断言。
//!
//! 用例通常只做四件事：`seed` 布置前提、`coordinator` 调关闭/终止、`member_mailbox` 看关闭请求、
//! 读档案与身份指针看收敛结果。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{
    Identity, MailboxEntry, Member, MemberStatus, MembershipPointer, TeamBackend, TeamManifest,
    TeamRole,
};
use chrono::Utc;
use context_management_contracts::session::service::SessionWorktreeService;
use context_management_contracts::session::session_worktree::{
    SessionWorktreeApi, WorktreeError, WorktreeExitAction, WorktreeExitResponse, WorktreeSession,
};
use core_contracts::{AgentId, CancellationToken, SessionId};
use subagent_contracts::ports::TaskId;

use codeagent_plugin_agent_team::team::{
    IdentityResolver, MemberLedger, MemberRound, SettleFuture, ShutdownCoordinator, TeamEventSink,
};

use super::fake_services::{
    CallLog, DiskFileStore, FakeAgentRuntime, FakeSession, FakeSessionMeta, FakeTaskRuntime,
    agent_runtime_service, session_service,
};
use super::team::TeamHarness;

/// 用例里的团队名。
pub const TEAM: &str = "refactor";
/// 用例里的成员名，同时是它邮箱里对自己的收件人名。
pub const MEMBER: &str = "explorer";
/// 成员的代理标识，同时也是它的会话标识。
pub const MEMBER_SESSION: &str = "member-1";
/// 成员的档案标识：与代理标识刻意不同，避免"拿代理标识当成员标识"的实现蒙混过关。
pub const MEMBER_ID: &str = "member-id-explorer";
/// 成员的识别色。
pub const MEMBER_COLOR: &str = "blue";
/// 成员登记的任务编号：任务运行时替身按它记录终止请求。
pub const MEMBER_TASK: &str = "task-1";
/// leader 的会话标识。
pub const LEADER_SESSION: &str = "leader-session";
/// leader 在邮箱里的收件人名。
pub const LEADER_MAILBOX: &str = "leader";
/// 轮次等待的上限：足够宽松，只用来在对实现不满意时报错而不是挂住。
const ROUND_TIMEOUT: Duration = Duration::from_secs(2);
/// 轮次轮询间隔。
const ROUND_POLL: Duration = Duration::from_millis(2);

/// 记录工作副本退出请求的替身。
pub struct RecordingWorktree {
    /// 收到的退出请求：会话与退出的动作。
    exits: Arc<Mutex<Vec<(SessionId, WorktreeExitAction)>>>,
}

impl RecordingWorktree {
    /// 空记录。
    pub fn new() -> Self {
        Self {
            exits: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// 共享记录句柄；装配后用它断言退出请求。
    pub fn exits(&self) -> Arc<Mutex<Vec<(SessionId, WorktreeExitAction)>>> {
        Arc::clone(&self.exits)
    }
}

impl Default for RecordingWorktree {
    /// 与 [`RecordingWorktree::new`] 相同。
    fn default() -> Self {
        Self::new()
    }
}

impl SessionWorktreeApi for RecordingWorktree {
    /// 测试不创建 worktree。
    fn create_worktree_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _name: Option<String>,
    ) -> context_management_contracts::BoxFuture<'a, Result<WorktreeSession, WorktreeError>> {
        Box::pin(async { Err(WorktreeError::NoActiveWorktree) })
    }

    /// 记录退出请求并返回一个 Remove 响应。
    fn exit_worktree<'a>(
        &'a self,
        session_id: &'a SessionId,
        action: WorktreeExitAction,
        _discard_changes: bool,
    ) -> context_management_contracts::BoxFuture<'a, Result<WorktreeExitResponse, WorktreeError>>
    {
        self.exits
            .lock()
            .unwrap()
            .push((session_id.clone(), action));
        Box::pin(async move {
            Ok(WorktreeExitResponse {
                action,
                original_cwd: PathBuf::from("/work"),
                worktree_path: PathBuf::from("/work"),
                worktree_branch: None,
                tmux_session_name: None,
                discarded_files: None,
                discarded_commits: None,
                message: "removed".to_owned(),
            })
        })
    }

    /// 测试没有陈旧 worktree。
    fn cleanup_stale_worktrees(
        &self,
    ) -> context_management_contracts::BoxFuture<'_, Result<(), WorktreeError>> {
        Box::pin(async { Ok(()) })
    }

    /// 测试不解析 PR 引用。
    fn parse_pr_reference(&self, _input: &str) -> Result<Option<u32>, WorktreeError> {
        Ok(None)
    }
}

/// 一次关闭收敛测试用的装配；替身句柄与服务句柄共享同一份状态。
pub struct ShutdownHarness {
    /// 团队持久化装配：档案、邮箱与身份层都落在它的临时目录上。
    team: TeamHarness,
    /// 运行时替身：记录 `abort`/`dispose`，并共享调用顺序记录。
    pub runtime: FakeAgentRuntime,
    /// 会话替身：协调器要求它，但终止链路不调用它。
    pub session: FakeSession,
    /// 任务运行时替身：记录 `stop`，并共享调用顺序记录。
    pub tasks: FakeTaskRuntime,
    /// 跨替身调用顺序记录：事件名依次为 `abort`、`dispose`、`stop`。
    pub log: CallLog,
    /// 独立成员台账：终止前取消该成员的在途轮次。
    ledger: Arc<Mutex<MemberLedger>>,
    /// 被测的协调器（克隆共享同一份上游服务与台账）。
    coordinator: ShutdownCoordinator,
    /// 域内取消信号：用例可以 `cancel` 它观察拒绝路径。
    signal: CancellationToken,
}

impl Default for ShutdownHarness {
    /// 与 [`ShutdownHarness::new`] 相同。
    fn default() -> Self {
        Self::new()
    }
}

impl ShutdownHarness {
    /// 装配一份空的关闭工作区：团队尚未建出，用例先调 [`ShutdownHarness::seed`]。
    pub fn new() -> Self {
        Self::with_tasks(FakeTaskRuntime::available())
    }

    /// 用给定的任务运行时替身装配：`FakeTaskRuntime::disabled()` 用来覆盖端口缺席的收敛结论。
    pub fn with_tasks(tasks: FakeTaskRuntime) -> Self {
        let team = TeamHarness::new();
        let runtime = FakeAgentRuntime::new();
        let session = FakeSession::new();
        let log = CallLog::new();
        runtime.attach_log(log.clone());
        tasks.attach_log(log.clone());
        let signal = CancellationToken::new();
        let ledger = Arc::new(Mutex::new(MemberLedger::new(
            signal.clone(),
            Arc::new(tasks.clone()),
        )));
        let coordinator = ShutdownCoordinator::new(
            Arc::new(agent_runtime_service(runtime.clone())),
            Arc::new(session_service(session.clone())),
            team.archive_service(),
            team.mailbox_service(),
            Arc::new(team.identity()),
            Arc::clone(&ledger),
            Arc::new(tasks.clone()),
            signal.clone(),
            TeamEventSink::disabled(),
        );
        Self {
            team,
            runtime,
            session,
            tasks,
            log,
            ledger,
            coordinator,
            signal,
        }
    }

    /// 被测的协调器（克隆；用例直接调 `request_shutdown`/`terminate`/`converge`）。
    pub fn coordinator(&self) -> ShutdownCoordinator {
        self.coordinator.clone()
    }

    /// 装配一个记录退出请求的工作副本服务；返回共享记录句柄。
    pub fn set_worktree(&self) -> Arc<Mutex<Vec<(SessionId, WorktreeExitAction)>>> {
        let worktree = RecordingWorktree::new();
        let exits = worktree.exits();
        self.coordinator
            .set_worktree(Some(Arc::new(SessionWorktreeService {
                api: Box::new(worktree),
            })));
        exits
    }

    /// 独立成员台账：用例可以用它登记合成轮次，观察 `cancel_member` 的效果。
    pub fn ledger(&self) -> Arc<Mutex<MemberLedger>> {
        Arc::clone(&self.ledger)
    }

    /// 域内取消信号：取消它模拟"代次退出"。
    pub fn signal(&self) -> CancellationToken {
        self.signal.clone()
    }

    /// 会话元数据替身：失败路径的用例用它脚本化"指针删不掉"。
    pub fn team_meta(&self) -> FakeSessionMeta {
        self.team.meta.clone()
    }

    /// 磁盘文件系统替身：用例用它脚本化持续写失败（名册收敛失败路径）。
    pub fn fs(&self) -> DiskFileStore {
        self.team.fs.clone()
    }

    /// 一份定稿的成员行：状态"运行中"，标识、颜色与权限模式取固定值，没有任务编号。
    pub fn member(&self) -> Member {
        self.member_with_task(None)
    }

    /// 一份带任务编号的成员行：三处收敛的"任务终态"一项靠它触发 `stop`。
    pub fn member_with_task(&self, task_id: Option<TaskId>) -> Member {
        Member {
            member_id: MEMBER_ID.to_owned(),
            name: MEMBER.to_owned(),
            member_agent_id: AgentId::from(MEMBER_SESSION),
            agent_type: Some("teammate".to_owned()),
            backend: TeamBackend::InProcess,
            cwd: PathBuf::from("/work"),
            initial_task: Some("explore the repository".to_owned()),
            model: None,
            color: Some(MEMBER_COLOR.to_owned()),
            force_plan: false,
            status: MemberStatus::Running,
            permission_mode: Some("accept_edits".to_owned()),
            joined_at: Utc::now(),
            updated_at: Utc::now(),
            task_id,
            pre_plan_mode: None,
        }
    }

    /// 布置一支已建好的团队（一个在册成员 + 成员的归属指针），返回落盘后的档案。
    pub async fn seed(&self) -> TeamManifest {
        self.seed_member(self.member()).await
    }

    /// 布置一支带指定成员行的团队，并写成员归属指针。
    pub async fn seed_member(&self, member: Member) -> TeamManifest {
        let mut manifest = self.team.manifest(TEAM, 0);
        manifest.members = vec![member.clone()];
        let stored = self
            .team
            .archive_service()
            .save(manifest, 0)
            .await
            .expect("the temporary directory accepts the manifest");
        self.team
            .identity()
            .bind(
                &SessionId::from(member.member_agent_id.as_str()),
                MembershipPointer {
                    team_id: stored.team_id.clone(),
                    team_name: TEAM.to_owned(),
                    member_id: member.member_id.clone(),
                    member_name: member.name.clone(),
                    color: member.color.clone(),
                    role: TeamRole::Member,
                },
            )
            .await
            .expect("the metadata fake accepts the membership pointer");
        stored
    }

    /// 落盘后的团队档案。
    pub async fn manifest(&self) -> TeamManifest {
        self.team
            .archive_service()
            .load(TEAM)
            .await
            .expect("the team archive is readable")
    }

    /// 档案里某个成员的行；不在册时返回 `None`。
    pub async fn manifest_member(&self, member_name: &str) -> Option<Member> {
        self.manifest()
            .await
            .members
            .into_iter()
            .find(|member| member.name == member_name)
    }

    /// 成员邮箱里尚未读过的消息（收件人是成员自己，游标按成员会话存）。
    pub async fn member_mailbox(&self) -> Vec<MailboxEntry> {
        self.team
            .mailbox_service()
            .pending(TEAM, &SessionId::from(MEMBER_SESSION), MEMBER, 10)
            .await
            .expect("the member mailbox is readable")
    }

    /// leader 邮箱里尚未读过的消息（收件人是 leader，游标按 leader 会话存）。
    pub async fn leader_mailbox(&self) -> Vec<MailboxEntry> {
        self.team
            .mailbox_service()
            .pending(TEAM, &SessionId::from(LEADER_SESSION), LEADER_MAILBOX, 10)
            .await
            .expect("the leader mailbox is readable")
    }

    /// 占住成员邮箱目录的路径（放一个同名文件）：下一次投递会在建目录时失败。
    ///
    /// 这是真实失败路径而不是替身脚本：`Mailbox::append` 先建收件人目录，路径被同名文件占住时
    /// 建目录失败，消息箱层按 [`AgentTeamError::MailboxWriteFailed`] 报出。
    pub fn block_member_mailbox(&self) {
        let mailbox = self.team.paths().mailbox_dir(TEAM, MEMBER);
        if let Some(parent) = mailbox.parent() {
            std::fs::create_dir_all(parent).expect("the mailbox parent directory is creatable");
        }
        std::fs::write(&mailbox, b"not a directory").expect("the mailbox path is occupiable");
    }

    /// 移走占位的文件：之后邮箱目录可以正常建出。
    pub fn unblock_member_mailbox(&self) {
        std::fs::remove_file(self.team.paths().mailbox_dir(TEAM, MEMBER))
            .expect("the placeholder file is removable");
    }

    /// 由会话反查成员身份；没有指针时返回 `None`。
    pub async fn resolve_identity(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<Identity>, AgentTeamError> {
        self.team.identity().resolve(session_id).await
    }

    /// 成员的会话标识：与成员代理标识相同。
    pub fn member_session() -> SessionId {
        SessionId::from(MEMBER_SESSION)
    }

    /// 在台账里登记一轮合成轮次：结算 future 永远挂起，等着被终止路径取消。
    ///
    /// 终止顺序里"先取消轮次"这一步只有存在在途轮次时才有可观察效果；这里不做真实派发，只登记
    /// 一条与真实轮次同形的记录（团队、成员、会话与提交标识），因为关闭链路只按台账取消。
    pub fn spawn_round(&self) {
        let round = MemberRound {
            team_name: TEAM.to_owned(),
            member_name: MEMBER.to_owned(),
            session_id: SessionId::from(MEMBER_SESSION),
            submission_id: "submission-0".to_owned(),
            task_id: Some(TaskId::new(MEMBER_TASK)),
            started_at: Utc::now(),
        };
        let settle: SettleFuture = Box::pin(std::future::pending::<()>());
        self.ledger
            .lock()
            .unwrap()
            .spawn(round, settle)
            .expect("the ledger accepts a synthetic round");
    }

    /// 某个成员当前的活跃轮次数。
    pub fn rounds(&self, member_name: &str) -> u32 {
        self.ledger
            .lock()
            .unwrap()
            .running_rounds(TEAM, member_name)
    }

    /// 等某个成员的活跃轮次数到达期望值；超时直接失败，避免用例挂在不确定的调度上。
    pub async fn wait_rounds(&self, member_name: &str, expected: u32) {
        let mut waited = Duration::ZERO;
        while waited < ROUND_TIMEOUT {
            if self.rounds(member_name) == expected {
                return;
            }
            tokio::time::sleep(ROUND_POLL).await;
            waited += ROUND_POLL;
        }
        panic!(
            "the member ledger of {member_name} did not reach {expected} running rounds in time"
        );
    }
}
