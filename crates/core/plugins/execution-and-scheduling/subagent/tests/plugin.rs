//! 插件装配集成用例：真实 Cordis 运行时 + 真实插件，宿主服务换成内存替身。
//!
//! 覆盖：服务槽发布、两个工具的注册面与清理顺序、必需依赖缺席的行为、经工具运行时的真实
//! 派发、任务注册表接缝（替身与真实 `task-jobs` 插件两档）、进度上报与取消融合、代次退出。
//!
//! 拆分备注（2026-12-16）：原合并套件中的团队用例（开关三形态、成员轮次、附件注入、
//! 团队事件、会话收尾、孤儿回收）随 `agent_team` 插件迁移；跨插件用例（同目录挂两个
//! 插件）由 `agent-team` 的 `tests/plugin.rs` 以 dev-dependency 挂本插件覆盖。
//!
//! 替身会话把数据根指向临时目录下的 `projects/`：子代理元数据与派发台账按生产口径落在
//! 父会话数据目录的 `subagents/` 下。

mod support;

use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::{RunId, ToolResult, VisibilityStatus};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    self as ev, BlockLocation, EventEnvelope, LoopStageEvent, ToolCallCompleted,
    ToolCallCompletedEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use codeagent_plugin_task_jobs::plugin::jobs::{TaskJobsPlugin, TaskJobsPluginConfig};
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    Context, Event as _, EventRouting, FiberHandle, FiberState, PreparedPlugin, Runtime, Service,
    ServiceVisibility,
};
use core_contracts::{
    AgentId, CallContext, RequestId, SessionId, SubjectId, ToolCallId, TraceId, TurnId,
};
use fs_contracts::FileSystemService;
use permission_contracts::{
    DecisionRewriteCall, DecisionRewriteValue, PermissionDecisionRewriteEvent,
    PermissionDecisionRewriteRequest, PermissionExemptRegistration, PermissionExemptToolsService,
};
use serde_json::{Value, json};
use subagent_contracts::SubagentMetadataService;
use subagent_contracts::SubagentService;
use subagent_contracts::subagent::SubagentStatus;
use subagent_management_contracts::{
    AgentConfig, AgentDefinition, AgentPermissionMode, AgentSource, SubagentCatalogService,
};
use task_jobs_contracts::services::TaskJobsService;
use task_jobs_contracts::{
    JobEvent, JobEventType, JobId, JobKind, JobStatus, OutputMode, StopCause, StopResult,
    Termination,
};
use tempfile::TempDir;
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolGateway, ToolName, ToolOutcome,
    ToolPreparation, ToolRuntimeService,
};

use codeagent_plugin_subagent::{GateSettings, SubagentConfig, SubagentPlugin};

use support::cordis::{Provides, ProvidesEmpty};
use support::fake_http::{FakeHttpServer, http_service};
use support::fake_services::{
    DiskFileStore, FakeAgentRuntime, FakeCatalog, FakeSession, FakeToolRuntime,
    agent_runtime_service, catalogue_service, session_service, tool_runtime_service,
};
use support::fake_task_jobs::FakeTaskJobs;

/// 用例里的父会话标识。
const LEADER_SESSION: &str = "parent-session";
/// 用例里的父代理标识。
const LEADER_AGENT: &str = "lead";
/// 不属于本用例的会话标识。
const OTHER_SESSION: &str = "other-session";
/// 轮次/状态等待的上限：足够宽松，只用来在对实现不满意时报错而不是挂住。
const WAIT_TIMEOUT: Duration = Duration::from_secs(5);
/// 轮次/状态轮询间隔。
const WAIT_POLL: Duration = Duration::from_millis(5);

/// 一次 Cordis 装配：替身、临时目录与被挂载的插件。
///
/// `new()` 只准备替身（不碰 Cordis）；[`PluginHarness::mount`] 在 tokio 上下文里创建运行时、挂载
/// 服务提供者与被测插件。用例在这两步之间调整"宿主能力"（缺哪个服务、注册表挂哪一档）。
struct PluginHarness {
    /// 工具运行时替身：记录登记、注销、排空与调用。
    tools: FakeToolRuntime,
    /// 代理运行时替身：记录受理、等待与中断/释放。
    agent: FakeAgentRuntime,
    /// 会话替身：记录建会话参数。
    session: FakeSession,
    /// 代理定义目录替身：提供 `reviewer` 定义。
    catalog: FakeCatalog,
    /// 直连磁盘的文件系统替身：派发台账与元数据都落在临时目录上。
    fs: DiskFileStore,
    /// 任务注册表替身：脚本化登记结果与启动闭包给出的输出位置。
    task_jobs: FakeTaskJobs,
    /// 任务注册表的挂载形状（见 [`TaskJobsMount`]）；默认挂替身，注册表是必需依赖。
    task_jobs_mount: TaskJobsMount,
    /// 代理定义目录的挂载形状：正常发布 / 只留空槽（"缺必需依赖"用例）。
    catalog_mount: Mount,
    /// 真实任务注册表插件发布的服务槽：只在 [`TaskJobsMount::Real`] 下存在。
    published_task_jobs: Option<Arc<TaskJobsService>>,
    /// 真实任务注册表插件的代次句柄：与被测插件一起在用例结束时退役。
    task_jobs_fiber: Option<FiberHandle>,
    /// 真实任务注册表插件发布出去的事件：只在 [`TaskJobsMount::Real`] 下收集。
    ///
    /// 事件是“登记确实带上了生产方属性”的唯一外部证据：属性被登记簿展平进事件载荷，因此这里
    /// 断言的就是模型侧通知文本与对外事件看到的同一份形状。
    task_events: Arc<Mutex<Vec<JobEvent>>>,
    /// 临时目录：`Drop` 时清理。
    directory: TempDir,
    /// 宿主铸造的工具授权：注册范围与工具调用上下文都来自它。
    authority: Arc<ToolAuthority>,
    /// Cordis 运行时；必须在整个用例里存活，因此只持有、不读取。
    _runtime: Option<Runtime>,
    /// 运行时上下文（根视图）。
    context: Option<Context>,
    /// 已挂载插件的代次句柄。
    fiber: Option<FiberHandle>,
    /// 挂载时用的工具运行时服务句柄：用例用它按真实路径调用工具。
    tool_runtime: Option<Arc<ToolRuntimeService>>,
    /// 可选的权限豁免登记表替身：记录插件登记了哪些工具。
    exempt: Option<support::cordis::RecordingExemptRegistry>,
}

