//! Core bootstrap consumes the logical plugin framework.
pub(crate) use codeagent_plugin_plugin_framework::{BuiltinRuntime, BuiltinRuntimeObserver};

/// Install the native Loader before any Core business plugins are assembled.
pub(super) async fn initialize(
    runtime: &mut BuiltinRuntime,
    data_dir: &std::path::Path,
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
    })
}
