//! Runtime 的内部调度实现：受理输入、维护实例目录并按实例队列调度 worker。
//!
//! 本对象不实现对外契约，只提供固有方法供 `AgentRuntimeController` 调用；每组插件
//! 代次由 Controller 创建一次，`sessionId → AgentInstance` 的目录因此天然共享。

use super::*;

/// Runtime 的内部调度服务。它持有一次插件代次的全部调度状态和 Cordis 上下文。
pub struct AgentRuntimeService<F: LoopFactory = DefaultLoopFactory, S = InMemorySessionDelegate> {
    /// 本次插件代次的 Cordis 上下文；创建实例时向下游传递。
    ctx: PluginRunContext,
    /// 本次插件代次的运行时标识，写入每个实例身份与报告归属校验。
    runtime_id: RuntimeId,
    /// 实例上限、排队容量、等待时限与终态保留策略。
    runtime_config: Arc<RuntimeConfig>,
    /// 为每个 Run 创建独立句柄的装配；实例持有其共享引用。
    loop_factory: Arc<F>,
    /// 在实例发布前查询、恢复或创建会话。
    session_preparer: S,
    /// 启用上下文装配时记录的公开对话，供同一实例的后续输入复用。
    conversation_history: Option<ConversationHistory>,
    /// `SessionLane → Creating | Live` 实例目录；创建占位与发布在同一把锁内完成。
    instance_directory: AgentRegistryHandle<F::Handle>,
}

impl AgentRuntimeService<DefaultLoopFactory, InMemorySessionDelegate> {
    /// 从本次代次的 Cordis 上下文组装生产实现。
    ///
    /// 模型由宿主发布为 `SharedModel` 服务：存在时用它装配公开对话，不存在时退回
    /// 本地占位模型。运行时限额使用契约默认值，后续可由宿主扩展配置覆盖。
    pub fn init(ctx: PluginRunContext) -> Result<Self, AgentError> {
        match published_model(&ctx) {
            Some(model) => Self::with_model(ctx, RuntimeConfig::default(), model),
            None => Self::assemble(
                ctx,
                RuntimeConfig::default(),
                DefaultLoopFactory::new(
                    DefaultContext::default(),
                    SharedModel::new(DelayedMockModel),
                    EmptyDelegates,
                ),
                InMemorySessionDelegate::default(),
                None,
            ),
        }
    }

    /// 用宿主提供的模型装配公开对话；模型只进入实例执行装配，不成为 Runtime 字段。
    pub fn with_model(
        ctx: PluginRunContext,
        runtime_config: RuntimeConfig,
        model: SharedModel,
    ) -> Result<Self, AgentError> {
        let conversation_history = ConversationHistory::default();
        Self::assemble(
            ctx,
            runtime_config,
            DefaultLoopFactory::new(
                DefaultContext(Some(conversation_history.clone())),
                model,
                EmptyDelegates,
            ),
            InMemorySessionDelegate::default(),
            Some(conversation_history),
        )
    }
}

