//! 最小多形态派发装配：门控 + 定义层 + 派发层 + 三种执行实现。
//!
//! 真实宿主在装配（`apply`）时取一次上游服务的 `Arc` 复制给执行层；测试里没有 Cordis
//! 上下文，因此这里直接用 `Arc::new(服务 { api: Box::new(替身) })` 造出同样的形状。
//! 三种执行实现共用同一份上游服务 `Arc` 与同一份任务运行时替身，用例可以对同一条链路断言
//! 形态、登记与运行记录。
//!
//! 两种装配对应两种宿主能力：默认装配（[`Harness::new`]）的后台不可用，所有请求都只能同步；
//! [`Harness::with_background`] 的派发层按“宿主声明后台可用”取快照，而后台能力本身仍由传入的
//! [`FakeTaskRuntime`] 决定。后者正是降级路径的来由：派发层认为后台可用（产出
//! `SubagentForm::Background` 计划），执行层却发现端口不可用，于是按同步执行。
//!
//! 用例通常只需要两件事：用装配好的链路走完“定义 → 门控 → 计划 → 执行”，然后对
//! [`Harness::runtime`]、[`Harness::session`]、[`Harness::tasks`] 与 [`Harness::fork`] 的记录
//! 断言。需要精确控制计划（例如同一子代理身份被两次派发）时，用 [`Harness::execute`] 直接
//! 投递计划。

use std::sync::{Arc, Mutex};

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, RunMode,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::{SessionForkService, SessionService};
use core_contracts::{AgentId, SessionId};
use subagent_management_contracts::{AgentDefinition, SubagentCatalogService};

use codeagent_plugin_agent_coordination::GateSettings;
use codeagent_plugin_agent_coordination::subagent::definition::{
    DefinitionLayer, ResolvedDefinition, SubagentDefinition,
};
use codeagent_plugin_agent_coordination::subagent::dispatch::{DispatchLayer, SubagentDispatch};
use codeagent_plugin_agent_coordination::subagent::execute_sync::{
    SubagentExecution, SyncExecution,
};
use codeagent_plugin_agent_coordination::subagent::gating::DispatchGate;
use codeagent_plugin_agent_coordination::subagent::recovery::RecoveryLayer;
use codeagent_plugin_agent_coordination::subagent::result::{ResultLayer, SubagentResults};
use codeagent_plugin_agent_coordination::subagent::types::DispatchPlan;
use codeagent_plugin_agent_coordination::subagent::{
    BackgroundExecution, InheritedExecution, SubagentCoordinator, SubagentPorts,
};

