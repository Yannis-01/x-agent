//! Runtime 的内部调度实现：受理输入、维护实例注册表并按实例队列调度 worker。
//!
//! 本对象不实现对外契约，只提供固有方法供 `AgentRuntime` 调用；每组插件
//! 代次由 Runtime 创建一次，`sessionId → AgentInstance` 的目录因此天然共享。

use super::*;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use futures_util::FutureExt;
use tool_execution_contracts::ToolAuthority;

/// Runtime 的内部调度器。它持有一次插件代次的全部调度状态和 Cordis 上下文。
pub struct AgentRuntimeController<F: LoopFactory = DefaultLoopFactory>
where
    F::Handle: 'static,
{
    /// 本次插件代次的 Cordis 上下文；创建实例时向下游传递。
    pub(super) ctx: PluginRunContext,
    /// 本次插件代次的运行时标识，写入每个实例身份与报告归属校验。
    runtime_id: RuntimeId,
    /// 实例上限、排队容量、等待时限与终态保留策略。
    runtime_config: Arc<RuntimeConfig>,
    /// 为每个 Run 创建独立句柄的装配；实例持有其共享引用。
    loop_factory: Arc<F>,
    /// `SessionId → 实例` 目录与进行中的共享创建；发布与摘除都在同一把锁内完成。
    instance_directory: AgentRegistryHandle<F::Handle>,
}

impl AgentRuntimeController<DefaultLoopFactory> {
    /// 为本次代次装配带 Cordis 上下文的 Loop。
    pub fn init(
        ctx: PluginRunContext,
        tool_authority: Option<Arc<ToolAuthority>>,
    ) -> Result<Self, AgentError> {
        let mut loop_factory = DefaultLoopFactory::new().with_plugin_ctx(ctx.clone());
        if let Some(authority) = tool_authority {
            loop_factory = loop_factory.with_tool_authority(authority);
        }
        Self::assemble(ctx, RuntimeConfig::default(), loop_factory)
    }

    /// 产品装配使用更小的进程内报告窗口；会话关闭监听会释放实例，
    /// 保留报告只需要覆盖短期重连，不再常驻一小时历史。
    pub fn with_low_footprint_config(
        ctx: PluginRunContext,
        tool_authority: Option<Arc<ToolAuthority>>,
    ) -> Result<Self, AgentError> {
        let mut loop_factory = DefaultLoopFactory::new().with_plugin_ctx(ctx.clone());
        if let Some(authority) = tool_authority {
            loop_factory = loop_factory.with_tool_authority(authority);
        }
        let runtime_config = RuntimeConfig {
            outcome_capacity: 32,
            outcome_retention: std::time::Duration::from_secs(300),
            ..RuntimeConfig::default()
        };
        Self::assemble(ctx, runtime_config, loop_factory)
    }
}

