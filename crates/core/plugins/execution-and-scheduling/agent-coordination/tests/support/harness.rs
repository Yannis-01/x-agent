//! 最小多形态派发装配：门控 + 定义层 + 派发层 + 执行实现（同步、后台与两种 fork）。
//!
//! 真实宿主在装配（`apply`）时取一次上游服务的 `Arc` 复制给执行层；测试里没有 Cordis
//! 上下文，因此这里直接用 `Arc::new(服务 { api: Box::new(替身) })` 造出同样的形状。
//! 执行实现共用同一份上游服务 `Arc` 与同一份任务运行时替身，用例可以对同一条链路断言
//! 形态、登记与运行记录。
//!
//! 两种装配对应两种宿主能力：默认装配（[`Harness::new`]）的后台不可用，所有请求都只能同步；
//! [`Harness::with_background`] 的派发层按“宿主声明后台可用”取快照，而后台能力本身仍由传入的
//! [`FakeTaskRuntime`] 决定。后者正是降级路径的来由：派发层认为后台可用（产出
//! `SubagentForm::Background` 计划），执行层却发现端口不可用，于是按同步执行。
//!
//! 用例通常只需要两件事：用装配好的链路走完“定义 → 门控 → 计划 → 执行”，然后对
//! [`Harness::runtime`]、[`Harness::session`]（含分叉请求）与 [`Harness::tasks`] 的记录断言。
//! 需要精确控制计划（例如同一子代理身份被两次派发）时，用 [`Harness::execute`] 直接投递计划。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::SubagentWorkspacePort;
use agent_coordination_contracts::ports::{TaskId, TaskRuntimePort};
use agent_coordination_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, DispatchResult, RunMode, SubagentMetadataStore,
    SubagentResult, SubagentStatus, SubagentTask,
};
use agent_runtime_contracts::execution_and_scheduling::SubmissionId;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;
use core_contracts::{AgentId, CancellationToken, SessionId};
use fs_contracts::FileSystemService;
use permission_contracts::{
    BoxFuture as PermissionFuture, QuerySessionPermissionMode, SessionModeQueryError,
};
use subagent_management_contracts::{AgentDefinition, SubagentCatalogService};

use codeagent_plugin_agent_coordination::GateSettings;
use codeagent_plugin_agent_coordination::subagent::definition::{
    DefinitionLayer, ResolvedDefinition, SubagentDefinition,
};
use codeagent_plugin_agent_coordination::subagent::dispatch::gate::DispatchGate;
use codeagent_plugin_agent_coordination::subagent::dispatch::{DispatchLayer, SubagentDispatch};
use codeagent_plugin_agent_coordination::subagent::execution::{SubagentExecution, SyncExecution};
use codeagent_plugin_agent_coordination::subagent::recovery::{DeliverTracking, RecoveryLayer};
use codeagent_plugin_agent_coordination::subagent::result::{
    BackgroundSettlement, ResultLayer, SubagentResults, TerminationClaim,
};
use codeagent_plugin_agent_coordination::subagent::types::{DispatchPlan, DispatchRecord};
use codeagent_plugin_agent_coordination::subagent::{
    Activations, BackgroundExecution, ForkExecution, MetadataStoreLayer, SubagentCoordinator,
    SubagentPorts, SubagentProgress,
};

use super::fake_services::{
    DiskFileStore, FakeAgentRuntime, FakeCatalog, FakeSession, FakeTaskRuntime, FakeWorkspace,
    agent_runtime_service, catalogue_service, session_service,
};

/// 默认调用方的父会话标识。
const PARENT_SESSION: &str = "parent-session";
/// 默认调用方的代理标识。
const CALLER_AGENT: &str = "lead";
/// 默认输入指向的具名定义。
const DEFAULT_AGENT_TYPE: &str = "reviewer";

