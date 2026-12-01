use crate::lifecycle::{Fiber, FiberId, FiberSnapshot};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(crate) struct Registry {
    residents: Mutex<BTreeMap<FiberId, Arc<Fiber>>>,
}

impl Registry {
    pub(crate) fn get(&self, id: FiberId) -> Option<Arc<Fiber>> {
        self.residents.lock().unwrap().get(&id).cloned()
    }

    pub(crate) fn fibers(&self) -> Vec<Arc<Fiber>> {
        self.residents.lock().unwrap().values().cloned().collect()
    }
    pub(crate) fn admit(&self, fiber: Arc<Fiber>) {
        let previous = self.residents.lock().unwrap().insert(fiber.id(), fiber);
        assert!(previous.is_none(), "FiberId 在进程内唯一");
    }

    pub(crate) fn remove(&self, id: FiberId) {
        // 最后一个 Arc 的析构可能释放插件对象，必须在锁外执行。
        let removed = self.residents.lock().unwrap().remove(&id);
        drop(removed);
    }

    pub(crate) fn snapshot(&self) -> Vec<FiberSnapshot> {
        let residents: Vec<_> = self.residents.lock().unwrap().values().cloned().collect();
        residents.iter().map(|fiber| fiber.snapshot()).collect()
    }
}

/// Read/control view over the same runtime registry, never a second plugin host.
#[derive(Clone)]
pub struct RegistryView {
    context: crate::Context,
}

/// A materialized group of instances sharing one plugin definition identity.
/// Groups and instances follow their first/own FiberId order. The membership
/// does not update after this call; each handle's state can still change.
/// Holding this snapshot does not pin services or delay resource cleanup.
#[derive(Clone, Debug)]
pub struct PluginGroupSnapshot {
    pub identity: crate::PluginIdentity,
    pub fibers: Vec<crate::FiberHandle>,
}

#[derive(Debug)]
pub struct RemovalReport {
    pub fiber_id: FiberId,
    pub outcome: Result<crate::DisposeReport, crate::LifecycleError>,
}

async fn remove_group(fibers: Vec<crate::FiberHandle>) -> Vec<RemovalReport> {
    // Reject recursive batches before making any selected instance terminal.
    let waits = fibers
        .iter()
        .map(|fiber| crate::lifecycle::wait_for_fiber(fiber.id()))
        .collect::<Result<Vec<_>, _>>();
    let Ok(waits) = waits else {
        return fibers
            .into_iter()
            .map(|fiber| RemovalReport {
                fiber_id: fiber.id(),
                outcome: Err(crate::LifecycleError::RecursiveWait),
            })
            .collect();
    };
    // Every dependent must receive its stop request before a provider is awaited.
    for fiber in &fibers {
        fiber.request_dispose();
    }
    let mut reports = Vec::with_capacity(fibers.len());
    for (fiber, wait) in fibers.into_iter().zip(waits) {
        let outcome = match wait.until(fiber.wait_disposed()).await {
            Ok(result) => result,
            Err(_) => Err(crate::LifecycleError::RecursiveWait),
        };
        reports.push(RemovalReport {
            fiber_id: fiber.id(),
            outcome,
        });
    }
    reports
}

impl crate::Context {
    pub fn registry(&self) -> RegistryView {
        RegistryView {
            context: self.clone(),
        }
    }
}

impl RegistryView {
    /// Enumerate all definitions, including pending and failed instances.
    /// Registry membership is copied under one lock; this is not an atomic
    /// snapshot of all lifecycle states. Disposing instances may still appear.
    pub fn plugin_groups(&self) -> Vec<PluginGroupSnapshot> {
        let residents = self.context.inner.registry.fibers();
        let mut positions = HashMap::<crate::PluginIdentity, usize>::new();
        let mut groups: Vec<PluginGroupSnapshot> = Vec::new();
        for fiber in residents {
            let identity = fiber.plugin_identity();
            let handle = crate::FiberHandle::from_fiber(fiber);
            if let Some(index) = positions.get(&identity).copied() {
                groups[index].fibers.push(handle);
            } else {
                positions.insert(identity, groups.len());
                groups.push(PluginGroupSnapshot {
                    identity,
                    fibers: vec![handle],
                });
            }
        }
        groups
    }

    pub fn fibers(&self) -> Vec<crate::FiberHandle> {
        self.context
            .inner
            .registry
            .fibers()
            .into_iter()
            .map(crate::FiberHandle::from_fiber)
            .collect()
    }
    pub fn get(&self, id: FiberId) -> Option<crate::FiberHandle> {
        self.context
            .inner
            .registry
            .get(id)
            .map(crate::FiberHandle::from_fiber)
    }
    pub fn has(&self, id: FiberId) -> bool {
        self.get(id).is_some()
    }
    pub fn len(&self) -> usize {
        self.context.inner.registry.residents.lock().unwrap().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn fibers_of<P: crate::Plugin>(&self) -> Vec<crate::FiberHandle> {
        self.context
            .inner
            .registry
            .fibers()
            .into_iter()
            .filter(|fiber| fiber.is_plugin::<P>())
            .map(crate::FiberHandle::from_fiber)
            .collect()
    }
    pub fn plugin_fibers(&self, identity: crate::PluginIdentity) -> Vec<crate::FiberHandle> {
        self.context
            .inner
            .registry
            .fibers()
            .into_iter()
            .filter(|fiber| fiber.has_plugin_identity(identity))
            .map(crate::FiberHandle::from_fiber)
            .collect()
    }
    pub fn has_plugin(&self, identity: crate::PluginIdentity) -> bool {
        !self.plugin_fibers(identity).is_empty()
    }
    pub async fn delete_plugin(
        &self,
        identity: crate::PluginIdentity,
    ) -> Vec<Result<crate::DisposeReport, crate::LifecycleError>> {
        remove_group(self.plugin_fibers(identity))
            .await
            .into_iter()
            .map(|report| report.outcome)
            .collect()
    }
    /// Remove the selected type as one admitted batch, preserving each identity.
    pub async fn remove_plugins<P: crate::Plugin>(&self) -> Vec<RemovalReport> {
        remove_group(self.fibers_of::<P>()).await
    }
}