impl<F> AgentRuntimeController<F>
where
    F: LoopFactory + 'static,
    F::Handle: 'static,
{
    /// 装配自定义 Loop，供组合根和测试替换执行侧；会话统一经上下文插件获取或创建。
    pub fn with_delegates(
        ctx: PluginRunContext,
        runtime_config: RuntimeConfig,
        loop_factory: F,
    ) -> Result<Self, AgentError>
    where
        F: RuntimeLoopFactory,
    {
        Self::assemble(ctx, runtime_config, loop_factory)
    }

    /// 校验限额与默认模型，然后建立本次代次的实例注册表。
    fn assemble(
        ctx: PluginRunContext,
        runtime_config: RuntimeConfig,
        loop_factory: F,
    ) -> Result<Self, AgentError>
    where
        F: RuntimeLoopFactory,
    {
        validate_runtime_config(&runtime_config)?;
        ctx.get::<session_state_contracts::SessionStateService>()
            .map_err(|_| AgentError::SessionUnavailable)?;
        let instance_directory = Arc::new(Mutex::new(AgentRegistry::default()));
        let loop_factory =
            loop_factory.with_input_observer(confirmation::observer(&instance_directory));
        session_work::register(&ctx, &instance_directory)?;
        let controller = Self {
            ctx,
            runtime_id: format!("runtime-{}", NEXT_RUNTIME.fetch_add(1, Ordering::Relaxed)).into(),
            runtime_config: Arc::new(runtime_config),
            loop_factory: Arc::new(loop_factory),
            instance_directory,
        };
        // 权限等待监听属于本代次的 Cordis 上下文：随代次撤销释放，不跨代次残留。
        permission_wait::register::<F>(
            controller.ctx.clone(),
            Arc::clone(&controller.instance_directory),
        )?;
        // 任务终态通知同样落在本代次：订阅 task.notification，按会话把通知投进插队队列。
        task_notification::register::<F>(
            controller.ctx.clone(),
            Arc::clone(&controller.instance_directory),
        )?;
        Ok(controller)
    }

    /// 受理一条输入；返回回执后由该实例的 worker 执行。
    pub async fn run_agent(&self, request: RunAgentRequest) -> Result<RunAgentReceipt, AgentError> {
        self.accept_input(request).await.map(|(receipt, _)| receipt)
    }

    /// 只返回已发布实例的控制句柄；创建中的占位不可见。
    pub fn get(&self, session_id: &SessionId) -> Option<AgentHandle<F::Handle>> {
        self.get_instance(session_id)
    }

    /// 实例目录句柄；插队输入的收集监听器按会话定位实例。
    pub(super) fn directory(&self) -> AgentRegistryHandle<F::Handle> {
        Arc::clone(&self.instance_directory)
    }

    /// 读取指定会话已发布代次的快照。
    pub fn status(&self, session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        Ok(self.get(session_id).ok_or(AgentError::NotFound)?.status())
    }

    /// 列出全部公开会话的实例快照。
    pub fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        let agent_instances = self
            .instance_directory
            .lock()
            .unwrap()
            .entries
            .values()
            .cloned()
            .collect::<Vec<_>>();
        Ok(agent_instances
            .iter()
            .map(|agent_instance| agent_instance.snapshot())
            .collect())
    }

    /// Runtime 内部调用只中断当前实例的 Run，不再选择或取消队列命令。
    pub async fn abort(&self, session_id: &SessionId) -> Result<AbortReceipt, AgentError> {
        self.serialized(session_id, |instance| {
            instance.ok_or(AgentError::NotFound)?.request_abort(None)
        })
    }

    /// 关闭实例并移出实例注册表；不卸载、不删除会话。
    ///
    /// 创建中的会话按 `ClosingDuringCreation` 结束：移除共享创建项并取消 closed 令牌，
    /// 等待同一 future 的请求都会收到稳定错误。
    pub async fn dispose(&self, session_id: &SessionId) -> Result<(), AgentError> {
        let handle = {
            let mut registry = self.instance_directory.lock().unwrap();
            if let Some(slot) = registry.creating.remove(session_id) {
                slot.tokens.closed.cancel();
                return Ok(());
            }
            match registry.entries.get(session_id) {
                Some(agent_instance) => {
                    AgentHandle::new(agent_instance.clone(), &self.instance_directory)
                }
                None => return Err(AgentError::NotFound),
            }
        };
        handle.dispose().await
    }

    /// 先关闭全局受理门禁，再按模式收敛所有实例；进行中的创建以 `RuntimeClosed` 结束。
    pub async fn shutdown(&self, mode: ShutdownMode) -> Result<(), AgentError> {
        let (agent_instances, creations, creation_tasks) = {
            let mut registry = self.instance_directory.lock().unwrap();
            if registry.lifecycle == RuntimeLifecycle::Closed {
                return Ok(());
            }
            registry.lifecycle = RuntimeLifecycle::Closing;
            let creations = registry
                .creating
                .drain()
                .map(|(_, slot)| slot)
                .collect::<Vec<_>>();
            let creation_tasks = creations
                .iter()
                .filter_map(|slot| slot.task.lock().unwrap().take())
                .collect::<Vec<_>>();
            let agent_instances = registry.entries.values().cloned().collect::<Vec<_>>();
            (agent_instances, creations, creation_tasks)
        };
        for slot in &creations {
            slot.tokens.shutdown.cancel();
        }
        // 取消后等创建 future 结束，确保等待者先拿到错误再收敛实例。
        for task in creation_tasks {
            let _ = task.await;
        }
        for agent_instance in &agent_instances {
            agent_instance.begin_shutdown(mode);
        }
        let results = futures_util::future::join_all(
            agent_instances
                .iter()
                .map(|agent_instance| agent_instance.join_worker()),
        )
        .await;
        for result in results {
            result?;
        }
        let mut registry = self.instance_directory.lock().unwrap();
        registry.entries.clear();
        registry.lifecycle = RuntimeLifecycle::Closed;
        Ok(())
    }

    /// 读取全局受理门禁状态。
    pub fn lifecycle(&self) -> RuntimeLifecycle {
        self.instance_directory.lock().unwrap().lifecycle
    }

    /// 在同一受理点绑定代次并提交回执。
    async fn accept_input(
        &self,
        mut request: RunAgentRequest,
    ) -> Result<(RunAgentReceipt, AgentHandle<F::Handle>), AgentError> {
        if self.lifecycle() != RuntimeLifecycle::Open {
            return Err(AgentError::RuntimeClosed);
        }
        normalize_request(&mut request)?;
        // 会话标识先于模型档案绑定取出：绑定失败时它同时是诊断日志的归属。
        let session_id = request.session_id.clone();
        use core_runtime_services::llm::profiles::{PROFILE_IDENTITY, SessionProfiles};
        match self.ctx.get::<SessionProfiles>() {
            Ok(views) => views
                .call(|v, _| v.bind_request(&mut request))
                .map_err(|_| {
                    session_unavailable(&session_id, "model_profile_service_call_failed")
                })??,
            Err(
                cordis_plugin_sdk::ServiceLookupError::Missing { .. }
                | cordis_plugin_sdk::ServiceLookupError::Undeclared { .. },
            ) if !request.agent_options.extras.contains_key(PROFILE_IDENTITY) => {}
            Err(error) => {
                return Err(session_unavailable_caused(
                    &session_id,
                    "model_profile_service_unavailable",
                    Some(error.code()),
                ));
            }
        }
        let (agent_instance, needs_session) = match registry::acquire_instance(
            &self.instance_directory,
            &session_id,
            self.runtime_config.max_instances,
            |tokens| self.creation_future(tokens, &request),
        )? {
            InstanceAcquisition::Create(slot) => {
                // 创建者被取消时让共享 future 以 CreationInterrupted 结束并清理注册表项。
                let _guard = registry::CreatorGuard(slot.tokens.aborted.clone());
                let (agent_instance, receipt) = slot.result.clone().await?;
                return Ok((
                    receipt,
                    AgentHandle::new(agent_instance, &self.instance_directory),
                ));
            }
            // 共享创建 future 已经准备过会话。
            InstanceAcquisition::Join(slot) => (slot.result.clone().await?.0, false),
            // 复用已发布实例时，会话准备推迟到准入之后：被拒绝的输入不该产生会话查询。
            InstanceAcquisition::Live(agent_instance) => (agent_instance, true),
        };
        let admission = {
            let registry = self.instance_directory.lock().unwrap();
            if registry.lifecycle != RuntimeLifecycle::Open {
                Err(AgentError::RuntimeClosed)
            } else {
                match registry.entries.get(&session_id) {
                    Some(current) if Arc::ptr_eq(current, &agent_instance) => Ok(()),
                    // 另一代次已接管该会话：本请求在竞争中落后。
                    Some(_) => Err(AgentError::StaleInstance),
                    // 代次在输入发布前被处置或退役。
                    None => Err(agent_instance
                        .current_admission_error()
                        .unwrap_or(AgentError::StaleInstance)),
                }
            }
        };
        admission?;
        // 准入阶段在锁外派发，受理时在串行区重新合并。
        self.admit(&agent_instance, &request.agent_options).await?;
        if needs_session {
            timeout(
                self.runtime_config.creation_timeout,
                prepare_session(self.ctx.clone(), session_id.clone()),
            )
            .await
            .map_err(|_| AgentError::CreationTimeout)??;
        }
        // 未声明插队语义时按插队受理。
        let steer = request.steer.unwrap_or(true);
        let receipt = agent_instance.admit_client_input(
            request.prompt,
            QueueKind::from_steer(steer),
            request.is_mute,
            request.limits,
            Some(&request.agent_options),
            || Ok(()),
        )?;
        Ok((
            receipt,
            AgentHandle::new(agent_instance, &self.instance_directory),
        ))
    }

    /// 派发准入 waterfall；订阅方可以否决这次输入。
    ///
    /// 合并在返回后的状态锁内完成，因此并发准入不会互相覆盖；监听器故障按失败关闭处理。
    async fn admit(
        &self,
        agent_instance: &Arc<AgentInstance<F::Handle>>,
        requested: &AgentOptions,
    ) -> Result<(), AgentError> {
        let current = agent_instance.current_options()?;
        let admission = ev::AgentInputAdmission {
            current,
            requested: requested.clone(),
        };
        self.ctx
            .waterfall::<ev::AgentInputAdmissionWaterfall, _, _>(admission, |_| async move {
                Ok(Ok(()))
            })
            .await
            .map_err(|_| AgentError::InstanceFaulted)??;
        admission::merge_options(&agent_instance.current_options()?, requested).map(|_| ())
    }

    /// 为一个会话构建共享创建 future：准备上下文、构造实例、受理创建者输入并发布。
    fn creation_future(
        &self,
        tokens: registry::CreationTokens,
        request: &RunAgentRequest,
    ) -> registry::CreationFuture<F::Handle> {
        let registry_handle = self.instance_directory.clone();
        let ctx = self.ctx.clone();
        let runtime_id = self.runtime_id.clone();
        let session_id = request.session_id.clone();
        let agent_options = request.agent_options.clone();
        let prompt = request.prompt.clone();
        let limits = request.limits.clone();
        let is_mute = request.is_mute;
        // 未声明插队语义时按插队受理。
        let steer = request.steer.unwrap_or(true);
        // 交互式语义来自进程的启动方式，同一进程内的实例一致；单次输入不能改写它。
        // 启动上下文晚于 Runtime 挂载，因此在创建实例时读取。
        let interactive = core_runtime_services::launch_mode(&self.ctx).is_interactive();
        let runtime_config = self.runtime_config.clone();
        let loop_factory = self.loop_factory.clone();
        let generation = tokens.generation;
        let recovery_claim = core_runtime_services::recovery::current_claim();
        let device = super::recovery::device_admission();
        let managed = core_runtime_services::recovery::work_item_turn();
        let request_principal = core_runtime_services::llm::model_route_principal();
        let future: BoxFuture<'static, Result<registry::CreatedInstance<F::Handle>, AgentError>> =
            Box::pin(async move {
                let fail = |error: AgentError| {
                    registry::withdraw_creation(&registry_handle, &session_id, generation);
                    error
                };
                if tokens.shutdown.is_cancelled() {
                    return Err(fail(AgentError::RuntimeClosed));
                }
                if tokens.closed.is_cancelled() {
                    return Err(fail(AgentError::ClosingDuringCreation));
                }
                if tokens.aborted.is_cancelled() {
                    return Err(fail(AgentError::CreationInterrupted));
                }
                let prepared = tokio::select! {
                    biased;
                    _ = tokens.shutdown.cancelled() => Err(AgentError::RuntimeClosed),
                    _ = tokens.closed.cancelled() => Err(AgentError::ClosingDuringCreation),
                    _ = tokens.aborted.cancelled() => Err(AgentError::CreationInterrupted),
                    prepared = timeout(
                        runtime_config.creation_timeout,
                        prepare_session(ctx.clone(), session_id.clone()),
                    ) => prepared.unwrap_or(Err(AgentError::CreationTimeout)),
                };
                if let Err(error) = prepared {
                    return Err(fail(error));
                }
                // 继承位置：根实例自己就是根，不查任何东西；子实例优先复用已在册的父身份，
                // 父实例不在本代次时再按会话树回溯（持久化事实，重启后同样成立）。
                let lineage = match agent_options.parent_agent_id.as_ref() {
                    None => InstanceLineage::default(),
                    Some(parent_agent_id) => {
                        // 按代理标识找父实例：注册表按会话索引，恢复场景下两者可能不一致。
                        let parent = registry_handle
                            .lock()
                            .unwrap()
                            .entries
                            .values()
                            .find(|instance| {
                                instance.identity.agent_id.as_str() == parent_agent_id.as_str()
                            })
                            .map(|instance| super::lineage::parent_lineage(&instance.identity));
                        match parent {
                            Some(lineage) => lineage,
                            None => super::lineage::tree_lineage(&ctx, &session_id).await,
                        }
                    }
                };
                // 调用方没有声明工具名单时，用运行时默认策略补全；合并规则不会替它补。
                let mut agent_options = agent_options;
                agent_options
                    .presenter
                    .tool_policy
                    .get_or_insert_with(|| runtime_config.default_tool_policy.clone());
                let identity = identity_for_instance(
                    runtime_id.clone(),
                    format!("{runtime_id}-i{generation}").into(),
                    &session_id,
                    lineage,
                    &agent_options,
                );
                let serial = registry_handle.lock().unwrap().serial(&session_id);
                let agent_instance = AgentInstance::new(AgentInstanceAssembly {
                    serial,
                    ctx,
                    identity,
                    session_id: session_id.clone(),
                    generation,
                    agent_options,
                    interactive,
                    runtime_config: runtime_config.clone(),
                    loop_factory,
                });
                let publish = || {
                    let mut registry = registry_handle.lock().unwrap();
                    if registry.lifecycle != RuntimeLifecycle::Open {
                        Err(AgentError::RuntimeClosed)
                    } else if tokens.aborted.is_cancelled() {
                        Err(AgentError::CreationInterrupted)
                    } else if registry
                        .creating
                        .get(&session_id)
                        .map(|slot| slot.tokens.generation)
                        != Some(generation)
                    {
                        Err(AgentError::ClosingDuringCreation)
                    } else {
                        registry.creating.remove(&session_id);
                        registry
                            .entries
                            .insert(session_id.clone(), agent_instance.clone());
                        Ok(())
                    }
                };
                let accept = async {
                    agent_instance.admit_client_input(
                        prompt,
                        QueueKind::from_steer(steer),
                        is_mute,
                        limits,
                        None,
                        publish,
                    )
                };
                let accept = super::recovery::with_device_admission(device, accept);
                let accept = core_runtime_services::recovery::with_work_item_turn(managed, accept);
                let accepted = core_runtime_services::llm::with_model_route_principal(
                    request_principal,
                    async {
                        match recovery_claim {
                            Some(key) => {
                                core_runtime_services::recovery::with_claim(key, accept).await
                            }
                            None => accept.await,
                        }
                    },
                )
                .await;
                let receipt = match accepted {
                    Ok(receipt) => receipt,
                    Err(error) => return Err(fail(error)),
                };
                Ok((agent_instance, receipt))
            });
        // 创建者、Join 请求和后台任务都可能轮询它；不能借用轮询者的提交上下文。
        let creation =
            agent_observation::with_incoming_context(agent_observation::incoming(), future);
        agent_observation::inherit_context(creation)
            .boxed()
            .shared()
    }

    /// 只返回已发布实例，创建阶段的快照不可见。
    fn get_instance(&self, session_id: &SessionId) -> Option<AgentHandle<F::Handle>> {
        let agent_instance = self
            .instance_directory
            .lock()
            .unwrap()
            .entries
            .get(session_id)
            .cloned()?;
        Some(AgentHandle::new(agent_instance, &self.instance_directory))
    }
}

