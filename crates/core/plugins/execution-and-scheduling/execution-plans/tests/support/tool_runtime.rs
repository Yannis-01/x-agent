//! 工具运行时的替身：`FakeToolRuntime` 是 `ToolRuntimeService` 的完整后端。
//!
//! execution-plans 插件把两个目标工具注册到工具运行时上，Runtime 的 Loop 经它执行模型发出的工具
//! 调用。真实的工具运行时属于另一个插件的实现，被测插件的测试不能依赖它。这个替身按契约语义
//! 实现登记、注销、排空、准备与调用，让测试能做两件事：
//!
//! - 断言**装配做了什么**：登记了哪些工具、注销与排空的先后；
//! - 让一次工具调用真的走完“工具运行时 → 定义 → 执行体”这条链，而不是直接调用定义。
//!
//! 与真实实现的差别只在能力上：它不做授权校验、不排队，也从不拒绝一次已经找到定义的调用。
//!
//! 写法照 `agent-coordination/tests/support/fake_services.rs` 的 `FakeToolRuntime`。两个插件的测试
//! 代码不能互相引用，所以是复制而不是共享；这里的版本多了一个 [`FakeToolRuntime::refuse_tool`]。
//!
//! 假件可 `Clone`，克隆共享同一份状态。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tool_execution_contracts::{
    ScopeKey, ToolAccessPolicy, ToolAfterBinding, ToolAfterRegistration, ToolAskBinding,
    ToolAskRegistration, ToolBeforeBinding, ToolBeforeRegistration, ToolBodyOutput, ToolCall,
    ToolCallContext, ToolCatalog, ToolDefinition, ToolEffect, ToolExecution, ToolExecutionBinding,
    ToolExecutionFeedback, ToolExecutionMode, ToolExecutionRegistration, ToolExecutionState,
    ToolGateway, ToolGuardBinding, ToolGuardRegistration, ToolInfo, ToolInputRewriteBinding,
    ToolInputRewriteRegistration, ToolInvocationResult, ToolName, ToolOutcome, ToolPreparation,
    ToolPreparationFuture, ToolPreparedCall, ToolPreparedData, ToolRegistration,
    ToolRegistrationOptions, ToolRegistrationOwner, ToolRuntimeBackend, ToolRuntimeError,
    ToolRuntimeFuture, ToolRuntimeService, ToolSchemaQuery, ToolSchemaSnapshot, ToolSourceId,
};

/// 一条已受理的工具登记：名称、授权范围、定义本身与登记元数据。
struct RegisteredTool {
    /// 注册名。
    name: ToolName,
    /// 授权范围（装配给的根范围）。
    scope: ScopeKey,
    /// 定义本身：调用时由替身按它执行。
    definition: ToolDefinition,
    /// 登记时由装配给出的 owner（回执身份的一部分）。
    owner: ToolRegistrationOwner,
    /// 来源标识。
    source: ToolSourceId,
    /// 登记时 `options.enabled` 的取值：禁用的登记仍占位，但不参与查找。
    enabled: bool,
    /// 这一代登记的编号。
    generation: u64,
}

/// 工具运行时替身的共享状态。
#[derive(Default)]
struct ToolRuntimeState {
    /// 在册的工具，按登记顺序。
    registrations: Vec<RegisteredTool>,
    /// 全部登记成功的工具名，按登记顺序（注销后仍保留）。
    registered: Vec<String>,
    /// 被注销的工具名，按注销顺序。
    unregistered: Vec<String>,
    /// 被排空过的工具名，按排空顺序。
    drained: Vec<String>,
    /// 已准备、尚未调用的执行，按调用标识索引。
    preparations: BTreeMap<String, ToolExecution>,
    /// 被调用过的工具名，按调用顺序。
    invocations: Vec<String>,
    /// 跨动作的事件名，按发生顺序：`register:<name>` / `unregister:<name>` / `drain:<name>` /
    /// `invoke:<name>`。用例靠它断言清理步骤之间的先后。
    events: Vec<String>,
    /// 下一代登记编号。
    next_generation: u64,
    /// 登记时被拒绝的工具名。
    refused: Vec<String>,
}

/// `ToolRuntimeService` 的内存后端：登记、注销、排空、准备与调用都按契约语义实现。
#[derive(Clone, Default)]
pub struct FakeToolRuntime {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<Mutex<ToolRuntimeState>>,
}