/// 一次派发用的装配；替身的句柄与真实服务共享同一份状态。
pub struct Harness {
    /// 运行时替身：记录提交、脚本化终态。
    pub runtime: FakeAgentRuntime,
    /// 会话替身：记录创建参数与继承型的分叉请求（源会话 + `ForkOptions`）。
    pub session: FakeSession,
    /// 定义目录服务：用例可继续从它取定义。
    pub catalog: SubagentCatalogService,
    /// 任务运行时替身：记录登记、推进与结算，按构造决定宿主能力。
    pub tasks: FakeTaskRuntime,
    /// 定义层：按 `agent_type` 解析定义。
    definition: DefinitionLayer,
    /// 门控句柄：派发层与结果层/恢复层共享同一份台账。
    gate: Arc<DispatchGate>,
    /// 派发层：形态判定、深度与门控。
    dispatch: DispatchLayer,
    /// 同步执行：建子会话、跑一次、投影结果。
    execution: SyncExecution,
    /// 结果层：执行实现把 submission 标识写回同一份台账。
    ///
    /// 外层是 [`RefusingNotify`]：用例可以让下一次 `notify_terminal` 失败（见
    /// [`Harness::script_notify_failure`]），其余调用原样转发给同一份真实结果层。
    results: Arc<dyn SubagentResults>,
    /// 结果层通知脚本：下一次 `notify_terminal` 是否失败。
    refuse_notify: Arc<AtomicBool>,
    /// 后台监控台账：异步形态受理后由它等终态并结算；用例可经
    /// [`Harness::activations`] 取同一份来做取消与 join 断言。
    activations: Arc<Activations>,
    /// 进度上报表：后台与继承型受理时登记、监控台账收场时删除；本装配里的事件监听器不挂，
    /// 用例直接调内部入口观察它的行为。
    progress: Arc<SubagentProgress>,
    /// 运行时服务：同步、后台与两种 fork 共用同一份，符合“一个进程一个服务实例”。
    runtime_service: Arc<AgentRuntimeService>,
    /// 会话服务：同步与后台的建会话入口，也是两种 fork 的分叉入口。
    session_service: Arc<SessionService>,
    /// 元数据存储：同步、后台与继承型在建出子会话之后把元数据落到这里的临时目录。
    metadata: Arc<dyn SubagentMetadataStore>,
    /// 隔离工作副本替身：请求隔离时记录建立与收尾。
    workspace: FakeWorkspace,
    /// 元数据落盘的临时目录；`Drop` 时清理。
    metadata_directory: tempfile::TempDir,
    /// 最近一次派发算出的计划；供用例断言计划里携带的调用方关系。
    last_plan: Mutex<Option<DispatchPlan>>,
    /// 父会话权限模式查询替身。
    pub parent_permission_mode: Option<Arc<FixedParentMode>>,
}

/// 固定返回一个权限模式的查询替身。
pub struct FixedParentMode(pub &'static str);

impl QuerySessionPermissionMode for FixedParentMode {
    fn get_session_permission_mode<'a>(
        &'a self,
        session_id: String,
    ) -> PermissionFuture<'a, Result<String, SessionModeQueryError>> {
        assert!(!session_id.is_empty());
        Box::pin(async move { Ok(self.0.to_owned()) })
    }
}

impl Default for Harness {
    /// 与 [`Harness::new`] 相同：默认门控、后台不可用。
    fn default() -> Self {
        Self::new()
    }
}

impl Harness {
    /// 装配一条同步派发链路：默认门控阈值、后台不可用（所有请求都只能同步）。
    pub fn new() -> Self {
        Self::with_catalog_and_background(FakeCatalog::new(), false, FakeTaskRuntime::disabled())
    }

    /// 装配一条“宿主声明后台可用”的链路，后台能力由 `tasks` 决定。
    ///
    /// 派发层按 `true` 取后台可用性快照，因此请求可以落成 `SubagentForm::Background` 或
    /// `SubagentForm::InheritFork`；执行阶段是否真的能登记任务由 `tasks.is_available()`
    /// 决定，不可用时后台执行降级为同步（继承型则在分叉之前被拒绝）。
    pub fn with_background(tasks: FakeTaskRuntime) -> Self {
        Self::with_catalog_and_background(FakeCatalog::new(), true, tasks)
    }