/// 经上下文插件取得会话的上下文；会话尚未创建时由上下文插件创建。
///
/// 上下文服务取不到、或它的调用代次已失效，都属于「新实例无法准备会话」：公开契约把它们
/// 折叠成 [`AgentError::SessionUnavailable`]，因此这里必须先留下上游失败。会话上下文本身
/// 加载失败是另一类原因，保留 `SessionLoadFailed`。
async fn prepare_session(ctx: PluginRunContext, session_id: SessionId) -> Result<(), AgentError> {
    let service = ctx.get::<ContextService>().map_err(|error| {
        session_unavailable_caused(
            &session_id,
            "context_service_unavailable",
            Some(error.code()),
        )
    })?;
    let session = session_id.clone();
    let prepared = service
        .call_async(
            |service, _| async move { session_context(service.api.as_ref(), &session).await },
        )
        .await
        .map_err(|_| session_unavailable(&session_id, "context_service_call_failed"))?;
    // Runtime 只负责确保会话上下文存在；装配请求上下文时由 Loop 自行读取。
    prepared.map(|_| ()).map_err(|error| {
        use context_management_contracts::context::ViewError;
        let error_type = match error {
            ViewError::SessionAlreadyExists => "session_already_exists",
            ViewError::SessionNotFound => "session_not_found",
            ViewError::InvalidRevision => "invalid_revision",
            ViewError::Internal(_) => "internal",
        };
        agent_telemetry::event!(
            Warn,
            "session_context_load_failed",
            session_id = session_id.as_str(),
        );
        tracing::warn!(
            target: crate::LOG_TARGET,
            session_id = session_id.as_str(),
            "error.type" = error_type,
            "session_context_load_failed"
        );
        AgentError::SessionLoadFailed
    })
}

