use cordis_rs::{Context, Event, EventNamespace, EventRouting, EventScope, Service};
use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration,
};
use std::{
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Named event telling clients to reload the provider catalog.
pub const CATALOG_UPDATED: &str = "CatalogUpdated";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventOrigin {
    pub workspace: Option<String>,
    pub session: Option<String>,
    pub session_generation: Option<u64>,
    pub turn: Option<String>,
    pub execution: Option<String>,
    pub agent: Option<String>,
    pub tool: Option<String>,
}

#[derive(Clone)]
pub struct EventScopeBinding {
    context: Context,
    namespace: EventNamespace,
    origin: EventOrigin,
    admission: Arc<Mutex<bool>>,
    ancestors: Vec<Arc<Mutex<bool>>>,
    queue: Arc<tokio::sync::Semaphore>,
}

/// 进程内唯一的写入通道。所有 `publish_input` 按调用顺序进入这里，
/// 由一个阻塞线程依次发出，发出的顺序就是到达总线的顺序。
///
/// 每次发布各自 `spawn_blocking` 时，先发出的请求可能被线程池后调度，
/// 总线按到达顺序分配序号，早发的事件会拿到更小的序号之后才落盘。
static WRITE_SENDER: std::sync::OnceLock<
    std::sync::mpsc::SyncSender<Box<dyn FnOnce() + Send>>,
> = std::sync::OnceLock::new();

/// 有界队列的容量，与单个来源的并发上限一致。
const WRITE_QUEUE_CAPACITY: usize = 1024;

/// 把一次写入排进进程内的唯一通道。通道未满时立即返回，调用方随后等待回执。
///
/// 返回 `Err` 表示通道已满或写入线程已经退出，调用方应把它当作本次发布失败。
fn enqueue_write(write: impl FnOnce() + Send + 'static) -> Result<(), EventAppendError> {
    let sender = WRITE_SENDER.get_or_init(|| {
        let (sender, receiver) =
            std::sync::mpsc::sync_channel::<Box<dyn FnOnce() + Send>>(WRITE_QUEUE_CAPACITY);
        std::thread::Builder::new()
            .name("sse-public-event-writer".into())
            .spawn(move || {
                for write in receiver {
                    write();
                }
            })
            .expect("spawn sse public event writer");
        sender
    });
    sender
        .try_send(Box::new(write))
        .map_err(|error| match error {
            std::sync::mpsc::TrySendError::Full(_) => EventAppendError::Busy,
            std::sync::mpsc::TrySendError::Disconnected(_) => EventAppendError::Unavailable,
        })
}

impl EventScopeBinding {
    pub fn new(context: Context, namespace: EventNamespace, origin: EventOrigin) -> Self {
        let routing = EventRouting::TargetAndAncestors(context.event_scope().clone());
        Self {
            context: context.with_event_routing(routing),
            namespace,
            origin,
            admission: Arc::new(Mutex::new(true)),
            ancestors: Vec::new(),
            queue: Arc::new(tokio::sync::Semaphore::new(128)),
        }
    }

    pub fn context(&self) -> &Context {
        &self.context
    }
    pub fn origin(&self) -> &EventOrigin {
        &self.origin
    }
    pub fn namespace(&self) -> EventNamespace {
        self.namespace
    }
    pub fn scope(&self) -> &EventScope {
        self.context.event_scope()
    }

    pub fn close(&self) {
        *self
            .admission
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = false;
    }

    fn child(&self, origin: EventOrigin) -> Self {
        let mut binding = Self::new(
            self.context.with_child_event_scope(),
            self.namespace,
            origin,
        );
        binding.ancestors = self.ancestors.clone();
        binding.ancestors.push(self.admission.clone());
        binding.queue = self.queue.clone();
        binding
    }

    pub fn turn(&self, turn: String, execution: String) -> Self {
        let mut origin = self.origin.clone();
        origin.turn = Some(turn);
        origin.execution = Some(execution);
        self.child(origin)
    }

    pub fn session(&self, session: String, generation: u64) -> Self {
        let mut origin = self.origin.clone();
        origin.session = Some(session);
        origin.session_generation = Some(generation);
        self.child(origin)
    }

    pub fn agent(&self, agent: String) -> Self {
        let mut origin = self.origin.clone();
        origin.agent = Some(agent);
        self.child(origin)
    }

    pub fn tool(&self, tool: String) -> Self {
        let mut origin = self.origin.clone();
        origin.tool = Some(tool);
        self.child(origin)
    }

    /// Publishes after a source commits a changed model catalog snapshot.
    ///
    /// Use the host's workspace binding for a workspace catalog or its process
    /// binding for changes visible across the process. No model or owner data
    /// is sent. Use a distinct publication key for each changed snapshot.
    pub fn publish_catalog_updated(
        &self,
        publication_key: String,
        issued_at: i64,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        if self.origin.session.is_some() {
            return Err(EventAppendError::InvalidContext);
        }
        self.publish_sync(
            publication_key,
            issued_at,
            CATALOG_UPDATED.into(),
            serde_json::json!({}),
        )
    }

    pub async fn publish(
        &self,
        publication_key: String,
        issued_at: i64,
        event_type: String,
        payload: serde_json::Value,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        self.publish_input(
            publication_key,
            issued_at,
            EventAppendInput::new(event_type, self.origin.session.clone(), payload),
        )
        .await
    }

    pub async fn publish_input(
        &self,
        publication_key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let permit = self
            .queue
            .clone()
            .try_acquire_owned()
            .map_err(|_| EventAppendError::Busy)?;
        let binding = self.clone();
        let (written, receipt) = tokio::sync::oneshot::channel();
        enqueue_write(move || {
            let _permit = permit;
            let result = binding.publish_input_sync(publication_key, issued_at, input);
            let _ = written.send(result);
        })?;
        // 写入线程只负责按顺序发出请求；等待回执期间当前异步任务会让出线程。
        receipt.await.map_err(|_| EventAppendError::Unavailable)?
    }

    pub fn publish_sync(
        &self,
        publication_key: String,
        issued_at: i64,
        event_type: String,
        payload: serde_json::Value,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let _permit = self
            .queue
            .try_acquire()
            .map_err(|_| EventAppendError::Busy)?;
        self.publish_input_sync(
            publication_key,
            issued_at,
            EventAppendInput::new(event_type, self.origin.session.clone(), payload),
        )
    }

    fn publish_input_sync(
        &self,
        publication_key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let ancestors: Vec<_> = self
            .ancestors
            .iter()
            .map(|admission| admission.lock().unwrap_or_else(|error| error.into_inner()))
            .collect();
        if ancestors.iter().any(|admission| !**admission) {
            return Err(EventAppendError::Retired);
        }
        let admission = self
            .admission
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !*admission {
            return Err(EventAppendError::Retired);
        }
        if input.session_id != self.origin.session {
            return Err(EventAppendError::InvalidContext);
        }
        let receipt = Arc::new(Mutex::new(None));
        self.context
            .emit::<PublicEventRequested>(PublicEventRequest {
                origin: self.origin.clone(),
                publication_key,
                issued_at,
                input,
                receipt: receipt.clone(),
            })
            .map_err(|_| EventAppendError::Unavailable)?;
        receipt
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .unwrap_or(Err(EventAppendError::Unavailable))
    }
}

#[derive(Clone)]
pub struct PublicEventRequest {
    pub origin: EventOrigin,
    pub publication_key: String,
    pub issued_at: i64,
    pub input: EventAppendInput,
    receipt: Arc<Mutex<Option<Result<EventAppendReceipt, EventAppendError>>>>,
}

impl PublicEventRequest {
    pub fn acknowledge(&self, receipt: Result<EventAppendReceipt, EventAppendError>) {
        let mut slot = self
            .receipt
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.is_none() {
            *slot = Some(receipt);
        }
    }
}

pub struct PublicEventRequested;

impl Event for PublicEventRequested {
    const NAME: &'static str = "core.public-event.requested";
    type Args = PublicEventRequest;
    type Output = ();
}

pub type ScopeObserver = Arc<dyn Fn(EventScopeBinding) -> Result<(), String> + Send + Sync>;

pub trait EventScopeRegistry: Send + Sync + 'static {
    fn process(&self) -> EventScopeBinding;
    fn workspace(&self, workspace: &str) -> Result<EventScopeBinding, String>;
    fn bind_session(
        &self,
        session: &str,
        workspace: &str,
        generation: u64,
    ) -> Result<EventScopeBinding, String>;
    fn session(&self, session: &str) -> Option<EventScopeBinding>;
    fn release_session(&self, session: &str, generation: u64);
    /// 某个工作区下当前已绑定的会话，按绑定时的目录归一化后比较。
    /// 用于把工作区级的事实通知给这个工作区下的每个会话。
    fn sessions_in_workspace(&self, workspace: &str) -> Vec<String> {
        let _ = workspace;
        Vec::new()
    }
    fn observe(&self, observer: ScopeObserver) -> Result<EventRegistration, String>;
}

#[derive(Clone)]
pub struct EventScopesService(pub Arc<dyn EventScopeRegistry>);

impl Service for EventScopesService {
    const NAME: &'static str = "codeagent.event_scopes";
}

pub fn normalize_workspace(value: &str) -> Result<String, String> {
    let value = value.trim().replace('\\', "/");
    // 规范化路径（`\\?\` 与 `\\?\UNC\`）与普通绝对路径指向同一目录，键必须一致。
    let value = if value.len() >= 8 && value[..8].eq_ignore_ascii_case("//?/unc/") {
        format!("\\\\{}", value[8..].replace('/', "\\"))
    } else if let Some(rest) = value.strip_prefix("//?/") {
        rest.to_owned()
    } else {
        value
    };
    if value.is_empty() || value.contains('\0') || !Path::new(&value).is_absolute() {
        return Err("workspace must be an absolute directory".into());
    }
    let mut normalized = PathBuf::new();
    for component in Path::new(&value).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err("workspace escapes its root".into());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut normalized = normalized.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        normalized.make_ascii_lowercase();
    }
    Ok(normalized)
}

#[cfg(test)]
#[path = "../tests/unit/event_scopes.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/write_throughput.rs"]
mod write_throughput;
