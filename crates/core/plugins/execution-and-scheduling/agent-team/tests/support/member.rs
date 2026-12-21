//! 成员台账与生命周期层的最小装配：真实临时目录（档案 / 邮箱 / 指针）加两个上游替身（运行时与会话）。
//!
//! 生命周期层要的上游里，档案、邮箱、身份三层都需要**真的**目录与**真的**字节（"结算写进档案"、
//! "汇报落在 leader 的邮箱分片里"、"成员指针按会话存"这类断言无法在纯内存里做），因此这里复用
//! [`TeamHarness`] 的临时目录；运行时、会话与任务运行时换成 [`fake_services`] 的替身——真实插件
//! 要经 Cordis 上下文装配，本 crate 的测试不依赖 `cordis-rs`。任务运行时替身默认可用，成员轮次
//! 因此真的走一遍"登记 → 结算"；[`MemberHarness::with_tasks`] 注入不可用的替身覆盖降级路径。
//!
//! 装配是"一支已经建好的团队 + 在册成员"：生命周期层的用例都从这里出发，分别脚本化运行时状态
//! （leader 空闲/忙）、终态（完成/失败）与等待闸门（在途轮次）。成员默认只有一个（[`MEMBER`]），
//! [`MemberHarness::seed_two_members`] 再加一个，用来覆盖"同一支团队的两个成员并发结算"。
//!
//! **leader 不写归属指针**（裁决 96）：唤醒从团队档案读 leader 会话，`codeagent.team`/`membership`
//! 指针只服务成员的会话反查与投递归属。因此这里的装配里没有 leader 指针，唤醒仍然可达。
//!
//! 用例通常只做四件事：`spawn` 受理一轮、`settle` 放行并等结算、`rounds` 看台账、`leader_mailbox`
//! 看汇报；`leader_requests` 用来断言"有没有唤醒 leader"。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentId as RuntimeAgentId, AgentOptions, AgentPresenter, ModelRef, RunAgentRequest,
    UsageSummary, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{
    MailboxEntry, Member, MemberInfo, MemberModel, MemberStatus, StructuredMessage, TeamBackend,
    TeamManifest,
};
use chrono::Utc;
use context_management_contracts::session::service::SessionService;
use core_contracts::{AgentId, CancellationToken, SessionId};
use subagent_contracts::ports::TaskRuntimePort;

use codeagent_plugin_agent_team::team::{
    IdentityResolver, LifecycleLayer, MemberLedger, MemberLifecycle, NewMailboxEntry,
    ShutdownCoordinator, SpawnMember, TaskHistoryLayer, TeamEventSink,
};

use super::fake_services::{
    FakeAgentRuntime, FakeSession, FakeTaskRuntime, agent_runtime_service, session_service,
};
use super::team::TeamHarness;

/// 用例里的团队名。
pub const TEAM: &str = "refactor";
/// 用例里的成员名。
pub const MEMBER: &str = "explorer";
/// 成员的代理标识，同时是它的会话标识。
pub const MEMBER_SESSION: &str = "member-1";
/// 成员的档案标识：与代理标识刻意不同，避免"拿代理标识当成员标识"的实现蒙混过关。
pub const MEMBER_ID: &str = "member-id-explorer";
/// 成员的识别色。
pub const MEMBER_COLOR: &str = "#8b5cf6";
/// 第二个成员的名字：与 [`MEMBER`] 同队，覆盖并发结算。
pub const SECOND_MEMBER: &str = "reviewer";
/// 第二个成员的代理标识，同时也是它的会话标识。
pub const SECOND_MEMBER_SESSION: &str = "member-2";
/// leader 会话标识。
pub const LEADER_SESSION: &str = "leader-session";
/// leader 的代理标识：与 leader 会话标识刻意不同（身份层按这个区别校对 leader 指针）。
pub const LEADER_AGENT: &str = "leader-agent";
/// leader 在邮箱里的收件人名。
pub const LEADER_MAILBOX: &str = "leader";
/// 轮次等待的上限：足够宽松（几秒），只用来在对实现不满意时报错而不是挂住。
const ROUND_TIMEOUT: Duration = Duration::from_secs(2);
/// 轮次轮询间隔。
const ROUND_POLL: Duration = Duration::from_millis(2);