    /// 用给定定义表装配一条同步派发链路；用例可借此让目录返回特定定义（例如同一字段的
    /// 六个权限模式变体）。
    pub fn with_definitions(definitions: Vec<AgentDefinition>) -> Self {
        Self::with_catalog_and_background(
            FakeCatalog::from_definitions(definitions),
            false,
            FakeTaskRuntime::disabled(),
        )
    }

    /// 用给定目录与后台可用性装配；真实宿主在 `apply` 时也只取一份目录克隆交给定义层。
    fn with_catalog_and_background(
        catalog: FakeCatalog,
        background_enabled: bool,
        tasks: FakeTaskRuntime,
    ) -> Self {
        Self::with_catalog_background_and_workspace(
            catalog,
            background_enabled,
            tasks,
            FakeWorkspace::disabled(),
        )
    }

    /// 装配一条带隔离副本替身的链路：`background_enabled` 是宿主能力快照，`workspace` 决定
    /// 请求隔离时是否真的建立副本。
    ///
    /// 继承型与后台形态需要宿主声明后台可用；同步形态两者都不需要。
    pub fn with_workspace(
        background_enabled: bool,
        tasks: FakeTaskRuntime,
        workspace: FakeWorkspace,
    ) -> Self {
        Self::with_catalog_background_and_workspace(
            FakeCatalog::new(),
            background_enabled,
            tasks,
            workspace,
        )
    }

    /// 用给定目录、后台可用性与隔离副本替身装配；真实宿主在 `apply` 时也只取一份目录克隆交给
    /// 定义层。
    fn with_catalog_background_and_workspace(
        catalog: FakeCatalog,
        background_enabled: bool,
        tasks: FakeTaskRuntime,
        workspace: FakeWorkspace,
    ) -> Self {
        let gates = GateSettings::default();
        let runtime = FakeAgentRuntime::new();
        // 元数据落在一个独立的临时目录里：用例据此断言目录与文件真的被建出来，且互不污染。
        // 会话数据目录由替身会话回答 `{临时根}/{会话标识}`，与真实宿主同形；结果层也要同一份
        // 存储：子代理收场时由它回写终态。
        let metadata_directory =
            tempfile::TempDir::new().expect("a temporary directory is available");
        let session = FakeSession::with_data_root(metadata_directory.path().to_path_buf());
        let catalog = catalogue_service(catalog);
        let gate = Arc::new(DispatchGate::new(gates));
        let runtime_service = Arc::new(agent_runtime_service(runtime.clone()));
        let session_service = Arc::new(session_service(session.clone()));
        let metadata: Arc<dyn SubagentMetadataStore> = Arc::new(MetadataStoreLayer::new(
            Arc::new(FileSystemService::new(DiskFileStore::new())),
            Arc::clone(&session_service),
            CancellationToken::new(),
        ));
        let result_layer: Arc<dyn SubagentResults> =
            Arc::new(ResultLayer::new(Arc::clone(&gate), Arc::clone(&metadata)));
        let refuse_notify = Arc::new(AtomicBool::new(false));
        let results: Arc<dyn SubagentResults> = Arc::new(RefusingNotify {
            inner: result_layer,
            refuse_next: Arc::clone(&refuse_notify),
        });
        // 后台监控台账与执行层共用同一个任务端口替身：结算记录因此落在 `tasks` 上。
        // 同步执行也共用同一份：前台登记与收场同样记录在 `tasks` 上。
        let task_runtime: Arc<dyn TaskRuntimePort> = Arc::new(tasks.clone());
        let progress = Arc::new(SubagentProgress::new(Arc::clone(&task_runtime)));
        let workspace_port: Arc<dyn SubagentWorkspacePort> = Arc::new(workspace.clone());
        let activations = Arc::new(Activations::new(CancellationToken::new()));
        Self {
            runtime: runtime.clone(),
            session: session.clone(),
            catalog: catalog.clone(),
            tasks,
            definition: DefinitionLayer::new(catalog, None),
            gate: Arc::clone(&gate),
            dispatch: DispatchLayer::new(gate, gates, background_enabled),
            execution: SyncExecution::new(
                runtime_service.clone(),
                session_service.clone(),
                Arc::clone(&task_runtime),
                Arc::clone(&results),
                Arc::clone(&progress),
                Arc::clone(&metadata),
                Arc::clone(&workspace_port),
            ),
            results,
            refuse_notify,
            activations,
            progress,
            runtime_service,
            session_service,
            metadata,
            workspace,
            metadata_directory,
            last_plan: Mutex::new(None),
            parent_permission_mode: None,
        }
    }