impl FakeToolRuntime {
    /// 构造一个空的后端。
    pub fn new() -> Self {
        Self::default()
    }

    /// 取共享状态；`Mutex` 中毒时沿用内部数据。
    fn locked(&self) -> std::sync::MutexGuard<'_, ToolRuntimeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 全部登记成功的工具名，按登记顺序（注销后仍保留）。
    pub fn registered_names(&self) -> Vec<String> {
        self.locked().registered.clone()
    }

    /// 当前在册的工具名，按登记顺序。
    pub fn active_names(&self) -> Vec<String> {
        self.locked()
            .registrations
            .iter()
            .map(|tool| tool.name.as_str().to_owned())
            .collect()
    }

    /// 被注销的工具名，按注销顺序。
    pub fn unregistered_names(&self) -> Vec<String> {
        self.locked().unregistered.clone()
    }

    /// 被排空的工具名，按排空顺序。
    pub fn drained_names(&self) -> Vec<String> {
        self.locked().drained.clone()
    }

    /// 被调用过的工具名，按调用顺序。
    pub fn invoked_names(&self) -> Vec<String> {
        self.locked().invocations.clone()
    }

    /// 跨动作的事件名，按发生顺序（见 `ToolRuntimeState::events` 的说明）。
    pub fn events(&self) -> Vec<String> {
        self.locked().events.clone()
    }

    /// 之后登记名为 `name` 的工具时返回错误，用来表达“工具运行时拒绝了这次注册”。
    ///
    /// 例如同一个名字已经被别的来源注册。被拒绝的登记不留在册。
    pub fn refuse_tool(&self, name: &str) {
        self.locked().refused.push(name.to_owned());
    }

    /// 按名称取一份在册定义（没有时 `None`）。
    pub fn definition(&self, name: &str) -> Option<ToolDefinition> {
        self.locked()
            .registrations
            .iter()
            .find(|tool| tool.name.as_str() == name)
            .map(|tool| tool.definition.clone())
    }

    /// 在册登记是否全部启用（空表返回 `true`）。
    ///
    /// 装配应当把两个工具都登记成**启用**；禁用的登记既不参与查找也不参与 schema 投影，模型
    /// 看不到它，所以这一点值得直接断言。
    pub fn all_enabled(&self) -> bool {
        self.locked().registrations.iter().all(|tool| tool.enabled)
    }

    /// 按名称造一份展示信息；没有登记时 `None`。
    fn info(&self, name: &ToolName) -> Option<ToolInfo> {
        let state = self.locked();
        let tool = state.registrations.iter().find(|tool| tool.name == *name)?;
        Some(ToolInfo {
            scope: tool.scope.clone(),
            schema: tool.definition.schema(),
            aliases: Vec::new(),
            source: tool.source.clone(),
            owner: tool.owner.clone(),
            generation: tool.generation,
            display_order: 0,
            required_capabilities: tool.definition.required_capabilities.clone(),
            effect: tool.definition.effect(),
            subject_path: None,
        })
    }

    /// 按名称取一份定义的克隆（用于在没有锁的情况下执行）。
    fn definition_by_name(&self, name: &ToolName) -> Result<ToolDefinition, ToolRuntimeError> {
        self.locked()
            .registrations
            .iter()
            .find(|tool| tool.name == *name)
            .map(|tool| tool.definition.clone())
            .ok_or_else(|| ToolRuntimeError::NotFound { name: name.clone() })
    }
}

impl ToolCatalog for FakeToolRuntime {
    /// 登记一个定义并发出回执；脚本拒绝的名字和同名重复按契约拒绝。
    fn register(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        options: ToolRegistrationOptions,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        let mut state = self.locked();
        let name = definition.name.as_str().to_owned();
        if state.refused.iter().any(|refused| *refused == name) {
            return Err(ToolRuntimeError::Duplicate {
                name: definition.name,
            });
        }
        if state
            .registrations
            .iter()
            .any(|tool| tool.name == definition.name)
        {
            return Err(ToolRuntimeError::Duplicate {
                name: definition.name,
            });
        }
        let generation = state.next_generation;
        state.next_generation = state.next_generation.saturating_add(1);
        state.registered.push(name.clone());
        state.events.push(format!("register:{name}"));
        state.registrations.push(RegisteredTool {
            name: definition.name.clone(),
            scope: scope.clone(),
            definition,
            owner: options.owner,
            source: options.source,
            enabled: options.enabled,
            generation,
        });
        Ok(ToolRegistration::new(
            scope.clone(),
            state
                .registrations
                .last()
                .map(|tool| tool.name.clone())
                .expect("the registration was just pushed"),
            generation,
        ))
    }

