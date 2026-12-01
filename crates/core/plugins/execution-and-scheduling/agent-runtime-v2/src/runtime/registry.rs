use super::*;
use std::collections::HashMap;

pub(super) enum Entry<H: LoopHandle> {
    Preparing(Arc<Creation<H>>),
    Live(Arc<Instance<H>>),
}
pub(super) struct Registry<H: LoopHandle> {
    pub lifecycle: RuntimeLifecycle,
    pub entries: HashMap<SessionId, Entry<H>>,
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
pub(super) struct Creation<H: LoopHandle> {
    pub options: AgentOptions,
    pub result: watch::Sender<Option<Result<Arc<Instance<H>>, AgentError>>>,
}
pub(super) type Directory<H> = Arc<Mutex<Registry<H>>>;
pub(super) struct Reservation<H: LoopHandle> {
    pub registry: Directory<H>,
    pub session: SessionId,
    pub generation: u64,
    pub creation: Arc<Creation<H>>,
}
impl<H: LoopHandle> Reservation<H> {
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
pub(super) enum Acquired<H: LoopHandle> {
    Live(Arc<Instance<H>>),
    Wait(Arc<Creation<H>>),
    Create(Reservation<H>),
}
pub(super) fn acquire<H: LoopHandle + 'static>(
    directory: &Directory<H>,
    request: &RunAgentRequest,
    max: usize,
) -> Result<Acquired<H>, AgentError> {
    let mut reg = directory.lock().unwrap();
    if reg.lifecycle != RuntimeLifecycle::Open {
        return Err(AgentError::RuntimeClosed);
    }
    match reg.entries.get(&request.session_id) {
        Some(Entry::Live(instance)) => {
            instance.check_admission(&request.agent_options)?;
            Ok(Acquired::Live(instance.clone()))
        }
        Some(Entry::Preparing(c)) if c.options == request.agent_options => {
            Ok(Acquired::Wait(c.clone()))
        }
        Some(Entry::Preparing(_)) => Err(AgentError::AgentOptionsConflict),
        None if reg.entries.len() >= max => Err(AgentError::InstanceLimit),
        None => {
            reg.next_generation += 1;
            let generation = reg.next_generation;
            let creation = Arc::new(Creation {
                options: request.agent_options.clone(),
                result: watch::channel(None).0,
            });
            reg.entries.insert(
                request.session_id.clone(),
                Entry::Preparing(creation.clone()),
            );
            Ok(Acquired::Create(Reservation {
                registry: directory.clone(),
                session: request.session_id.clone(),
                generation,
                creation,
            }))
        }
    }
}
