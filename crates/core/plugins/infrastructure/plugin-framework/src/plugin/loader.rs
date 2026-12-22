//! Prelinked business plugins share the host Loader's configuration tree.
use cordis_plugin_sdk::{
    Context, FiberFailure, FiberHandle, FiberState, Plugin, PluginRunContext, PreparedPlugin,
    loader::{
        ConfigNode, ConfigTreeError, LiveEntrySnapshot, LiveLoader, ModuleCatalog, ModuleError,
        ModuleExports, PluginModule, PreparedModule, TreeLoader,
    },
};
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    error::Error,
    fmt, io,
    sync::{Arc, Mutex},
};

type Factory = Arc<dyn Fn() -> PreparedModule + Send + Sync>;
type Register = Box<dyn Fn(&str, PluginModule) -> io::Result<()> + Send + Sync>;

struct StartupFailures {
    id: String,
    live: LiveLoader,
    causes: Mutex<Vec<(String, Arc<FiberFailure>)>>,
}

impl StartupFailures {
    fn record(&self, entry: &LiveEntrySnapshot) -> Option<ModuleError> {
        let fiber = entry
            .fiber
            .as_ref()
            .filter(|fiber| fiber.state == FiberState::Failed)?;
        let failure = fiber.failure.as_ref()?;
        if entry.key.as_ref() != self.id || self.live.fiber(&self.id)?.id() != fiber.fiber_id {
            return None;
        }
        // Cordis flattens the primary module error to text before appending
        // rollback diagnostics. Carry the unique failed generation across that boundary.
        let error = ModuleError::Configuration(format!(
            "built-in activation failed [{:?}]",
            failure.generation_id
        ));
        self.causes
            .lock()
            .unwrap()
            .push((error.to_string(), failure.clone()));
        Some(error)
    }

    fn classify(&self, tree: ConfigTreeError) -> BuiltinLoadError {
        if let ConfigTreeError::Invalid(primary) = &tree
            && let Some((_, failure)) = self
                .causes
                .lock()
                .unwrap()
                .drain(..)
                .find(|(message, _)| primary.starts_with(message.as_str()))
        {
            return BuiltinLoadError::Activation { failure, tree };
        }
        BuiltinLoadError::Tree(tree)
    }
}

/// 内置插件装配时的准备、激活和配置树错误，可从 [`io::Error::get_ref`] 取得。
/// 仅覆盖 [`BuiltinLoader`] 及其宿主的装配路径，不改变外部模块或运行期业务错误。
/// 按 [`Self::code`] 分组。对用户只展示 Display，原始错误链和配置树仅供受信宿主诊断。
#[non_exhaustive]
pub enum BuiltinLoadError {
    Preparation(Box<dyn Error + Send + Sync>),
    Activation {
        failure: Arc<FiberFailure>,
        tree: ConfigTreeError,
    },
    Tree(ConfigTreeError),
}

impl BuiltinLoadError {
    /// 准备、激活和配置树错误分别使用 `cordis.prepare`、`cordis.activate` 和
    /// `cordis.load`，不随插件类型或底层错误文本变化。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Preparation(_) => "cordis.prepare",
            Self::Activation { .. } => "cordis.activate",
            Self::Tree(_) => "cordis.load",
        }
    }
}

impl fmt::Display for BuiltinLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Preparation(_) => "内置插件准备失败",
            Self::Activation { .. } => "内置插件激活失败",
            Self::Tree(_) => "内置插件加载失败",
        };
        write!(f, "{message} ({})", self.code())
    }
}

impl fmt::Debug for BuiltinLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("BuiltinLoadError")
            .field(&self.code())
            .finish()
    }
}

impl Error for BuiltinLoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(match self {
            Self::Preparation(error) => error.as_ref(),
            Self::Activation { failure, .. } => failure.cause.as_ref(),
            Self::Tree(error) => error,
        })
    }
}

/// Trusted host control for auxiliary entries in the same business-plugin tree.
#[derive(Clone)]
pub struct BuiltinLoader {
    inner: Arc<Inner>,
}

struct Inner {
    owner: FiberHandle,
    tree: TreeLoader,
    factories: Arc<Mutex<HashMap<String, Factory>>>,
    registered: Mutex<HashSet<String>>,
    mutations: Arc<tokio::sync::Mutex<()>>,
    closed: std::sync::atomic::AtomicBool,
    register: Register,
}