/// 一次成员生命周期测试用的装配；替身句柄与服务句柄共享同一份状态。
pub struct MemberHarness {
    /// 团队持久化装配：档案、邮箱与身份层都落在它的临时目录上。
    team: TeamHarness,
    /// 运行时替身：记录提交、脚本化终态与状态查询。
    pub runtime: FakeAgentRuntime,
    /// 会话替身：记录建会话参数、可脚本化"会话已存在"。
    pub session: FakeSession,
    /// 任务运行时替身：记录成员轮次的登记、结算与终止请求。
    pub tasks: FakeTaskRuntime,
    /// 生命周期层句柄；克隆共享同一份台账。
    layer: LifecycleLayer,
    /// 共享的成员台账：生命周期层与（装配方给的）关闭协调器拿到的是同一个实例。
    ledger: Arc<Mutex<MemberLedger>>,
    /// 域内取消信号：用例可以 `cancel` 它观察轮次是否随之收场。
    signal: CancellationToken,
    /// 任务历史层：结算后可直接读 JSONL。
    history: Arc<TaskHistoryLayer>,
}

impl Default for MemberHarness {
    /// 与 [`MemberHarness::new`] 相同。
    fn default() -> Self {
        Self::new()
    }
}

impl MemberHarness {
    /// 装配一份空的成员工作区：团队尚未建出，用例先调 [`MemberHarness::seed`]。
    ///
    /// 任务运行时默认可用：成员轮次因此真的登记一条任务，与"宿主装上了任务注册表"的生产形态
    /// 一致；覆盖降级路径的用例用 [`MemberHarness::with_tasks`] 注入不可用的替身。
    pub fn new() -> Self {
        Self::with_tasks(FakeTaskRuntime::available())
    }

    /// 用给定的任务运行时替身装配：`FakeTaskRuntime::disabled()` 覆盖"端口不可用"的降级路径。
    pub fn with_tasks(tasks: FakeTaskRuntime) -> Self {
        let team = TeamHarness::new();
        let runtime = FakeAgentRuntime::new();
        let session = FakeSession::new();
        let signal = CancellationToken::new();
        let runtime_service: Arc<AgentRuntimeService> =
            Arc::new(agent_runtime_service(runtime.clone()));
        let session_service: Arc<SessionService> = Arc::new(session_service(session.clone()));
        let task_runtime: Arc<dyn TaskRuntimePort> = Arc::new(tasks.clone());
        let ledger = Arc::new(Mutex::new(MemberLedger::new(
            signal.clone(),
            task_runtime.clone(),
        )));
        let history = Arc::new(TaskHistoryLayer::new(
            team.fs_service(),
            team.paths().clone(),
            signal.clone(),
        ));
        let layer = LifecycleLayer::new(
            runtime_service,
            session_service,
            team.archive_service(),
            team.mailbox_service(),
            Arc::new(team.identity()),
            ledger.clone(),
            task_runtime,
            TeamEventSink::disabled(),
            Arc::clone(&history),
        );
        Self {
            team,
            runtime,
            session,
            tasks,
            layer,
            ledger,
            signal,
            history,
        }
    }

    /// 任务历史层；结算后读 JSONL。
    pub fn history(&self) -> Arc<TaskHistoryLayer> {
        Arc::clone(&self.history)
    }

    /// 用同一组上游（档案、邮箱、身份、台账、任务运行时、代次信号）装配关闭协调器。
    ///
    /// 终止用例需要真实的派生路径与真实的终止路径共用一份台账：生命周期层登记出来的轮次必须
    /// 能被 `terminate` 取消，成员行里的 `task_id` 必须能被收敛链路读到来请求 `stop`。
    pub fn shutdown(&self) -> ShutdownCoordinator {
        ShutdownCoordinator::new(
            Arc::new(agent_runtime_service(self.runtime.clone())),
            Arc::new(session_service(self.session.clone())),
            self.team.archive_service(),
            self.team.mailbox_service(),
            Arc::new(self.team.identity()),
            self.ledger.clone(),
            Arc::new(self.tasks.clone()),
            self.signal.clone(),
            TeamEventSink::disabled(),
        )
    }