/// 任务注册表的挂载形状。
///
/// 注册表是必需依赖，因此常规用例必须挂一个：替身用于断言适配器发出的登记/结算形状，真实插件
/// 用于验证适配器与真实注册表之间的接缝。`Absent` 只为"缺依赖时装配必须停住"这一条断言而留。
#[derive(Clone, Copy, Eq, PartialEq)]
enum TaskJobsMount {
    /// 不挂：装配停在依赖等待，不进入 `apply`。
    Absent,
    /// 挂脚本化替身：只验证适配器发出的调用。
    Fake,
    /// 挂真实插件：不替换 `TaskJobs`，也不替换 `TaskRuntimePort`。
    Real,
}

/// 一个必需服务的挂载形状。
#[derive(Clone, Copy, Eq, PartialEq)]
enum Mount {
    /// 正常发布。
    Published,
    /// 只预留空槽位：注入被满足，读取失败。
    Empty,
}

impl PluginHarness {
    /// 准备替身与临时目录；此时还没有 Cordis 运行时。
    fn new() -> Self {
        let directory = TempDir::new().expect("a temporary directory is available");
        // 子代理元数据落在父会话的数据目录下：替身会话把根指向临时目录下的 `projects/`。
        let session = FakeSession::with_data_root(directory.path().join("projects"));
        Self {
            tools: FakeToolRuntime::new(),
            agent: FakeAgentRuntime::new(),
            session,
            catalog: FakeCatalog::new(),
            fs: DiskFileStore::new(),
            task_jobs: FakeTaskJobs::new(),
            task_jobs_mount: TaskJobsMount::Fake,
            catalog_mount: Mount::Published,
            published_task_jobs: None,
            task_jobs_fiber: None,
            task_events: Arc::new(Mutex::new(Vec::new())),
            directory,
            authority: Arc::new(ToolAuthority::new()),
            _runtime: None,
            context: None,
            fiber: None,
            tool_runtime: None,
            exempt: None,
        }
    }

    /// 在挂载前指定豁免登记表替身；`mount` 会把它发布成服务。
    fn with_exempt_registry(&mut self, registry: support::cordis::RecordingExemptRegistry) {
        self.exempt = Some(registry);
    }