    /// 共享的派发台账。
    ///
    /// 结果层与恢复层装配时会拿同一个 `Arc`；用例也可以直接用它核对记录、补写协调器负责的
    /// 字段（例如失败类型）。
    pub fn gate(&self) -> Arc<DispatchGate> {
        Arc::clone(&self.gate)
    }

    /// 结果层：与本装配的派发链路共用同一份台账与元数据存储。
    pub fn results(&self) -> ResultLayer {
        ResultLayer::new(self.gate(), Arc::clone(&self.metadata))
    }

    /// 脚本化：让下一次经装配结果层发出的 `notify_terminal` 失败一次。
    ///
    /// 终止链路的 `notify_terminal` 排在 `stop_task` 之后；用例用它复现“任务已经停止、终止通知
    /// 失败”的路径，断言终止认领不会被回滚（见 `subagent_lifecycle.rs`）。只生效一次，失败之后
    /// 的调用照常转发。
    pub fn script_notify_failure(&self) {
        self.refuse_notify.store(true, Ordering::SeqCst);
    }

    /// 在途 activation 表：与本装配的后台/继承型执行共用同一份。
    ///
    /// 用例用它做两件事：等监控任务把记录结算成终态，或在代次退出场景里 `cancel_all` + `drain`
    /// 断言 join 真的发生。
    pub fn activations(&self) -> Arc<Activations> {
        Arc::clone(&self.activations)
    }

    /// 进度上报表：与后台、继承型执行和监控台账共用同一份。
    ///
    /// 本装配不挂 Cordis 事件监听器（测试里没有运行时），用例直接驱动它的内部入口来观察
    /// "登记 → 逐轮上报 → 收场删除"这条链路。
    pub fn progress(&self) -> Arc<SubagentProgress> {
        Arc::clone(&self.progress)
    }

    /// 元数据存储：与三种执行形态共用同一份。
    ///
    /// 用例用它直接读回"执行层写下的那份元数据"，不必经过私有实现。
    pub fn metadata(&self) -> Arc<dyn SubagentMetadataStore> {
        Arc::clone(&self.metadata)
    }

    /// 元数据落盘的项目根目录；会话目录是它下面的 `{session_id}`。
    pub fn metadata_root(&self) -> &Path {
        self.metadata_directory.path()
    }

    /// 恢复层：共用同一份台账、同一组上游服务与同一份元数据存储。
    ///
    /// 唤醒跟踪端口包同样接线（与本装配的后台执行共用同一份在途 activation 表、任务端口、
    /// 进度上报表与工作副本端口）：投递与续命因此走和首轮派发同一条登记、跟踪、结算链路。
    pub fn recovery(&self) -> RecoveryLayer {
        let task_runtime: Arc<dyn TaskRuntimePort> = Arc::new(self.tasks.clone());
        RecoveryLayer::new(
            self.gate(),
            self.runtime_service.clone(),
            self.session_service.clone(),
            Arc::clone(&self.metadata),
            Some(DeliverTracking {
                activations: Arc::clone(&self.activations),
                task_runtime,
                progress: Arc::clone(&self.progress),
                workspace: Arc::new(self.workspace.clone()),
            }),
        )
    }

