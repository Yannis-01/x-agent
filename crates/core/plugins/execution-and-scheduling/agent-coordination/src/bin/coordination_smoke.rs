//! `coordination-smoke`：协同插件的真实运行冒烟工具（仅用于手工冒烟）。
//!
//! 本可执行体在一个**真实进程**里跑完整条链路：Cordis 运行时 → 上游服务 → 插件装配 → 四个
//! 工具的真实调用（`ToolRuntimeService::prepare` → `invoke`）→ 团队成员轮次 → 磁盘上的团队
//! 档案与邮箱 → 代次退出。每一步都把观察到的值打印出来，全部通过才以 0 退出。
//!
//! 上游服务用 [`smoke_services`] 里的最小内存实现（不复用 `tests/support`，理由见该模块文档）。
//! 它们刻意**不**模拟真实实现的调度、并发与故障注入：冒烟回答的是"这条链路能跑通吗、留下了
//! 什么可观察的证据"，单元与集成测试回答的是"每种边界都怎么处理"。
//!
//! 运行：
//!
//! ```text
//! cargo run -p codeagent-plugin-agent-coordination --bin coordination-smoke
//! ```
//!
//! 环境变量：
//!
//! - `COORDINATION_SMOKE_KEEP`：置位时保留临时目录并打印路径，便于事后检查 `team.json` 与邮箱
//!   分片；不置位时在退出前删除。
//!
//! 临时目录固定在系统临时目录下的 `coordination-smoke-<pid>`，同时作为 `teams_root` 与文件系统
//! 服务的基准目录：团队档案、邮箱分片与存储写入都落在它的真实磁盘上。

#[path = "coordination_smoke/smoke_services.rs"]
mod smoke_services;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use agent_coordination_contracts::AgentCoordinationService;
use agent_coordination_contracts::team::{MemberDetail, TeamSummary};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    Context, FiberHandle, FiberState, PreparedPlugin, Runtime, Service, ServiceVisibility,
};
use core_contracts::{AgentId, CallContext, RequestId, SessionId, SubjectId, ToolCallId, TraceId};
use serde_json::{Value, json};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolGateway, ToolInvocationResult,
    ToolName, ToolOutcome, ToolPreparation, ToolRuntimeService,
};

use codeagent_plugin_agent_coordination::{
    AgentCoordinationConfig, AgentCoordinationPlugin, GateSettings,
};

use smoke_services::{
    SmokeAgentRuntime, SmokeCatalog, SmokeFeatureFlags, SmokeFileStore, SmokeSession,
    SmokeSessionMeta, SmokeStorage, SmokeToolRuntime,
};

/// 冒烟用的 Cordis 服务提供者：把一个已构造的服务实例发布到当前上下文。
///
/// 它只表达"宿主已经装好这个服务"这一件事；没有代次语义，也没有状态。放在这里而不是
/// [`smoke_services`]：它是装配机制的一部分，不是某个上游服务的替身。
pub struct Provides<S: cordis_plugin_sdk::Service> {
    /// 要发布的服务实例。
    value: Arc<S>,
}

impl<S: cordis_plugin_sdk::Service> Provides<S> {
    /// 用给定实例构造提供者。
    pub fn new(value: Arc<S>) -> Self {
        Self { value }
    }
}

impl<S: cordis_plugin_sdk::Service> cordis_plugin_sdk::Plugin for Provides<S> {
    /// 没有可序列化的配置。
    type Config = ();
    /// 没有输入。
    type Input = ();
    /// 准备阶段不会失败。
    type PrepareError = std::io::Error;
    /// 发布失败只可能是槽位已被占用。
    type ApplyError = std::io::Error;

    /// 服务名只用于诊断。
    fn name(&self) -> &str {
        S::NAME
    }

    /// 没有输入需要校验。
    fn prepare(&self, _config: ()) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    /// 提供者不依赖别的服务。
    fn inject(&self, _input: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }

    /// 发布服务实例。
    async fn apply(
        &self,
        context: cordis_plugin_sdk::PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .provide(self.value.clone())
            .map(|_| ())
            .map_err(|_| std::io::Error::other("the smoke provider could not publish its service"))
    }
}

/// 冒烟用的团队名。
const TEAM: &str = "smoke-team";
/// 冒烟用的成员名。
const MEMBER: &str = "explorer";
/// leader 的邮箱名：成员结算后的 idle 汇报写到这里。
const LEADER_MAILBOX: &str = "leader";
/// leader 会话标识：工具调用的可信上下文与团队归属都用它。
const LEADER_SESSION: &str = "smoke-session";
/// leader 代理标识。
const LEADER_AGENT: &str = "smoke-lead";
/// 保留临时目录的环境变量。
const KEEP_VARIABLE: &str = "COORDINATION_SMOKE_KEEP";
/// 等待成员轮次收场与代次退出的上限：足够宽松，只在实现卡住时报错。
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);
/// 等待轮询间隔。
const WAIT_POLL: Duration = Duration::from_millis(10);
/// 工具调用编号：一次进程内单调递增，让每次调用的标识互不相同。
static CALL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 冒烟里的失败：带上步骤名，便于在结论行里定位。
struct StepFailure {
    /// 失败的步骤名。
    step: &'static str,
    /// 失败原因。
    error: SmokeError,
}

/// 冒烟链路的错误类型；所有上游错误都压成这一种，退出时只打印一句。
type SmokeError = Box<dyn std::error::Error + Send + Sync>;

/// 把一句固定说明变成冒烟错误。
fn fail(message: impl Into<String>) -> SmokeError {
    message.into().into()
}

/// 打印一个通过的步骤并计数；失败时立即带着步骤名返回。
macro_rules! run_step {
    ($steps:ident, $name:expr, $future:expr) => {
        match $future.await {
            Ok(observations) => {
                println!("[ok] {:<16} {}", $name, observations);
                $steps += 1;
            }
            Err(error) => return Err(StepFailure { step: $name, error }),
        }
    };
}

/// 一步步跑完冒烟；返回成功的步骤数。
async fn run(directory: &Path) -> Result<usize, StepFailure> {
    let mut steps = 0usize;
    let smoke = Smoke::mount(directory.to_path_buf())
        .await
        .map_err(|error| StepFailure {
            step: "mount",
            error,
        })?;
    println!(
        "[ok] {:<16} registered_tools={:?} all_enabled={} teams_root={}",
        "mount",
        smoke.tools.registered_names(),
        smoke.tools.all_enabled(),
        smoke.directory.display()
    );
    steps += 1;
    run_step!(steps, "TeamCreate", smoke.step_create_team());
    run_step!(steps, "Agent(member)", smoke.step_create_member());
    run_step!(steps, "SendMessage", smoke.step_send_message());
    // 成员轮次先收场：同步子代理的受理会占用同一个运行时替身的计数，排在它前面会掩盖唤醒。
    run_step!(steps, "member-round", smoke.step_member_round());
    run_step!(steps, "Agent(sync)", smoke.step_sync_dispatch());
    run_step!(steps, "disk-evidence", smoke.step_disk_evidence());
    run_step!(steps, "dispose", smoke.step_dispose());
    Ok(steps)
}

/// 一次冒烟装配：Cordis 运行时、临时目录、被挂载的插件代次与工具运行时句柄。
struct Smoke {
    /// 同时作为 `teams_root` 与文件系统基准目录的临时目录。
    directory: PathBuf,
    /// Cordis 运行时；必须整段存活，因此只持有、不读取。
    _runtime: Runtime,
    /// 根上下文：服务反射与业务调用都经它。
    context: Context,
    /// 被挂载插件的代次句柄。
    fiber: FiberHandle,
    /// 宿主铸造的工具授权：调用方与访问策略都来自它。
    authority: Arc<ToolAuthority>,
    /// 工具运行时服务句柄（装配拿到的那一份）。
    tool_runtime: Arc<ToolRuntimeService>,
    /// 工具运行时后端：宿主要注销的名单从它这里观察。
    tools: SmokeToolRuntime,
    /// 代理运行时替身：记录受理过的提交。
    agent: SmokeAgentRuntime,
}