    /// 挂载替身服务与被测插件；返回插件的代次句柄。
    async fn mount(&mut self) -> io::Result<FiberHandle> {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        // 七个必需服务。
        let tool_runtime = tool_runtime_service(self.tools.clone());
        let agent_runtime: Arc<AgentRuntimeService> =
            Arc::new(agent_runtime_service(self.agent.clone()));
        let session: Arc<SessionService> = Arc::new(session_service(self.session.clone()));
        let fs: Arc<FileSystemService> = Arc::new(FileSystemService::new(self.fs.clone()));
        mount_service(&context, tool_runtime.clone()).await?;
        mount_service(&context, agent_runtime).await?;
        mount_service(&context, session).await?;
        match self.catalog_mount {
            Mount::Published => {
                mount_service(&context, Arc::new(catalogue_service(self.catalog.clone()))).await?
            }
            Mount::Empty => mount_empty::<SubagentCatalogService>(&context).await?,
        }
        mount_service(&context, fs).await?;
        // HTTP 服务器是必需依赖（两条 REST 的挂载点）：装配只取它的 `registrar_for`，不监听端口。
        mount_service(&context, http_service(&FakeHttpServer::new())).await?;
        match self.task_jobs_mount {
            // 只给"缺必需依赖"的用例用：不发布服务槽，代次停在等待。
            TaskJobsMount::Absent => {}
            TaskJobsMount::Fake => {
                mount_service(
                    &context,
                    Arc::new(TaskJobsService::new(Arc::new(self.task_jobs.clone()))),
                )
                .await?;
            }
            TaskJobsMount::Real => {
                let prepared = PreparedPlugin::prepare(
                    TaskJobsPlugin,
                    TaskJobsPluginConfig {
                        activity: Default::default(),
                        enabled: true,
                        max_running_per_session: 4,
                        output_limit: 1024 * 1024,
                        termination_grace: Duration::from_millis(100),
                        output_root: self.directory.path().join("task-outputs"),
                        events: {
                            let recorded = Arc::clone(&self.task_events);
                            Arc::new(move |event: JobEvent| {
                                recorded
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .push(event);
                            })
                        },
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
                let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
                self.published_task_jobs = Some(
                    context
                        .reflect()
                        .get::<TaskJobsService>(ServiceVisibility::Published)
                        .expect("the reflection lookup succeeds")
                        .expect("the task registry service slot is published"),
                );
                self.task_jobs_fiber = Some(fiber);
            }
        }
        // 被测插件。子代理元数据与派发台账的落点都由会话服务回答父会话数据目录，配置里没有
        // 它们的路径字段。
        if let Some(registry) = &self.exempt {
            mount_service(&context, registry.service()).await?;
        }
        let config = SubagentConfig {
            tool_authority: Arc::clone(&self.authority),
            gates: GateSettings::from_pairs(&[]),
        };
        let prepared = PreparedPlugin::prepare(SubagentPlugin, config)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
        self._runtime = Some(runtime);
        self.context = Some(context);
        self.fiber = Some(fiber.clone());
        self.tool_runtime = Some(tool_runtime);
        Ok(fiber)
    }

    /// 发布后的服务槽；没有发布时 `None`。
    fn published(&self) -> Option<Arc<SubagentService>> {
        self.context
            .as_ref()
            .expect("the harness is mounted")
            .reflect()
            .get::<SubagentService>(ServiceVisibility::Published)
            .expect("the reflection lookup succeeds")
    }

    /// 发布后的元数据服务槽；没有发布时 `None`。
    fn published_metadata(&self) -> Option<Arc<SubagentMetadataService>> {
        self.context
            .as_ref()
            .expect("the harness is mounted")
            .reflect()
            .get::<SubagentMetadataService>(ServiceVisibility::Published)
            .expect("the reflection lookup succeeds")
    }

    /// 发布后的服务槽；用例的常规入口。
    fn service(&self) -> Arc<SubagentService> {
        self.published().expect("the service slot is published")
    }

    /// 运行时根上下文：用例在它上面发进度事件（与上游插件的入口一致）。
    fn context(&self) -> &Context {
        self.context.as_ref().expect("the harness is mounted")
    }

    /// 工具运行时服务句柄（挂载时交给插件的那一份）。
    fn tool_runtime(&self) -> Arc<ToolRuntimeService> {
        self.tool_runtime
            .as_ref()
            .expect("the harness is mounted")
            .clone()
    }

    /// 真实任务注册表插件的服务槽：只有 [`TaskJobsMount::Real`] 下才存在。
    fn task_jobs_service(&self) -> Arc<TaskJobsService> {
        self.published_task_jobs
            .as_ref()
            .expect("the real task-jobs plugin is mounted")
            .clone()
    }

    /// 真实注册表发布过的事件快照（按发布顺序）；只在 [`TaskJobsMount::Real`] 下有内容。
    fn recorded_task_events(&self) -> Vec<JobEvent> {
        self.task_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 某个任务某一类事件的第一条；没有时给出带任务编号的失败说明。
    fn task_event(&self, task_id: &str, event_type: JobEventType) -> JobEvent {
        self.recorded_task_events()
            .into_iter()
            .find(|event| event.task_id.as_str() == task_id && event.event_type == event_type)
            .unwrap_or_else(|| {
                panic!("the registry published no {event_type:?} event for task {task_id}")
            })
    }

    /// 卸载被测插件；真实任务注册表插件（如果挂了）在同一处退役。
    async fn dispose(&mut self) {
        let fiber = self.fiber.take().expect("the plugin is mounted");
        tokio::time::timeout(WAIT_TIMEOUT, fiber.dispose())
            .await
            .expect("the dispose completes: the defer cancels and joins every in-flight run")
            .expect("the fiber disposes without an error");
        if let Some(fiber) = self.task_jobs_fiber.take() {
            let report = tokio::time::timeout(WAIT_TIMEOUT, fiber.dispose())
                .await
                .expect("the task-jobs dispose completes")
                .expect("the task-jobs fiber disposes without an error");
            assert!(
                report.cleanup_failures.is_empty(),
                "the task registry retires cleanly: {:?}",
                report.cleanup_failures
            );
        }
    }

    /// 当前工具名（在册，按登记顺序）。
    fn tool_names(&self) -> Vec<String> {
        let mut names = self.tools.active_names();
        names.sort_unstable();
        names
    }

    /// 一次工具调用的可信上下文：授权范围就是装配用的根范围。
    fn call_context(&self) -> ToolCallContext {
        let trusted = self
            .authority
            .caller(
                AgentId::from(LEADER_AGENT),
                SessionId::from(LEADER_SESSION),
                Vec::new(),
            )
            .expect("the caller is minted in this authority domain");
        let policy = ToolAccessPolicy::new(
            trusted,
            self.authority.root_scope(),
            None::<BTreeSet<ToolName>>,
            BTreeSet::new(),
        )
        .expect("the policy is in the same authority domain");
        let mut request = CallContext::new(
            RequestId::new("request"),
            TraceId::new("trace"),
            Instant::now() + Duration::from_secs(60),
            SubjectId::from("test"),
        );
        request.session_id = Some(SessionId::from(LEADER_SESSION));
        // 轮次与调用编号都会进任务事件：给一个非空轮次，断言才有意义。
        request.turn_id = Some(TurnId::from("turn-1"));
        ToolCallContext::new(request, policy)
            .expect("the request and the caller agree on the session")
    }
}

/// 挂载一个服务提供者并等它进入活动状态。
async fn mount_service<S: cordis_plugin_sdk::Service>(
    context: &Context,
    value: Arc<S>,
) -> io::Result<()> {
    let prepared = PreparedPlugin::prepare(Provides::new(value), ())
        .map_err(|error| io::Error::other(error.to_string()))?;
    let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
    assert_eq!(
        fiber.state().state,
        FiberState::Active,
        "the fake provider becomes active"
    );
    Ok(())
}

/// 只把一个服务槽预留为空。
async fn mount_empty<S: cordis_plugin_sdk::Service>(context: &Context) -> io::Result<()> {
    let prepared = PreparedPlugin::prepare(ProvidesEmpty::<S>::new(), ())
        .map_err(|error| io::Error::other(error.to_string()))?;
    let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
    assert_eq!(
        fiber.state().state,
        FiberState::Active,
        "the empty slot becomes active"
    );
    Ok(())
}

/// 轮询直到条件成立；超时直接失败，避免用例挂在不确定的调度上。
async fn wait_until(label: &str, mut predicate: impl FnMut() -> bool) {
    let mut waited = Duration::ZERO;
    while waited < WAIT_TIMEOUT {
        if predicate() {
            return;
        }
        tokio::time::sleep(WAIT_POLL).await;
        waited += WAIT_POLL;
    }
    panic!("timed out waiting for {label}");
}

/// 经工具运行时调用一次 `Agent`，返回结构化载荷。
///
/// 走的是真实路径：工具运行时准备 → 调用注册的定义 → 返回结构化值。用例只关心载荷，因此把
/// "准备是即时的、结果是值"这两条前置断言收在这里，与既有同步派发用例保持同一口径。
async fn invoke_agent(harness: &PluginHarness, arguments: Value) -> Value {
    let runtime = harness.tool_runtime();
    let prepared = runtime
        .prepare(
            ToolCall {
                call_id: ToolCallId::new("call-agent"),
                name: ToolName::new("Agent").expect("constant tool name"),
                arguments,
            },
            harness.call_context(),
        )
        .await
        .expect("the tool runtime accepts the call");
    let ToolPreparation::Ready(prepared) = prepared else {
        panic!("a registered tool is prepared, not settled up front");
    };
    let result = runtime
        .invoke(prepared)
        .await
        .expect("the tool body returns a value");
    let Ok(ToolOutcome::Completed(tool_result)) = result.outcome() else {
        panic!("the agent call produces a value: {:?}", result.outcome());
    };
    tool_result
        .structured
        .as_ref()
        .expect("the produced payload is structured")
        .clone()
}

/// 按 agent-runtime 的发布方式给业务载荷套上统一外层：来源标签取运行时的 `SOURCE`，会话标识取自
/// 载荷，事件名取事件类型的常量。
fn runtime_event<T>(name: &'static str, session_id: &SessionId, properties: T) -> EventEnvelope<T> {
    EventEnvelope::new(
        "evt_subagent_test",
        name,
        "2026-12-14T00:00:00.000Z",
        properties,
    )
    .with_source(ev::SOURCE)
    .with_session_id(session_id.to_string())
}

/// 一次工具调用完成的运行时事件；进度上报表据此记下"本轮最近工具"。
fn tool_call_completed(session_id: &SessionId, tool: &str) -> EventEnvelope<ToolCallCompleted> {
    runtime_event(
        ToolCallCompletedEvent::NAME,
        session_id,
        ToolCallCompleted {
            session_id: session_id.clone(),
            run_id: RunId::new("run-1"),
            turn_id: TurnId::new("turn-1"),
            call_id: format!("call-{tool}"),
            tool: tool.to_owned(),
            input: json!({}),
            block: BlockLocation {
                message_id: "message-1".to_owned(),
                part_id: "part-1".to_owned(),
                started_at_ms: 0,
            },
            // 流量事件只用来驱动进度：结果内容不参与上报，这里取最简单的终态值。
            result: ToolResult::Cancelled,
            ended_at_ms: 0,
        },
    )
}

/// 一轮结束的运行时事件；进度上报表据此把这一轮写进任务登记簿。
fn turn_end(session_id: &SessionId) -> EventEnvelope<LoopStageNotification> {
    runtime_event(
        LoopStageEvent::NAME,
        session_id,
        LoopStageNotification {
            session_id: session_id.clone(),
            run_id: RunId::new("run-1"),
            turn_id: Some(TurnId::new("turn-1")),
            stage: LoopStage::TurnEnd,
        },
    )
}

#[tokio::test]
async fn mounting_publishes_both_slots_and_registers_both_tools() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    let service = harness.service();
    assert!(
        service
            .subagent
            .list_subagents(&SessionId::from(LEADER_SESSION))
            .await
            .expect("the dispatch ledger answers")
            .is_empty(),
        "a fresh generation has no dispatched subagents"
    );
    assert!(
        harness.published_metadata().is_some(),
        "the read-only metadata slot is published for session.children"
    );
    // 拆分（2026-12-16）：派发与消息是本插件的自身能力，两个工具恒注册、不读任何特性开关。
    assert_eq!(
        harness.tool_names(),
        vec!["Agent".to_owned(), "SendMessage".to_owned()],
        "exactly the two dispatch tools are registered"
    );
    assert_eq!(
        harness.tools.events(),
        vec![
            "register:Agent".to_owned(),
            "register:SendMessage".to_owned(),
        ],
        "the definitions are registered in assembly order"
    );
    assert!(
        harness.tools.all_enabled(),
        "every registration is enabled: a disabled one is invisible to the model"
    );

    harness.dispose().await;
}

/// 派发与投递是本插件的自身能力：装配时向权限豁免登记表登记两个工具，退役时注销。
#[tokio::test]
async fn registers_both_tools_as_permission_exempt_and_unregisters_on_retire() {
    use support::cordis::ExemptCall;

    let mut harness = PluginHarness::new();
    let registry = support::cordis::RecordingExemptRegistry::default();
    harness.with_exempt_registry(registry.clone());
    harness.mount().await.expect("the assembly succeeds");

    assert_eq!(
        registry.recorded(),
        vec![ExemptCall::Register {
            source: codeagent_plugin_subagent::PLUGIN_ID.to_owned(),
            tools: Some(vec!["Agent".to_owned(), "SendMessage".to_owned()]),
        }],
        "exactly the two dispatch tools are exempt, registered under the plugin's own source"
    );

    harness.dispose().await;
    assert_eq!(
        registry.recorded(),
        vec![
            ExemptCall::Register {
                source: codeagent_plugin_subagent::PLUGIN_ID.to_owned(),
                tools: Some(vec!["Agent".to_owned(), "SendMessage".to_owned()]),
            },
            ExemptCall::Unregister,
        ],
        "the exemption is withdrawn together with the tools"
    );
}

#[tokio::test]
async fn disposing_withdraws_the_slot_and_unregisters_everything_in_order() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    // 布置一个停在后台的派发：`hold_waits` 让监控任务挂在终态等待上。
    harness.agent.script_completed("the review is done");
    harness.agent.hold_waits();
    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    wait_until(
        "the background run is waiting for its terminal state",
        || harness.agent.in_flight_waits() == 1,
    )
    .await;

    harness.dispose().await;

    assert!(
        harness.published().is_none(),
        "the service slot is withdrawn on dispose"
    );
    assert!(
        harness.published_metadata().is_none(),
        "the metadata slot is withdrawn on dispose"
    );
    assert!(
        harness.tool_names().is_empty(),
        "every dispatch tool is unregistered"
    );
    // 先注销、后排空：两步各自覆盖两个工具，顺序在事件记录里可见（按前缀过滤，不按位置切，
    // 前面的 invoke 事件不影响清点）。
    let cleanup: Vec<String> = harness
        .tools
        .events()
        .into_iter()
        .filter(|event| event.starts_with("unregister:") || event.starts_with("drain:"))
        .collect();
    assert_eq!(
        cleanup.len(),
        4,
        "two unregister steps and two drains: {cleanup:?}"
    );
    assert!(
        cleanup[..2]
            .iter()
            .all(|event| event.starts_with("unregister:")),
        "the registration surface is withdrawn before draining: {cleanup:?}"
    );
    assert!(
        cleanup[2..].iter().all(|event| event.starts_with("drain:")),
        "each receipt is drained after unregistering: {cleanup:?}"
    );
    assert_eq!(
        harness.agent.in_flight_waits(),
        0,
        "dispose cancels and joins the background run instead of leaving it waiting"
    );
}

#[tokio::test]
async fn a_missing_required_service_fails_apply_without_publishing() {
    let mut harness = PluginHarness::new();
    // 只预留空槽位：依赖门禁放行，`apply` 取服务时失败。
    harness.catalog_mount = Mount::Empty;
    let fiber = harness.mount().await.expect("the fiber is admitted");

    assert_eq!(
        fiber.state().state,
        FiberState::Failed,
        "apply fails instead of publishing a partial assembly"
    );
    assert!(
        harness.published().is_none(),
        "nothing is published when a required service is missing"
    );
    assert!(
        harness.tools.registered_names().is_empty(),
        "no tool is registered when the assembly fails"
    );
}

#[tokio::test]
async fn a_tool_call_through_the_tool_runtime_dispatches_a_sync_subagent() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness
        .agent
        .script_completed("the subagent finished the review");