/// 拒绝会让实例无法受理或无法结算的零值配置。
fn validate_runtime_config(runtime_config: &RuntimeConfig) -> Result<(), AgentError> {
    if runtime_config.max_instances == 0
        || runtime_config.outcome_capacity == 0
        || runtime_config.creation_timeout.is_zero()
        || runtime_config.drain_timeout.is_zero()
        || runtime_config.outcome_retention.is_zero()
    {
        return Err(AgentError::ConfigError);
    }
    Ok(())
}

/// 规范字符串和名单；默认工具策略留到实例落实例时再补。
fn normalize_request(request: &mut RunAgentRequest) -> Result<(), AgentError> {
    let agent_options = &mut request.agent_options;
    request.session_id = request.session_id.as_str().trim().into();
    agent_options.agent_id = agent_options.agent_id.as_str().trim().into();
    agent_options.parent_agent_id = agent_options
        .parent_agent_id
        .as_ref()
        .map(|id| id.as_str().trim().into());
    agent_options.agent_name = agent_options.agent_name.trim().to_owned();
    // `agent_type` 是可选标签：调用方未指定时保留空串，不合成默认类型。
    agent_options.agent_type = agent_options.agent_type.trim().to_owned();
    agent_options.system_prompt = agent_options.system_prompt.trim().to_owned();
    if request.session_id.as_str().trim().is_empty()
        || request.prompt.text.trim().is_empty()
        || request
            .prompt
            .parts
            .iter()
            .any(|part| !matches!(part, PromptPart::Text { .. }))
        || agent_options.agent_id.is_empty()
        || agent_options.agent_name.is_empty()
        || agent_options.parent_agent_id.as_ref() == Some(&agent_options.agent_id)
    {
        return Err(AgentError::InvalidInput);
    }
    // 调用方未指定模型时保持为空：模型由模型服务按会话选择或部署默认值解析，
    // Runtime 不注入 `default_model` 这类占位快照，避免把它当成真实模型传给下游。
    if let Some(model) = &mut agent_options.presenter.model {
        // 模型目标的两个字段都必填：provider 是路由的一部分，空串无法路由到任何接入；
        // 模型标识同样必填。
        model.provider = model.provider.trim().to_owned();
        model.model = model.model.trim().to_owned();
        model.reasoning_effort = model
            .reasoning_effort
            .as_ref()
            .map(|value| value.trim().to_owned());
        if model.provider.is_empty() || model.model.is_empty() {
            return Err(AgentError::InvalidInput);
        }
    }
    // 只规范化调用方声明的名单。未声明时保持 `None`：默认策略在实例落实例时补，
    // 否则「未声明」会被当成「显式声明默认值」，把实例上收窄过的名单放大回去。
    fn names(values: &mut Vec<String>) {
        *values = values
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        values.sort();
        values.dedup()
    }
    if let Some(policy) = &mut agent_options.presenter.tool_policy {
        names(&mut policy.deny);
        if let Some(allow) = &mut policy.allow {
            names(allow)
        }
    }
    Ok(())
}