    /// 协调器：把五层、任务运行时端口与运行时服务按 trait 注入装成对外 [`Subagent`] 端口。
    ///
    /// 三种执行实现各注入一次（裁决 47），由协调器按 `plan.form` 选择；任务运行时端口与
    /// 上层服务共用同一份替身，因此终止链路里的 `stop` 与后台执行里的登记都记录在同一处。
    ///
    /// [`Subagent`]: agent_coordination_contracts::subagent::Subagent
    pub fn coordinator(&self) -> SubagentCoordinator {
        SubagentCoordinator::new(SubagentPorts {
            definition: Arc::new(self.definition.clone()),
            dispatch: Arc::new(self.dispatch.clone()),
            sync: Arc::new(SyncExecution::new(
                self.runtime_service.clone(),
                self.session_service.clone(),
                Arc::new(self.tasks.clone()),
                Arc::clone(&self.results),
                Arc::clone(&self.progress),
                Arc::clone(&self.metadata),
                self.workspace_port(),
            )),
            background: Arc::new(BackgroundExecution::new(
                self.runtime_service.clone(),
                self.session_service.clone(),
                Arc::new(self.tasks.clone()),
                Arc::clone(&self.results),
                Arc::clone(&self.activations),
                Arc::clone(&self.progress),
                Arc::clone(&self.metadata),
                self.workspace_port(),
            )),
            inherited: Arc::new(self.tracked_fork()),
            silent_fork: Arc::new(self.silent_fork()),
            // 协调器与执行层、监控台账共用同一份（被装饰的）结果层：终止的认领、收场与
            // `notify_terminal` 因此都经过同一个装饰入口，脚本化失败才能覆盖到 terminate。
            results: Arc::clone(&self.results),
            recovery: Arc::new(self.recovery()),
            task_runtime: Arc::new(self.tasks.clone()),
            runtime: self.runtime_service.clone(),
            parent_permission_mode: self
                .parent_permission_mode
                .clone()
                .map(|query| query as Arc<dyn QuerySessionPermissionMode>),
        })
    }

    /// 把本装配的会话服务、任务运行时替身、结果层与元数据存储装成可跟踪的继承型执行。
    ///
    /// 子会话由同一份会话服务分叉产生（`fork_session`），不再有独立的分叉服务槽。
    fn tracked_fork(&self) -> ForkExecution {
        ForkExecution::tracked(
            self.runtime_service.clone(),
            self.session_service.clone(),
            Arc::new(self.tasks.clone()),
            Arc::clone(&self.results),
            Arc::clone(&self.activations),
            Arc::clone(&self.progress),
            Arc::clone(&self.metadata),
            self.workspace_port(),
        )
    }

    /// 同一个分叉骨架的静默形态：不登记任务、不写元数据，只留内存记录。
    fn silent_fork(&self) -> ForkExecution {
        ForkExecution::silent(
            self.runtime_service.clone(),
            self.session_service.clone(),
            Arc::clone(&self.results),
            Arc::clone(&self.activations),
            self.workspace_port(),
        )
    }

    /// 隔离工作副本端口：每次换一个 `Arc`，但共享同一份替身状态。
    fn workspace_port(&self) -> Arc<dyn SubagentWorkspacePort> {
        Arc::new(self.workspace.clone())
    }