    let runtime = harness.tool_runtime();
    let call = ToolCall {
        call_id: ToolCallId::new("call-1"),
        name: ToolName::new("Agent").expect("constant tool name"),
        arguments: json!({
            "description": "review",
            "prompt": "say hi"
        }),
    };
    let prepared = runtime
        .prepare(call, harness.call_context())
        .await
        .expect("the tool runtime accepts the call");
    let ToolPreparation::Ready(prepared) = prepared else {
        panic!("a registered tool is prepared, not settled up front");
    };
    let result = runtime
        .invoke(prepared)
        .await
        .expect("the tool body returns a value");

    let Ok(ToolOutcome::Completed(tool_result)) = result.outcome() else {
        panic!("a plain prompt produces a value: {:?}", result.outcome());
    };
    let payload = tool_result
        .structured
        .as_ref()
        .expect("the produced payload is structured");
    assert_eq!(
        payload["form"], "sync",
        "the assembly-level dispatch is synchronous: {payload}"
    );
    assert_eq!(payload["content"], "the subagent finished the review");
    assert!(
        payload["task_id"].is_null(),
        "a synchronous subagent never registers a task"
    );
    assert_eq!(
        harness.tools.invoked_names(),
        vec!["Agent".to_owned()],
        "the invocation went through the registered definition"
    );