    /// 共享的成员台账句柄：装配方可以把同一个实例交给关闭协调器。
    pub fn ledger(&self) -> Arc<Mutex<MemberLedger>> {
        self.ledger.clone()
    }

    /// 生命周期层句柄（克隆；用例用它直接调 `mark_idle`/`mark_status`/`wake_leader`/`drain_rounds`）。
    pub fn layer(&self) -> LifecycleLayer {
        self.layer.clone()
    }

    /// 域内取消信号：取消它模拟"代次退出"，在途轮次应当随之收场。
    pub fn signal(&self) -> CancellationToken {
        self.signal.clone()
    }

    /// 会话元数据替身：失败路径的用例用它脚本化"会话已关闭"。
    pub fn team_meta(&self) -> super::fake_services::FakeSessionMeta {
        self.team.meta.clone()
    }

    /// 一份定稿的成员行：状态是"运行中"，标识、颜色、权限模式与模型都取固定值。
    ///
    /// 协调器（后续任务）负责分配这些值；本装配替它把"定稿"这一步做完。
    pub fn member(&self) -> Member {
        self.member_named(MEMBER, MEMBER_SESSION)
    }

    /// 第二个定稿成员：同一支团队的另一个成员（并发结算用）。
    pub fn second_member(&self) -> Member {
        self.member_named(SECOND_MEMBER, SECOND_MEMBER_SESSION)
    }

    /// 按名字与代理标识造一份成员行；颜色与权限模式等其余字段取固定值。
    pub fn member_named(&self, name: &str, member_agent_id: &str) -> Member {
        Member {
            member_id: format!("member-id-{name}"),
            name: name.to_owned(),
            member_agent_id: AgentId::from(member_agent_id),
            agent_type: Some("teammate".to_owned()),
            backend: TeamBackend::InProcess,
            cwd: PathBuf::from("/work"),
            initial_task: Some("explore the repository".to_owned()),
            model: Some(MemberModel::Specific {
                provider: "main".to_owned(),
                model: "model-x".to_owned(),
                reasoning_effort: Some("high".to_owned()),
            }),
            color: Some(MEMBER_COLOR.to_owned()),
            force_plan: false,
            status: MemberStatus::Running,
            permission_mode: Some("accept_edits".to_owned()),
            joined_at: Utc::now(),
            updated_at: Utc::now(),
            task_id: None,
            pre_plan_mode: None,
        }
    }

    /// 布置一支已建好的团队：档案（含一个在册成员）。
    ///
    /// 返回落盘后的档案（`revision = 0`），用例据此断言第一次状态迁移把版本推进到 1。
    pub async fn seed(&self) -> TeamManifest {
        self.seed_members(Some(SessionId::from(LEADER_SESSION)), vec![self.member()])
            .await
    }

    /// 与 [`MemberHarness::seed`] 相同，但档案里**没有** leader 会话（旧档案/建队未完成的形状）。
    ///
    /// 结算时"没有 leader 会话就不唤醒"的分支靠它覆盖。
    pub async fn seed_without_leader_session(&self) -> TeamManifest {
        self.seed_members(None, vec![self.member()]).await
    }

    /// 布置一支带两个在册成员的团队：并发结算"两个成员同一支团队"的用例用它。
    pub async fn seed_two_members(&self) -> TeamManifest {
        self.seed_members(
            Some(SessionId::from(LEADER_SESSION)),
            vec![self.member(), self.second_member()],
        )
        .await
    }

    /// 派生请求：调用方就是 leader 会话本身。
    pub fn request(&self) -> SpawnMember {
        self.request_for(self.member())
    }

    /// 指定成员的派生请求（团队与调用方仍取固定值）。
    pub fn request_for(&self, member: Member) -> SpawnMember {
        let task_prompt = member
            .initial_task
            .clone()
            .unwrap_or_else(|| "explore the repository".to_owned());
        SpawnMember {
            team_name: TEAM.to_owned(),
            member,
            task_prompt,
            caller_session: SessionId::from(LEADER_SESSION),
            caller_agent: AgentId::from(LEADER_AGENT),
        }
    }

