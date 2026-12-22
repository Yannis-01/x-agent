//! 服务端持有内建插件句柄并协调关停顺序。

use cordis_plugin_sdk::{
    Context, FiberHandle, FiberState, Plugin, PreparedPlugin, Runtime, Service, ServiceLookupError,
};
use core_contracts::PluginId;
use std::{io, sync::Arc};

mod loader;
use loader::BuiltinLoader;
pub use loader::{BuiltinLoadError, BuiltinLoader as BuiltinPluginHost};

// 宿主在业务插件之前建立事件归属，避免 SSE 传输组件拥有业务 Namespace 的生命周期。
mod event_scopes;
pub use event_scopes::{EventScopeDirectory, EventScopesPlugin};

type LifecycleObserver = Box<dyn Fn(&'static str, &PluginId) + Send + Sync>;

pub struct BuiltinRuntime {
    runtime: Runtime,
    loader: Option<BuiltinLoader>,
    executor: tokio::runtime::Handle,
    instance_lock: Option<Arc<std::fs::File>>,
    mounted: Vec<(PluginId, Arc<FiberHandle>)>,
    lifecycle_observer: Option<LifecycleObserver>,
    primitives: Option<Arc<core_runtime_services::CorePrimitivesService>>,
}

impl Default for BuiltinRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl BuiltinRuntime {
    pub fn new() -> Self {
        let executor = tokio::runtime::Handle::current();
        Self {
            runtime: Runtime::new(executor.clone()),
            loader: None,
            executor,
            instance_lock: None,
            mounted: Vec::new(),
            lifecycle_observer: None,
            primitives: None,
        }
    }

    pub fn with_lifecycle_observer(
        mut self,
        observer: impl Fn(&'static str, &PluginId) + Send + Sync + 'static,
    ) -> Self {
        self.lifecycle_observer = Some(Box::new(observer));
        self
    }

    /// Attach the host's native Loader before the first business plugin starts.
    pub fn attach_loader(
        &mut self,
        owner: FiberHandle,
        tree: cordis_plugin_sdk::loader::TreeLoader,
        register: impl Fn(&str, cordis_plugin_sdk::loader::PluginModule) -> io::Result<()>
        + Send
        + Sync
        + 'static,
    ) -> io::Result<()> {
        if self.loader.is_some() || !self.mounted.is_empty() {
            self.executor.spawn(async move {
                let _ = owner.dispose().await;
            });
            return Err(io::Error::other(
                "attach Loader before mounting built-in plugins",
            ));
        }
        self.loader = Some(BuiltinLoader::new(owner, tree, register));
        Ok(())
    }

    async fn ensure_loader(&mut self) -> io::Result<()> {
        if self.loader.is_none() {
            self.loader = Some(BuiltinLoader::prelinked(&self.runtime.context()).await?);
        }
        Ok(())
    }

    /// Share the existing Loader with trusted adapters that own auxiliary entries.
    pub async fn plugin_host(&mut self) -> io::Result<BuiltinPluginHost> {
        self.ensure_loader().await?;
        Ok(self.loader.as_ref().unwrap().clone())
    }

    pub fn bind_primitives(
        &mut self,
        primitives: Arc<core_runtime_services::CorePrimitivesService>,
    ) {
        self.primitives = Some(primitives);
    }
    pub fn with_instance_lock(mut self, guard: Arc<std::fs::File>) -> Self {
        self.instance_lock = Some(guard);
        self
    }

    pub async fn mount<P: Plugin>(
        &mut self,
        id: PluginId,
        plugin: P,
        config: P::Config,
    ) -> io::Result<FiberState> {
        self.mount_handle(id, plugin, config)
            .await
            .map(|handle| handle.state().state)
    }

    pub async fn mount_handle<P: Plugin>(
        &mut self,
        id: PluginId,
        plugin: P,
        config: P::Config,
    ) -> io::Result<Arc<FiberHandle>> {
        let live = self.loader.as_ref().map(|loader| loader.live());
        self.mounted.retain(|(id, saved)| {
            let current = live.as_ref().and_then(|live| live.get(id.as_str()));
            match current {
                Some(entry) => entry
                    .fiber
                    .is_none_or(|fiber| fiber.state != FiberState::Disposed),
                None => saved.state().state != FiberState::Disposed,
            }
        });
        if id.as_str().trim().is_empty() || self.mounted.iter().any(|(key, _)| key == &id) {
            return Err(io::Error::other(format!(
                "invalid or duplicate built-in plugin {}",
                id.as_str()
            )));
        }
        let _admission = self
            .primitives
            .as_ref()
            .map(|source| {
                source
                    .admit_mount()
                    .ok_or_else(|| io::Error::other("Core primitive scope is retired"))
            })
            .transpose()?;
        let prepared = PreparedPlugin::prepare(plugin, config)
            .map_err(|error| io::Error::other(BuiltinLoadError::Preparation(Box::new(error))))?;
        self.ensure_loader().await?;
        let handle = self
            .loader
            .as_mut()
            .unwrap()
            .install(id.as_str(), prepared)
            .await?;
        let handle = Arc::new(handle);
        if let Some(observe) = &self.lifecycle_observer {
            observe("mount", &id);
            if handle.state().state == FiberState::Active {
                observe("ready", &id);
            }
        }
        self.mounted.push((id, handle.clone()));
        Ok(handle)
    }

    pub async fn settled_state(&self, id: &PluginId) -> io::Result<Option<FiberState>> {
        let Some((_, handle)) = self.mounted.iter().find(|(key, _)| key == id) else {
            return Ok(None);
        };
        let current = self
            .loader
            .as_ref()
            .and_then(|loader| loader.fiber(id.as_str()));
        let handle = current.as_ref().unwrap_or(handle.as_ref());
        let state = handle.settle().await.map_err(io::Error::other)?.state;
        if state == FiberState::Active {
            if let Some(observe) = &self.lifecycle_observer {
                observe("ready", id);
            }
        }
        Ok(Some(state))
    }

    pub fn service<S: Service>(&self) -> Result<Arc<S>, ServiceLookupError> {
        let context = self.runtime.context();
        let service = context.get::<S>()?;
        Ok(Arc::clone(service.trace(context).original()))
    }

    /// The trusted composition root uses this context to dispatch typed events.
    pub fn context(&self) -> Context {
        self.runtime.context()
    }

    pub async fn mount_service<P: Plugin, S: Service>(
        &mut self,
        plugin: P,
        config: P::Config,
    ) -> io::Result<Arc<S>> {
        let handle = self
            .mount_handle(PluginId::from(S::NAME), plugin, config)
            .await?;
        let snapshot = handle.state();
        if snapshot.state != FiberState::Active {
            // 保留实际状态和缺失依赖，避免启动失败只报服务名而掩盖维护装配问题。
            return Err(io::Error::other(format!(
                "built-in service {} did not become active (state: {:?}, missing dependencies: {:?})",
                S::NAME,
                snapshot.state,
                snapshot.missing_dependencies
            )));
        }
        self.service::<S>().map_err(io::Error::other)
    }

    pub fn health_observer(&self) -> BuiltinRuntimeObserver {
        BuiltinRuntimeObserver {
            mounted: self.mounted.clone().into(),
            live: self.loader.as_ref().map(|loader| loader.live()),
        }
    }

    pub async fn unmount(&mut self, id: &PluginId) -> io::Result<bool> {
        let Some(index) = self.mounted.iter().position(|(key, _)| key == id) else {
            return Ok(false);
        };
        self.loader.as_mut().unwrap().remove(id.as_str()).await?;
        self.mounted.remove(index);
        if let Some(observe) = &self.lifecycle_observer {
            observe("retire", id);
        }
        Ok(true)
    }

    pub async fn shutdown(&mut self) -> io::Result<()> {
        let Some(loader) = self.loader.as_ref() else {
            return Ok(());
        };
        loader.stop_installing();
        let mut first_error = None;
        // Dispose in reverse mount order without waiting for the Loader worker,
        // which may still be inside an auxiliary plugin's apply.
        while let Some((id, saved)) = self.mounted.last() {
            let current = loader.fiber(id.as_str());
            let result = current.as_ref().unwrap_or(saved).dispose().await;
            let error = match result {
                Ok(report) => report.cleanup_failures.first().map(ToString::to_string),
                Err(error) => Some(error.to_string()),
            };
            if let Some(observe) = &self.lifecycle_observer {
                if error.is_none() {
                    observe("retire", id);
                }
            }
            if let Some(error) = error {
                first_error
                    .get_or_insert_with(|| io::Error::other(format!("{}: {error}", id.as_str())));
            }
            self.mounted.pop();
        }
        if let Err(error) = self.loader.take().unwrap().close().await {
            first_error.get_or_insert(error);
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for BuiltinRuntime {
    fn drop(&mut self) {
        if self.mounted.is_empty() && self.loader.is_none() {
            return;
        }
        // 调用方在启动或装配期间取消时，产品仍负责显式收回自己挂载的 Fiber。
        // 实例锁跟随清理任务，旧宿主完全退出前不能由另一服务接管数据目录。
        let mounted = std::mem::take(&mut self.mounted);
        let loader = self.loader.take();
        let instance_lock = self.instance_lock.take();
        self.executor.spawn(async move {
            let _guard = instance_lock;
            for (id, saved) in mounted.into_iter().rev() {
                eprintln!("runtime drop disposing {}", id.as_str());
                let handle = loader
                    .as_ref()
                    .and_then(|loader| loader.fiber(id.as_str()))
                    .map(Arc::new)
                    .unwrap_or(saved);
                match handle.dispose().await {
                    Ok(report) if !report.cleanup_failures.is_empty() => {
                        eprintln!("runtime drop disposed {} with failures", id.as_str());
                        agent_telemetry::event!(Warn, "plugin cleanup incomplete");
                        tracing::warn!(
                            plugin = id.as_str(),
                            failures = report.cleanup_failures.len(),
                            "plugin cleanup incomplete"
                        );
                    }
                    Err(error) => {
                        eprintln!("runtime drop dispose {} error: {error}", id.as_str());
                        agent_telemetry::event!(Warn, "plugin disposal interrupted");
                        tracing::warn!(plugin = id.as_str(), %error, "plugin disposal interrupted")
                    }
                    Ok(_) => eprintln!("runtime drop disposed {}", id.as_str()),
                }
            }
            if let Some(loader) = loader {
                eprintln!("runtime drop closing loader");
                if let Err(error) = loader.close().await {
                    eprintln!("runtime drop loader close error: {error}");
                    agent_telemetry::event!(Warn, "plugin Loader cleanup incomplete");
                    tracing::warn!(%error, "plugin Loader cleanup incomplete");
                }
                eprintln!("runtime drop loader closed");
            }
        });
    }
}

#[derive(Clone)]
pub struct BuiltinRuntimeObserver {
    mounted: Arc<[(PluginId, Arc<FiberHandle>)]>,
    live: Option<cordis_plugin_sdk::loader::LiveLoader>,
}

pub use core_contracts::runtime_diagnostics::CoreFiberHealth as BuiltinRuntimeHealth;

#[cfg(test)]
#[path = "../tests/unit/plugin/tests.rs"]
mod tests;

impl BuiltinRuntimeObserver {
    /// Snapshot the live declarations and publications for tracked, active plan entries.
    pub fn acceptance_inventory(&self, root: &Context) -> serde_json::Value {
        let active: Vec<_> = self
            .mounted
            .iter()
            .filter_map(|(id, saved)| {
                let handle = self
                    .live
                    .as_ref()
                    .and_then(|live| live.fiber(id.as_str()))
                    .unwrap_or_else(|| saved.as_ref().clone());
                let snapshot = handle.state();
                (snapshot.state == FiberState::Active).then_some((id, handle, snapshot))
            })
            .collect();
        let services = root.service_inventory(cordis_plugin_sdk::ServiceVisibility::Published);
        let mut inventory = serde_json::Map::new();
        for (id, handle, snapshot) in &active {
            let context = handle.context();
            let mut provides: Vec<_> = services
                .iter()
                .filter(|service| service.provider == Some(handle.id()) && service.available)
                .map(|service| service.name)
                .collect();
            provides.sort_unstable();
            provides.dedup();
            let mut dependencies = Vec::new();
            for dependency in handle.inject().unwrap_or_default() {
                let mut providers: Vec<_> = services
                    .iter()
                    .filter(|service| {
                        service.available
                            && service.name == dependency.name
                            && service.rust_type == dependency.rust_type
                            && dependency.realm.map_or_else(
                                || service.same_position(&context),
                                |realm| service.realm == Some(realm),
                            )
                    })
                    .filter_map(|service| {
                        active
                            .iter()
                            .find(|(_, provider, _)| service.provider == Some(provider.id()))
                            .map(|(id, _, _)| id.as_str())
                    })
                    .collect();
                providers.sort_unstable();
                providers.dedup();
                dependencies.push(serde_json::json!({
                    "service": dependency.name, "required": dependency.required,
                    "providers": providers,
                }));
            }
            dependencies.sort_unstable_by_key(serde_json::Value::to_string);
            inventory.insert(
                id.as_str().into(),
                serde_json::json!({
                    "implementation": snapshot.plugin_name.as_ref(),
                    "provides": provides, "dependencies": dependencies,
                }),
            );
        }
        serde_json::Value::Object(inventory)
    }

    pub fn snapshot(&self) -> BuiltinRuntimeHealth {
        let mut health = BuiltinRuntimeHealth::default();
        for (id, saved) in self.mounted.iter() {
            let current = self.live.as_ref().and_then(|live| live.fiber(id.as_str()));
            let handle = current.as_ref().unwrap_or(saved.as_ref());
            match handle.state().state {
                FiberState::Active => health.active_fibers += 1,
                FiberState::Pending => health.pending_fibers += 1,
                FiberState::Loading | FiberState::Unloading => health.transitioning_fibers += 1,
                FiberState::Failed | FiberState::Disposed => health.unavailable_fibers += 1,
            }
        }
        health
    }
}

/// A generation-owned view of the selected Core fibers. Cordis remains their runtime.
pub struct PluginFrameworkPlugin;
struct ScopedFramework {
    observer: BuiltinRuntimeObserver,
    generation: cordis_plugin_sdk::GenerationCancellation,
}
impl core_runtime_services::RuntimeSnapshotBackend for ScopedFramework {
    fn snapshot(&self) -> Option<BuiltinRuntimeHealth> {
        (!self.generation.is_cancelled()).then(|| self.observer.snapshot())
    }
}
impl Plugin for PluginFrameworkPlugin {
    type Config = BuiltinRuntimeObserver;
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = cordis_plugin_sdk::ResourceError;
    fn name(&self) -> &str {
        core_runtime_services::PluginFrameworkService::NAME
    }
    fn prepare(&self, source: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(source)
    }
    fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }
    async fn apply(
        &self,
        ctx: cordis_plugin_sdk::PluginRunContext,
        observer: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(
            core_runtime_services::PluginFrameworkService::new(ScopedFramework {
                observer: observer.clone(),
                generation: ctx.cancellation(),
            }),
        ))?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
