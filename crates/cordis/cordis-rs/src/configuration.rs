//! Erased configuration values and synchronous, lifecycle-owned middleware.
use crate::{Context, FiberHandle, FiberId, ResourceGroup, plugin::PluginPayload};
use std::{
    any::Any,
    cell::RefCell,
    sync::{Arc, Mutex, Weak},
    thread::ThreadId,
};

#[derive(Clone)]
pub struct ConfigValue {
    pub(crate) value: Arc<dyn Any + Send + Sync>,
    projection: Option<Arc<dyn Any + Send + Sync>>,
    name: &'static str,
}
impl ConfigValue {
    pub fn new<T: Any + Send + Sync>(value: T) -> Self {
        Self::from_shared(Arc::new(value))
    }
    pub fn from_shared<T: Any + Send + Sync>(value: Arc<T>) -> Self {
        Self {
            value,
            projection: None,
            name: std::any::type_name::<T>(),
        }
    }
    pub(crate) fn erased(value: Arc<dyn Any + Send + Sync>, name: &'static str) -> Self {
        Self {
            value,
            projection: None,
            name,
        }
    }
    pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.value.clone().downcast().ok()
    }
    pub fn with_projection<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.projection = Some(Arc::new(value));
        self
    }
    pub fn projection<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.projection.as_ref()?.clone().downcast().ok()
    }
    pub fn same_object(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.value, &other.value)
    }
    pub fn rust_type(&self) -> &'static str {
        self.name
    }
}
impl std::fmt::Debug for ConfigValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigValue")
            .field("rust_type", &self.name)
            .finish_non_exhaustive()
    }
}
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("configuration resolution is unavailable for this plugin")]
    Unsupported,
    #[error("configuration target is closing")]
    Closing,
    #[error("configuration preparation or projection panicked")]
    Panicked,
    #[error("configuration resolution re-entered fiber {0:?}")]
    Recursive(FiberId),
    #[error("configuration next is expired or already called")]
    ExpiredNext,
    #[error("configuration next must run on its originating thread")]
    ForeignThread,
    #[error("configuration preview cannot own live effects")]
    PreviewEffects,
    #[error("configuration resolution has already finished")]
    Finished,
    #[error("configuration value uses {actual}, expected {expected}")]
    WrongInput {
        expected: &'static str,
        actual: &'static str,
    },
    #[error("configuration projection must preserve input identity")]
    InvalidProjection,
    #[error("configuration resolution failed: {0}")]
    Message(String),
    #[error(transparent)]
    Dispatch(#[from] crate::DispatchError),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigPhase {
    Apply,
    Update,
    Preview,
}
type NextCall = Box<dyn FnOnce() -> Result<ConfigValue, ConfigError> + Send>;
struct Continuation {
    thread: ThreadId,
    call: Mutex<Option<NextCall>>,
}
/// Weak one-shot continuation: retaining it does not retain uncalled owners.
#[derive(Clone)]
pub struct ConfigNext(Weak<Continuation>);
impl ConfigNext {
    pub fn call(&self) -> Result<ConfigValue, ConfigError> {
        let continuation = self.0.upgrade().ok_or(ConfigError::ExpiredNext)?;
        if continuation.thread != std::thread::current().id() {
            return Err(ConfigError::ForeignThread);
        }
        let call = continuation
            .call
            .lock()
            .unwrap()
            .take()
            .ok_or(ConfigError::ExpiredNext)?;
        call()
    }
}
struct ResourceState {
    closed: bool,
    group: Option<ResourceGroup>,
}
struct ResolutionResources {
    target: FiberHandle,
    phase: ConfigPhase,
    state: Mutex<ResourceState>,
}
impl ResolutionResources {
    fn group(&self) -> Result<ResourceGroup, ConfigError> {
        if self.phase == ConfigPhase::Preview {
            return Err(ConfigError::PreviewEffects);
        }
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return Err(ConfigError::Finished);
        }
        if state.group.is_none() {
            state.group = Some(self.target.config_resources()?);
        }
        Ok(state.group.as_ref().unwrap().clone())
    }
    fn finish(&self) -> Option<ResourceGroup> {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.group.take()
    }
}
#[derive(Clone)]
pub struct ConfigRequest {
    target: FiberHandle,
    phase: ConfigPhase,
    raw: Option<ConfigValue>,
    current: Option<ConfigValue>,
    resources: Arc<ResolutionResources>,
    next: Option<ConfigNext>,
}
impl ConfigRequest {
    pub fn target(&self) -> &FiberHandle {
        &self.target
    }
    pub fn phase(&self) -> ConfigPhase {
        self.phase
    }
    pub fn raw(&self) -> Option<&ConfigValue> {
        self.raw.as_ref()
    }
    pub fn current(&self) -> Option<&ConfigValue> {
        self.current.as_ref()
    }
    pub fn resources(&self) -> Result<ResourceGroup, ConfigError> {
        self.resources.group()
    }
    pub fn next(&self) -> Result<ConfigNext, ConfigError> {
        self.next.clone().ok_or(ConfigError::ExpiredNext)
    }
}
pub struct InternalConfig;
impl crate::Event for InternalConfig {
    const NAME: &'static str = "internal/config";
    type Args = ConfigRequest;
    type Output = ConfigValue;
}
pub(crate) struct ConfigResolution {
    result: Result<ConfigValue, ConfigError>,
    resources: Arc<ResolutionResources>,
}
impl ConfigResolution {
    pub(crate) fn take_value(&mut self) -> Result<ConfigValue, ConfigError> {
        std::mem::replace(&mut self.result, Err(ConfigError::Finished))
    }
    pub(crate) fn commit(self) -> Option<ResourceGroup> {
        self.resources.finish()
    }
    pub(crate) async fn discard(self) {
        if let Some(group) = self.resources.finish() {
            let _ = group.close().await;
        }
    }
}
impl Drop for ConfigResolution {
    fn drop(&mut self) {
        if let Some(group) = self.resources.finish() {
            group.request_close();
        }
    }
}
thread_local! { static RESOLVING: RefCell<Vec<FiberId>> = const { RefCell::new(Vec::new()) }; }
struct Resolving;
impl Drop for Resolving {
    fn drop(&mut self) {
        RESOLVING.with(|ids| {
            ids.borrow_mut().pop();
        });
    }
}
fn chain(
    mut callbacks: std::vec::IntoIter<crate::event::SyncInvocation<InternalConfig>>,
    request: ConfigRequest,
    terminal: NextCall,
) -> Result<ConfigValue, ConfigError> {
    let Some(callback) = callbacks.next() else {
        return terminal();
    };
    let inner = request.clone();
    let continuation = Arc::new(Continuation {
        thread: std::thread::current().id(),
        call: Mutex::new(Some(Box::new(move || chain(callbacks, inner, terminal)))),
    });
    let next = ConfigNext(Arc::downgrade(&continuation));
    let mut call = request;
    call.next = Some(next.clone());
    match callback(call)? {
        Some(value) => Ok(value),
        None => next.call(),
    }
}
pub(crate) async fn prepare_payload(
    target: &FiberHandle,
    payload: &PluginPayload,
    phase: ConfigPhase,
) -> Result<(PluginPayload, ConfigResolution), ConfigError> {
    let mut resolution = resolve(target, payload, phase, None)?;
    match resolution
        .take_value()
        .and_then(|value| payload.with_value(&value))
    {
        Ok(payload) => Ok((payload, resolution)),
        Err(error) => {
            resolution.discard().await;
            Err(error)
        }
    }
}

