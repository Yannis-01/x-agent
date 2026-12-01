//! Per-session admission, instance generations, and serialized execution.
mod handle;
mod instance;
mod registry;
mod session;
mod worker;

use crate::DefaultLoopFactory;
use core_contracts::{CancellationToken, SessionId, execution_and_scheduling::*};
pub use handle::AgentHandle;
use instance::Instance;
use registry::{Acquired, Directory, Entry, Registry};
pub use session::InMemorySession;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::watch;
use tokio::time::timeout;

static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);

pub struct AgentRuntime<F: LoopFactory = DefaultLoopFactory, S = InMemorySession> {
    id: RuntimeId,
    config: Arc<RuntimeConfig>,
    factory: Arc<F>,
    sessions: S,
    registry: Directory<F::Handle>,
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
            registry: Arc::new(Mutex::new(Registry::default())),
        })
    }
    pub fn lifecycle(&self) -> RuntimeLifecycle {
        self.registry.lock().unwrap().lifecycle
    }
    pub async fn run_agent(
        &self,
        mut request: RunAgentRequest,
    ) -> Result<RunAgentReceipt, AgentError> {
        if self.lifecycle() != RuntimeLifecycle::Open {
            return Err(AgentError::RuntimeClosed);
        }
        normalize(&mut request, &self.config)?;
        let instance = match registry::acquire(&self.registry, &request, self.config.max_instances)?
        {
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
                    result = timeout(self.config.creation_timeout, session::prepare(&self.sessions, &request, true)) => {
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
                    slot.generation,
                    request.agent_options,
                    self.config.clone(),
                    self.factory.clone(),
                );
                let receipt = instance.submit(request.prompt)?;
                registry
                    .entries
                    .insert(request.session_id, Entry::Live(instance.clone()));
                slot.creation.result.send_replace(Some(Ok(instance)));
                return Ok(receipt);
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
                    session::prepare(&self.sessions, &request, false),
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
        if !matches!(reg.entries.get(&request.session_id),Some(Entry::Live(current)) if Arc::ptr_eq(current,&instance))
        {
            return Err(AgentError::StaleInstance);
        }
        instance.submit(request.prompt)
    }
    pub fn get(&self, id: &SessionId) -> Option<AgentHandle<F::Handle>> {
        match self.registry.lock().unwrap().entries.get(id) {
            Some(Entry::Live(instance)) => Some(AgentHandle::new(instance.clone(), &self.registry)),
            _ => None,
        }
    }
    pub fn status(&self, id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        Ok(self.get(id).ok_or(AgentError::NotFound)?.status())
    }
    pub fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        let instances = self
            .registry
            .lock()
            .unwrap()
            .entries
            .values()
            .filter_map(|e| match e {
                Entry::Live(i) => Some(i.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        Ok(instances.iter().map(|i| i.snapshot()).collect())
    }
    pub async fn abort(&self, id: &SessionId) -> Result<AbortReceipt, AgentError> {
        self.get(id).ok_or(AgentError::NotFound)?.abort().await
    }
    pub async fn dispose(&self, id: &SessionId) -> Result<(), AgentError> {
        let handle = {
            let mut registry = self.registry.lock().unwrap();
            match registry.entries.get(id) {
                Some(Entry::Preparing(c)) => {
                    c.result
                        .send_replace(Some(Err(AgentError::ClosingDuringCreation)));
                    registry.entries.remove(id);
                    return Ok(());
                }
                Some(Entry::Live(i)) => AgentHandle::new(i.clone(), &self.registry),
                None => return Err(AgentError::NotFound),
            }
        };
        handle.dispose().await
    }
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

fn normalize(request: &mut RunAgentRequest, config: &RuntimeConfig) -> Result<(), AgentError> {
    let options = &mut request.agent_options;
    request.session_id = request.session_id.as_str().trim().into();
    options.agent_id = options.agent_id.as_str().trim().into();
    options.parent_agent_id = options
        .parent_agent_id
        .as_ref()
        .map(|id| id.as_str().trim().into());
    options.agent_name = options.agent_name.trim().to_owned();
    options.agent_type = options.agent_type.trim().to_owned();
    options.system_prompt = options.system_prompt.trim().to_owned();
    if request.session_id.is_empty()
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