impl Smoke {
    /// 建临时目录、挂载七个必需服务与特性开关，再挂上被测插件。
    async fn mount(directory: PathBuf) -> Result<Self, SmokeError> {
        std::fs::create_dir_all(&directory)
            .map_err(|error| fail(format!("the smoke directory could not be created: {error}")))?;
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        let tools = SmokeToolRuntime::default();
        let tool_runtime = smoke_services::tool_runtime_service(tools.clone());
        let agent = SmokeAgentRuntime::default();
        // 七个必需服务。
        mount_service(&context, tool_runtime.clone()).await?;
        mount_service(
            &context,
            smoke_services::agent_runtime_service(agent.clone()),
        )
        .await?;
        mount_service(
            &context,
            smoke_services::session_service(SmokeSession::default()),
        )
        .await?;
        mount_service(
            &context,
            smoke_services::session_meta_service(SmokeSessionMeta::default()),
        )
        .await?;
        mount_service(
            &context,
            smoke_services::catalogue_service(SmokeCatalog::default()),
        )
        .await?;
        mount_service(
            &context,
            smoke_services::file_system_service(SmokeFileStore::new(directory.clone())),
        )
        .await?;
        mount_service(&context, smoke_services::storage_service(SmokeStorage)).await?;
        // 可选服务：团队开关（`team.enabled = true`）。
        mount_service(
            &context,
            smoke_services::feature_flags_service(SmokeFeatureFlags::new()),
        )
        .await?;
        // 被测插件。
        let authority = Arc::new(ToolAuthority::new());
        let config = AgentCoordinationConfig {
            tool_authority: Arc::clone(&authority),
            teams_root: directory.clone(),
            gates: GateSettings::from_pairs(&[]),
        };
        let prepared = PreparedPlugin::prepare(AgentCoordinationPlugin, config)
            .map_err(|error| fail(format!("the plugin could not be prepared: {error}")))?;
        let fiber = context
            .spawn(prepared)
            .await
            .map_err(|error| fail(format!("the plugin could not be mounted: {error}")))?;
        let state = fiber.state().state;
        if state != FiberState::Active {
            return Err(fail(format!(
                "the coordination plugin is {state:?} after assembly instead of Active"
            )));
        }
        // 装配产物本身就是断言对象：缺一个工具或停用一个工具，冒烟都必须当场失败，而不是等到
        // 某次调用报 `NotFound`。
        let registered = tools.registered_names();
        let expected = ["Agent", "TeamCreate", "TeamDelete", "SendMessage"];
        if registered != expected {
            return Err(fail(format!(
                "the assembly registered {registered:?}, expected {expected:?}"
            )));
        }
        if !tools.all_enabled() {
            return Err(fail("the assembly registered a disabled coordination tool"));
        }
        Ok(Self {
            directory,
            _runtime: runtime,
            context,
            fiber,
            authority,
            tool_runtime,
            tools,
            agent,
        })
    }