pub(crate) fn resolve(
    target: &FiberHandle,
    payload: &PluginPayload,
    phase: ConfigPhase,
    raw: Option<ConfigValue>,
) -> Result<ConfigResolution, ConfigError> {
    if RESOLVING.with(|ids| ids.borrow().contains(&target.id())) {
        return Err(ConfigError::Recursive(target.id()));
    }
    RESOLVING.with(|ids| ids.borrow_mut().push(target.id()));
    let _guard = Resolving;
    let resources = Arc::new(ResolutionResources {
        target: target.clone(),
        phase,
        state: Mutex::new(ResourceState {
            closed: false,
            group: None,
        }),
    });
    let current = if phase == ConfigPhase::Apply {
        None
    } else {
        Some(target.effective_config()?)
    };
    let request = ConfigRequest {
        target: target.clone(),
        phase,
        raw: raw.clone(),
        current,
        resources: resources.clone(),
        next: None,
    };
    let context: Context = target.parent_context();
    let input = payload.clone();
    let terminal: NextCall = Box::new(move || match raw {
        Some(raw) => input.resolve_raw(raw),
        None => input.base_value(),
    });
    let result = (|| {
        let (selection, request) = context.prepare_dispatch::<InternalConfig>(
            crate::EventRouting::Broadcast,
            request,
            crate::DispatchMode::Bail,
        )?;
        let dispatch = crate::Dispatch::bind(
            selection,
            request.clone(),
            crate::DispatchMode::Bail,
            context.clone(),
        );
        chain(
            dispatch.into_sync_callbacks().into_iter(),
            request,
            terminal,
        )
    })();
    Ok(ConfigResolution { result, resources })
}
