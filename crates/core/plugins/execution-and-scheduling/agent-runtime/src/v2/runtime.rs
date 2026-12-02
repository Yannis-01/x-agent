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
use core_contracts::{CancellationToken, SessionId, execution_and_scheduling::*};
use core_services::execution_and_scheduling::*;
pub use handle::AgentHandle;
use instance::Instance;
pub use persistent::PersistentTurnSettlement;
use registry::{Acquired, Directory, Entry, Registry, SessionSlot};
pub use session::InMemorySession;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{oneshot, watch};

/// 活动槽将身份和回报通道交给宿主；借用的 Provider 只在原调用栈执行。
type ScopedDispatch = oneshot::Sender<(LoopInput, oneshot::Sender<LoopReport>)>;
use tokio::time::timeout;

static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);

/// 会话共享一个实例和一条 FIFO 队列，不同会话可并行执行。
pub struct AgentRuntime<F: LoopFactory = DefaultLoopFactory, S = InMemorySession> {
    id: RuntimeId,
    config: Arc<RuntimeConfig>,
    factory: Arc<F>,
    sessions: S,
    conversation: Option<ConversationHistory>,
    registry: Directory<F::Handle>,
}
impl AgentRuntime {
    /// 接入宿主提供的模型，启用会话内的上下文装配，工具仍使用空 delegate。
    pub fn with_model(config: RuntimeConfig, model: SharedModel) -> Result<Self, AgentError> {
        let conversation = ConversationHistory::default();
        let factory = DefaultLoopFactory::new(
            DefaultContext(Some(conversation.clone())),
            model,
            EmptyDelegates,
        );
        let mut runtime = Self::new(config, factory, InMemorySession::default())?;
        runtime.conversation = Some(conversation);
        Ok(runtime)
    }
}
impl Default for AgentRuntime {
    fn default() -> Self {
        Self::new(
            RuntimeConfig::default(),
            DefaultLoopFactory::default(),
            InMemorySession::default(),
        )
        .expect("valid default runtime configuration")
    }
}
impl<F: LoopFactory + 'static, S: SessionDelegate> AgentRuntime<F, S>
where
    F::Handle: 'static,
{
    /// 绑定 Loop 工厂、会话服务与资源上限，在接收请求前校验配置。
    pub fn new(config: RuntimeConfig, factory: F, sessions: S) -> Result<Self, AgentError> {
        if config.max_instances == 0
            || config.outcome_capacity == 0
            || config.creation_timeout.is_zero()
            || config.drain_timeout.is_zero()
            || config.outcome_retention.is_zero()
            || config.default_model.provider.trim().is_empty()
            || config.default_model.model.trim().is_empty()
        {
            return Err(AgentError::ConfigError);
        }
        Ok(Self {
            id: format!("runtime-{}", NEXT_RUNTIME.fetch_add(1, Ordering::Relaxed)).into(),
            config: Arc::new(config),
            factory: Arc::new(factory),
            sessions,
            conversation: None,
            registry: Arc::new(Mutex::new(Registry::default())),
        })
    }
    /// 读取全局受理状态，Closing 期间可以重试关闭。
    pub fn lifecycle(&self) -> RuntimeLifecycle {
        self.registry.lock().unwrap().lifecycle
    }
    /// 准备会话并受理一个独立输入。返回回执后，由该实例的 worker 执行。
    pub async fn run_agent(&self, request: RunAgentRequest) -> Result<RunAgentReceipt, AgentError> {
        self.submit(request, None).await.map(|(receipt, _)| receipt)
    }

    /// 使用同一受理队列和结算规则执行宿主提供的 Loop，允许阶段服务持有短期借用。
    async fn run_scoped<R, Fut>(
        &self,
        request: RunAgentRequest,
        execute: impl FnOnce(LoopInput) -> Fut,
    ) -> Result<R, AgentError>
    where
        Fut: std::future::Future<Output = (LoopReport, R)>,
    {
        let (dispatch, start) = oneshot::channel();
        let (receipt, handle) = self.submit(request, Some(dispatch)).await?;
        // 先订阅终态；即使极小的历史容量使报告立即被淘汰，等待者也能获得结果。
        let work = async {
            let (input, finish) = start.await.ok()?;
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
    async fn submit(
        &self,
        mut request: RunAgentRequest,
        scoped: Option<ScopedDispatch>,
    ) -> Result<(RunAgentReceipt, AgentHandle<F::Handle>), AgentError> {
        if self.lifecycle() != RuntimeLifecycle::Open {
            return Err(AgentError::RuntimeClosed);
        }
        normalize(&mut request, &self.config, scoped.is_some())?;
        let session_slot = SessionSlot {
            session: request.session_id.clone(),
            persistent: scoped.is_some(),
        };
        let instance = match registry::acquire(
            &self.registry,
            &session_slot,
            &request,
            self.config.max_instances,
        )? {
            Acquired::Create(slot) => {
                let mut closed = slot.creation.result.subscribe();
                let result = tokio::select! {
                    biased;
                    retired = closed.wait_for(Option::is_some) => {
                        let reason = retired.ok().and_then(|value| {
                            value.as_ref().and_then(|result| result.as_ref().err()).copied()
                        });
                        Err(reason.unwrap_or(AgentError::CreationInterrupted))
                    },
                    result = timeout(self.config.creation_timeout, self.prepare_session(&request, &session_slot, true)) => {
                        result.unwrap_or(Err(AgentError::CreationTimeout))
                    },
                };
                let mut registry = self.registry.lock().unwrap();
                if !matches!(registry.entries.get(&slot.session),Some(Entry::Preparing(c)) if Arc::ptr_eq(c,&slot.creation))
                {
                    return Err(closed
                        .borrow()
                        .as_ref()
                        .and_then(|r| r.as_ref().err())
                        .copied()
                        .unwrap_or(AgentError::ClosingDuringCreation));
                }
                if let Err(error) = result {
                    registry.entries.remove(&slot.session);
                    slot.creation.result.send_replace(Some(Err(error)));
                    return Err(error);
                }
                let identity = AgentIdentity {
                    runtime_id: self.id.clone(),
                    session_id: request.session_id.clone(),
                    agent_instance_id: format!("{}-i{}", self.id, slot.generation).into(),
                };
                let instance = Instance::new(
                    identity,
                    session_slot.clone(),
                    slot.generation,
                    request.agent_options,
                    self.config.clone(),
                    self.factory.clone(),
                    self.conversation.clone(),
                );
                let receipt = instance.submit(request.prompt, scoped)?;
                registry
                    .entries
                    .insert(session_slot.clone(), Entry::Live(instance.clone()));
                slot.creation
                    .result
                    .send_replace(Some(Ok(instance.clone())));
                return Ok((receipt, AgentHandle::new(instance, &self.registry)));
            }
            Acquired::Wait(creation) => {
                let mut rx = creation.result.subscribe();
                let result = rx
                    .wait_for(Option::is_some)
                    .await
                    .map_err(|_| AgentError::CreationInterrupted)?
                    .clone();
                result.expect("watch condition checked")?
            }
            Acquired::Live(instance) => {
                timeout(
                    self.config.creation_timeout,
                    self.prepare_session(&request, &session_slot, false),
                )
                .await
                .map_err(|_| AgentError::CreationTimeout)??;
                instance
            }
        };
        let reg = self.registry.lock().unwrap();
        if reg.lifecycle != RuntimeLifecycle::Open {
            return Err(AgentError::RuntimeClosed);
        }
        if !matches!(reg.entries.get(&session_slot),Some(Entry::Live(current)) if Arc::ptr_eq(current,&instance))
        {
            return Err(AgentError::StaleInstance);
        }
        let receipt = instance.submit(request.prompt, scoped)?;
        Ok((receipt, AgentHandle::new(instance, &self.registry)))
    }
    /// 持久 Turn 的存在和权限由应用在执行租约内校验。
    async fn prepare_session(
        &self,
        request: &RunAgentRequest,
        slot: &SessionSlot,
        new_instance: bool,
    ) -> Result<(), AgentError> {
        if slot.persistent {
            return Ok(());
        }
        session::prepare(&self.sessions, request, new_instance).await
    }
    /// 只返回已发布实例，创建阶段的占位无法取得控制句柄。
    pub fn get(&self, id: &SessionId) -> Option<AgentHandle<F::Handle>> {
        self.get_slot(&SessionSlot {
            session: id.clone(),
            persistent: false,
        })
    }
    fn get_slot(&self, slot: &SessionSlot) -> Option<AgentHandle<F::Handle>> {
        match self.registry.lock().unwrap().entries.get(slot) {
            Some(Entry::Live(instance)) => Some(AgentHandle::new(instance.clone(), &self.registry)),
            _ => None,
        }
    }
    /// 读取指定会话已发布代次的快照。
    pub fn status(&self, id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        Ok(self.get(id).ok_or(AgentError::NotFound)?.status())
    }
    /// 在锁内取出公开对话的实例引用，释放目录锁后分别查询状态。
    pub fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        let instances = self
            .registry
            .lock()
            .unwrap()
            .entries
            .iter()
            .filter_map(|(slot, e)| match e {
                Entry::Live(i) if !slot.persistent => Some(i.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        Ok(instances.iter().map(|i| i.snapshot()).collect())
    }
    /// 请求中断会话当前活动的 Run，保留队列中的独立输入。
    pub async fn abort(&self, id: &SessionId) -> Result<AbortReceipt, AgentError> {
        self.get(id).ok_or(AgentError::NotFound)?.abort().await
    }
    /// 撤销尚未发布的创建，或关闭已发布实例并等待 worker 退出。
    pub async fn dispose(&self, id: &SessionId) -> Result<(), AgentError> {
        let handle = {
            let mut registry = self.registry.lock().unwrap();
            let slot = SessionSlot {
                session: id.clone(),
                persistent: false,
            };
            match registry.entries.get(&slot) {
                Some(Entry::Preparing(c)) => {
                    c.result
                        .send_replace(Some(Err(AgentError::ClosingDuringCreation)));
                    registry.entries.remove(&slot);
                    return Ok(());
                }
                Some(Entry::Live(i)) => AgentHandle::new(i.clone(), &self.registry),
                None => return Err(AgentError::NotFound),
            }
        };
        handle.dispose().await
    }
    /// 先关闭全局受理门禁，再按指定模式收敛各实例。
    pub async fn shutdown(&self, mode: ShutdownMode) -> Result<(), AgentError> {
        let instances = {
            let mut registry = self.registry.lock().unwrap();
            if registry.lifecycle == RuntimeLifecycle::Closed {
                return Ok(());
            }
            registry.lifecycle = RuntimeLifecycle::Closing;
            registry.entries.retain(|_, entry| match entry {
                Entry::Preparing(c) => {
                    c.result.send_replace(Some(Err(AgentError::RuntimeClosed)));
                    false
                }
                Entry::Live(_) => true,
            });
            registry
                .entries
                .values()
                .filter_map(|entry| match entry {
                    Entry::Live(i) => Some(i.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for instance in &instances {
            instance.begin_close(mode);
        }
        let results =
            futures_util::future::join_all(instances.iter().map(|instance| instance.join())).await;
        for result in results {
            result?;
        }
        let mut registry = self.registry.lock().unwrap();
        registry.entries.clear();
        registry.lifecycle = RuntimeLifecycle::Closed;
        Ok(())
    }
}

/// 用运行时默认值补全配置，规范字符串和名单后再判断实例是否可复用。
fn normalize(
    request: &mut RunAgentRequest,
    config: &RuntimeConfig,
    persistent: bool,
) -> Result<(), AgentError> {
    let options = &mut request.agent_options;
    // 持久会话使用 SQLite 的精确标识，保留可能区分两个会话的首尾空白。
    if !persistent {
        request.session_id = request.session_id.as_str().trim().into();
    }
    options.agent_id = options.agent_id.as_str().trim().into();
    options.parent_agent_id = options
        .parent_agent_id
        .as_ref()
        .map(|id| id.as_str().trim().into());
    options.agent_name = options.agent_name.trim().to_owned();
    options.agent_type = options.agent_type.trim().to_owned();
    options.system_prompt = options.system_prompt.trim().to_owned();
    if request.session_id.as_str().trim().is_empty()
        || request.prompt.text.trim().is_empty()
        || options.agent_id.is_empty()
        || options.agent_name.is_empty()
        || options.agent_type.is_empty()
        || options.parent_agent_id.as_ref() == Some(&options.agent_id)
    {
        return Err(AgentError::InvalidInput);
    }
    let model = options
        .model
        .get_or_insert_with(|| config.default_model.clone());
    model.provider = model.provider.trim().to_owned();
    model.model = model.model.trim().to_owned();
    model.reasoning_effort = model
        .reasoning_effort
        .as_ref()
        .map(|value| value.trim().to_owned());
    if model.provider.is_empty() || model.model.is_empty() {
        return Err(AgentError::InvalidInput);
    }
    let policy = options
        .tool_policy
        .get_or_insert_with(|| config.default_tool_policy.clone());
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