    // 台账里正好一条已完成的记录：装配后的服务与工具调用看到的是同一份台账。
    let listed = harness
        .service()
        .subagent
        .list_subagents(&SessionId::from(LEADER_SESSION))
        .await
        .expect("the dispatch ledger answers");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].status,
        subagent_contracts::subagent::SubagentStatus::Completed
    );

    harness.dispose().await;
}

#[tokio::test]
async fn the_task_registry_is_a_required_dependency() {
    // 任务注册表没有降级形态：宿主没发布 `TaskJobsService` 时代次停在等待，而不是装出一个
    // "看起来能派发、其实不登记"的派发层。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Absent;
    let fiber = harness.mount().await.expect("the fiber is admitted");

    let snapshot = fiber.state();
    assert_eq!(
        snapshot.state,
        FiberState::Pending,
        "the generation waits for the registry instead of applying"
    );
    assert!(
        snapshot
            .missing_dependencies
            .contains(&TaskJobsService::NAME),
        "the registry is the missing dependency: {:?}",
        snapshot.missing_dependencies
    );
    assert!(
        harness.published().is_none(),
        "nothing is published while the required registry is missing"
    );
    assert!(
        harness.tools.registered_names().is_empty(),
        "no tool is registered while the required registry is missing"
    );
}

#[tokio::test]
async fn a_sync_subagent_registers_a_foreground_task_with_the_agent_id() {
    // 同步派发也登记任务：以前台形态入册（不进入任务列表、不发 `task.started`），编号就是子代理
    // 标识，收场时发一条带 `foreground` 标记的通知。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Fake;
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("the review is done");

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "review",
            "prompt": "say hi"
        }),
    )
    .await;
    assert_eq!(payload["form"], "sync", "{payload}");
    assert!(
        payload["task_id"].is_null(),
        "a synchronous run has no task id in the tool payload: the result is the reply"
    );

    let specs = harness.task_jobs.started_specs();
    assert_eq!(
        specs.len(),
        1,
        "the synchronous dispatch registers exactly one task"
    );
    let spec = &specs[0];
    assert!(
        spec.foreground,
        "a synchronous dispatch is registered in the foreground form"
    );
    assert_eq!(
        spec.task_id.as_ref().map(|id| id.as_str()),
        payload["agent_id"].as_str(),
        "the task id is the subagent id, so the ledger and the child session share the key"
    );
    assert_eq!(
        spec.kind,
        JobKind::Managed,
        "the coordinated task is producer driven"
    );
    // 同步子代理与后台同形地可见，因此也必须能被通用取消接口停止：登记带取消钩子。
    assert_eq!(
        spec.termination,
        Termination::CancelClosure,
        "a synchronous subagent is stoppable through the generic task API"
    );
    assert!(
        spec.cancel.is_some(),
        "the registered cancel closure is what interrupts the run"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn a_background_subagent_reports_progress_once_per_tool_turn() {
    // task.progress 的唯一生产调用方是进度上报表：它观察子会话的工具调用与轮次事件，按轮把
    // "最近一次工具"写进任务登记簿。用例经真实的 Cordis 上下文发事件，断言端口收到的入参。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Fake;
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("the review is done");
    // 运行停在"已受理、未收场"：进度表项在收场时删除，必须先让它活着才能观察上报。
    harness.agent.hold_waits();

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    let session = SessionId::from(
        payload["agent_id"]
            .as_str()
            .expect("the payload names the subagent"),
    );

    // 一轮里两次工具调用 + 一次轮次结束：只在轮次结束时上报一次，工具名取这一轮的最后一次。
    harness
        .context()
        .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Bash"))
        .expect("the tool-completed event is dispatched");
    harness
        .context()
        .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Read"))
        .expect("the tool-completed event is dispatched");
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&session))
        .expect("the turn-end event is dispatched");

    let reports = harness.task_jobs.progress_reports();
    assert_eq!(
        reports.len(),
        1,
        "one tool turn produces exactly one progress report"
    );
    let (task_id, report) = &reports[0];
    assert_eq!(
        task_id.as_str(),
        "task-1",
        "the report targets the task handle the registry returned at registration"
    );
    assert_eq!(
        report.last_tool_name.as_deref(),
        Some("Read"),
        "the report carries the last tool of the turn"
    );
    assert!(
        report.description.is_none(),
        "the port has no description to carry"
    );
    assert!(
        report.usage.is_none(),
        "the port has no usage to carry at progress time"
    );

    // 没有工具调用的轮次不上报；未跟踪的会话也不会产生任何上报。
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&session))
        .expect("the turn-end event is dispatched");
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&SessionId::from(OTHER_SESSION)))
        .expect("the turn-end event is dispatched");
    assert_eq!(
        harness.task_jobs.progress_reports().len(),
        1,
        "a turn without tool calls and a stranger session report nothing"
    );

    // 收场之后迟到的事件不再产生上报：表项由监控台账删除。
    harness.agent.release_waits();
    wait_until("the background run settles in the task registry", || {
        !harness.task_jobs.finishes().is_empty()
    })
    .await;
    harness
        .context()
        .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Write"))
        .expect("the tool-completed event is dispatched");
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&session))
        .expect("the turn-end event is dispatched");
    assert_eq!(
        harness.task_jobs.progress_reports().len(),
        1,
        "a settled run reports no further progress"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn a_sync_subagent_reports_progress_through_its_foreground_task() {
    // 同步前台与后台在进度上报上一致（登记簿的约定）：等待期间发轮次事件应当写进登记簿；
    // 等待返回后表项随即删除，迟到事件不再上报。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Fake;
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("the review is done");
    harness.agent.hold_waits();

    let driver = async {
        wait_until(
            "the synchronous run is waiting for its terminal state",
            || harness.agent.in_flight_waits() >= 1,
        )
        .await;
        let session = harness
            .session
            .created_sessions()
            .first()
            .and_then(|params| params.session_id.clone())
            .expect("the child session carries its id");
        harness
            .context()
            .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Read"))
            .expect("the tool-completed event is dispatched");
        harness
            .context()
            .emit::<LoopStageEvent>(turn_end(&session))
            .expect("the turn-end event is dispatched");
        harness.agent.release_waits();
        session
    };
    let (payload, session) = tokio::join!(
        invoke_agent(
            &harness,
            json!({
                "description": "review",
                "prompt": "say hi"
            }),
        ),
        driver
    );
    assert_eq!(payload["form"], "sync", "{payload}");

    let reports = harness.task_jobs.progress_reports();
    assert_eq!(
        reports.len(),
        1,
        "the foreground task reports the tool turn like a background task"
    );
    assert_eq!(
        reports[0].1.last_tool_name.as_deref(),
        Some("Read"),
        "the report carries the last tool of the turn"
    );

    // 等待已经返回：表项删除，迟到事件不再上报。
    harness
        .context()
        .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Bash"))
        .expect("the tool-completed event is dispatched");
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&session))
        .expect("the turn-end event is dispatched");
    assert_eq!(
        harness.task_jobs.progress_reports().len(),
        1,
        "a settled foreground run reports no further progress"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn cancelling_a_background_task_aborts_the_run_and_settles_both_ledgers() {
    // 取消融合：通用任务取消接口直接调登记簿的 `stop`，生产方钩子负责中断 Run、释放实例并
    // 结算派发台账；任务终态由登记簿自己写成 `Terminated`，不再借 `finish(Failed)` 表达。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Real;
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("never observed");
    let registry = harness.task_jobs_service();
    let owner = SessionId::from(LEADER_SESSION);

    harness.agent.hold_waits();
    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    let agent_id = payload["agent_id"]
        .as_str()
        .expect("the payload names the subagent")
        .to_owned();

    let stopped = registry
        .registry()
        .stop(&JobId::new(agent_id.clone()), StopCause::User)
        .expect("the registry accepts the stop");
    assert!(
        matches!(stopped, StopResult::Requested),
        "the first stop is accepted: {stopped:?}"
    );

    let job = registry
        .registry()
        .get(&JobId::new(agent_id.clone()))
        .expect("the stopped task stays readable");
    assert_eq!(
        job.status,
        JobStatus::Terminated,
        "the registry settles the task itself: {job:?}"
    );

    let notification = harness.task_event(&agent_id, JobEventType::Notification);
    assert_eq!(
        notification.properties["status"], "stopped",
        "a cancelled task reports the stopped terminal: {}",
        notification.properties
    );
    assert_eq!(
        notification.properties["cancelled"], true,
        "a user cancel is flagged on the notification: {}",
        notification.properties
    );

    // 钩子是异步的：等它中断 Run、释放实例并结算派发台账。
    let mut waited = Duration::ZERO;
    loop {
        let aborted = harness
            .agent
            .aborts()
            .iter()
            .any(|session| session.as_str() == agent_id);
        let disposed = harness
            .agent
            .disposes()
            .iter()
            .any(|session| session.as_str() == agent_id);
        let record = harness
            .service()
            .subagent
            .get_subagent_result(&owner, &AgentId::from(agent_id.as_str()))
            .await
            .expect("the dispatch ledger answers");
        if aborted && disposed && record.status == SubagentStatus::Terminated {
            break;
        }
        assert!(
            waited < WAIT_TIMEOUT,
            "timed out waiting for the cancel hook to interrupt the run"
        );
        tokio::time::sleep(WAIT_POLL).await;
        waited += WAIT_POLL;
    }

    harness.agent.release_waits();
    harness.dispose().await;
}

#[tokio::test]
async fn a_background_request_registers_the_task_in_the_mounted_registry() {
    // 注册表在位的宿主：装配选真实适配器，后台请求经注册表登记，任务编号回到工具载荷。
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;

    assert_eq!(
        payload["form"], "background",
        "a mounted registry keeps the request in the background: {payload}"
    );
    assert_eq!(
        payload["task_id"], "task-1",
        "the id the registry allocated is carried into the tool payload"
    );

    let specs = harness.task_jobs.started_specs();
    assert_eq!(specs.len(), 1, "exactly one task is registered");
    let spec = &specs[0];
    assert_eq!(
        spec.kind,
        JobKind::Managed,
        "the coordinated task is producer driven"
    );
    assert_eq!(spec.label, "explore", "the description is the label");
    // 生产方指定的编号就是子代理标识：任务台账、`task.*` 事件与子会话共用同一个键。
    assert_eq!(
        spec.task_id.as_ref().map(|id| id.as_str()),
        payload["agent_id"].as_str(),
        "the task id is the subagent id"
    );
    assert!(
        !spec.foreground,
        "a background dispatch is not registered in the foreground form"
    );
    // 装配层只看得到派发链路的登记口径：后台派发把 `owner` 与 `parent_session_id` 都填成调用方
    // 会话，因此这里两者相等是**被测行为**，不是夹具偷懒；`owner` 与 `parent` 取值不同的守卫在
    // `agent-task-jobs-adapter` 的单元测试 `registration()` 夹具里。
    assert_eq!(
        spec.owner,
        SessionId::from(LEADER_SESSION),
        "the registry owner is the parent session"
    );
    assert_eq!(
        spec.parent_session_id,
        Some(SessionId::from(LEADER_SESSION)),
        "the direct parent session is passed through"
    );
    assert_eq!(
        spec.output,
        OutputMode::Append,
        "the producer appends its own output"
    );
    // 子代理类型与父代理是登记时的两条自定义属性：请求没声明类型，解析结果是内置的通用代理；
    // 父代理固定是这次派发的调用方。
    assert_eq!(
        spec.attributes.get("agent_type"),
        Some(&json!("general-purpose")),
        "the subagent type rides along as a producer attribute: {}",
        Value::Object(spec.attributes.clone())
    );
    assert_eq!(
        spec.attributes.get("parent_agent_id"),
        Some(&json!(LEADER_AGENT)),
        "the dispatching agent rides along as a producer attribute: {}",
        Value::Object(spec.attributes.clone())
    );
    // 工具调用身份整份进登记簿：事件因此能带上调用编号、任务类型与轮次。
    let tool_call = spec
        .tool_call
        .as_ref()
        .expect("a tool-initiated dispatch registers its tool call");
    assert_eq!(tool_call.tool_use_id, "call-agent");
    assert_eq!(tool_call.task_type.as_deref(), Some("local_agent"));
    assert_eq!(
        tool_call.turn_id,
        Some(TurnId::from("turn-1")),
        "the turn comes from the tool call context"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn a_background_subagent_settles_the_real_task_registry_and_the_dispatch_record_together() {
    // 接缝用例：不替换 `TaskJobs`，也不替换 `TaskRuntimePort`。挂真实 `task-jobs` 插件与派发
    // 插件，后台派发 → 注册表登记 → 后台监控台账等终态并结算 → 两个台账对同一个终态达成一致。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Real;
    harness.mount().await.expect("the assembly succeeds");
    harness
        .agent
        .script_completed("the subagent finished the review");
    let registry = harness.task_jobs_service();

    // 把终态等待挂起：登记已经发生、结算还没有，因此可以观察两边都在跑。
    harness.agent.hold_waits();
    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    let agent_id = AgentId::from(
        payload["agent_id"]
            .as_str()
            .expect("the payload names the subagent"),
    );
    let task_id = payload["task_id"]
        .as_str()
        .expect("the payload carries the task id")
        .to_owned();

    // 注册表里真的有一条同编号的任务，此刻仍在运行。
    let listed = registry.registry().list(&SessionId::from(LEADER_SESSION));
    assert_eq!(
        listed.len(),
        1,
        "the registry registered the dispatch: {listed:?}"
    );
    assert_eq!(
        listed[0].id.as_str(),
        task_id,
        "the task id in the tool payload is the registry id"
    );
    assert_eq!(
        listed[0].status,
        JobStatus::Running,
        "the run is still in flight: {listed:?}"
    );

    // 登记事件里带着子代理类型、父代理与工具调用身份：属性由登记簿展平进载荷，模型侧通知文本与
    // 对外事件读的是同一份。
    let started = harness.task_event(&task_id, JobEventType::Started);
    assert_eq!(
        started.properties["agent_type"], "general-purpose",
        "the producer attribute is flattened into the started event: {}",
        started.properties
    );
    assert_eq!(
        started.properties["parent_agent_id"], LEADER_AGENT,
        "the dispatching agent is part of the registration: {}",
        started.properties
    );
    assert_eq!(
        started.properties["tool_use_id"], "call-agent",
        "the tool call identity of the dispatch is part of the event: {}",
        started.properties
    );
    assert_eq!(
        started.properties["task_type"], "local_agent",
        "the tool declares its own task type: {}",
        started.properties
    );
    assert_eq!(
        started.properties["turn_id"], "turn-1",
        "the turn rides along with the tool call: {}",
        started.properties
    );

    let running = harness
        .service()
        .subagent
        .get_subagent_result(&SessionId::from(LEADER_SESSION), &agent_id)
        .await
        .expect("the dispatch ledger answers");
    assert_eq!(
        running.task_id.as_ref().map(|id| id.as_str()),
        Some(task_id.as_str()),
        "the dispatch record carries the same task id"
    );
    assert_eq!(
        running.status,
        SubagentStatus::Running,
        "the dispatch record is running while the run is held"
    );

    // 放行终态：后台监控台账等 `wait_submission`、结算注册表，然后写派发记录。
    harness.agent.release_waits();
    let mut waited = Duration::ZERO;
    loop {
        let job = registry.registry().get(&JobId::new(task_id.clone()));
        let record = harness
            .service()
            .subagent
            .get_subagent_result(&SessionId::from(LEADER_SESSION), &agent_id)
            .await
            .expect("the dispatch ledger answers");
        if job.as_ref().is_some_and(|job| job.status.is_terminal())
            && matches!(
                record.status,
                SubagentStatus::Completed | SubagentStatus::Failed | SubagentStatus::Terminated
            )
        {
            break;
        }
        assert!(
            waited < WAIT_TIMEOUT,
            "timed out waiting for the registry and the dispatch record to settle"
        );
        tokio::time::sleep(WAIT_POLL).await;
        waited += WAIT_POLL;
    }

    let job = registry
        .registry()
        .get(&JobId::new(task_id.clone()))
        .expect("the registry still lists the settled task");
    let record = harness
        .service()
        .subagent
        .get_subagent_result(&SessionId::from(LEADER_SESSION), &agent_id)
        .await
        .expect("the dispatch ledger answers");

    // 两个台账写出同一个终态与同一句摘要：适配器没有在两边各说各话。
    assert_eq!(
        record.status,
        SubagentStatus::Completed,
        "the dispatch record settles as completed"
    );
    assert_eq!(
        job.status,
        JobStatus::Completed,
        "the registry settles as completed"
    );
    assert_eq!(
        record.summary.as_deref(),
        Some("the subagent finished the review"),
        "the dispatch record keeps the run report's summary"
    );
    assert_eq!(
        job.summary.as_deref(),
        Some("the subagent finished the review"),
        "the registry keeps the same summary the adapter forwarded"
    );

    // 终态通知同样带着子代理类型：模型侧的 `task.notification` 文本按这个属性补 `agent_type` 行。
    let notification = harness.task_event(&task_id, JobEventType::Notification);
    assert_eq!(
        notification.properties["agent_type"], "general-purpose",
        "the producer attribute survives into the terminal notification: {}",
        notification.properties
    );
    // 登记簿不区分事件类型，`parent_agent_id` 一样带出；只有公开投影会按事件类型裁掉它
    // （见 `bootstrap` 的 `STARTED_ONLY_ATTRIBUTES`）。
    assert_eq!(
        notification.properties["parent_agent_id"], LEADER_AGENT,
        "the registry keeps every attribute on every event: {}",
        notification.properties
    );

    harness.dispose().await;
}

#[tokio::test]
async fn disposing_without_a_background_run_still_unregisters_everything() {
    // 没有在途运行时清理也必须完整：defer 的每一步都不能依赖"有东西可清"。
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    assert_eq!(harness.agent.in_flight_waits(), 0);

    harness.dispose().await;

    assert!(harness.published().is_none());
    assert!(harness.tool_names().is_empty());
    assert_eq!(harness.tools.drained_names().len(), 2);
    assert_eq!(harness.tools.unregistered_names().len(), 2);
}

/// 一次改写请求里的调用资料：只给会话与工具名，其余字段按最小形状补齐。
fn rewrite_call(session: &SessionId, tool: &str) -> DecisionRewriteCall {
    DecisionRewriteCall {
        subject: "test".to_owned(),
        workspace: None,
        session: session.to_string(),
        run: None,
        turn_id: String::new(),
        tool_use_id: "call-1".to_owned(),
        tool_name: tool.to_owned(),
        tool_version: "unknown".to_owned(),
        input: json!({}),
    }
}

/// 一次"需要用户确认"的权限结论：改写只看结论本身，标题、消息与展示数据不参与判断。
fn an_ask() -> DecisionRewriteValue {
    DecisionRewriteValue::Ask {
        title: "Confirm tool execution".to_owned(),
        message: "This operation requires your approval.".to_owned(),
        details: Value::Null,
        reasons: vec!["mode: default".to_owned()],
    }
}

/// 从根上下文派发一次权限结论改写，返回最终结论。
///
/// 与权限插件的派发方式一致：`Broadcast` 路由 + waterfall，缺省终端原样返回上游结论。
async fn rewrite_decision(
    harness: &PluginHarness,
    session: &SessionId,
    decision: DecisionRewriteValue,
) -> DecisionRewriteValue {
    let request = PermissionDecisionRewriteRequest::new(rewrite_call(session, "Bash"), decision);
    harness
        .context()
        .with_event_routing(EventRouting::Broadcast)
        .waterfall::<PermissionDecisionRewriteEvent, _, _>(request, |request| async move {
            Ok(request.decision().clone())
        })
        .await
        .expect("the permission rewrite waterfall reaches the listener")
}

/// 一条声明 `permissionMode: bubble` 的定义：询问照常冒泡到父会话。
fn bubble_definition() -> AgentDefinition {
    AgentDefinition {
        name: "bubbler".to_owned(),
        description: "Bubbles its asks to the parent session".to_owned(),
        source: AgentSource::Project,
        path: String::new(),
        system_prompt: "You review changes.".to_owned(),
        config: AgentConfig {
            permission_mode: Some(AgentPermissionMode::Bubble),
            ..AgentConfig::default()
        },
    }
}

/// 断言一次改写结论是策略拒绝：保留原原因、追加固定说明，并带上稳定分类码。
fn assert_policy_denial(decision: &DecisionRewriteValue) {
    let DecisionRewriteValue::Deny { reasons, code } = decision else {
        panic!("an unattended ask is denied: {decision:?}");
    };
    assert_eq!(
        code.as_deref(),
        Some("subagent_unattended_denied"),
        "the denial carries the subagent policy code"
    );
    let expected = vec![
        "mode: default".to_owned(),
        "a detached subagent cannot ask for approval".to_owned(),
    ];
    assert_eq!(
        reasons, &expected,
        "the original reasons are kept and the policy reason is appended"
    );
}

/// 从工具载荷里取这次运行所在的子会话（同步/后台建会话时就等于子代理标识）。
fn child_session(payload: &Value) -> SessionId {
    SessionId::from(
        payload["agent_id"]
            .as_str()
            .expect("the payload carries the agent id"),
    )
}

#[tokio::test]
async fn a_background_subagent_cannot_wait_for_approval() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("done");
    // 把运行停在"已受理、还没有终态"的窗口里：此时子会话真的在跑，表项一定还在。
    harness.agent.hold_waits();

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    wait_until("the background run waits for its terminal state", || {
        harness.agent.in_flight_waits() == 1
    })
    .await;

    let rewritten = rewrite_decision(&harness, &child_session(&payload), an_ask()).await;
    assert_policy_denial(&rewritten);

    harness.dispose().await;
}

#[tokio::test]
async fn a_forked_subagent_cannot_wait_for_approval() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("done");
    harness.agent.hold_waits();

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "fork",
            "prompt": "review the diff",
            "inherit_context": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "inherited", "{payload}");
    wait_until("the inherited run waits for its terminal state", || {
        harness.agent.in_flight_waits() == 1
    })
    .await;

    let rewritten = rewrite_decision(&harness, &child_session(&payload), an_ask()).await;
    assert_policy_denial(&rewritten);

    harness.dispose().await;
}