    /// 一次工具调用的可信上下文：调用方与访问策略都来自装配用的根范围。
    fn call_context(&self) -> Result<ToolCallContext, SmokeError> {
        let trusted = self
            .authority
            .caller(
                AgentId::from(LEADER_AGENT),
                SessionId::from(LEADER_SESSION),
                Vec::new(),
            )
            .map_err(|error| fail(format!("the smoke caller could not be minted: {error}")))?;
        let policy = ToolAccessPolicy::new(
            trusted,
            self.authority.root_scope(),
            None::<BTreeSet<ToolName>>,
            BTreeSet::new(),
        )
        .map_err(|error| fail(format!("the smoke access policy is invalid: {error}")))?;
        let mut request = CallContext::new(
            RequestId::new(format!(
                "smoke-request-{}",
                CALL_SEQUENCE.fetch_add(1, Ordering::SeqCst)
            )),
            TraceId::new("smoke-trace"),
            Instant::now() + Duration::from_secs(60),
            SubjectId::from("coordination-smoke"),
        );
        request.session_id = Some(SessionId::from(LEADER_SESSION));
        ToolCallContext::new(request, policy)
            .map_err(|error| fail(format!("the smoke call context is invalid: {error}")))
    }

    /// 走真实工具链路：准备 → 调用 → 取结构化载荷。
    async fn call_tool(&self, name: &'static str, arguments: Value) -> Result<Value, SmokeError> {
        let call = ToolCall {
            call_id: ToolCallId::new(format!(
                "smoke-call-{}",
                CALL_SEQUENCE.fetch_add(1, Ordering::SeqCst)
            )),
            name: ToolName::new(name)
                .map_err(|error| fail(format!("the tool name {name} is invalid: {error}")))?,
            arguments,
        };
        let prepared = self
            .tool_runtime
            .prepare(call, self.call_context()?)
            .await
            .map_err(|error| {
                fail(format!(
                    "the tool runtime could not prepare {name}: {error}"
                ))
            })?;
        let prepared = match prepared {
            ToolPreparation::Ready(prepared) => prepared,
            ToolPreparation::Finished(result) => return outcome_payload(&result),
        };
        let result =
            self.tool_runtime.invoke(prepared).await.map_err(|error| {
                fail(format!("the tool runtime could not invoke {name}: {error}"))
            })?;
        outcome_payload(&result)
    }

    /// 发布后的协同服务槽；被注销后为 `None`。
    fn published(&self) -> Result<Option<Arc<AgentCoordinationService>>, SmokeError> {
        self.context
            .reflect()
            .get::<AgentCoordinationService>(ServiceVisibility::Published)
            .map_err(|error| fail(format!("the service reflection lookup failed: {error}")))
    }

    /// 经发布的服务列团队：走 `ServiceRef::call_async`，与会话/宿主看到的是同一代服务。
    async fn list_teams(&self) -> Result<Vec<TeamSummary>, SmokeError> {
        let reference = self
            .context
            .get::<AgentCoordinationService>()
            .map_err(|error| {
                fail(format!(
                    "the coordination service is not reachable: {error}"
                ))
            })?;
        let session = SessionId::from(LEADER_SESSION);
        reference
            .call_async(
                move |service, _caller| async move { service.team.list_teams(&session).await },
            )
            .await
            .map_err(|error| fail(format!("the team list call could not be admitted: {error}")))?
            .map_err(|error| fail(format!("the team list failed: {error}")))
    }

    /// 经发布的服务查一个成员的详情。
    async fn member_detail(&self) -> Result<MemberDetail, SmokeError> {
        let reference = self
            .context
            .get::<AgentCoordinationService>()
            .map_err(|error| {
                fail(format!(
                    "the coordination service is not reachable: {error}"
                ))
            })?;
        reference
            .call_async(move |service, _caller| async move {
                service.team.get_member_detail(TEAM, MEMBER).await
            })
            .await
            .map_err(|error| {
                fail(format!(
                    "the member detail call could not be admitted: {error}"
                ))
            })?
            .map_err(|error| fail(format!("the member detail failed: {error}")))
    }

