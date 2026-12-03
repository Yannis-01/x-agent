use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    sync::{Arc, Mutex, MutexGuard, Weak},
};

use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use cordis_plugin_sdk::GenerationCancellation;
use storage_contracts::storage::StorageError;
use tokio::sync::watch;

use crate::StorageConfig;

pub(crate) mod platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Medium {
    Database,
    Jsonl,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ResourceKey {
    medium: Medium,
    directory: (u64, u64),
    name: OsString,
}

impl ResourceKey {
    pub(crate) fn new(medium: Medium, directory: (u64, u64), name: OsString) -> Self {
        Self {
            medium,
            directory,
            name,
        }
    }
}

pub(crate) struct ResourceRegistry {
    entries: Mutex<HashMap<Arc<ResourceKey>, Weak<ResourceEntry>>>,
}

impl ResourceRegistry {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn acquire(
        self: &Arc<Self>,
        key: ResourceKey,
    ) -> Result<Arc<ResourceEntry>, StorageError> {
        let mut entries = lock(&self.entries);
        if let Some(entry) = entries.get(&key).and_then(Weak::upgrade) {
            return Ok(entry);
        }
        entries
            .try_reserve(1)
            .map_err(|_| StorageError::ResourceLimit("resource registry"))?;
        let implicit_open = key.medium == Medium::File;
        let key = Arc::new(key);
        let resource = Arc::new(ResourceEntry {
            key: key.clone(),
            registry: Arc::downgrade(self),
            state: Mutex::new(EntryState {
                phase: if implicit_open {
                    Phase::Open
                } else {
                    Phase::Closed
                },
                faulted: false,
                bytes: ByteBudget::new(usize::MAX),
                first_ticket: 0,
                pending: VecDeque::new(),
            }),
            changed: watch::channel(()).0,
            open_lock: Arc::new(tokio::sync::Mutex::new(())),
        });
        entries.insert(key, Arc::downgrade(&resource));
        Ok(resource)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Opening,
    Open,
    Closing,
    Closed,
}

pub(crate) struct ResourceEntry {
    key: Arc<ResourceKey>,
    registry: Weak<ResourceRegistry>,
    state: Mutex<EntryState>,
    changed: watch::Sender<()>,
    pub(crate) open_lock: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for ResourceEntry {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            let mut entries = lock(&registry.entries);
            if entries
                .get(&self.key)
                .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self))
            {
                entries.remove(&self.key);
            }
        }
    }
}

struct EntryState {
    phase: Phase,
    faulted: bool,
    bytes: ByteBudget,
    first_ticket: u64,
    pending: VecDeque<bool>,
}

struct GateState {
    closed: bool,
    total_bytes: ByteBudget,
    databases: usize,
    writers: usize,
}

pub(crate) struct OperationGate {
    config: StorageConfig,
    state: Mutex<GateState>,
    activity: DetachedWrites,
    generation: Option<GenerationCancellation>,
}

impl OperationGate {
    pub(crate) fn new(config: &StorageConfig) -> Arc<Self> {
        Self::with_generation(config, None)
    }

    pub(crate) fn for_generation(
        config: &StorageConfig,
        generation: GenerationCancellation,
    ) -> Arc<Self> {
        Self::with_generation(config, Some(generation))
    }