    /// 按回执注销一个在册定义；返回它之前是否存在。
    fn unregister(&self, registration: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        let mut state = self.locked();
        let name = registration.name().as_str().to_owned();
        let before = state.registrations.len();
        state
            .registrations
            .retain(|tool| tool.name != *registration.name());
        state.unregistered.push(name.clone());
        state.events.push(format!("unregister:{name}"));
        Ok(state.registrations.len() != before)
    }

    /// 模型侧 schema 查询不在本套件的路径上：被调用即说明执行层越界。
    fn schemas(&self, _query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        unreachable!("the goal tests never query the model-facing schema snapshot")
    }

    /// 按名称与访问策略查一份展示信息；不在册或不许可见时 `None`。
    fn lookup(
        &self,
        name: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        if !access.permits_name(name) {
            return Ok(None);
        }
        Ok(self.info(name))
    }
}

impl ToolGateway for FakeToolRuntime {
    /// 找到定义、造好已准备调用，并把执行体存到内部表里等 `invoke` 取回。
    fn prepare<'a>(
        &'a self,
        call: ToolCall,
        context: ToolCallContext,
    ) -> ToolPreparationFuture<'a> {
        Box::pin(async move {
            let definition = self.definition_by_name(&call.name)?;
            let info = self
                .info(&call.name)
                .ok_or_else(|| ToolRuntimeError::NotFound {
                    name: call.name.clone(),
                })?;
            let mode = definition.execution_mode(&call.arguments);
            // 入参在执行之前先按定义里的校验器检查；不符合时这次调用在准备阶段就结束。
            definition.validate_input(&call.arguments)?;
            let call = Arc::new(call);
            let arguments = Arc::new(call.arguments.clone());
            let data = ToolPreparedData::new(
                call.clone(),
                arguments.clone(),
                context.clone(),
                Arc::new(info.clone()),
                mode,
            );
            let execution = ToolExecution::new(
                ToolPreparedData::new(call.clone(), arguments, context, Arc::new(info), mode),
                ToolExecutionFeedback::new(|_| Ok(())),
            );
            self.locked()
                .preparations
                .insert(call.call_id.as_str().to_owned(), execution);
            let binding = call.call_id.as_str().to_owned();
            Ok(ToolPreparation::Ready(ToolPreparedCall::new(
                Arc::new(data),
                binding,
            )))
        })
    }

    /// 已准备调用的执行模式来自定义自己的解析器。
    fn execution_mode(
        &self,
        prepared: &ToolPreparedCall,
    ) -> Result<ToolExecutionMode, ToolRuntimeError> {
        let call = prepared.data().call();
        let definition = self.definition_by_name(&call.name)?;
        Ok(definition.execution_mode(prepared.data().effective_arguments()))
    }

    /// 取回准备时存下的执行体，交给定义自己的执行体跑完，再把原始输出按描述器物化。
    fn invoke<'a>(
        &'a self,
        prepared: ToolPreparedCall,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        Box::pin(async move {
            let data = prepared.data();
            let call = data.call().clone();
            let arguments = data.effective_arguments().clone();
            let caller = data.context().access().caller().reference();
            let definition = self.definition_by_name(&call.name)?;
            let execution = self
                .locked()
                .preparations
                .remove(call.call_id.as_str())
                .ok_or(ToolRuntimeError::InvalidPreparation)?;
            {
                let mut state = self.locked();
                state.invocations.push(call.name.as_str().to_owned());
                state.events.push(format!("invoke:{}", call.name.as_str()));
            }
            let outcome = match definition.execute(execution).await? {
                ToolBodyOutput::Produced(raw) => {
                    ToolOutcome::Completed(definition.describe_output(&raw)?)
                }
                ToolBodyOutput::Denied { reason, code } => ToolOutcome::Denied { reason, code },
            };
            Ok(Arc::new(ToolInvocationResult::new(
                Arc::new(call),
                caller,
                Some(Arc::new(arguments)),
                None,
                Ok(outcome),
                ToolExecutionState::Returned,
            )))
        })
    }

    /// 预检拒绝不在本套件的路径上：被调用即说明执行层越界。
    fn reject<'a>(
        &'a self,
        _call: ToolCall,
        _context: ToolCallContext,
        _error: ToolRuntimeError,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        unreachable!("the goal tests never reject a call before dispatch")
    }
}