impl<F, S> AgentRuntimeService<F, S>
where
    F: LoopFactory + 'static,
    F::Handle: 'static,
    S: SessionDelegate + 'static,
{
    /// 装配自定义 Loop 与会话准备实现，供组合根和测试替换执行侧。
    pub fn with_delegates(
        ctx: PluginRunContext,
        runtime_config: RuntimeConfig,
        loop_factory: F,
        session_preparer: S,
    ) -> Result<Self, AgentError> {
        Self::assemble(ctx, runtime_config, loop_factory, session_preparer, None)
    }

    /// 校验限额与默认模型，然后建立本次代次的实例目录。
    fn assemble(
        ctx: PluginRunContext,
        runtime_config: RuntimeConfig,
        loop_factory: F,
        session_preparer: S,
        conversation_history: Option<ConversationHistory>,
    ) -> Result<Self, AgentError> {
        validate_runtime_config(&runtime_config)?;
        Ok(Self {
            ctx,
            runtime_id: format!("runtime-{}", NEXT_RUNTIME.fetch_add(1, Ordering::Relaxed)).into(),
            runtime_config: Arc::new(runtime_config),
            loop_factory: Arc::new(loop_factory),
            session_preparer,
            conversation_history,
            instance_directory: Arc::new(Mutex::new(AgentRegistry::default())),
        })
    }

    /// 受理一条输入；返回回执后由该实例的 worker 执行。
    pub async fn run_agent(&self, request: RunAgentRequest) -> Result<RunAgentReceipt, AgentError> {
        self.accept_input(request, None)
            .await
            .map(|(receipt, _)| receipt)
    }

    /// 只返回已发布实例的控制句柄；创建中的占位不可见。
    pub fn get(&self, session_id: &SessionId) -> Option<AgentHandle<F::Handle>> {
        self.get_lane(&SessionLane {
            session_id: session_id.clone(),
            persistent: false,
        })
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
            .iter()
            .filter_map(|(session_lane, entry)| match entry {
                AgentEntry::Live(agent_instance) if !session_lane.persistent => {
                    Some(agent_instance.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        Ok(agent_instances
            .iter()
            .map(|agent_instance| agent_instance.snapshot())
            .collect())
    }

    /// 中断会话当前活动 Run；排队输入不受影响。
    pub async fn abort(&self, session_id: &SessionId) -> Result<AbortReceipt, AgentError> {
        self.get(session_id)
            .ok_or(AgentError::NotFound)?
            .abort()
            .await
    }

    /// 关闭实例并移出实例目录；不卸载、不删除会话。
    pub async fn dispose(&self, session_id: &SessionId) -> Result<(), AgentError> {
        let handle = {
            let mut registry = self.instance_directory.lock().unwrap();
            let session_lane = SessionLane {
                session_id: session_id.clone(),
                persistent: false,
            };
            match registry.entries.get(&session_lane) {
                Some(AgentEntry::Creating(creation_transaction)) => {
                    creation_transaction
                        .publish_result
                        .send_replace(Some(Err(AgentError::ClosingDuringCreation)));
                    registry.entries.remove(&session_lane);
                    return Ok(());
                }
                Some(AgentEntry::Live(agent_instance)) => {
                    AgentHandle::new(agent_instance.clone(), &self.instance_directory)
                }
                None => return Err(AgentError::NotFound),
            }
        };
        handle.dispose().await
    }

    /// 先关闭全局受理门禁，再按模式收敛所有实例。
    pub async fn shutdown(&self, mode: ShutdownMode) -> Result<(), AgentError> {
        let agent_instances = {
            let mut registry = self.instance_directory.lock().unwrap();
            if registry.lifecycle == RuntimeLifecycle::Closed {
                return Ok(());
            }
            registry.lifecycle = RuntimeLifecycle::Closing;
            registry.entries.retain(|_, entry| match entry {
                AgentEntry::Creating(creation_transaction) => {
                    creation_transaction
                        .publish_result
                        .send_replace(Some(Err(AgentError::RuntimeClosed)));
                    false
                }
                AgentEntry::Live(_) => true,
            });
            registry
                .entries
                .values()
                .filter_map(|entry| match entry {
                    AgentEntry::Live(agent_instance) => Some(agent_instance.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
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

    /// 获取持久会话当前代次的句柄。
    pub fn persistent_handle(&self, session_id: &SessionId) -> Option<AgentHandle<F::Handle>> {
        self.get_lane(&SessionLane {
            session_id: session_id.clone(),
            persistent: true,
        })
    }

    /// 在持久会话的活动槽内执行应用回调，等执行及持久化都结算后再放行下一项。
    pub async fn run_persistent_turn<R>(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        execute: impl AsyncFnOnce(CancellationToken) -> (PersistentTurnReport, R),
    ) -> Result<R, AgentError>
    where
        R: Send + 'static,
    {
        let request = RunAgentRequest::new(
            session_id,
            Prompt::text(turn_id.as_str()),
            AgentOptions::new("persistent-turn".into(), "persistent-turn"),
        );
        self.run_hosted(request, move |input| async move {
            let LoopInput {
                runtime_id,
                session_id,
                agent_instance_id,
                submission_id,
                run_id,
                cancellation,
                ..
            } = input;
            let (turn_report, business_value) = execute(cancellation).await;
            let mut report = LoopReport::completed(
                runtime_id,
                session_id,
                agent_instance_id,
                submission_id,
                run_id,
            );
            report.outcome = turn_report.outcome;
            report.reply = turn_report.reply;
            report.usage = turn_report.usage;
            report.turns.push(TurnSummary {
                turn_id,
                succeeded: report.outcome == LoopOutcome::Completed,
                usage: report.usage.clone(),
                finalize_complete: true,
                ..Default::default()
            });
            (report, business_value)
        })
        .await
    }

    /// 在同一受理点绑定代次、提交回执与可选的宿主执行入口。
    async fn accept_input(
        &self,
        mut request: RunAgentRequest,
        host_dispatch: Option<HostedRunDispatch>,
    ) -> Result<(RunAgentReceipt, AgentHandle<F::Handle>), AgentError> {
        if self.lifecycle() != RuntimeLifecycle::Open {
            return Err(AgentError::RuntimeClosed);
        }
        normalize_request(&mut request, &self.runtime_config, host_dispatch.is_some())?;
        let session_lane = SessionLane {
            session_id: request.session_id.clone(),
            persistent: host_dispatch.is_some(),
        };
        let agent_instance = match registry::acquire_instance(
            &self.instance_directory,
            &session_lane,
            &request,
            self.runtime_config.max_instances,
        )? {
            InstanceAcquisition::Create(creation_reservation) => {
                let mut published = creation_reservation
                    .creation_transaction
                    .publish_result
                    .subscribe();
                let preparation = tokio::select! {
                    biased;
                    retired = published.wait_for(Option::is_some) => {
                        let reason = retired.ok().and_then(|value| {
                            value.as_ref().and_then(|result| result.as_ref().err()).copied()
                        });
                        Err(reason.unwrap_or(AgentError::CreationInterrupted))
                    },
                    prepared = timeout(self.runtime_config.creation_timeout, self.prepare_session(&request, &session_lane, true)) => {
                        prepared.unwrap_or(Err(AgentError::CreationTimeout))
                    },
                };
                let mut registry = self.instance_directory.lock().unwrap();
                if !matches!(registry.entries.get(&creation_reservation.session_lane), Some(AgentEntry::Creating(creation_transaction)) if Arc::ptr_eq(creation_transaction, &creation_reservation.creation_transaction))
                {
                    return Err(published
                        .borrow()
                        .as_ref()
                        .and_then(|result| result.as_ref().err())
                        .copied()
                        .unwrap_or(AgentError::ClosingDuringCreation));
                }
                if let Err(error) = preparation {
                    registry.entries.remove(&creation_reservation.session_lane);
                    creation_reservation
                        .creation_transaction
                        .publish_result
                        .send_replace(Some(Err(error)));
                    return Err(error);
                }
                let identity = AgentIdentity {
                    runtime_id: self.runtime_id.clone(),
                    session_id: request.session_id.clone(),
                    agent_instance_id: format!(
                        "{}-i{}",
                        self.runtime_id, creation_reservation.instance_generation
                    )
                    .into(),
                };
                let agent_instance = AgentInstance::new(AgentInstanceAssembly {
                    ctx: self.ctx.clone(),
                    identity,
                    session_lane: session_lane.clone(),
                    generation: creation_reservation.instance_generation,
                    agent_options: request.agent_options,
                    runtime_config: self.runtime_config.clone(),
                    loop_factory: self.loop_factory.clone(),
                    conversation_history: self.conversation_history.clone(),
                });
                let receipt = agent_instance.accept_input(request.prompt, host_dispatch)?;
                registry.entries.insert(
                    session_lane.clone(),
                    AgentEntry::Live(agent_instance.clone()),
                );
                creation_reservation
                    .creation_transaction
                    .publish_result
                    .send_replace(Some(Ok(agent_instance.clone())));
                return Ok((
                    receipt,
                    AgentHandle::new(agent_instance, &self.instance_directory),
                ));
            }
            InstanceAcquisition::Join(creation_transaction) => {
                let mut published = creation_transaction.publish_result.subscribe();
                let created = published
                    .wait_for(Option::is_some)
                    .await
                    .map_err(|_| AgentError::CreationInterrupted)?
                    .clone();
                created.expect("watch condition checked")?
            }
            InstanceAcquisition::Live(agent_instance) => {
                timeout(
                    self.runtime_config.creation_timeout,
                    self.prepare_session(&request, &session_lane, false),
                )
                .await
                .map_err(|_| AgentError::CreationTimeout)??;
                agent_instance
            }
        };
        let admission = {
            let registry = self.instance_directory.lock().unwrap();
            if registry.lifecycle != RuntimeLifecycle::Open {
                Err(AgentError::RuntimeClosed)
            } else {
                match registry.entries.get(&session_lane) {
                    Some(AgentEntry::Live(current)) if Arc::ptr_eq(current, &agent_instance) => {
                        Ok(())
                    }
                    // 另一代次已接管该会话：本请求在竞争中落后。
                    Some(AgentEntry::Live(_)) | Some(AgentEntry::Creating(_)) => {
                        Err(AgentError::StaleInstance)
                    }
                    // 代次在输入发布前被处置或退役。
                    None => Err(agent_instance
                        .current_admission_error()
                        .unwrap_or(AgentError::StaleInstance)),
                }
            }
        };
        admission?;
        let receipt = agent_instance.accept_input(request.prompt, host_dispatch)?;
        Ok((
            receipt,
            AgentHandle::new(agent_instance, &self.instance_directory),
        ))
    }

    /// 持久 Turn 的存在与权限由应用在执行租约内校验。
    async fn prepare_session(
        &self,
        request: &RunAgentRequest,
        session_lane: &SessionLane,
        new_instance: bool,
    ) -> Result<(), AgentError> {
        if session_lane.persistent {
            return Ok(());
        }
        session::prepare_session(&self.session_preparer, request, new_instance).await
    }

    /// 只返回已发布实例，创建阶段的占位无法取得控制句柄。
    fn get_lane(&self, session_lane: &SessionLane) -> Option<AgentHandle<F::Handle>> {
        match self
            .instance_directory
            .lock()
            .unwrap()
            .entries
            .get(session_lane)
        {
            Some(AgentEntry::Live(agent_instance)) => Some(AgentHandle::new(
                agent_instance.clone(),
                &self.instance_directory,
            )),
            _ => None,
        }
    }

    /// 使用同一受理队列和结算规则执行宿主提供的 Loop。
    async fn run_hosted<R, Fut>(
        &self,
        request: RunAgentRequest,
        execute: impl FnOnce(LoopInput) -> Fut,
    ) -> Result<R, AgentError>
    where
        Fut: std::future::Future<Output = (LoopReport, R)>,
    {
        let (host_dispatch, hosted_start) = oneshot::channel();
        let (receipt, handle) = self.accept_input(request, Some(host_dispatch)).await?;
        // 先订阅终态；即使极小的历史容量使报告立即被淘汰，等待者也能获得结果。
        let work = async {
            let (input, finish) = hosted_start.await.ok()?;
            let (report, value) = execute(input).await;
            finish.send(report).ok()?;
            Some(value)
        };
        let (settled, value) = tokio::join!(biased; handle.wait(receipt.submission_id), work);
        let settled = settled?;
        match settled.outcome {
            SubmissionOutcome::Executed(_) => value.ok_or(AgentError::WorkerFaulted),
            SubmissionOutcome::CancelledBeforeStart => Err(AgentError::CancelledBeforeStart),
            _ => Err(settled
                .errors
                .first()
                .copied()
                .unwrap_or(AgentError::InstanceFaulted)),
        }
    }
}

/// 从本次代次已发布的服务读取宿主模型；未配置时返回 `None` 由调用方选择占位模型。
fn published_model(ctx: &PluginRunContext) -> Option<SharedModel> {
    let published = ctx.get::<SharedModel>().ok()?;
    published.call(|model, _| model.clone()).ok()
}

/// 拒绝会让实例无法受理或无法结算的零值配置。
fn validate_runtime_config(runtime_config: &RuntimeConfig) -> Result<(), AgentError> {
    if runtime_config.max_instances == 0
        || runtime_config.outcome_capacity == 0
        || runtime_config.creation_timeout.is_zero()
        || runtime_config.drain_timeout.is_zero()
        || runtime_config.outcome_retention.is_zero()
        || runtime_config.default_model.provider.trim().is_empty()
        || runtime_config.default_model.model.trim().is_empty()
    {
        return Err(AgentError::ConfigError);
    }
    Ok(())
}

/// 用运行时默认值补全配置，规范字符串和名单后再判断实例是否可复用。
fn normalize_request(
    request: &mut RunAgentRequest,
    runtime_config: &RuntimeConfig,
    persistent: bool,
) -> Result<(), AgentError> {
    let agent_options = &mut request.agent_options;
    // 持久会话使用 SQLite 的精确标识，保留可能区分两个会话的首尾空白。
    if !persistent {
        request.session_id = request.session_id.as_str().trim().into();
    }
    agent_options.agent_id = agent_options.agent_id.as_str().trim().into();
    agent_options.parent_agent_id = agent_options
        .parent_agent_id
        .as_ref()
        .map(|id| id.as_str().trim().into());
    agent_options.agent_name = agent_options.agent_name.trim().to_owned();
    agent_options.agent_type = agent_options.agent_type.trim().to_owned();
    agent_options.system_prompt = agent_options.system_prompt.trim().to_owned();
    if request.session_id.as_str().trim().is_empty()
        || request.prompt.text.trim().is_empty()
        || agent_options.agent_id.is_empty()
        || agent_options.agent_name.is_empty()
        || agent_options.agent_type.is_empty()
        || agent_options.parent_agent_id.as_ref() == Some(&agent_options.agent_id)
    {
        return Err(AgentError::InvalidInput);
    }
    let model = agent_options
        .model
        .get_or_insert_with(|| runtime_config.default_model.clone());
    model.provider = model.provider.trim().to_owned();
    model.model = model.model.trim().to_owned();
    model.reasoning_effort = model
        .reasoning_effort
        .as_ref()
        .map(|value| value.trim().to_owned());
    if model.provider.is_empty() || model.model.is_empty() {
        return Err(AgentError::InvalidInput);
    }
    let policy = agent_options
        .tool_policy
        .get_or_insert_with(|| runtime_config.default_tool_policy.clone());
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
    names(&mut policy.deny);
    if let Some(allow) = &mut policy.allow {
        names(allow)
    }
    Ok(())
}
