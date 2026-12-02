//! 用创建占位协调同一会话的并发首请求，只有成功准备的代次才对外发布。

use super::*;
use std::collections::HashMap;

/// 同一原始会话标识可用于进程内对话和应用持久 Turn，两种入口拥有独立代次。
#[derive(Clone, Eq, Hash, PartialEq)]
pub(super) struct SessionLane {
    pub session_id: SessionId,
    pub persistent: bool,
}

/// 目录项在准备期间共享创建结果，发布后持有实例。
pub(super) enum AgentEntry<H: LoopHandle> {
    Creating(Arc<CreationTransaction<H>>),
    Live(Arc<AgentInstance<H>>),
}
/// 全局生命周期、会话索引和代次计数在同一把锁下更新。
pub(super) struct AgentRegistry<H: LoopHandle> {
    pub lifecycle: RuntimeLifecycle,
    pub entries: HashMap<SessionLane, AgentEntry<H>>,
    pub next_generation: u64,
}
impl<H: LoopHandle> Default for AgentRegistry<H> {
    fn default() -> Self {
        Self {
            lifecycle: RuntimeLifecycle::Open,
            entries: HashMap::new(),
            next_generation: 0,
        }
    }
}
/// 等待同一代次的提交者通过 watch 领取相同的创建结果。
pub(super) struct CreationTransaction<H: LoopHandle> {
    pub agent_options: AgentOptions,
    pub publish_result: watch::Sender<Option<Result<Arc<AgentInstance<H>>, AgentError>>>,
}
/// 创建和关闭都经由此索引检查当前代次。
pub(super) type AgentRegistryHandle<H> = Arc<Mutex<AgentRegistry<H>>>;
/// 创建者持有的占位凭证，异步操作被丢弃时也能释放占位。
pub(super) struct CreationReservation<H: LoopHandle> {
    pub registry_handle: AgentRegistryHandle<H>,
    pub session_lane: SessionLane,
    pub instance_generation: u64,
    pub creation_transaction: Arc<CreationTransaction<H>>,
}
impl<H: LoopHandle> CreationReservation<H> {
    /// 仅撤销仍属于本创建者的占位，避免旧请求删除新代次。
    pub fn fail(&self, error: AgentError) {
        let mut registry = self.registry_handle.lock().unwrap();
        if matches!(registry.entries.get(&self.session_lane), Some(AgentEntry::Creating(transaction)) if Arc::ptr_eq(transaction, &self.creation_transaction))
        {
            registry.entries.remove(&self.session_lane);
            self.creation_transaction
                .publish_result
                .send_replace(Some(Err(error)));
        }
    }
}
impl<H: LoopHandle> Drop for CreationReservation<H> {
    fn drop(&mut self) {
        self.fail(AgentError::CreationInterrupted);
    }
}
/// 区分复用已发布实例、等待另一个创建者，以及负责首次创建。
pub(super) enum InstanceAcquisition<H: LoopHandle> {
    Live(Arc<AgentInstance<H>>),
    Join(Arc<CreationTransaction<H>>),
    Create(CreationReservation<H>),
}
/// 在单次加锁中检查容量与配置，确定由谁执行会话准备。
pub(super) fn acquire_instance<H: LoopHandle + 'static>(
    registry_handle: &AgentRegistryHandle<H>,
    session_lane: &SessionLane,
    request: &RunAgentRequest,
    max_instances: usize,
) -> Result<InstanceAcquisition<H>, AgentError> {
    let mut registry = registry_handle.lock().unwrap();
    if registry.lifecycle != RuntimeLifecycle::Open {
        return Err(AgentError::RuntimeClosed);
    }
    match registry.entries.get(session_lane) {
        Some(AgentEntry::Live(agent_instance)) => {
            agent_instance.check_acceptance(&request.agent_options)?;
            Ok(InstanceAcquisition::Live(agent_instance.clone()))
        }
        Some(AgentEntry::Creating(creation_transaction))
            if creation_transaction.agent_options == request.agent_options =>
        {
            Ok(InstanceAcquisition::Join(creation_transaction.clone()))
        }
        Some(AgentEntry::Creating(_)) => Err(AgentError::AgentOptionsConflict),
        None => {
            if registry.entries.len() >= max_instances {
                // 持久会话的数据由应用保存，可在容量满时回收已安全空闲的代次。
                let idle_lane = registry
                    .entries
                    .iter()
                    .find_map(|(lane, entry)| {
                        if lane.persistent
                            && let AgentEntry::Live(agent_instance) = entry
                            && agent_instance.retire_idle_generation()
                        {
                            return Some(lane.clone());
                        }
                        None
                    })
                    .ok_or(AgentError::InstanceLimit)?;
                registry.entries.remove(&idle_lane);
            }
            registry.next_generation += 1;
            let instance_generation = registry.next_generation;
            let creation_transaction = Arc::new(CreationTransaction {
                agent_options: request.agent_options.clone(),
                publish_result: watch::channel(None).0,
            });
            registry.entries.insert(
                session_lane.clone(),
                AgentEntry::Creating(creation_transaction.clone()),
            );
            Ok(InstanceAcquisition::Create(CreationReservation {
                registry_handle: registry_handle.clone(),
                session_lane: session_lane.clone(),
                instance_generation,
                creation_transaction,
            }))
        }
    }
}
