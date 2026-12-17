//! Core bootstrap consumes the logical plugin framework.
pub use codeagent_plugin_plugin_framework::{BuiltinRuntime, BuiltinRuntimeObserver};
use codeagent_plugin_session_controller::InspectorConfigPlugin;
use cordis_rs::FiberState;
use core_bootstrap_plan::SegmentRuntime;
use core_contracts::PluginId;
use core_runtime_services::inspector::{InspectorConfig, InspectorConfigService};

/// Install the native Loader before any Core business plugins are assembled.
pub(super) async fn initialize(
    runtime: &mut BuiltinRuntime,
    data_dir: &std::path::Path,
    launch: core_runtime_services::LaunchMode,
    inspector_port: Option<u16>,
) -> std::io::Result<()> {
    use cordis_loader::{LoaderConfig, LoaderPlugin, PluginLoader};
    let root = data_dir.join("native-plugins");
    std::fs::create_dir_all(&root)?;
    let context = runtime.context();
    let owner = context
        .plugin(LoaderPlugin, LoaderConfig::new(root))
        .await
        .map_err(std::io::Error::other)?;
    let prepared = (|| {
        let loader = context
            .get::<PluginLoader>()
            .map_err(std::io::Error::other)?
            .call(|loader, _| loader.clone())
            .map_err(std::io::Error::other)?;
        let tree = loader
            .configuration()
            .ok_or_else(|| std::io::Error::other("native Loader has no configuration tree"))?;
        Ok::<_, std::io::Error>((loader, tree))
    })();
    let (loader, tree) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            let _ = owner.dispose().await;
            return Err(error);
        }
    };
    runtime.attach_loader(owner, tree, move |name, module| {
        loader
            .register_builtin(name, module)
            .map_err(std::io::Error::other)
    })?;
    // 启动方式先于所有业务插件发布，任何插件都能在挂载时把它作为可选依赖读取。
    runtime
        .mount_service::<_, core_runtime_services::LaunchContextService>(
            codeagent_plugin_core_primitives::LaunchContextPlugin,
            launch,
        )
        .await?;
    // Inspector 是宿主显式开启的调试能力；插件只读取这个可选服务，不解析进程参数。
    runtime
        .mount_service::<_, InspectorConfigService>(
            InspectorConfigPlugin,
            InspectorConfig::new(inspector_port),
        )
        .await?;
    // 先接好原生 Loader，避免首次挂载 Scope 插件时自动创建第二个 Loader。
    // Scope 仍先于业务插件安装，保证业务首条公开事件已有归属。
    runtime
        .mount_service::<_, core_runtime_services::event_scopes::EventScopesService>(
            super::event_scopes::EventScopesPlugin,
            (),
        )
        .await?;
    Ok(())
}

/// Plan executor access to the native runtime.
///
/// `SegmentRuntime` is defined outside this crate and `BuiltinRuntime` is a foreign
/// type, so the trait cannot be implemented for `BuiltinRuntime` directly. This
/// adapter owns the runtime while one declared segment is executed.
pub(crate) struct PlanRuntime(BuiltinRuntime);

impl std::ops::Deref for PlanRuntime {
    type Target = BuiltinRuntime;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for PlanRuntime {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl SegmentRuntime for PlanRuntime {
    async fn settled_state(&self, id: &PluginId) -> std::io::Result<Option<FiberState>> {
        self.0.settled_state(id).await
    }

    async fn unmount(&mut self, id: &PluginId) -> std::io::Result<bool> {
        self.0.unmount(id).await
    }
}

/// Run one declared segment and restore the native runtime afterwards.
pub(crate) async fn execute_segment(
    runtime: &mut BuiltinRuntime,
    entries: &[core_assembly::PlanEntry],
    actions: &mut core_bootstrap_plan::MountActions<PlanRuntime>,
) -> std::io::Result<()> {
    let mut host = PlanRuntime(std::mem::take(runtime));
    let result = core_bootstrap_plan::execute(&mut host, entries, actions).await;
    *runtime = host.0;
    result
}

// 在正常业务装配时先注册环境声明，再启动观察者，确保能收到首个 Agent 事件。
pub(super) async fn mount_environment_and_observers(
    runtime: &mut BuiltinRuntime,
) -> std::io::Result<()> {
    use codeagent_plugin_environment_management::{
        EnvironmentManagementPlugin, EnvironmentProvider,
    };
    runtime
        .mount_service::<_, EnvironmentProvider>(
            EnvironmentManagementPlugin,
            EnvironmentManagementPlugin::process_config(),
        )
        .await?;
    mount_optional(
        runtime,
        codeagent_plugin_otel_telemetry::Factory.registration(),
    )
    .await;
    Ok(())
}

// Optional observers must be ready immediately. Only remove a Fiber installed
// by this call: a rejected duplicate can have a healthy predecessor.
async fn mount_optional<P: cordis_rs::Plugin>(
    runtime: &mut BuiltinRuntime,
    registration: Option<(P, P::Config)>,
) {
    let Some((plugin, config)) = registration else {
        return;
    };
    let id = core_contracts::PluginId::from(plugin.name());
    let reason = match runtime.mount(id.clone(), plugin, config).await {
        Ok(cordis_rs::FiberState::Active) => return,
        Err(_) => "mount_failed",
        Ok(_) => match runtime.unmount(&id).await {
            Ok(_) => "not_active",
            Err(_) => "cleanup_failed",
        },
    };
    // Loader errors may contain credentials or paths.
    tracing::warn!(
        target: crate::observability::LOCAL_PLUGIN_TARGET,
        plugin_id = id.as_str(),
        reason,
        "optional built-in plugin unavailable"
    );
}

#[cfg(test)]
#[path = "../../tests/unit/service/builtin_runtime.rs"]
mod tests;
