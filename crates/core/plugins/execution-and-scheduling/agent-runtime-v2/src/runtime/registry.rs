//! 用创建占位协调同一会话的并发首请求，只有成功准备的代次才对外发布。

use super::*;
use std::collections::HashMap;

/// 同一原始会话标识可用于进程内对话和应用持久 Turn，两种入口拥有独立代次。
#[derive(Clone, Eq, Hash, PartialEq)]
pub(super) struct SessionSlot {
    pub session: SessionId,
    pub persistent: bool,
}

/// 目录项在准备期间共享创建结果，发布后持有实例。
pub(super) enum Entry<H: LoopHandle> {
    Preparing(Arc<Creation<H>>),
    Live(Arc<Instance<H>>),
}
/// 全局生命周期、会话索引和代次计数在同一把锁下更新。
pub(super) struct Registry<H: LoopHandle> {
    pub lifecycle: RuntimeLifecycle,
    pub entries: HashMap<SessionSlot, Entry<H>>,
    pub next_generation: u64,
}
impl<H: LoopHandle> Default for Registry<H> {
    fn default() -> Self {
        Self {
            lifecycle: RuntimeLifecycle::Open,
            entries: HashMap::new(),
            next_generation: 0,
        }
    }
}
/// 等待同一代次的提交者通过 watch 领取相同的创建结果。
pub(super) struct Creation<H: LoopHandle> {
    pub options: AgentOptions,
    pub result: watch::Sender<Option<Result<Arc<Instance<H>>, AgentError>>>,
}
/// 创建和关闭都经由此索引检查当前代次。
pub(super) type Directory<H> = Arc<Mutex<Registry<H>>>;
/// 创建者持有的占位凭证，异步操作被丢弃时也能释放占位。
pub(super) struct Reservation<H: LoopHandle> {
    pub registry: Directory<H>,
    pub session: SessionSlot,
    pub generation: u64,
    pub creation: Arc<Creation<H>>,
}
impl<H: LoopHandle> Reservation<H> {
    /// 仅撤销仍属于本创建者的占位，避免旧请求删除新代次。
    pub fn fail(&self, error: AgentError) {
        let mut registry = self.registry.lock().unwrap();
        if matches!(registry.entries.get(&self.session), Some(Entry::Preparing(c)) if Arc::ptr_eq(c,&self.creation))
        {
            registry.entries.remove(&self.session);
            self.creation.result.send_replace(Some(Err(error)));
        }
    }
}
impl<H: LoopHandle> Drop for Reservation<H> {
    fn drop(&mut self) {
        self.fail(AgentError::CreationInterrupted);
    }
}
/// 区分复用已发布实例、等待另一个创建者，以及负责首次创建。
pub(super) enum Acquired<H: LoopHandle> {
    Live(Arc<Instance<H>>),
    Wait(Arc<Creation<H>>),
    Create(Reservation<H>),
}
/// 在单次加锁中检查容量与配置，确定由谁执行会话准备。
pub(super) fn acquire<H: LoopHandle + 'static>(
    directory: &Directory<H>,
    slot: &SessionSlot,
    request: &RunAgentRequest,
    max: usize,
) -> Result<Acquired<H>, AgentError> {
    let mut reg = directory.lock().unwrap();
    if reg.lifecycle != RuntimeLifecycle::Open {
        return Err(AgentError::RuntimeClosed);
    }
    match reg.entries.get(slot) {
        Some(Entry::Live(instance)) => {
            instance.check_admission(&request.agent_options)?;
            Ok(Acquired::Live(instance.clone()))
        }
        Some(Entry::Preparing(c)) if c.options == request.agent_options => {
            Ok(Acquired::Wait(c.clone()))
        }
        Some(Entry::Preparing(_)) => Err(AgentError::AgentOptionsConflict),
        None => {
            if reg.entries.len() >= max {
                // 持久会话的数据由应用保存，可在容量满时回收已安全空闲的代次。
                let idle = reg
                    .entries
                    .iter()
                    .find_map(|(key, entry)| {
                        if key.persistent
                            && let Entry::Live(instance) = entry
                            && instance.retire_idle()
                        {
                            return Some(key.clone());
                        }
                        None
                    })
                    .ok_or(AgentError::InstanceLimit)?;
                reg.entries.remove(&idle);
            }
            reg.next_generation += 1;
            let generation = reg.next_generation;
            let creation = Arc::new(Creation {
                options: request.agent_options.clone(),
                result: watch::channel(None).0,
            });
            reg.entries
                .insert(slot.clone(), Entry::Preparing(creation.clone()));
            Ok(Acquired::Create(Reservation {
                registry: directory.clone(),
                session: slot.clone(),
                generation,
                creation,
            }))
        }
    }
}
