//! 按 Session 路由输入，管理实例代次、受理门禁和 worker 的关闭。
mod handle;
mod instance;
mod persistent;
mod registry;
mod session;
mod worker;

use crate::{
    DefaultLoopFactory, SharedModel,
    v2::delegates::{ConversationHistory, DefaultContext, EmptyDelegates},
};
use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{CancellationToken, SessionId};
pub use handle::AgentHandle;
use instance::AgentInstance;
pub use persistent::PersistentTurnReport;
use registry::{AgentEntry, AgentRegistry, AgentRegistryHandle, InstanceAcquisition, SessionLane};
pub use session::InMemorySessionDelegate;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{oneshot, watch};

/// 活动槽将身份和回报通道交给宿主；借用的 Provider 只在原调用栈执行。
type HostedRunDispatch = oneshot::Sender<(LoopInput, oneshot::Sender<LoopReport>)>;
use tokio::time::timeout;

static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);

/// 会话共享一个实例和一条 FIFO 队列，不同会话可并行执行。
pub struct AgentRuntime<F: LoopFactory = DefaultLoopFactory, S = InMemorySessionDelegate> {
    runtime_id: RuntimeId,
    runtime_config: Arc<RuntimeConfig>,
    loop_factory: Arc<F>,
    session_delegate: S,
    conversation_history: Option<ConversationHistory>,
    registry_handle: AgentRegistryHandle<F::Handle>,
}
impl AgentRuntime {
    /// 接入宿主提供的模型，启用会话内的上下文装配，工具仍使用空 delegate。
    ///
    /// `plugin_ctx` 绑定到默认 Loop 工厂，使运行时创建的每个 Loop 句柄都携带宿主上下文。
    pub fn with_model(
        runtime_config: RuntimeConfig,
        model: SharedModel,
        plugin_ctx: PluginRunContext,
    ) -> Result<Self, AgentError> {
        let conversation_history = ConversationHistory::default();
        let loop_factory = DefaultLoopFactory::new(
            DefaultContext(Some(conversation_history.clone())),
            model,
            EmptyDelegates,
        )
        .with_plugin_ctx(plugin_ctx);
        let mut runtime = Self::new(
            runtime_config,
            loop_factory,
            InMemorySessionDelegate::default(),
        )?;
        runtime.conversation_history = Some(conversation_history);
        Ok(runtime)
    }
}
impl Default for AgentRuntime {
    fn default() -> Self {
        Self::new(
            RuntimeConfig::default(),
            DefaultLoopFactory::default(),
            InMemorySessionDelegate::default(),
        )
        .expect("valid default runtime configuration")
    }
}
impl<F: LoopFactory + 'static, S: SessionDelegate> AgentRuntime<F, S>
where
    F::Handle: 'static,
{
    /// 绑定 Loop 工厂、会话服务与资源上限，在接收请求前校验配置。
    pub fn new(
        runtime_config: RuntimeConfig,
        loop_factory: F,
        session_delegate: S,
    ) -> Result<Self, AgentError> {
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
        Ok(Self {
            runtime_id: format!("runtime-{}", NEXT_RUNTIME.fetch_add(1, Ordering::Relaxed)).into(),
            runtime_config: Arc::new(runtime_config),
            loop_factory: Arc::new(loop_factory),
            session_delegate,
            conversation_history: None,
            registry_handle: Arc::new(Mutex::new(AgentRegistry::default())),
        })
    }
    /// 读取全局受理状态，Closing 期间可以重试关闭。
    pub fn lifecycle(&self) -> RuntimeLifecycle {
        self.registry_handle.lock().unwrap().lifecycle
    }
    /// 准备会话并受理一个独立输入。返回回执后，由该实例的 worker 执行。
    pub async fn run_agent(&self, request: RunAgentRequest) -> Result<RunAgentReceipt, AgentError> {
        self.accept_input(request, None)
            .await
            .map(|(receipt, _)| receipt)
    }

    /// 使用同一受理队列和结算规则执行宿主提供的 Loop，允许阶段服务持有短期借用。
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
            &self.registry_handle,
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
                let mut registry = self.registry_handle.lock().unwrap();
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
                let agent_instance = AgentInstance::new(
                    identity,
                    session_lane.clone(),
                    creation_reservation.instance_generation,
                    request.agent_options,
                    self.runtime_config.clone(),
                    self.loop_factory.clone(),
                    self.conversation_history.clone(),
                );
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
                    AgentHandle::new(agent_instance, &self.registry_handle),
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
            let registry = self.registry_handle.lock().unwrap();
            if registry.lifecycle != RuntimeLifecycle::Open {
                Err(AgentError::RuntimeClosed)
            } else {
                match registry.entries.get(&session_lane) {
                    Some(AgentEntry::Live(current)) if Arc::ptr_eq(current, &agent_instance) => {
                        Ok(())
                    }
                    // A different generation owns this lane; this request lost the race.
                    Some(AgentEntry::Live(_)) | Some(AgentEntry::Creating(_)) => {
                        Err(AgentError::StaleInstance)
                    }
                    // The generation was disposed/retired before publication of this input.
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
            AgentHandle::new(agent_instance, &self.registry_handle),
        ))
    }
    /// 持久 Turn 的存在和权限由应用在执行租约内校验。
    async fn prepare_session(
        &self,
        request: &RunAgentRequest,
        session_lane: &SessionLane,
        new_instance: bool,
    ) -> Result<(), AgentError> {
        if session_lane.persistent {
            return Ok(());
        }
        session::prepare_session(&self.session_delegate, request, new_instance).await
    }
    /// 只返回已发布实例，创建阶段的占位无法取得控制句柄。
    pub fn get(&self, id: &SessionId) -> Option<AgentHandle<F::Handle>> {
        self.get_lane(&SessionLane {
            session_id: id.clone(),
            persistent: false,
        })
    }
    fn get_lane(&self, session_lane: &SessionLane) -> Option<AgentHandle<F::Handle>> {
        match self
            .registry_handle
            .lock()
            .unwrap()
            .entries
            .get(session_lane)
        {
            Some(AgentEntry::Live(agent_instance)) => Some(AgentHandle::new(
                agent_instance.clone(),
                &self.registry_handle,
            )),
            _ => None,
        }
    }
    /// 读取指定会话已发布代次的快照。
    pub fn status(&self, id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        Ok(self.get(id).ok_or(AgentError::NotFound)?.status())
    }
    /// 在锁内取出公开对话的实例引用，释放目录锁后分别查询状态。
    pub fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        let agent_instances = self
            .registry_handle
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
    /// 请求中断会话当前活动的 Run，保留队列中的独立输入。
    pub async fn abort(&self, id: &SessionId) -> Result<AbortReceipt, AgentError> {
        let Some(handle) = self.get(id) else {
            tracing::info!(
                target: "codeagent_observability",
                session_id = ?id,
                "runtime abort found no instance"
            );
            return Err(AgentError::NotFound);
        };
        let receipt = handle.abort().await?;
        tracing::info!(
            target: "codeagent_observability",
            session_id = ?id,
            disposition = ?receipt.disposition,
            run_id = ?receipt.run_id,
            "runtime abort returned receipt"
        );
        Ok(receipt)
    }
    /// 撤销尚未发布的创建，或关闭已发布实例并等待 worker 退出。
    pub async fn dispose(&self, id: &SessionId) -> Result<(), AgentError> {
        let handle = {
            let mut registry = self.registry_handle.lock().unwrap();
            let session_lane = SessionLane {
                session_id: id.clone(),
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
                    AgentHandle::new(agent_instance.clone(), &self.registry_handle)
                }
                None => return Err(AgentError::NotFound),
            }
        };
        handle.dispose().await
    }
    /// 先关闭全局受理门禁，再按指定模式收敛各实例。
    pub async fn shutdown(&self, mode: ShutdownMode) -> Result<(), AgentError> {
        let agent_instances = {
            let mut registry = self.registry_handle.lock().unwrap();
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
        let mut registry = self.registry_handle.lock().unwrap();
        registry.entries.clear();
        registry.lifecycle = RuntimeLifecycle::Closed;
        Ok(())
    }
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