    /// 受理一轮工作；调用方必须先把团队 `seed` 出来。
    pub async fn spawn(&self) -> Result<MemberInfo, AgentTeamError> {
        self.layer.spawn(self.request()).await
    }

    /// 为指定成员受理一轮工作。
    pub async fn spawn_member(&self, member: Member) -> Result<MemberInfo, AgentTeamError> {
        self.layer.spawn(self.request_for(member)).await
    }

    /// 一个成员当前活跃的轮次数。
    pub async fn rounds_of(&self, member_name: &str) -> u32 {
        self.layer.running_rounds(TEAM, member_name).await
    }

    /// [`MEMBER`] 当前活跃的轮次数。
    pub async fn rounds(&self) -> u32 {
        self.rounds_of(MEMBER).await
    }

    /// 等一个成员的活跃轮次数到达期望值；超时直接失败，避免用例挂在不确定的调度上。
    pub async fn wait_rounds_of(&self, member_name: &str, expected: u32) {
        let mut waited = Duration::ZERO;
        while waited < ROUND_TIMEOUT {
            if self.rounds_of(member_name).await == expected {
                return;
            }
            tokio::time::sleep(ROUND_POLL).await;
            waited += ROUND_POLL;
        }
        panic!(
            "the member ledger of {member_name} did not reach {expected} running rounds in time"
        );
    }

    /// 等 [`MEMBER`] 的活跃轮次数到达期望值。
    pub async fn wait_rounds(&self, expected: u32) {
        self.wait_rounds_of(MEMBER, expected).await;
    }

    /// 等派生进入 `run_agent`；配合 [`FakeAgentRuntime::hold_runs`] 把派生停在提交窗口里。
    pub async fn wait_run_entry(&self) {
        let mut waited = Duration::ZERO;
        while waited < ROUND_TIMEOUT {
            if self.runtime.run_entries() > 0 {
                return;
            }
            tokio::time::sleep(ROUND_POLL).await;
            waited += ROUND_POLL;
        }
        panic!("the member spawn never entered run_agent");
    }

    /// 放行被挂住的终态等待，并等到这一轮结算完（活跃轮次归零）。
    pub async fn settle(&self) {
        self.runtime.release_waits();
        self.wait_rounds(0).await;
    }

    /// 档案里 [`MEMBER`] 的行。
    pub async fn manifest_member(&self) -> Member {
        self.manifest_member_named(MEMBER).await
    }

    /// 档案里某个成员的行。
    pub async fn manifest_member_named(&self, member_name: &str) -> Member {
        self.archive_manifest()
            .await
            .members
            .into_iter()
            .find(|member| member.name == member_name)
            .expect("the member is on the roster")
    }

    /// 落盘后的团队档案。
    pub async fn archive_manifest(&self) -> TeamManifest {
        self.team
            .archive_service()
            .load(TEAM)
            .await
            .expect("the team archive is readable")
    }

