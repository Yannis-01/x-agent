//! Committed dependency views and provider retirement barriers.
use super::{BoundDependency, Declaration, Publication, Service, ServiceKey, ServiceLookupError};
use crate::{
    FiberId,
    wait_graph::{WaitEdge, WaitNode},
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Notify;

#[derive(Default)]
pub(crate) struct PublicationReaders {
    fibers: Mutex<BTreeMap<FiberId, usize>>,
    leases: Mutex<LeaseAdmission>,
    changed: Notify,
}

#[derive(Default)]
struct LeaseAdmission {
    closed: bool,
    tokens: BTreeMap<usize, Arc<()>>,
}
impl LeaseAdmission {
    fn admit(&mut self, token: Arc<()>) -> bool {
        if self.closed {
            return false;
        }
        self.tokens.insert(Arc::as_ptr(&token) as usize, token);
        true
    }
    fn close(&mut self) {
        self.closed = true;
    }
}

pub(crate) struct LeaseGuard {
    readers: Arc<PublicationReaders>,
    token: Arc<()>,
}
impl LeaseGuard {
    /// An already-held lease may invoke during retirement. Give every call a
    /// distinct pin/node: clones and nested calls are different executions.
    pub(crate) fn invocation(&self) -> Self {
        let token = Arc::new(());
        self.readers
            .leases
            .lock()
            .unwrap()
            .tokens
            .insert(Arc::as_ptr(&token) as usize, token.clone());
        Self {
            readers: self.readers.clone(),
            token,
        }
    }
    pub(crate) fn node(&self) -> WaitNode {
        WaitNode::Lease(Arc::as_ptr(&self.token) as usize)
    }
}
impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.readers
            .leases
            .lock()
            .unwrap()
            .tokens
            .remove(&(Arc::as_ptr(&self.token) as usize));
        self.readers.changed.notify_waiters();
    }
}

impl PublicationReaders {
    pub(crate) fn pin(self: &Arc<Self>) -> Result<Arc<LeaseGuard>, ServiceLookupError> {
        let mut leases = self.leases.lock().unwrap();
        let token = Arc::new(());
        if !leases.admit(token.clone()) {
            return Err(ServiceLookupError::InactiveContext);
        }
        Ok(Arc::new(LeaseGuard {
            readers: self.clone(),
            token,
        }))
    }
    pub(crate) fn close(&self) {
        self.leases.lock().unwrap().close();
    }
    pub(crate) fn acquire(&self, fiber: FiberId) {
        *self.fibers.lock().unwrap().entry(fiber).or_default() += 1;
    }

    fn release(&self, fiber: FiberId) {
        let mut fibers = self.fibers.lock().unwrap();
        if let Some(count) = fibers.get_mut(&fiber) {
            *count -= 1;
            if *count == 0 {
                fibers.remove(&fiber);
            }
        }
        drop(fibers);
        self.changed.notify_waiters();
    }

    pub(crate) async fn drain(&self, owner: Option<FiberId>) {
        self.drain_with(owner, false).await;
    }
    pub(crate) async fn drain_leases(&self, owner: Option<FiberId>) {
        self.drain_with(owner, true).await;
    }
    async fn drain_with(&self, owner: Option<FiberId>, leases_only: bool) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let fibers: Vec<_> = if leases_only {
                Vec::new()
            } else {
                self.fibers.lock().unwrap().keys().copied().collect()
            };
            let leases: Vec<_> = self
                .leases
                .lock()
                .unwrap()
                .tokens
                .values()
                .cloned()
                .collect();
            if fibers.is_empty() && leases.is_empty() {
                return;
            }
            let from = WaitNode::current().or(owner.map(WaitNode::Fiber));
            let _edges: Vec<_> = fibers
                .into_iter()
                .map(|id| WaitEdge::mandatory(from, WaitNode::Fiber(id)))
                .collect();
            let _lease_edges: Vec<_> = leases
                .iter()
                .map(|token| {
                    WaitEdge::mandatory(from, WaitNode::Lease(Arc::as_ptr(token) as usize))
                })
                .collect();
            changed.await;
        }
    }
}

pub(crate) struct ServiceBindings {
    owner: FiberId,
    declared: Vec<BoundDependency>,
    selected: Vec<Publication>,
    active: AtomicBool,
    declarations: Arc<Mutex<BTreeMap<FiberId, Vec<BoundDependency>>>>,
}

impl ServiceBindings {
    pub(crate) fn declares(&self, key: ServiceKey) -> bool {
        self.declared.iter().any(|entry| entry.key == key)
    }
    pub(crate) fn new(
        owner: FiberId,
        declared: Vec<BoundDependency>,
        selected: Vec<Publication>,
        declarations: Arc<Mutex<BTreeMap<FiberId, Vec<BoundDependency>>>>,
    ) -> Self {
        for publication in &selected {
            publication.readers.acquire(owner);
        }
        declarations
            .lock()
            .expect("service dependency declarations")
            .insert(owner, declared.clone());
        Self {
            owner,
            declared,
            selected,
            active: AtomicBool::new(true),
            declarations,
        }
    }

    pub(crate) fn release(&self) {
        if !self.active.swap(false, Ordering::AcqRel) {
            return;
        }
        self.declarations
            .lock()
            .expect("service dependency declarations")
            .remove(&self.owner);
        for publication in &self.selected {
            publication.readers.release(self.owner);
        }
    }

    pub(crate) fn publication<S: Service>(
        &self,
        key: ServiceKey,
    ) -> Result<Publication, ServiceLookupError> {
        if !self.active.load(Ordering::Acquire) {
            return Err(ServiceLookupError::InactiveContext);
        }
        let expected = Declaration::of::<S>();
        let Some(declaration) = self.declared.iter().find(|entry| entry.key == key) else {
            return Err(ServiceLookupError::Undeclared { name: S::NAME });
        };
        if declaration.declaration.kind != expected.kind {
            return Err(ServiceLookupError::TypeConflict {
                name: S::NAME,
                expected: expected.rust_type,
                actual: declaration.declaration.rust_type,
            });
        }
        self.selected
            .iter()
            .find(|entry| entry.key == key)
            .cloned()
            .ok_or(ServiceLookupError::Missing { name: S::NAME })
    }
}

impl Drop for ServiceBindings {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(all(test, feature = "loom-tests"))]
#[path = "../../tests/unit/service/lease_models.rs"]
mod lease_models;