impl ToolRuntimeBackend for FakeToolRuntime {
    /// 记录一次排空；真实实现等的是在途调用，替身没有在途调用。
    fn drain_registration<'a>(
        &'a self,
        registration: &'a ToolRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        let mut state = self.locked();
        let name = registration.name().as_str().to_owned();
        state.drained.push(name.clone());
        state.events.push(format!("drain:{name}"));
        Box::pin(async { Ok::<(), ToolRuntimeError>(()) })
    }

    /// 守卫登记不在本套件的路径上。
    fn register_guard(
        &self,
        _binding: ToolGuardBinding,
    ) -> Result<ToolGuardRegistration, ToolRuntimeError> {
        unreachable!("the goal tests never register a tool guard")
    }

    /// 守卫注销不在本套件的路径上。
    fn unregister_guard(
        &self,
        _registration: &ToolGuardRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the goal tests never unregister a tool guard")
    }

    /// 结果后置不在本套件的路径上。
    fn register_after(
        &self,
        _binding: ToolAfterBinding,
    ) -> Result<ToolAfterRegistration, ToolRuntimeError> {
        unreachable!("the goal tests never register an after policy")
    }

    /// 结果后置注销不在本套件的路径上。
    fn unregister_after(
        &self,
        _registration: &ToolAfterRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the goal tests never unregister an after policy")
    }

    /// 结果后置排空不在本套件的路径上。
    fn drain_after<'a>(
        &'a self,
        _registration: &'a ToolAfterRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        unreachable!("the goal tests never drain an after policy")
    }

    /// 输入重写不在本套件的路径上。
    fn register_rewrite(
        &self,
        _binding: ToolInputRewriteBinding,
    ) -> Result<ToolInputRewriteRegistration, ToolRuntimeError> {
        unreachable!("the goal tests never register an input rewrite")
    }

    /// 输入重写注销不在本套件的路径上。
    fn unregister_rewrite(
        &self,
        _registration: &ToolInputRewriteRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the goal tests never unregister an input rewrite")
    }

    /// 执行扩展不在本套件的路径上。
    fn register_execution(
        &self,
        _binding: ToolExecutionBinding,
    ) -> Result<ToolExecutionRegistration, ToolRuntimeError> {
        unreachable!("the goal tests never register an execution extension")
    }

    /// 执行扩展注销不在本套件的路径上。
    fn unregister_execution(
        &self,
        _registration: &ToolExecutionRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the goal tests never unregister an execution extension")
    }

    /// 执行扩展排空不在本套件的路径上。
    fn drain_execution<'a>(
        &'a self,
        _registration: &'a ToolExecutionRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        unreachable!("the goal tests never drain an execution extension")
    }

    /// 审批询问不在本套件的路径上。
    fn register_ask(
        &self,
        _binding: ToolAskBinding,
    ) -> Result<ToolAskRegistration, ToolRuntimeError> {
        unreachable!("the goal tests never register an ask handler")
    }

    /// 审批询问注销不在本套件的路径上。
    fn unregister_ask(
        &self,
        _registration: &ToolAskRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the goal tests never unregister an ask handler")
    }

    /// 执行前策略不在本套件的路径上。
    fn register_before(
        &self,
        _binding: ToolBeforeBinding,
    ) -> Result<ToolBeforeRegistration, ToolRuntimeError> {
        unreachable!("the goal tests never register a before policy")
    }

    /// 执行前策略注销不在本套件的路径上。
    fn unregister_before(
        &self,
        _registration: &ToolBeforeRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the goal tests never unregister a before policy")
    }
}

/// 把工具运行时替身包装成可以交给装配的真实服务句柄。
pub fn tool_runtime_service(runtime: FakeToolRuntime) -> Arc<ToolRuntimeService> {
    Arc::new(ToolRuntimeService::new(Arc::new(runtime)))
}