#[tokio::test]
async fn a_sync_subagent_keeps_its_asks() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("done");

    let payload = invoke_agent(
        &harness,
        json!({"description": "review", "prompt": "say hi"}),
    )
    .await;
    assert_eq!(payload["form"], "sync", "{payload}");
    let decision = an_ask();
    assert_eq!(
        rewrite_decision(&harness, &child_session(&payload), decision.clone()).await,
        decision,
        "a sync run blocks in the parent turn, so its asks can be answered"
    );
    assert_eq!(
        rewrite_decision(&harness, &SessionId::from(LEADER_SESSION), decision.clone()).await,
        decision,
        "sessions outside the table are never rewritten"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn a_bubble_definition_keeps_asking_even_in_the_background() {
    let mut harness = PluginHarness::new();
    // 定义面是唯一能声明 bubble 的地方：目录里给一条 bubble 定义。
    harness.catalog = FakeCatalog::from_definitions(vec![bubble_definition()]);
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("done");
    harness.agent.hold_waits();

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "bubble",
            "prompt": "review the diff",
            "subagent_type": "bubbler",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    wait_until("the bubble run waits for its terminal state", || {
        harness.agent.in_flight_waits() == 1
    })
    .await;

    // bubble 不是第七种会话模式：运行面看到的仍然是"未声明"，不是 "bubble"。
    let sent = harness.agent.requests();
    assert_eq!(
        sent[0].agent_options.presenter.permission_mode, None,
        "bubble never reaches the runtime as a session mode"
    );
    let decision = an_ask();
    assert_eq!(
        rewrite_decision(&harness, &child_session(&payload), decision.clone()).await,
        decision,
        "a bubble definition keeps the ask and lets it travel to the parent session"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn a_settled_run_stops_denying_asks() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("done");

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    let session = child_session(&payload);
    let decision = an_ask();
    // 收场由监控任务驱动：等到结论不再被改写，即表项已经删除。
    let mut waited = Duration::ZERO;
    loop {
        if rewrite_decision(&harness, &session, decision.clone()).await == decision {
            break;
        }
        assert!(waited < WAIT_TIMEOUT, "the settled run keeps denying asks");
        tokio::time::sleep(WAIT_POLL).await;
        waited += WAIT_POLL;
    }

    harness.dispose().await;
}
