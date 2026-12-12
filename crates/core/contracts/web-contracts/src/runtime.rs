//! Provider registries and execution-time provider selection.

use crate::{
    WebError, WebErrorCode, WebFetchRequest, WebFetchResult, WebSearchRequest, WebSearchResult,
};
use std::{
    fmt,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::watch;

/// A search-capable backend.
pub trait WebSearchProvider: Send + Sync + 'static {
    /// Stable id, unique within the search capability kind.
    fn id(&self) -> &str;
    /// Cheap local usability check; must not make network calls.
    fn available(&self) -> bool;
    fn search(&self, request: WebSearchRequest) -> WebSearchFuture<'_>;
}

pub type WebSearchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<WebSearchResult, WebError>> + Send + 'a>>;

/// A fetch-capable backend.
pub trait WebFetchProvider: Send + Sync + 'static {
    /// Stable id, unique within the fetch capability kind.
    fn id(&self) -> &str;
    /// Cheap local usability check; must not make network calls.
    fn available(&self) -> bool;
    fn fetch(&self, request: WebFetchRequest) -> WebFetchFuture<'_>;
}

pub type WebFetchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<WebFetchResult, WebError>> + Send + 'a>>;

/// One registered provider as listed by [`WebRuntime::list_providers`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebProviderInfo {
    pub id: String,
}

/// Every currently registered provider, in registration order. Availability
/// does not filter the lists.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WebProviderList {
    pub search: Vec<WebProviderInfo>,
    pub fetch: Vec<WebProviderInfo>,
}

/// The web access service. It owns the provider registries and selects a
/// provider at execution time; it never depends on registration order.
///
/// Selection: a configured id that is registered and available wins. Without a
/// configured id, exactly one usable provider is required; several usable
/// providers are an error rather than a silent pick.
#[derive(Clone)]
pub struct WebRuntime {
    shared: Arc<Shared>,
}

struct Shared {
    search: Mutex<Vec<Arc<dyn WebSearchProvider>>>,
    fetch: Mutex<Vec<Arc<dyn WebFetchProvider>>>,
    configured_search: Mutex<Option<String>>,
    configured_fetch: Mutex<Option<String>>,
    /// Whether a search can currently be served. Subscribers are notified on
    /// every change so the model-facing tool can follow the backend.
    search_ready: watch::Sender<bool>,
}

impl Default for WebRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl WebRuntime {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                search: Mutex::new(Vec::new()),
                fetch: Mutex::new(Vec::new()),
                configured_search: Mutex::new(None),
                configured_fetch: Mutex::new(None),
                search_ready: watch::channel(false).0,
            }),
        }
    }

    /// Register a search provider. Duplicate ids are rejected.
    pub fn register_search(
        &self,
        provider: Arc<dyn WebSearchProvider>,
    ) -> Result<ProviderRegistration, WebError> {
        register(
            &self.shared.search,
            provider,
            Arc::downgrade(&self.shared),
            Registry::Search,
        )
    }

    /// Register a fetch provider. Duplicate ids are rejected.
    pub fn register_fetch(
        &self,
        provider: Arc<dyn WebFetchProvider>,
    ) -> Result<ProviderRegistration, WebError> {
        register(
            &self.shared.fetch,
            provider,
            Arc::downgrade(&self.shared),
            Registry::Fetch,
        )
    }

    /// Pin the search provider id. Applies to the next search without remount.
    pub fn configure_search(&self, id: Option<String>) {
        *self
            .shared
            .configured_search
            .lock()
            .expect("web search selection poisoned") = id;
        self.refresh_search();
    }

    /// Whether a search would be served right now. Readiness is derived from
    /// the registry and the providers' own `available()` answers.
    pub fn search_ready(&self) -> bool {
        let registry = self
            .shared
            .search
            .lock()
            .expect("web search registry poisoned");
        let configured = self
            .shared
            .configured_search
            .lock()
            .expect("web search selection poisoned");
        select(&registry, &configured).is_ok()
    }

    /// Re-evaluate readiness and notify subscribers when it changed. A
    /// provider whose `available()` answer depends on state it refreshes
    /// itself calls this after that state changes.
    pub fn refresh_search(&self) {
        self.shared.publish_search_ready();
    }

    /// Follow search readiness. The receiver holds the current value and
    /// yields each later change.
    pub fn subscribe_search_ready(&self) -> watch::Receiver<bool> {
        self.shared.search_ready.subscribe()
    }

    /// Pin the fetch provider id. Applies to the next fetch without remount.
    pub fn configure_fetch(&self, id: Option<String>) {
        *self
            .shared
            .configured_fetch
            .lock()
            .expect("web fetch selection poisoned") = id;
    }

    pub fn list_providers(&self) -> WebProviderList {
        WebProviderList {
            search: infos(
                &self
                    .shared
                    .search
                    .lock()
                    .expect("web search registry poisoned"),
            ),
            fetch: infos(
                &self
                    .shared
                    .fetch
                    .lock()
                    .expect("web fetch registry poisoned"),
            ),
        }
    }

    /// Run one search through the selected provider and enforce `max_results`.
    pub async fn search(&self, request: WebSearchRequest) -> Result<WebSearchResult, WebError> {
        let provider = {
            let registry = self
                .shared
                .search
                .lock()
                .expect("web search registry poisoned");
            let configured = self
                .shared
                .configured_search
                .lock()
                .expect("web search selection poisoned");
            select(&registry, &configured)?
        };
        let max_results = request.max_results;
        let mut result = provider.search(request).await?;
        if let Some(max_results) = max_results {
            if result.sources.len() > max_results {
                result.sources.truncate(max_results);
                result.truncated = true;
            }
        }
        Ok(result)
    }

    /// Retrieve one URL through the selected provider.
    pub async fn fetch(&self, request: WebFetchRequest) -> Result<WebFetchResult, WebError> {
        // Resolve under the locks, then drop them before awaiting so the
        // returned future stays `Send` and never holds a registry lock across
        // provider I/O.
        let provider = {
            let registry = self
                .shared
                .fetch
                .lock()
                .expect("web fetch registry poisoned");
            let configured = self
                .shared
                .configured_fetch
                .lock()
                .expect("web fetch selection poisoned");
            select(&registry, &configured)?
        };
        provider.fetch(request).await
    }
}