    fn with_generation(
        config: &StorageConfig,
        generation: Option<GenerationCancellation>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config: config.clone(),
            state: Mutex::new(GateState {
                closed: false,
                total_bytes: ByteBudget::new(config.max_queued_bytes_total),
                databases: 0,
                writers: 0,
            }),
            activity: DetachedWrites::default(),
            generation,
        })
    }

    pub(crate) fn admit(
        self: &Arc<Self>,
        entry: &Arc<ResourceEntry>,
        bytes: usize,
    ) -> Result<Permit, StorageError> {
        self.admit_reserved(entry, self.reserve_payload(bytes)?)
    }

    pub(crate) fn reserve_payload(self: &Arc<Self>, bytes: usize) -> Result<Payload, StorageError> {
        let mut gate = lock(&self.state);
        if self.closed(&gate) {
            return Err(StorageError::Closed);
        }
        let total = gate.total_bytes.next(bytes)?;
        gate.total_bytes.used = total;
        Ok(Payload {
            gate: self.clone(),
            bytes,
        })
    }

    pub(crate) fn admit_reserved(
        self: &Arc<Self>,
        entry: &Arc<ResourceEntry>,
        payload: Payload,
    ) -> Result<Permit, StorageError> {
        let gate = lock(&self.state);
        if self.closed(&gate) {
            return Err(StorageError::Closed);
        }
        let mut resource = lock(&entry.state);
        if resource.faulted {
            return Err(StorageError::ResourceFaulted);
        }
        match resource.phase {
            Phase::Open => {}
            Phase::Closed if entry.key.medium == Medium::Jsonl => {}
            Phase::Opening => return Err(StorageError::ResourceBusy),
            Phase::Closing | Phase::Closed => return Err(StorageError::Closed),
        }
        let queued = resource.pending.len();
        if queued >= self.config.max_pending_operations_per_resource {
            return Err(StorageError::ResourceLimit("operations per resource"));
        }
        let ticket = u64::try_from(queued)
            .ok()
            .and_then(|queued| resource.first_ticket.checked_add(queued))
            .filter(|ticket| *ticket < u64::MAX)
            .ok_or(StorageError::ResourceLimit("resource queue sequence"))?;
        resource.bytes.limit = self.config.max_queued_bytes_per_resource;
        let resource_bytes = resource.bytes.next(payload.bytes)?;
        resource
            .pending
            .try_reserve(1)
            .map_err(|_| StorageError::ResourceLimit("resource queue memory"))?;
        let activity = self.activity.admit().ok_or(StorageError::Closed)?;
        resource.bytes.used = resource_bytes;
        resource.pending.push_back(false);
        Ok(Permit {
            entry: entry.clone(),
            ticket,
            payload,
            _activity: activity,
        })
    }

    pub(crate) fn check_open(&self) -> Result<(), StorageError> {
        if self.closed(&lock(&self.state)) {
            return Err(StorageError::Closed);
        }
        Ok(())
    }

    fn closed(&self, state: &GateState) -> bool {
        state.closed
            || self
                .generation
                .as_ref()
                .is_some_and(GenerationCancellation::is_cancelled)
    }

    pub(crate) fn begin_open(
        self: &Arc<Self>,
        entry: &Arc<ResourceEntry>,
    ) -> Result<WorkerSlot, StorageError> {
        let mut gate = lock(&self.state);
        if self.closed(&gate) {
            return Err(StorageError::Closed);
        }
        let mut resource = lock(&entry.state);
        if resource.faulted {
            return Err(StorageError::ResourceFaulted);
        }
        if resource.phase != Phase::Closed {
            return Err(StorageError::ResourceBusy);
        }
        let (counter, limit) = match entry.key.medium {
            Medium::Database => (&mut gate.databases, self.config.max_open_databases),
            Medium::Jsonl => (&mut gate.writers, self.config.max_jsonl_writers),
            Medium::File => {
                return Err(StorageError::InvalidQuery(
                    "ordinary files use operation permits".into(),
                ));
            }
        };
        if *counter >= limit {
            return Err(StorageError::ResourceLimit("open storage resources"));
        }
        let opening = self.activity.admit().ok_or(StorageError::Closed)?;
        *counter = counter.saturating_add(1);
        resource.phase = Phase::Opening;
        Ok(WorkerSlot {
            gate: self.clone(),
            entry: entry.clone(),
            opening: Some(opening),
        })
    }

    pub(crate) fn close_admission(&self) {
        lock(&self.state).closed = true;
    }

    pub(crate) async fn close_and_drain(&self) {
        self.close_admission();
        self.activity.close_and_drain().await;
    }
}