    /// 第 1 步：`TeamCreate` 建队，返回实际团队名与档案版本。
    ///
    /// 唤醒的 leader 会话由团队档案给出（裁决 96），因此这一步**不写任何归属指针**：冒烟断言的
    /// 正是"只有档案时唤醒也可达"。
    async fn step_create_team(&self) -> Result<String, SmokeError> {
        let payload = self
            .call_tool("TeamCreate", json!({ "name": TEAM }))
            .await?;
        let team_name = payload["team_name"]
            .as_str()
            .ok_or_else(|| fail("TeamCreate returned no team_name"))?;
        let revision = payload["revision"]
            .as_u64()
            .ok_or_else(|| fail("TeamCreate returned no revision"))?;
        if team_name != TEAM {
            return Err(fail(format!(
                "the actual team name is {team_name}, expected {TEAM}"
            )));
        }
        // 新建档案的版本从 0 开始（设计约定），因此这里只记录、不假定一个下界；成员入册之后
        // 版本必须已经递增，那一条由磁盘证据步骤检验。
        Ok(format!("team_name={team_name} revision={revision}"))
    }

    /// 第 2 步：`Agent` 的团队分支派生一个成员。
    async fn step_create_member(&self) -> Result<String, SmokeError> {
        let payload = self
            .call_tool(
                "Agent",
                json!({
                    "description": "member",
                    "prompt": "say hi",
                    "team_name": TEAM,
                    "member_name": MEMBER
                }),
            )
            .await?;
        let form = payload["form"]
            .as_str()
            .ok_or_else(|| fail("the member creation returned no form"))?;
        if form != "member" {
            return Err(fail(format!(
                "the member creation reported the form {form}, expected member"
            )));
        }
        let member_agent_id = payload["member_agent_id"]
            .as_str()
            .ok_or_else(|| fail("the member creation returned no member_agent_id"))?;
        if member_agent_id.is_empty() {
            return Err(fail("the member agent id is empty"));
        }
        let color = payload["color"]
            .as_str()
            .ok_or_else(|| fail("the member creation returned no color"))?;
        Ok(format!(
            "member_agent_id={member_agent_id} color={color} form={form}"
        ))
    }

    /// 第 3 步：`SendMessage` 给成员投一条纯文本消息。
    async fn step_send_message(&self) -> Result<String, SmokeError> {
        let payload = self
            .call_tool(
                "SendMessage",
                json!({
                    "team_name": TEAM,
                    "recipient": MEMBER,
                    "message": "hello"
                }),
            )
            .await?;
        if payload["success"].as_bool() != Some(true) {
            return Err(fail(format!("the delivery was not confirmed: {payload}")));
        }
        let recipient = payload["recipient_name"]
            .as_str()
            .ok_or_else(|| fail("the delivery returned no recipient_name"))?;
        if recipient != MEMBER {
            return Err(fail(format!(
                "the actual recipient is {recipient}, expected {MEMBER}"
            )));
        }
        Ok(format!("recipient_name={recipient} success=true"))
    }