impl cordis_rs::Service for WebRuntime {
    const NAME: &'static str = "codeagent.web";
}

/// Owning receipt for one committed registration. Dropping it unregisters the
/// provider, so a retired provider fiber takes its registration with it.
pub struct ProviderRegistration {
    shared: Weak<Shared>,
    id: String,
    registry: Registry,
}

/// Identifies which of the two independent registries a registration lives in.
#[derive(Clone, Copy)]
enum Registry {
    Search,
    Fetch,
}

impl fmt::Debug for ProviderRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderRegistration")
            .finish_non_exhaustive()
    }
}

impl Drop for ProviderRegistration {
    fn drop(&mut self) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        match self.registry {
            Registry::Search => remove(&shared.search, &self.id),
            Registry::Fetch => remove(&shared.fetch, &self.id),
        }
        shared.refresh_search_after(self.registry);
    }
}

impl Shared {
    /// Re-publish search readiness after a registry change. Only the search
    /// registry affects it, so fetch changes publish nothing.
    fn refresh_search_after(&self, registry: Registry) {
        if matches!(registry, Registry::Search) {
            self.publish_search_ready();
        }
    }

    /// Publish readiness when it differs from the published value.
    fn publish_search_ready(&self) {
        let ready = select(
            &self.search.lock().expect("web search registry poisoned"),
            &self
                .configured_search
                .lock()
                .expect("web search selection poisoned"),
        )
        .is_ok();
        self.search_ready.send_if_modified(|current| {
            if *current == ready {
                false
            } else {
                *current = ready;
                true
            }
        });
    }
}

fn remove<P: HasId + ?Sized>(registry: &Mutex<Vec<Arc<P>>>, id: &str) {
    registry
        .lock()
        .expect("web provider registry poisoned")
        .retain(|existing| existing.id() != id);
}
trait HasId {
    fn id(&self) -> &str;
    fn is_available(&self) -> bool;
}

impl HasId for dyn WebSearchProvider {
    fn id(&self) -> &str {
        WebSearchProvider::id(self)
    }
    fn is_available(&self) -> bool {
        WebSearchProvider::available(self)
    }
}

impl HasId for dyn WebFetchProvider {
    fn id(&self) -> &str {
        WebFetchProvider::id(self)
    }
    fn is_available(&self) -> bool {
        WebFetchProvider::available(self)
    }
}

fn register<P: HasId + ?Sized>(
    registry: &Mutex<Vec<Arc<P>>>,
    provider: Arc<P>,
    shared: Weak<Shared>,
    registry_kind: Registry,
) -> Result<ProviderRegistration, WebError> {
    let mut entries = registry.lock().expect("web provider registry poisoned");
    if entries
        .iter()
        .any(|existing| existing.id() == provider.id())
    {
        return Err(WebError::new(
            WebErrorCode::Provider,
            format!("web provider \"{}\" is already registered", provider.id()),
        ));
    }
    let id = provider.id().to_owned();
    entries.push(provider);
    drop(entries);
    if let Some(shared) = shared.upgrade() {
        shared.refresh_search_after(registry_kind);
    }
    Ok(ProviderRegistration {
        shared,
        id,
        registry: registry_kind,
    })
}
fn infos<P: HasId + ?Sized>(registry: &[Arc<P>]) -> Vec<WebProviderInfo> {
    registry
        .iter()
        .map(|provider| WebProviderInfo {
            id: provider.id().to_owned(),
        })
        .collect()
}

/// Resolve the selected provider or return the matching error.
///
/// A configured id wins when it is registered and usable. Otherwise exactly
/// one usable provider is required, so the outcome never depends on order.
fn select<P: HasId + ?Sized>(
    registry: &[Arc<P>],
    configured: &Option<String>,
) -> Result<Arc<P>, WebError> {
    if let Some(configured) = configured {
        let Some(provider) = registry.iter().find(|provider| provider.id() == configured) else {
            return Err(WebError::new(
                WebErrorCode::ConfiguredProviderMissing,
                format!("configured web provider \"{configured}\" is not registered"),
            ));
        };
        if !provider.is_available() {
            return Err(WebError::new(
                WebErrorCode::ConfiguredProviderUnavailable,
                format!("configured web provider \"{configured}\" is registered but unavailable"),
            ));
        }
        return Ok(Arc::clone(provider));
    }
    let mut usable = registry.iter().filter(|provider| provider.is_available());
    let Some(single) = usable.next() else {
        return Err(WebError::new(
            WebErrorCode::Unavailable,
            "no usable web provider is registered",
        ));
    };
    if usable.next().is_some() {
        return Err(WebError::new(
            WebErrorCode::Ambiguous,
            "multiple usable web providers are registered; configure one explicitly",
        ));
    }
    Ok(Arc::clone(single))
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;