impl BuiltinLoader {
    pub(super) fn new(
        owner: FiberHandle,
        tree: TreeLoader,
        register: impl Fn(&str, PluginModule) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                owner,
                tree,
                factories: Arc::default(),
                registered: Mutex::default(),
                mutations: Arc::new(tokio::sync::Mutex::new(())),
                closed: std::sync::atomic::AtomicBool::new(false),
                register: Box::new(register),
            }),
        }
    }

    pub(super) async fn prelinked(context: &Context) -> io::Result<Self> {
        let modules = ModuleCatalog::default();
        let owner = context
            .plugin(PrelinkedLoader, modules.clone())
            .await
            .map_err(io::Error::other)?;
        let tree = context
            .get::<TreeLoader>()
            .map_err(io::Error::other)?
            .call(|tree, _| tree.clone())
            .map_err(io::Error::other)?;
        Ok(Self::new(owner, tree, move |name, module| {
            modules
                .register(
                    name,
                    ModuleExports {
                        default: Some(module),
                        ..Default::default()
                    },
                    true,
                )
                .map_err(io::Error::other)
        }))
    }

    #[cfg(test)]
    pub(super) fn register_for_test(&self, name: &str, module: PluginModule) -> io::Result<()> {
        (self.inner.register)(name, module)
    }

    pub(super) fn live(&self) -> cordis_plugin_sdk::loader::LiveLoader {
        self.inner.tree.live()
    }
    /// Return the entry's currently published Fiber, or `None` if none is published.
    pub fn fiber(&self, id: &str) -> Option<FiberHandle> {
        self.live().fiber(id)
    }

    /// Install a prepared plugin in the shared tree and return its published Fiber.
    ///
    /// An existing entry must be disposed before its ID can be reused. Once the
    /// mutation is submitted, cancelling the caller's wait does not cancel it.
    ///
    /// # Errors
    /// Return an error if the Loader is closed, the ID is still occupied, or
    /// module registration, startup, or the mutation task fails.
    pub async fn install<P: Plugin>(
        &self,
        id: &str,
        prepared: PreparedPlugin<P>,
    ) -> io::Result<FiberHandle> {
        let mutation = self.inner.mutations.clone().lock_owned().await;
        let host = self.clone();
        let id = id.to_owned();
        // Keep the lock until the submitted edit completes, even if its caller
        // stops waiting. Cleanup can then inspect this entry without settling
        // unrelated fibers that may be draining leased requests.
        tokio::spawn(async move {
            let _mutation = mutation;
            host.install_locked(&id, prepared).await
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn install_locked<P: Plugin>(
        &self,
        id: &str,
        prepared: PreparedPlugin<P>,
    ) -> io::Result<FiberHandle> {
        if self.inner.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(io::Error::other("built-in Loader is closed"));
        }
        if let Some(entry) = self.live().get(id) {
            if entry
                .fiber
                .is_none_or(|fiber| fiber.state != FiberState::Disposed)
            {
                return Err(io::Error::other(format!(
                    "Loader entry already exists: {id}"
                )));
            }
            self.remove_locked(id)
                .await
                .map_err(|error| io::Error::other(BuiltinLoadError::Tree(error)))?;
        }
        // Replaying the factory after this edit must not retain later failures.
        let failures = Arc::new(StartupFailures {
            id: id.to_owned(),
            live: self.live(),
            causes: Mutex::default(),
        });
        let diagnostic = Arc::downgrade(&failures);
        let factory: Factory = Arc::new(move || {
            let prepared = prepared.clone();
            let diagnostic = diagnostic.clone();
            PreparedModule::new(move |live, location, key, enabled| {
                Box::pin(async move {
                    let entry = live.insert_at(location, key, prepared, enabled).await?;
                    if let Some(error) = diagnostic.upgrade().and_then(|slot| slot.record(&entry)) {
                        return Err(error);
                    }
                    Ok(entry)
                })
            })
        });
        let previous = self
            .inner
            .factories
            .lock()
            .unwrap()
            .insert(id.into(), factory);
        drop(previous);
        let name = format!("core.builtin/{id}");
        if !self.inner.registered.lock().unwrap().contains(id) {
            let factories = Arc::downgrade(&self.inner.factories);
            let key = id.to_owned();
            let module = PluginModule::from_factory(move |config| {
                if !config.is_null() {
                    return Err(ModuleError::Configuration(
                        "built-in inputs are owned by Core; replace the module to change code"
                            .into(),
                    ));
                }
                let factory = factories
                    .upgrade()
                    .and_then(|factories| factories.lock().unwrap().get(&key).cloned())
                    .ok_or_else(|| {
                        ModuleError::Configuration("built-in input is retired".into())
                    })?;
                Ok(factory())
            });
            if let Err(error) = (self.inner.register)(&name, module) {
                let rejected = self.inner.factories.lock().unwrap().remove(id);
                drop(rejected);
                return Err(error);
            }
            self.inner.registered.lock().unwrap().insert(id.into());
        }
        let snapshot = self.inner.tree.snapshot();
        let result = self
            .inner
            .tree
            .create(
                snapshot.revision,
                None,
                snapshot.tree.root().len(),
                ConfigNode::Plugin {
                    id: id.into(),
                    module: name,
                    config: serde_json::Value::Null,
                    disabled: false,
                },
            )
            .await;
        if let Err(error) = result {
            if self.inner.tree.store(id).is_none() {
                let rejected = self.inner.factories.lock().unwrap().remove(id);
                drop(rejected);
            }
            return Err(io::Error::other(failures.classify(error)));
        }
        self.fiber(id)
            .ok_or_else(|| io::Error::other("Loader did not publish a built-in Fiber"))
    }

    /// Remove an entry from the configuration tree and release its factory inputs.
    ///
    /// During host shutdown, only the inputs are released here; the Loader owner
    /// disposes its Fibers. Use [`Self::retire`] to drain leases before removal.
    ///
    /// # Errors
    /// Return an error if the tree edit or mutation task fails.
    pub async fn remove(&self, id: &str) -> io::Result<()> {
        self.remove_if(id, |_, _| true).await
    }

    async fn remove_if(
        &self,
        id: &str,
        matches: impl FnOnce(&Self, &str) -> bool + Send + 'static,
    ) -> io::Result<()> {
        let mutation = self.inner.mutations.clone().lock_owned().await;
        let host = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let _mutation = mutation;
            if matches(&host, &id) {
                host.remove_locked(&id).await.map_err(io::Error::other)?;
            }
            Ok(())
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn remove_locked(&self, id: &str) -> Result<(), ConfigTreeError> {
        if self.inner.tree.store(id).is_some()
            && !self.inner.closed.load(std::sync::atomic::Ordering::Acquire)
        {
            self.inner
                .tree
                .remove(self.inner.tree.snapshot().revision, id.into())
                .await?;
        }
        let retired = self.inner.factories.lock().unwrap().remove(id);
        drop(retired);
        Ok(())
    }

    /// Drain existing leases before removing an auxiliary entry. No mutation lock
    /// is held while an outgoing request finishes or a plugin cleans up.
    pub async fn retire(&self, id: &str) -> io::Result<()> {
        let Some(fiber) = self.fiber(id) else {
            let Some(entry) = self.live().get(id).filter(|entry| entry.fiber.is_none()) else {
                return Ok(());
            };
            return self
                .remove_if(id, move |host, id| {
                    host.live().get(id).is_some_and(|current| {
                        current.revision == entry.revision && current.fiber.is_none()
                    })
                })
                .await;
        };
        let identity = fiber.id();
        let report = fiber.retire().await.map_err(io::Error::other)?;
        let removed = self
            .remove_if(id, move |host, id| {
                host.fiber(id)
                    .is_some_and(|current| current.id() == identity)
            })
            .await;
        if let Some(error) = report.cleanup_failures.first().cloned() {
            return Err(io::Error::other(error));
        }
        removed
    }

    pub(super) fn stop_installing(&self) {
        self.inner
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(super) async fn close(self) -> io::Result<()> {
        self.stop_installing();
        // Interrupt an unfinished apply before waiting for its mutation lock.
        self.inner.owner.request_dispose();
        tokio::spawn(async move {
            let _mutation = self.inner.mutations.lock().await;
            let report = self.inner.owner.dispose().await;
            let retired = std::mem::take(&mut *self.inner.factories.lock().unwrap());
            drop(retired);
            match report.map_err(io::Error::other)?.cleanup_failures.first() {
                Some(error) => Err(io::Error::other(error.to_string())),
                None => Ok(()),
            }
        })
        .await
        .map_err(io::Error::other)?
    }
}

struct PrelinkedLoader;
impl Plugin for PrelinkedLoader {
    type Config = ModuleCatalog;
    type Input = ModuleCatalog;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "codeagent.prelinked-loader"
    }
    fn prepare(&self, modules: ModuleCatalog) -> Result<ModuleCatalog, Infallible> {
        Ok(modules)
    }
    async fn apply(&self, context: PluginRunContext, modules: &ModuleCatalog) -> io::Result<()> {
        let tree = TreeLoader::owned(&context, modules.clone())
            .await
            .map_err(io::Error::other)?;
        context
            .provide(Arc::new(tree.live()))
            .map_err(io::Error::other)?;
        context.provide(Arc::new(tree)).map_err(io::Error::other)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/loader.rs"]
mod tests;
