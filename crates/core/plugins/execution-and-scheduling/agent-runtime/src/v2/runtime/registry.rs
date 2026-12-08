//! 实例注册表：已发布实例与按会话共享的创建 future。
//!
//! 同一会话的并发首请求不再各自维护创建占位事务，而是共享一个由 controller
//! 派生的创建 future：创建者被取消、会话被 dispose 或 Runtime 退役时，通过
//! 取消令牌让 future 以稳定错误码结束，并清理注册表项。

use super::*;
use futures_util::future::{BoxFuture, Shared};
use std::collections::HashMap;

/// 一次成功创建的结果：实例与本请求已受理的输入回执。
pub(super) type CreatedInstance<H> = (Arc<AgentInstance<H>>, RunAgentReceipt);
/// 同一会话共享的创建 future；等待者拿到同一份结果。
pub(super) type CreationFuture<H> =
    Shared<BoxFuture<'static, Result<CreatedInstance<H>, AgentError>>>;
/// 代次与三条取消来源；创建 future 用它们决定以哪个错误码结束。
#[derive(Clone)]
pub(super) struct CreationTokens {
    pub generation: u64,
    /// 创建者请求被取消（任务被丢弃）。
    pub aborted: CancellationToken,
    /// 会话在创建期间被 dispose。
    pub closed: CancellationToken,
    /// Runtime 开始退役。
    pub shutdown: CancellationToken,
}

/// 注册表里“正在创建”的条目：配置、代次、取消来源与共享 future。
pub(super) struct CreationSlot<H: LoopHandle + 'static> {
    pub agent_options: AgentOptions,
    pub tokens: CreationTokens,
    pub result: CreationFuture<H>,
    /// 保证 future 即使没有等待者也会被轮询，取消后才能完成清理。
    pub task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// 全局生命周期、会话索引和代次计数在同一把锁下更新。
pub(super) struct AgentRegistry<H: LoopHandle + 'static> {
    pub lifecycle: RuntimeLifecycle,
    pub entries: HashMap<SessionId, Arc<AgentInstance<H>>>,
    pub creating: HashMap<SessionId, Arc<CreationSlot<H>>>,
    pub next_generation: u64,
}
impl<H: LoopHandle + 'static> Default for AgentRegistry<H> {
    fn default() -> Self {
        Self {
            lifecycle: RuntimeLifecycle::Open,
            entries: HashMap::new(),
            creating: HashMap::new(),
            next_generation: 0,
        }
    }
}
impl<H: LoopHandle + 'static> AgentRegistry<H> {
    /// 在册实例与进行中的创建都计入容量。
    pub fn admitted(&self) -> usize {
        self.entries.len() + self.creating.len()
    }
}
/// 创建和关闭都经由此索引检查当前代次。
pub(super) type AgentRegistryHandle<H> = Arc<Mutex<AgentRegistry<H>>>;
/// 区分复用已发布实例、等待共享创建，以及负责发起创建。
pub(super) enum InstanceAcquisition<H: LoopHandle + 'static> {
    Live(Arc<AgentInstance<H>>),
    Join(Arc<CreationSlot<H>>),
    Create(Arc<CreationSlot<H>>),
}
/// 在单次加锁中检查容量与配置，并决定由谁发起会话准备。
pub(super) fn acquire_instance<H, F>(
    registry_handle: &AgentRegistryHandle<H>,
    session_id: &SessionId,
    request: &RunAgentRequest,
    has_run_model: bool,
    max_instances: usize,
    make_future: F,
) -> Result<InstanceAcquisition<H>, AgentError>
where
    H: LoopHandle + 'static,
    F: FnOnce(CreationTokens) -> CreationFuture<H>,
{
    let mut registry = registry_handle.lock().unwrap();
    if registry.lifecycle != RuntimeLifecycle::Open {
        return Err(AgentError::RuntimeClosed);
    }
    if let Some(agent_instance) = registry.entries.get(session_id) {
        agent_instance.check_acceptance(&request.agent_options, has_run_model)?;
        return Ok(InstanceAcquisition::Live(agent_instance.clone()));
    }
    match registry.creating.get(session_id) {
        Some(slot)
            if same_agent_options(&slot.agent_options, &request.agent_options, has_run_model) =>
        {
            return Ok(InstanceAcquisition::Join(slot.clone()));
        }
        Some(_) => return Err(AgentError::AgentOptionsConflict),
        None => {}
    }
    if registry.admitted() >= max_instances {
        return Err(AgentError::InstanceLimit);
    }
    registry.next_generation += 1;
    let tokens = CreationTokens {
        generation: registry.next_generation,
        aborted: CancellationToken::new(),
        closed: CancellationToken::new(),
        shutdown: CancellationToken::new(),
    };
    let result = make_future(tokens.clone());
    // 即使没有任何等待者，也让共享 future 被轮询，取消后才能完成清理。
    let polled = result.clone();
    let task = tokio::spawn(async move {
        let _ = polled.await;
    });
    let slot = Arc::new(CreationSlot {
        agent_options: request.agent_options.clone(),
        tokens,
        result,
        task: Mutex::new(Some(task)),
    });
    registry.creating.insert(session_id.clone(), slot.clone());
    Ok(InstanceAcquisition::Create(slot))
}

/// A run-bound model supersedes the instance model for this input alone.
pub(super) fn same_agent_options(
    existing: &AgentOptions,
    requested: &AgentOptions,
    has_run_model: bool,
) -> bool {
    if has_run_model && existing.model != requested.model {
        AgentOptions {
            model: requested.model.clone(),
            ..existing.clone()
        } == *requested
    } else {
        existing == requested
    }
}

/// 创建 future 结束前撤回自己仍持有的注册表项；代次不符时说明已被接管。
pub(super) fn withdraw_creation<H: LoopHandle + 'static>(
    registry_handle: &AgentRegistryHandle<H>,
    session_id: &SessionId,
    generation: u64,
) {
    let mut registry = registry_handle.lock().unwrap();
    if registry
        .creating
        .get(session_id)
        .is_some_and(|slot| slot.tokens.generation == generation)
    {
        registry.creating.remove(session_id);
    }
}

/// 创建者请求被取消时让共享 future 以 `CreationInterrupted` 结束。
pub(super) struct CreatorGuard(pub(super) CancellationToken);
impl Drop for CreatorGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