    /// 解析定义 → 派发门控 → 同步执行，返回执行结果。
    pub async fn dispatch_sync(
        &self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> Result<DispatchResult, AgentCoordinationError> {
        let resolved = self
            .definition
            .resolve_definition(input.agent_type.as_deref(), &caller)
            .await?;
        self.dispatch_resolved(resolved, input, caller).await
    }

    /// 解析定义 → 派发门控 → 后台执行，返回执行结果。
    ///
    /// 派发层按 [`Harness::with_background`] 的快照给出 `SubagentForm::Background`；
    /// 任务运行时不可用时，后台执行自己降级成同步（结果仍是 `Sync`）。
    ///
    /// 槽位在 `execute` 返回后立即归还，与生产链路一致（裁决 48）：后台形态的返回只是受理，
    /// 运行继续在任务侧推进，但不再占并发名额。不要据此认为“并发上限统计的是在跑的子代理”。
    pub async fn dispatch_background(
        &self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> Result<DispatchResult, AgentCoordinationError> {
        let resolved = self
            .definition
            .resolve_definition(input.agent_type.as_deref(), &caller)
            .await?;
        let planned = self
            .dispatch
            .route_and_gate(resolved, &input, &caller)
            .await?;
        self.record_plan(&planned.plan);
        let result = self.background().execute(planned.plan).await;
        planned.slot.release();
        result
    }

    /// 解析定义 → 派发门控 → 继承型执行，返回执行结果。
    ///
    /// 分叉由会话替身的 `fork_session` 完成（脚本化成功或错误见 [`FakeSession`]）；执行层必须在
    /// 分叉之前拒绝“任务运行时不可用”的请求，因此那种情况下 [`Harness::session`] 的分叉记录
    /// 必然为空。槽位释放时机与 [`Harness::dispatch_background`] 相同：`execute` 返回（受理）
    /// 即归还，运行继续在任务侧推进（裁决 48）。
    pub async fn dispatch_inherited(
        &self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> Result<DispatchResult, AgentCoordinationError> {
        let resolved = self
            .definition
            .resolve_definition(input.agent_type.as_deref(), &caller)
            .await?;
        let planned = self
            .dispatch
            .route_and_gate(resolved, &input, &caller)
            .await?;
        self.record_plan(&planned.plan);
        let result = self.tracked_fork().execute(planned.plan).await;
        planned.slot.release();
        result
    }

    /// 用调用方给的定义走派发与同步执行；权限模式等字段可以超出目录能表达的范围。
    pub async fn dispatch_resolved(
        &self,
        resolved: ResolvedDefinition,
        input: DispatchInput,
        caller: CallerContext,
    ) -> Result<DispatchResult, AgentCoordinationError> {
        let planned = self
            .dispatch
            .route_and_gate(resolved, &input, &caller)
            .await?;
        self.record_plan(&planned.plan);
        let result = self.execution.execute(planned.plan).await;
        // 与生产链路一致：槽位在 `execute` 返回后立即归还（裁决 48）。同步形态的返回就是终态；
        // 后台/继承型的返回只是受理，运行继续但不占名额。
        planned.slot.release();
        result
    }

    /// 直接投递一份执行计划；同一标识的两次执行由运行时替身比较选项。
    pub async fn execute(
        &self,
        plan: DispatchPlan,
    ) -> Result<DispatchResult, AgentCoordinationError> {
        self.record_plan(&plan);
        self.execution.execute(plan).await
    }

    /// 最近一次派发算出的执行计划。
    pub fn last_plan(&self) -> Option<DispatchPlan> {
        self.last_plan.lock().unwrap().clone()
    }

    /// 记下本次派发的计划，供用例在结果之外核对计划字段。
    fn record_plan(&self, plan: &DispatchPlan) {
        *self.last_plan.lock().unwrap() = Some(plan.clone());
    }

    /// 用本装配的服务与任务运行时替身构造后台执行。
    fn background(&self) -> BackgroundExecution {
        BackgroundExecution::new(
            self.runtime_service.clone(),
            self.session_service.clone(),
            Arc::new(self.tasks.clone()),
            Arc::clone(&self.results),
            Arc::clone(&self.activations),
            Arc::clone(&self.progress),
            Arc::clone(&self.metadata),
            self.workspace_port(),
        )
    }
}

/// 结果层装饰器：可以让下一次 `notify_terminal` 失败一次，其余调用原样转发。
///
/// 终止链路的 `notify_terminal` 排在 `stop_task` 之后；用例用它复现“任务已经停止、通知失败”的
/// 路径（见 [`Harness::script_notify_failure`]），并断言终止认领不会因为通知失败而回滚。失败只
/// 生效一次，后续调用照常转发。
struct RefusingNotify {
    /// 被包装的真实结果层；与台账共享同一份门控。
    inner: Arc<dyn SubagentResults>,
    /// 下一次 `notify_terminal` 是否失败；取用后清空。
    refuse_next: Arc<AtomicBool>,
}

impl SubagentResults for RefusingNotify {
    /// 登记直接转发。
    fn register<'a>(
        &'a self,
        plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<SubagentTask, AgentCoordinationError>> {
        self.inner.register(plan)
    }

    /// 脚本化失败一次，其余转发。
    fn notify_terminal<'a>(
        &'a self,
        agent_id: &'a AgentId,
        status: SubagentStatus,
        summary: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async move {
            if self.refuse_next.swap(false, Ordering::SeqCst) {
                return Err(AgentCoordinationError::Internal {
                    detail: "the terminal notification was refused for the test".to_owned(),
                });
            }
            self.inner.notify_terminal(agent_id, status, summary).await
        })
    }

    /// 查询直接转发。
    fn get_result<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, AgentCoordinationError>> {
        self.inner.get_result(parent_session, agent_id)
    }

    /// 批量等待直接转发。
    fn wait_many<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
        timeout: Option<Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, AgentCoordinationError>> {
        self.inner.wait_many(parent_session, agent_ids, timeout)
    }

    /// 列表直接转发。
    fn list<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, AgentCoordinationError>> {
        self.inner.list(parent_session)
    }

    /// 记录读取直接转发。
    fn record<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<DispatchRecord, AgentCoordinationError>> {
        self.inner.record(parent_session, agent_id)
    }

    /// 归属判定直接转发。
    fn is_owned_by_another_session<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, bool> {
        self.inner
            .is_owned_by_another_session(parent_session, agent_id)
    }

    /// 失败分类直接转发。
    fn classify_failure<'a>(
        &'a self,
        agent_id: &'a AgentId,
        error_type: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        self.inner.classify_failure(agent_id, error_type)
    }

