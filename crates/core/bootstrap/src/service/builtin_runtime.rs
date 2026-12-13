//! Core bootstrap consumes the logical plugin framework.
use codeagent_plugin_environment_management::{EnvironmentManagementPlugin, EnvironmentProvider};
pub(crate) use codeagent_plugin_plugin_framework::{BuiltinRuntime, BuiltinRuntimeObserver};

/// Install the native Loader before any Core business plugins are assembled.
pub(super) async fn initialize(
    runtime: &mut BuiltinRuntime,
    data_dir: &std::path::Path,
    launch: core_runtime_services::LaunchMode,
) -> std::io::Result<()> {
    use cordis_loader::{LoaderConfig, LoaderPlugin, PluginLoader};
    if runtime.context().get::<EnvironmentProvider>().is_err() {
        mount_environment(runtime).await?;
    }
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

/// The launcher passes this same runtime to the service after validating its options.
pub(crate) async fn for_launch() -> std::io::Result<BuiltinRuntime> {
    let mut runtime = BuiltinRuntime::new();
    mount_environment(&mut runtime).await?;
    Ok(runtime)
}

async fn mount_environment(runtime: &mut BuiltinRuntime) -> std::io::Result<()> {
    runtime
        .mount_root_service::<_, EnvironmentProvider>(
            EnvironmentManagementPlugin,
            EnvironmentManagementPlugin::process_config(),
        )
        .await?;
    EnvironmentManagementPlugin::ensure_ready(&runtime.context()).await
}
