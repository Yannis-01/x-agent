use super::{epoch::EpochManager, service::SseEventBusBackend};
use agent_event_journal::EventJournal;
use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration, ServerEvent,
};
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::sync::broadcast;

pub const BROADCAST_CAPACITY: usize = 4096;

/// 事件监听器：进程内扩展钩子，事件发布后同步回调。
pub type EventListener = Box<dyn Fn(&ServerEvent) + Send + Sync>;

#[derive(Clone, Default)]
pub struct EventBusOptions {
    pub journal: Option<Arc<EventJournal>>,
}

pub struct EventBus {
    journal: Arc<EventJournal>,
    broadcast: RwLock<Option<broadcast::Sender<ServerEvent>>>,
    listeners: Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>>,
    publication_sequence: AtomicU64,
    publication_identity: EpochManager,
    notify_lock: Mutex<()>,
    retired: AtomicBool,
    retirement: tokio::sync::watch::Sender<bool>,
    generation: Option<cordis_plugin_sdk::GenerationCancellation>,
    activity: agent_runtime_activity::DetachedWrites,
}

impl EventBus {
    pub fn new(options: EventBusOptions) -> std::io::Result<Arc<Self>> {
        Self::new_with_generation(options, None)
    }

    pub(super) fn new_with_generation(
        options: EventBusOptions,
        generation: Option<cordis_plugin_sdk::GenerationCancellation>,
    ) -> std::io::Result<Arc<Self>> {
        let journal = options
            .journal
            .map(Ok)
            .unwrap_or_else(|| EventJournal::temporary().map(Arc::new))
            .map_err(std::io::Error::other)?;
        Ok(Arc::new(Self {
            journal,
            broadcast: RwLock::new(Some(broadcast::channel(BROADCAST_CAPACITY).0)),
            listeners: Arc::default(),
            publication_sequence: AtomicU64::new(0),
            publication_identity: EpochManager::new()?,
            notify_lock: Mutex::new(()),
            retired: AtomicBool::new(false),
            retirement: tokio::sync::watch::channel(false).0,
            generation,
            activity: Default::default(),
        }))
    }

    pub fn current_epoch(&self) -> String {
        self.publication_identity.current().to_owned()
    }
    pub fn current_event_id(&self) -> String {
        format!("{}:{}", self.journal.identity(), self.journal.position())
    }

    pub fn add_listener(&self, listener: EventListener) {
        let mut listeners = self
            .listeners
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if !self.is_retired() {
            listeners.push(Arc::from(listener));
        }
    }

    pub fn add_scoped_listener(&self, listener: EventListener) -> EventRegistration {
        let listener: Arc<dyn Fn(&ServerEvent) + Send + Sync> = Arc::from(listener);
        {
            let mut listeners = self
                .listeners
                .write()
                .unwrap_or_else(|error| error.into_inner());
            if !self.is_retired() {
                listeners.push(listener.clone());
            }
        }
        let registry = Arc::downgrade(&self.listeners);
        let listener = Arc::downgrade(&listener);
        EventRegistration::new(move || {
            if let (Some(registry), Some(listener)) = (registry.upgrade(), listener.upgrade()) {
                registry
                    .write()
                    .unwrap_or_else(|error| error.into_inner())
                    .retain(|registered| !Arc::ptr_eq(registered, &listener));
            }
        })
    }

    pub(super) async fn retire(&self) {
        self.retired.store(true, Ordering::Release);
        self.retirement.send_replace(true);
        self.activity.close_and_drain().await;
        self.broadcast
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        self.listeners
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }

    fn append_publication_inner(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
        on_append: &dyn Fn(),
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let _activity = self.activity.admit().ok_or(EventAppendError::Retired)?;
        let ordering = self
            .notify_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.is_retired() {
            return Err(EventAppendError::Retired);
        }
        let previous = self.journal.position();
        let receipt = self
            .journal
            .append(workspace, key, issued_at, input)
            .map_err(|error| match error {
                agent_event_journal::JournalError::InvalidPublication
                | agent_event_journal::JournalError::PublicationConflict
                | agent_event_journal::JournalError::PublicationExpired => {
                    EventAppendError::InvalidContext
                }
                _ => EventAppendError::Unavailable,
            })?;
        if receipt.event.sequence <= previous {
            return Ok(receipt);
        }
        // 只对新写入的事件更新预览，避免并发重投重复拼接增量。预览失败不影响日志与广播。
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(on_append)).is_err() {
            tracing::warn!(target: "codeagent_sse_event_bus", "progress_observer_panicked");
        }
        if let Some(sender) = self
            .broadcast
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            let _ = sender.send(receipt.event.clone());
        }
        drop(ordering);
        let listeners = self
            .listeners
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        for listener in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(&receipt.event)))
                .is_err()
            {
                tracing::warn!(target: "codeagent_sse_event_bus", "event_listener_panicked");
            }
        }
        Ok(receipt)
    }
}

impl SseEventBusBackend for EventBus {
    fn journal(&self) -> Arc<EventJournal> {
        self.journal.clone()
    }
    fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError> {
        let sequence = self
            .publication_sequence
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| EventAppendError::SequenceExhausted)?;
        self.append_publication_inner(
            None,
            format!("{}:{sequence}", self.publication_identity.current()),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            input,
            &|| {},
        )
    }
    fn append_with_observer(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
        on_append: &dyn Fn(),
    ) -> Result<EventAppendReceipt, EventAppendError> {
        self.append_publication_inner(workspace, key, issued_at, input, on_append)
    }
    fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
            || self
                .generation
                .as_ref()
                .is_some_and(|generation| generation.is_cancelled())
    }
    fn retirement(&self) -> tokio::sync::watch::Receiver<bool> {
        self.retirement.subscribe()
    }
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        if !self.is_retired()
            && let Some(sender) = self
                .broadcast
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
        {
            return sender.subscribe();
        }
        broadcast::channel(BROADCAST_CAPACITY).1
    }
    fn epoch(&self) -> String {
        self.current_epoch()
    }
    fn current_event_id(&self) -> String {
        self.current_event_id()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/bus.rs"]
mod bus_tests;