    /// 任务编号直接转发。
    fn attach_task<'a>(
        &'a self,
        agent_id: &'a AgentId,
        task_id: TaskId,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        self.inner.attach_task(agent_id, task_id)
    }

    /// 提交标识直接转发。
    fn attach_submission<'a>(
        &'a self,
        agent_id: &'a AgentId,
        submission_id: String,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        self.inner.attach_submission(agent_id, submission_id)
    }

    /// 标识迁移直接转发。
    fn rekey<'a>(&'a self, from: &'a AgentId, to: AgentId) -> BoxFuture<'a, ()> {
        self.inner.rekey(from, to)
    }

    /// 终止认领直接转发。
    fn claim_termination<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminationClaim, AgentCoordinationError>> {
        self.inner.claim_termination(parent_session, agent_id)
    }

    /// 认领回滚直接转发。
    fn release_termination<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        self.inner.release_termination(parent_session, agent_id)
    }

    /// 后台收场直接转发。
    fn settle_background<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        submission: &'a SubmissionId,
        status: SubagentStatus,
        summary: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BackgroundSettlement, AgentCoordinationError>> {
        self.inner
            .settle_background(parent_session, agent_id, submission, status, summary)
    }
}

/// 默认调用方：主会话（门控里没有它的深度登记，按深度 0 处理）。
pub fn caller() -> CallerContext {
    CallerContext {
        session_id: SessionId::from(PARENT_SESSION),
        agent_id: AgentId::from(CALLER_AGENT),
        agent_type: None,
    }
}

/// 默认输入：指向目录里的具名定义 `reviewer`。
pub fn input(task_prompt: &str) -> DispatchInput {
    input_for(Some(DEFAULT_AGENT_TYPE), task_prompt)
}

/// 指定代理类型的输入；`None` 走内置通用代理。
pub fn input_for(agent_type: Option<&str>, task_prompt: &str) -> DispatchInput {
    DispatchInput {
        description: "review".to_owned(),
        task_prompt: task_prompt.to_owned(),
        agent_type: agent_type.map(str::to_owned),
        ..DispatchInput::default()
    }
}

/// 显式请求后台的输入：派发层据此落成 `SubagentForm::Background`。
pub fn background_input() -> DispatchInput {
    DispatchInput {
        run_mode: Some(RunMode::Background),
        ..input("say hi")
    }
}

/// 显式请求继承父上下文的输入：派发层据此落成 `SubagentForm::InheritFork`。
pub fn inherit_input() -> DispatchInput {
    DispatchInput {
        run_mode: Some(RunMode::Fork),
        ..input("say hi")
    }
}

/// 显式请求静默 fork 的输入：派发层据此落成 `SubagentForm::SilentFork`。
pub fn silent_input() -> DispatchInput {
    DispatchInput {
        run_mode: Some(RunMode::SilentFork),
        ..input("say hi")
    }
}