    /// 第 4 步：等成员第一轮结算，再经服务端口读名册投影、idle 汇报与 **leader 唤醒**。
    ///
    /// 同步子代理的派发排在**这一步之后**（见 `run`）：它的受理同样落在运行时替身上，先跑会把
    /// 这里的按会话计数搅在一起——过去那个"总受理数 ≥ 2"的断言就是这么假阳性的。
    async fn step_member_round(&self) -> Result<String, SmokeError> {
        let deadline = Instant::now() + WAIT_TIMEOUT;
        // 只把"在途轮次归零"当停机条件：成员状态来自替身运行时，恒为 Idle，拿它做断言是空的
        // （名册状态由同一个步骤里的 `idle_count` 断言，磁盘档案则由下一步检验）。
        let detail = loop {
            let detail = self.member_detail().await?;
            if detail.running_rounds == 0 {
                break detail;
            }
            if Instant::now() >= deadline {
                return Err(fail(format!(
                    "the member round did not settle within {WAIT_TIMEOUT:?}: running_rounds={}",
                    detail.running_rounds
                )));
            }
            tokio::time::sleep(WAIT_POLL).await;
        };
        let teams = self.list_teams().await?;
        let summary = teams
            .first()
            .ok_or_else(|| fail("the team disappeared from the team list"))?;
        if teams.len() != 1 {
            return Err(fail(format!(
                "the leader sees {} teams, expected exactly one",
                teams.len()
            )));
        }
        // 名册投影来自团队档案（不是运行时替身）：这里的 idle 计数才是真的状态断言。
        if summary.member_count != 1 || summary.idle_count != 1 {
            return Err(fail(format!("the roster projection is off: {summary:?}")));
        }
        // 两次受理、分属两个会话：成员首轮落在成员会话上，结算后的唤醒落在 leader 会话上。
        let member_session = SessionId::from(detail.member.member_agent_id.as_str().to_owned());
        let member_requests = self.agent.request_count_for(&member_session);
        if member_requests != 1 {
            return Err(fail(format!(
                "the member session accepted {member_requests} submissions, expected exactly its first round"
            )));
        }
        let leader_wakes = self.agent.wake_count(&SessionId::from(LEADER_SESSION));
        if leader_wakes < 1 {
            return Err(fail(format!(
                "the idle leader was woken {leader_wakes} times, expected at least one steer submission after the settle"
            )));
        }
        let reports = shard_lines(&self.directory, LEADER_MAILBOX, MEMBER)?;
        let idle_reports = reports
            .iter()
            .filter(|line| line.contains(r#""type":"idle_report""#))
            .count();
        if idle_reports < 1 {
            return Err(fail(format!(
                "the leader mailbox holds no idle_report (shard lines: {reports:?})"
            )));
        }
        Ok(format!(
            "member_status={:?} running_rounds={} teams=[{} members, {} running, {} idle] member_requests={member_requests} leader_wakes={leader_wakes} idle_reports={idle_reports}",
            detail.status,
            detail.running_rounds,
            summary.member_count,
            summary.running_count,
            summary.idle_count
        ))
    }

    /// 第 5 步：不带团队参数的 `Agent` 走普通同步派发；按它**自己的子会话**计数。
    async fn step_sync_dispatch(&self) -> Result<String, SmokeError> {
        let payload = self
            .call_tool(
                "Agent",
                json!({
                    "description": "sync",
                    "prompt": "do work",
                    "subagent_type": "reviewer"
                }),
            )
            .await?;
        let form = payload["form"]
            .as_str()
            .ok_or_else(|| fail("the synchronous dispatch returned no form"))?;
        if form != "sync" {
            return Err(fail(format!(
                "the dispatch reported the form {form}, expected sync"
            )));
        }
        let agent_id = payload["agent_id"]
            .as_str()
            .ok_or_else(|| fail("the synchronous dispatch returned no agent_id"))?;
        if agent_id.is_empty() {
            return Err(fail("the synchronous subagent id is empty"));
        }
        let content = payload["content"]
            .as_str()
            .ok_or_else(|| fail("the synchronous dispatch returned no content"))?;
        if content != "smoke reply: do work" {
            return Err(fail(format!(
                "the synchronous reply is {content:?}, expected the scripted reply"
            )));
        }
        // 同步子代理的提交落在它自己的子会话上，与成员/leader 的计数互不影响。
        let agent_requests = self
            .agent
            .request_count_for(&SessionId::from(agent_id.to_owned()));
        if agent_requests != 1 {
            return Err(fail(format!(
                "the synchronous subagent session accepted {agent_requests} submissions, expected exactly one"
            )));
        }
        Ok(format!(
            "agent_id={agent_id} form={form} content={content} agent_requests={agent_requests}"
        ))
    }

    /// 第 6 步：直接读磁盘证据——档案的团队/leader/成员状态与邮箱分片的正文。
    async fn step_disk_evidence(&self) -> Result<String, SmokeError> {
        let manifest = self.directory.join(TEAM).join("team.json");
        let text = std::fs::read_to_string(&manifest).map_err(|error| {
            fail(format!(
                "the team archive {} could not be read: {error}",
                manifest.display()
            ))
        })?;
        let size = std::fs::metadata(&manifest)
            .map_err(|error| fail(format!("the team archive metadata failed: {error}")))?
            .len();
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|error| fail(format!("the team archive is not valid JSON: {error}")))?;
        if parsed["name"].as_str() != Some(TEAM) {
            return Err(fail(format!(
                "the archive records the team name {:?}, expected {TEAM}",
                parsed["name"]
            )));
        }
        let leader_session = parsed["leader_session"]
            .as_str()
            .ok_or_else(|| fail("the team archive records no leader session"))?;
        if leader_session != LEADER_SESSION {
            return Err(fail(format!(
                "the archive records the leader session {leader_session}, expected {LEADER_SESSION}"
            )));
        }
        let revision = parsed["revision"]
            .as_u64()
            .ok_or_else(|| fail("the team archive carries no revision"))?;
        // 建队写入 0，成员入册与首轮结算各自递增一次；磁盘上至少是 2，0 说明成员没有落盘。
        if revision < 2 {
            return Err(fail(format!(
                "the persisted revision is {revision}, expected at least 2 after the member round"
            )));
        }
        let members = parsed["members"]
            .as_array()
            .ok_or_else(|| fail("the team archive carries no member list"))?;
        if members.len() != 1 {
            return Err(fail(format!(
                "the team archive records {} members, expected one",
                members.len()
            )));
        }
        let member_name = members[0]["name"]
            .as_str()
            .ok_or_else(|| fail("the archived member carries no name"))?;
        let member_status = members[0]["status"]
            .as_str()
            .ok_or_else(|| fail("the archived member carries no status"))?;
        if member_name != MEMBER {
            return Err(fail(format!(
                "the archived member is {member_name}, expected {MEMBER}"
            )));
        }
        if member_status != "idle" {
            return Err(fail(format!(
                "the archived member status is {member_status}, expected idle"
            )));
        }
        let lines = shard_lines(&self.directory, MEMBER, "user")?;
        if lines.len() != 1 {
            return Err(fail(format!(
                "the user shard of {MEMBER} holds {} lines, expected exactly the message",
                lines.len()
            )));
        }
        let entry: Value = serde_json::from_str(&lines[0])
            .map_err(|error| fail(format!("the mailbox entry is not valid JSON: {error}")))?;
        if entry["sender"].as_str() != Some("user")
            || entry["recipient"].as_str() != Some(MEMBER)
            || entry["body"].as_str() != Some("hello")
        {
            return Err(fail(format!(
                "the mailbox entry is not the expected user -> {MEMBER} message: {entry}"
            )));
        }
        let sequence = entry["seq"].as_u64().unwrap_or(0);
        Ok(format!(
            "team.json bytes={size} revision={revision} members=1 leader_session={leader_session} member={member_name}:{member_status}; mailbox/{MEMBER}/user.jsonl lines=1 seq={sequence} sender=user body=hello"
        ))
    }

    /// 第 7 步：代次退出，服务槽与工具名册都必须收干净。
    async fn step_dispose(&self) -> Result<String, SmokeError> {
        let published_before = self.published()?.is_some();
        let tools_before = self.tools.active_names();
        self.fiber
            .dispose()
            .await
            .map_err(|error| fail(format!("the plugin could not be disposed: {error}")))?;
        let published_after = self.published()?.is_some();
        let tools_after = self.tools.active_names();
        if !published_before {
            return Err(fail("the service slot was not published before dispose"));
        }
        if published_after {
            return Err(fail("the service slot is still published after dispose"));
        }
        if !tools_after.is_empty() {
            return Err(fail(format!(
                "the tool catalogue still holds {tools_after:?} after dispose"
            )));
        }
        Ok(format!(
            "published_before={published_before} published_after={published_after} tools_before={tools_before:?} tools_after={tools_after:?} agent_requests={}",
            self.agent.request_count()
        ))
    }
}

/// 挂载一个服务提供者并确认它进入活动状态。
async fn mount_service<S: Service>(context: &Context, value: Arc<S>) -> Result<(), SmokeError> {
    let prepared = PreparedPlugin::prepare(Provides::new(value), ()).map_err(|error| {
        fail(format!(
            "the {} provider could not be prepared: {error}",
            S::NAME
        ))
    })?;
    let fiber = context.spawn(prepared).await.map_err(|error| {
        fail(format!(
            "the {} provider could not be mounted: {error}",
            S::NAME
        ))
    })?;
    let state = fiber.state().state;
    if state != FiberState::Active {
        return Err(fail(format!(
            "the {} provider is {state:?} instead of Active",
            S::NAME
        )));
    }
    Ok(())
}

/// 把工具结果投影成载荷：成功取结构化值，拒绝与失败都转成可读错误。
fn outcome_payload(result: &ToolInvocationResult) -> Result<Value, SmokeError> {
    match result.outcome() {
        Ok(ToolOutcome::Completed(tool_result)) => tool_result
            .structured
            .clone()
            .ok_or_else(|| fail("the tool returned no structured payload")),
        Ok(ToolOutcome::Denied { reason, code }) => Err(fail(format!(
            "the tool denied the call: {reason} (code: {})",
            code.as_deref().unwrap_or("<none>")
        ))),
        Err(error) => Err(fail(format!("the tool call failed: {error}"))),
    }
}

/// 读一个邮箱分片的非空行：`{root}/<team>/mailbox/<recipient>/<sender>.jsonl`。
///
/// 分片必须已经存在：冒烟正是在验证"这一步真的落盘了"，把缺失当成空列表会让断言失去意义。
fn shard_lines(root: &Path, recipient: &str, sender: &str) -> Result<Vec<String>, SmokeError> {
    let path = root
        .join(TEAM)
        .join("mailbox")
        .join(recipient)
        .join(format!("{sender}.jsonl"));
    let text = std::fs::read_to_string(&path).map_err(|error| {
        fail(format!(
            "the mailbox shard {} could not be read: {error}",
            path.display()
        ))
    })?;
    Ok(text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect())
}

/// 临时目录清理：不在 `COORDINATION_SMOKE_KEEP` 下才删除。
struct Cleanup {
    /// 冒烟临时目录。
    directory: PathBuf,
    /// 是否保留目录。
    keep: bool,
}

impl Cleanup {
    /// 按开关删除或保留目录；删除失败只提示，不影响退出码。
    fn finish(&self) {
        if self.keep {
            println!("[keep] {}", self.directory.display());
            return;
        }
        match std::fs::remove_dir_all(&self.directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => println!(
                "[warn] the smoke directory {} could not be removed: {error}",
                self.directory.display()
            ),
        }
    }
}

/// 入口：装配并跑完所有步骤，最后打印结论行。
#[tokio::main]
async fn main() -> ExitCode {
    let keep = std::env::var_os(KEEP_VARIABLE).is_some();
    // pid 会被复用：再拼一个 uuid，避免上一次被杀掉的运行留下的目录让 `create_dir_all` 或
    // "邮箱至少有 1 行"这类断言命中旧证据。
    let directory = std::env::temp_dir().join(format!(
        "coordination-smoke-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let cleanup = Cleanup {
        directory: directory.clone(),
        keep,
    };
    let outcome = run(&directory).await;
    cleanup.finish();
    match outcome {
        Ok(steps) => {
            println!("[done] {steps} steps");
            ExitCode::SUCCESS
        }
        Err(failure) => {
            println!("[failed] {}: {}", failure.step, failure.error);
            ExitCode::FAILURE
        }
    }
}
