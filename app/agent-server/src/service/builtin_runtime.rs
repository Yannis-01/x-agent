//! 服务端持有内建插件句柄并协调关停顺序。

use agent_contracts::PluginId;
use cordis_kernel::{
    FiberHandle, FiberState, Plugin, PreparedPlugin, Runtime, Service, ServiceLookupError,
};
use std::{io, sync::Arc};

pub(crate) struct BuiltinRuntime {
    runtime: Runtime,
    executor: tokio::runtime::Handle,
    instance_lock: Option<Arc<std::fs::File>>,
    mounted: Vec<(PluginId, FiberHandle)>,
}

impl BuiltinRuntime {
    pub(crate) fn new() -> Self {
        let executor = tokio::runtime::Handle::current();
        Self {
            runtime: Runtime::new(executor.clone()),
            executor,
            instance_lock: None,
            mounted: Vec::new(),
        }
    }

    pub(super) fn with_instance_lock(mut self, guard: Arc<std::fs::File>) -> Self {
        self.instance_lock = Some(guard);
        self
    }

    pub(crate) async fn mount<P: Plugin>(
        &mut self,
        id: PluginId,
        plugin: P,
        config: P::Config,
    ) -> io::Result<FiberState> {
        if id.as_str().trim().is_empty() || self.mounted.iter().any(|(key, _)| key == &id) {
            return Err(io::Error::other(format!(
                "invalid or duplicate built-in plugin {}",
                id.as_str()
            )));
        }
        let prepared = PreparedPlugin::prepare(plugin, config).map_err(io::Error::other)?;
        let handle = self
            .runtime
            .context()
            .spawn(prepared)
            .await
            .map_err(io::Error::other)?;
        let state = handle.state().state;
        self.mounted.push((id, handle));
        Ok(state)
    }

    pub(crate) async fn settled_state(&self, id: &PluginId) -> io::Result<Option<FiberState>> {
        let Some((_, handle)) = self.mounted.iter().find(|(key, _)| key == id) else {
            return Ok(None);
        };
        handle
            .ready()
            .await
            .map(|snapshot| Some(snapshot.state))
            .map_err(io::Error::other)
    }

    pub(crate) fn service<S: Service>(&self) -> Result<Arc<S>, ServiceLookupError> {
        self.runtime.context().try_service::<S>()
    }

    pub(crate) async fn mount_service<P: Plugin, S: Service>(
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

    pub(crate) fn health_observer(&self) -> BuiltinRuntimeObserver {
        BuiltinRuntimeObserver(
            self.mounted
                .iter()
                .map(|(_, fiber)| fiber.clone())
                .collect(),
        )
    }

    pub(crate) async fn unmount(&mut self, id: &PluginId) -> io::Result<bool> {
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

    pub(crate) async fn shutdown(&mut self) -> io::Result<()> {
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
pub(crate) struct BuiltinRuntimeObserver(Arc<[FiberHandle]>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BuiltinRuntimeHealth {
    pub(crate) active_fibers: usize,
    pub(crate) pending_fibers: usize,
    pub(crate) transitioning_fibers: usize,
    pub(crate) unavailable_fibers: usize,
}

#[cfg(test)]
#[path = "../../tests/unit/service/builtin_runtime/tests.rs"]
mod tests;

impl BuiltinRuntimeObserver {
    pub(crate) fn snapshot(&self) -> BuiltinRuntimeHealth {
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