pub(crate) struct WorkerSlot {
    gate: Arc<OperationGate>,
    entry: Arc<ResourceEntry>,
    opening: Option<DetachedWritePermit>,
}

impl WorkerSlot {
    pub(crate) fn opened(mut self) -> Result<Self, StorageError> {
        let gate = lock(&self.gate.state);
        if self.gate.closed(&gate) {
            return Err(StorageError::Closed);
        }
        lock(&self.entry.state).phase = Phase::Open;
        self.opening.take();
        drop(gate);
        Ok(self)
    }

    pub(crate) fn fault(&self) {
        lock(&self.entry.state).faulted = true;
        self.entry.changed.send_replace(());
    }

    pub(crate) fn finish_close(&mut self) {
        lock(&self.entry.state).phase = Phase::Closing;
    }

    pub(crate) async fn close(&mut self) {
        let mut changed = self.entry.changed.subscribe();
        lock(&self.entry.state).phase = Phase::Closing;
        loop {
            if lock(&self.entry.state).pending.is_empty() {
                return;
            }
            if changed.changed().await.is_err() {
                return;
            }
        }
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        let mut gate = lock(&self.gate.state);
        let mut resource = lock(&self.entry.state);
        // 执行任务持有底层物理句柄期间，始终保留该资源名额。
        // 正常使用期间工作线程意外退出时，将该资源项隔离。
        resource.faulted = resource.phase == Phase::Open || !resource.pending.is_empty();
        resource.phase = Phase::Closed;
        match self.entry.key.medium {
            Medium::Database => gate.databases = gate.databases.saturating_sub(1),
            Medium::Jsonl => gate.writers = gate.writers.saturating_sub(1),
            Medium::File => {}
        }
        self.entry.changed.send_replace(());
    }
}

pub(crate) struct Permit {
    entry: Arc<ResourceEntry>,
    ticket: u64,
    payload: Payload,
    _activity: DetachedWritePermit,
}

impl Permit {
    pub(crate) async fn ready(self) -> Result<Self, StorageError> {
        let mut changed = self.entry.changed.subscribe();
        loop {
            {
                let resource = lock(&self.entry.state);
                if resource.faulted {
                    return Err(StorageError::ResourceFaulted);
                }
                if resource.first_ticket == self.ticket {
                    break;
                }
            }
            if changed.changed().await.is_err() {
                return Err(StorageError::Closed);
            }
        }
        Ok(self)
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut resource = lock(&self.entry.state);
        resource.bytes.release(self.payload.bytes);
        let position = self.ticket.saturating_sub(resource.first_ticket);
        if let Ok(position) = usize::try_from(position)
            && let Some(done) = resource.pending.get_mut(position)
        {
            *done = true;
        }
        while resource.pending.front() == Some(&true) {
            resource.pending.pop_front();
            resource.first_ticket = resource.first_ticket.saturating_add(1);
        }
        self.entry.changed.send_replace(());
    }
}

pub(crate) struct Payload {
    gate: Arc<OperationGate>,
    pub(crate) bytes: usize,
}

impl Drop for Payload {
    fn drop(&mut self) {
        lock(&self.gate.state).total_bytes.release(self.bytes);
    }
}

pub(super) struct ByteBudget {
    limit: usize,
    used: usize,
}

impl ByteBudget {
    pub(super) fn new(limit: usize) -> Self {
        Self { limit, used: 0 }
    }

    fn next(&self, bytes: usize) -> Result<usize, StorageError> {
        self.used
            .checked_add(bytes)
            .filter(|next| *next <= self.limit)
            .ok_or(StorageError::ResourceLimit("queued storage bytes"))
    }

    #[cfg(test)]
    pub(super) fn reserve(&mut self, bytes: usize) -> Result<(), StorageError> {
        self.used = self.next(bytes)?;
        Ok(())
    }

    pub(super) fn release(&mut self, bytes: usize) {
        self.used = self.used.saturating_sub(bytes);
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