use super::fake_services::{
    FakeAgentRuntime, FakeCatalog, FakeSession, FakeSessionFork, FakeTaskRuntime,
    agent_runtime_service, catalogue_service, session_fork_service, session_service,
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
    /// 会话替身：记录创建参数。
    pub session: FakeSession,
    /// 定义目录服务：用例可继续从它取定义。
    pub catalog: SubagentCatalogService,
    /// 任务运行时替身：记录登记、推进与结算，按构造决定宿主能力。
    pub tasks: FakeTaskRuntime,
    /// 会话分叉替身：记录被分叉的源会话，按脚本给出结果。
    pub fork: FakeSessionFork,
    /// 定义层：按 `agent_type` 解析定义。
    definition: DefinitionLayer,
    /// 门控句柄：派发层与结果层/恢复层共享同一份台账。
    gate: Arc<DispatchGate>,
    /// 派发层：形态判定、深度与门控。
    dispatch: DispatchLayer,
    /// 同步执行：建子会话、跑一次、投影结果。
    execution: SyncExecution,
    /// 结果层：三种执行形态把 submission 标识写回同一份台账。
    results: Arc<dyn SubagentResults>,
    /// 运行时服务：同步、后台与继承型共用同一份，符合“一个进程一个服务实例”。
    runtime_service: Arc<AgentRuntimeService>,
    /// 会话服务：同步与后台的建会话入口。
    session_service: Arc<SessionService>,
    /// 最近一次派发算出的计划；供用例断言计划里携带的调用方关系。
    last_plan: Mutex<Option<DispatchPlan>>,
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
        let gates = GateSettings::default();
        let runtime = FakeAgentRuntime::new();
        let session = FakeSession::new();
        let catalog = catalogue_service(catalog);
        let gate = Arc::new(DispatchGate::new(gates));
        let runtime_service = Arc::new(agent_runtime_service(runtime.clone()));
        let session_service = Arc::new(session_service(session.clone()));
        let results: Arc<dyn SubagentResults> = Arc::new(ResultLayer::new(Arc::clone(&gate)));
        Self {
            runtime: runtime.clone(),
            session: session.clone(),
            catalog: catalog.clone(),
            tasks,
            fork: FakeSessionFork::new(),
            definition: DefinitionLayer::new(catalog, None),
            gate: Arc::clone(&gate),
            dispatch: DispatchLayer::new(gate, gates, background_enabled),
            execution: SyncExecution::new(
                runtime_service.clone(),
                session_service.clone(),
                Arc::clone(&results),
            ),
            results,
            runtime_service,
            session_service,
            last_plan: Mutex::new(None),
        }
    }

    /// 共享的派发台账。
    ///
    /// 结果层与恢复层装配时会拿同一个 `Arc`；用例也可以直接用它核对记录、补写协调器负责的
    /// 字段（例如失败类型）。
    pub fn gate(&self) -> Arc<DispatchGate> {
        Arc::clone(&self.gate)
    }

    /// 结果层：与本装配的派发链路共用同一份台账。
    pub fn results(&self) -> ResultLayer {
        ResultLayer::new(self.gate())
    }

    /// 恢复层：共用同一份台账与同一组上游服务。
    pub fn recovery(&self) -> RecoveryLayer {
        RecoveryLayer::new(
            self.gate(),
            self.runtime_service.clone(),
            self.session_service.clone(),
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
                Arc::clone(&self.results),
            )),
            background: Arc::new(BackgroundExecution::new(
                self.runtime_service.clone(),
                self.session_service.clone(),
                Arc::new(self.tasks.clone()),
                Arc::clone(&self.results),
            )),
            inherited: Arc::new(InheritedExecution::new(
                self.runtime_service.clone(),
                self.session_service.clone(),
                Some(self.fork_service()),
                Arc::new(self.tasks.clone()),
                Arc::clone(&self.results),
            )),
            results: Arc::new(self.results()),
            recovery: Arc::new(self.recovery()),
            task_runtime: Arc::new(self.tasks.clone()),
            runtime: self.runtime_service.clone(),
        })
    }

    /// 把本装配的会话分叉替身包装成执行层要的服务句柄。
    pub fn fork_service(&self) -> Arc<SessionForkService> {
        Arc::new(session_fork_service(self.fork.clone()))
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
    /// `fork` 为 `None` 时模拟宿主不提供会话分叉能力；执行层必须在分叉之前拒绝，因此此时
    /// [`Harness::fork`] 的调用记录必然为空。槽位释放时机与 [`Harness::dispatch_background`]
    /// 相同：`execute` 返回（受理）即归还，运行继续在任务侧推进（裁决 48）。
    pub async fn dispatch_inherited(
        &self,
        input: DispatchInput,
        caller: CallerContext,
        fork: Option<Arc<SessionForkService>>,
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
        let result = self.inherited(fork).execute(planned.plan).await;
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

    /// 用本装配的服务、任务运行时替身与给定分叉服务构造后台执行。
    fn background(&self) -> BackgroundExecution {
        BackgroundExecution::new(
            self.runtime_service.clone(),
            self.session_service.clone(),
            Arc::new(self.tasks.clone()),
            Arc::clone(&self.results),
        )
    }

    /// 用本装配的服务、任务运行时替身与给定分叉服务构造继承型执行。
    fn inherited(&self, fork: Option<Arc<SessionForkService>>) -> InheritedExecution {
        InheritedExecution::new(
            self.runtime_service.clone(),
            self.session_service.clone(),
            fork,
            Arc::new(self.tasks.clone()),
            Arc::clone(&self.results),
        )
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
        inherit_context: true,
        ..input("say hi")
    }
}
