//! 服务端持有内建插件句柄并协调关停顺序。

use cordis_plugin_sdk::{
    Context, FiberHandle, FiberState, InjectSpec, Plugin, PreparedPlugin, Runtime, Service,
    ServiceLookupError,
};
use core_contracts::PluginId;
use std::{future::Future, io, pin::Pin, sync::Arc};

type StartProvider = fn(Context) -> Pin<Box<dyn Future<Output = io::Result<FiberHandle>> + Send>>;

struct OnDemandProvider {
    name: &'static str,
    rust_type: &'static str,
    available: fn(&Context) -> bool,
    start: StartProvider,
}

pub struct BuiltinRuntime {
    runtime: Runtime,
    executor: tokio::runtime::Handle,
    instance_lock: Option<Arc<std::fs::File>>,
    on_demand: Vec<OnDemandProvider>,
    mounted: Vec<(PluginId, Arc<FiberHandle>)>,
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
            executor,
            instance_lock: None,
            mounted: Vec::new(),
            on_demand: Vec::new(),
            primitives: None,
        }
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

    /// Register a root service provider. Preparing and spawning it is deferred until a
    /// host-mounted plugin requires that service in the default realm.
    pub fn register_on_demand<S, P>(&mut self)
    where
        S: Service,
        P: Plugin<Config = ()> + Default,
    {
        self.on_demand.push(OnDemandProvider {
            name: S::NAME,
            rust_type: std::any::type_name::<S>(),
            available: |ctx| ctx.lookup_service::<S>().is_ok(),
            start: |ctx| {
                Box::pin(async move {
                    let provider =
                        PreparedPlugin::prepare(P::default(), ()).map_err(io::Error::other)?;
                    ctx.spawn(provider).await.map_err(io::Error::other)
                })
            },
        });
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
        self.mounted
            .retain(|(_, handle)| handle.state().state != FiberState::Disposed);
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
        let prepared = PreparedPlugin::prepare(plugin, config).map_err(io::Error::other)?;
        self.start_required_providers(&id, prepared.dependencies())
            .await?;
        let ctx = self.runtime.context();
        let handle = ctx.spawn(prepared).await.map_err(io::Error::other)?;
        let handle = Arc::new(handle);
        self.mounted.push((id, handle.clone()));
        Ok(handle)
    }

    async fn start_required_providers(
        &mut self,
        consumer: &PluginId,
        dependencies: &InjectSpec,
    ) -> io::Result<()> {
        let ctx = self.runtime.context();
        for demand in dependencies.entries() {
            if !demand.required || demand.realm.is_some() {
                continue;
            }
            let Some(provider) = self
                .on_demand
                .iter()
                .find(|p| p.name == demand.name && p.rust_type == demand.rust_type)
            else {
                continue;
            };
            let provider_id = PluginId::from(provider.name);
            if (provider.available)(&ctx) {
                continue;
            }
            if &provider_id == consumer || self.mounted.iter().any(|(key, _)| key == &provider_id) {
                return Err(io::Error::other(format!(
                    "cannot start on-demand service {}: plugin ID is in use",
                    provider.name
                )));
            }
            let handle = (provider.start)(ctx.clone()).await?;
            self.mounted.push((provider_id, Arc::new(handle)));
            if !(provider.available)(&ctx) {
                self.unmount(&PluginId::from(demand.name)).await?;
                return Err(io::Error::other(format!(
                    "on-demand service {} did not become available",
                    demand.name
                )));
            }
        }
        Ok(())
    }

    pub async fn settled_state(&self, id: &PluginId) -> io::Result<Option<FiberState>> {
        let Some((_, handle)) = self.mounted.iter().find(|(key, _)| key == id) else {
            return Ok(None);
        };
        handle
            .settle()
            .await
            .map(|snapshot| Some(snapshot.state))
            .map_err(io::Error::other)
    }

    pub fn service<S: Service>(&self) -> Result<Arc<S>, ServiceLookupError> {
        self.runtime.context().lookup_service::<S>()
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
        if self.mount(PluginId::from(S::NAME), plugin, config).await? != FiberState::Active {
            return Err(io::Error::other(format!(
                "built-in service {} did not become active",
                S::NAME
            )));
        }
        self.service::<S>().map_err(io::Error::other)
    }

    pub fn health_observer(&self) -> BuiltinRuntimeObserver {
        BuiltinRuntimeObserver(
            self.mounted
                .iter()
                .map(|(_, fiber)| fiber.clone())
                .collect(),
        )
    }

    pub async fn unmount(&mut self, id: &PluginId) -> io::Result<bool> {
        let Some(index) = self.mounted.iter().position(|(key, _)| key == id) else {
            return Ok(false);
        };
        let report = self.mounted[index]
            .1
            .dispose()
            .await
            .map_err(io::Error::other)?;
        self.mounted.remove(index);
        if let Some(error) = report.cleanup_failures.first() {
            return Err(io::Error::other(error.clone()));
        }
        Ok(true)
    }

    pub async fn shutdown(&mut self) -> io::Result<()> {
        let mut first_error = None;
        while let Some((id, _)) = self.mounted.last() {
            let id = id.clone();
            let count = self.mounted.len();
            if let Err(error) = self.unmount(&id).await {
                if self.mounted.len() == count {
                    return Err(error);
                }
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for BuiltinRuntime {
    fn drop(&mut self) {
        if self.mounted.is_empty() {
            return;
        }
        // 调用方在启动或装配期间取消时，产品仍负责显式收回自己挂载的 Fiber。
        // 实例锁跟随清理任务，旧宿主完全退出前不能由另一服务接管数据目录。
        let mounted = std::mem::take(&mut self.mounted);
        let instance_lock = self.instance_lock.take();
        self.executor.spawn(async move {
            let _guard = instance_lock;
            for (id, handle) in mounted.into_iter().rev() {
                match handle.dispose().await {
                    Ok(report) if !report.cleanup_failures.is_empty() => {
                        tracing::warn!(
                            plugin = id.as_str(),
                            failures = report.cleanup_failures.len(),
                            "plugin cleanup incomplete"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(plugin = id.as_str(), %error, "plugin disposal interrupted")
                    }
                    Ok(_) => {}
                }
            }
        });
    }
}

#[derive(Clone)]
pub struct BuiltinRuntimeObserver(Arc<[Arc<FiberHandle>]>);

pub use core_contracts::runtime_diagnostics::CoreFiberHealth as BuiltinRuntimeHealth;

#[cfg(test)]
#[path = "../tests/unit/plugin/tests.rs"]
mod tests;

impl BuiltinRuntimeObserver {
    pub fn snapshot(&self) -> BuiltinRuntimeHealth {
        let mut health = BuiltinRuntimeHealth::default();
        for handle in self.0.iter() {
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