    /// 由会话反查成员身份；没有指针时返回 `None`。
    ///
    /// 失败路径的用例用它断言"半成品成员的指针被撤掉了"。
    pub async fn resolve_identity(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<agent_team_contracts::team::Identity>, AgentTeamError> {
        self.team.identity().resolve(session_id).await
    }

    /// leader 邮箱里尚未读过的消息。
    pub async fn leader_mailbox(&self) -> Vec<MailboxEntry> {
        self.team
            .mailbox_service()
            .pending(TEAM, &SessionId::from(LEADER_SESSION), LEADER_MAILBOX, 10)
            .await
            .expect("the leader mailbox is readable")
    }

    /// 提交给 leader 会话的全部 `run_agent` 请求（唤醒就是其中一条）。
    pub fn leader_requests(&self) -> Vec<RunAgentRequest> {
        let leader = SessionId::from(LEADER_SESSION);
        self.runtime
            .requests()
            .into_iter()
            .filter(|request| request.session_id == leader)
            .collect()
    }

    /// 往 leader 邮箱写一条结构化协议消息（关闭请求、任务分派之类）。
    ///
    /// 唤醒判定只对普通汇报生效，协议消息因此是"邮箱非空但不该唤醒"的夹具。
    pub async fn write_protocol_message(&self, sender: &str, structured: StructuredMessage) {
        self.team
            .mailbox_service()
            .append(
                TEAM,
                LEADER_MAILBOX,
                sender,
                NewMailboxEntry {
                    sender: sender.to_owned(),
                    recipient: LEADER_MAILBOX.to_owned(),
                    body: None,
                    structured: Some(structured),
                    request_id: None,
                    expires_at: None,
                },
            )
            .await
            .expect("the leader mailbox accepts the protocol message");
    }

    /// 往 leader 邮箱写一条纯文本消息（成员对 leader 的普通发言）。
    pub async fn write_text_message(&self, sender: &str, body: &str) {
        self.team
            .mailbox_service()
            .append(
                TEAM,
                LEADER_MAILBOX,
                sender,
                NewMailboxEntry {
                    sender: sender.to_owned(),
                    recipient: LEADER_MAILBOX.to_owned(),
                    body: Some(body.to_owned()),
                    structured: None,
                    request_id: None,
                    expires_at: None,
                },
            )
            .await
            .expect("the leader mailbox accepts the text message");
    }

    /// leader 的冻结 `AgentOptions`：协调器（后续任务）本该在派生成员时提供它。
    ///
    /// 结算发生在后台任务里，拿不到调用方的局部变量，因此用例把它交给层（`set_leader_options`）。
    pub fn leader_options(&self) -> AgentOptions {
        self.leader_options_tagged(TEAM)
    }

    /// 带可区分标记的 leader 选项：`tag` 只写进名字与系统提示，供"多团队不能互相覆盖"的用例比较。
    pub fn leader_options_tagged(&self, tag: &str) -> AgentOptions {
        AgentOptions {
            agent_id: RuntimeAgentId::from(LEADER_AGENT),
            parent_agent_id: None,
            agent_name: format!("leader-{tag}"),
            agent_type: "general-purpose".to_owned(),
            // leader 不属于子代理形态，不写派发形态。
            agent_kind: None,
            system_prompt: format!("You lead the {tag} team."),
            extras: Default::default(),
            source: "primary".to_owned(),
            presenter: AgentPresenter {
                model: Some(ModelRef::new("main", "model-x")),
                ..AgentPresenter::default()
            },
        }
    }

    /// 把 [`TEAM`] 的 leader 冻结选项交给层：没有它时结算不唤醒 leader。
    pub fn set_leader_options(&self) {
        self.layer.set_leader_options(TEAM, self.leader_options());
    }

    /// 把某个团队的 leader 冻结选项交给层（多团队的用例用它验证槽位按团队名索引）。
    pub fn set_leader_options_for(&self, team_name: &str, tag: &str) {
        self.layer
            .set_leader_options(team_name, self.leader_options_tagged(tag));
    }

    /// 脚本化 leader 的对外状态（唤醒判定读的就是它）。
    pub fn script_leader_status(&self, status: VisibilityStatus) {
        self.runtime.script_status(status);
    }

    /// 默认用量：一次模型请求、两条工具调用。
    pub fn default_usage() -> UsageSummary {
        super::fake_services::default_usage()
    }

    /// 布置档案（可选带 leader 会话）。
    ///
    /// **不写 leader 的归属指针**（裁决 96）：唤醒从档案读 leader 会话，指针只服务成员身份。这里
    /// 因此是"只有档案"的最简装配——唤醒可达本身就是回归断言。
    async fn seed_members(
        &self,
        leader_session: Option<SessionId>,
        members: Vec<Member>,
    ) -> TeamManifest {
        let mut manifest = self.team.manifest(TEAM, 0);
        manifest.leader_id = AgentId::from(LEADER_AGENT);
        manifest.leader_session = leader_session;
        manifest.members = members;
        self.team
            .archive_service()
            .save(manifest, 0)
            .await
            .expect("the temporary directory accepts the manifest")
    }
}
