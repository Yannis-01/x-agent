use crate::{BuildSpec, Error, Result, native::NativeImage};
use cordis_rs::{
    FiberState, InjectSpec, Plugin, PluginRunContext, Service,
    loader::{LiveEntrySnapshot, LiveLoader, ModuleCatalog, PreparedModule, TreeLoader},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex;

#[derive(Clone, Debug)]
pub struct LoaderConfig {
    pub root: PathBuf,
    /// Host library manifest, used only by the managed builder to keep shared
    /// dependency features aligned. Plugin authors do not depend on the host.
    pub host_manifest: Option<PathBuf>,
}
impl LoaderConfig {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            host_manifest: None,
        }
    }
}
#[derive(Clone)]
struct Definition {
    image: NativeImage,
    config: Value,
}
struct State {
    definitions: HashMap<String, Definition>,
}
#[derive(Clone)]
pub struct PluginLoader {
    pub(crate) scope: PluginRunContext,
    pub(crate) root: PathBuf,
    pub(crate) host_manifest: Option<PathBuf>,
    pub(crate) artifacts: Arc<crate::artifacts::ArtifactCatalog>,
    live: LiveLoader,
    provider: crate::NativeModuleProvider,
    modules: ModuleCatalog,
    tree: Option<TreeLoader>,
    state: Arc<Mutex<State>>,
}
impl Service for PluginLoader {
    const NAME: &'static str = "cordis.loader";
}
pub struct LoaderPlugin;
impl Plugin for LoaderPlugin {
    type Config = LoaderConfig;
    type Input = LoaderConfig;
    type PrepareError = Error;
    type ApplyError = Error;
    fn name(&self) -> &str {
        "cordis-loader"
    }
    fn prepare(&self, mut config: LoaderConfig) -> Result<LoaderConfig> {
        config.root = config.root.canonicalize().map_err(Error::new)?;
        if let Some(path) = config.host_manifest {
            config.host_manifest = Some(path.canonicalize().map_err(Error::new)?);
        }
        Ok(config)
    }
    fn inject(&self, _: &LoaderConfig) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, input: &LoaderConfig) -> Result<()> {
        let mut loader = PluginLoader::owned(ctx.clone(), input.clone())?;
        let tree = TreeLoader::owned(&ctx, loader.modules.clone())
            .await
            .map_err(Error::new)?;
        loader.live = tree.live();
        loader.tree = Some(tree.clone());
        ctx.provide(Arc::new(loader.live.clone()))
            .map_err(Error::new)?;
        ctx.provide(Arc::new(loader)).map_err(Error::new)?;
        ctx.provide(Arc::new(tree)).map_err(Error::new)?;
        Ok(())
    }
}
impl PluginLoader {
    pub fn owned(scope: PluginRunContext, config: LoaderConfig) -> Result<Self> {
        let root = config.root.canonicalize().map_err(Error::new)?;
        let lock = crate::build::host_lock(config.host_manifest.as_deref());
        let artifacts = Arc::new(crate::artifacts::ArtifactCatalog::capture(
            &root,
            lock.as_deref(),
        )?);
        let provider = crate::NativeModuleProvider::with_builder(
            root.clone(),
            crate::build::Builder::new(
                root.clone(),
                config.host_manifest.clone(),
                artifacts.clone(),
            ),
        )?;
        let modules = ModuleCatalog::with_provider(Arc::new(provider.clone()));
        Ok(Self {
            live: LiveLoader::owned(&scope).map_err(Error::new)?,
            root,
            host_manifest: config.host_manifest,
            artifacts,
            provider,
            modules,
            tree: None,
            scope,
            state: Arc::new(Mutex::new(State {
                definitions: HashMap::new(),
            })),
        })
    }
    pub fn entries(&self) -> Vec<LiveEntrySnapshot> {
        self.live.entries()
    }
    pub fn module_catalog(&self) -> ModuleCatalog {
        self.modules.clone()
    }
    pub fn register_module(&self, name: String, spec: crate::NativeModuleSpec) -> Result<()> {
        self.provider.set(name, spec)
    }
    pub fn register_source(&self, name: String, spec: BuildSpec) -> Result<()> {
        self.provider.set_source(name, spec)
    }
    pub fn configuration(&self) -> Option<TreeLoader> {
        self.tree.clone()
    }
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.live.get(id).is_some()
    }
    pub(crate) fn trusted_path(&self, path: &Path) -> Result<PathBuf> {
        crate::trusted_path(
            &self.root,
            path,
            "plugin source is outside the trusted development directory",
        )
    }
    pub async fn load(&self, spec: &BuildSpec) -> Result<LiveEntrySnapshot> {
        let artifact = self.build(spec).await?;
        self.load_built(&spec.id, &artifact, spec.config.clone())
            .await
    }
    async fn install_built(&self, id: &str, prepared: PreparedModule) -> Result<LiveEntrySnapshot> {
        prepared
            .install(
                &self.live,
                cordis_rs::loader::LiveLocation::root(),
                id.into(),
                true,
            )
            .await
            .map_err(Error::new)
    }
    pub(crate) async fn load_built(
        &self,
        id: &str,
        path: &Path,
        config: Value,
    ) -> Result<LiveEntrySnapshot> {
        let mut state = self.state.lock().await;
        if self.scope.is_closing() {
            return Err(Error::new("loader is closing"));
        }
        if self.contains(id) {
            return Err(Error::new("plugin already loaded; use replace"));
        }
        let image = NativeImage::open(&self.trusted_path(path)?)?;
        let prepared = image.prepare(&config)?;
        let entry = self.install_built(id, prepared).await?;
        if entry
            .fiber
            .as_ref()
            .is_some_and(|fiber| fiber.state == FiberState::Failed)
        {
            let cause = format!("plugin apply failed: {:?}", entry.fiber);
            let _ = self.live.remove(id, entry.revision).await;
            return Err(Error::new(cause));
        }
        state
            .definitions
            .insert(id.into(), Definition { image, config });
        Ok(entry)
    }
    pub async fn replace(&self, spec: &BuildSpec) -> Result<LiveEntrySnapshot> {
        let artifact = self.build(spec).await?;
        self.replace_built(&spec.id, &artifact, spec.config.clone())
            .await
    }
    pub(crate) async fn replace_built(
        &self,
        id: &str,
        path: &Path,
        config: Value,
    ) -> Result<LiveEntrySnapshot> {
        let mut state = self.state.lock().await;
        if self.scope.is_closing() {
            return Err(Error::new("loader is closing"));
        }
        let old = state
            .definitions
            .get(id)
            .cloned()
            .ok_or_else(|| Error::new("plugin not loaded"))?;
        let image = NativeImage::open(&self.trusted_path(path)?)?;
        // Configure and prepare before the old instance is stopped. This uses
        // exactly the original Plugin::prepare and its original input type.
        let prepared = image.prepare(&config)?;
        self.stop(id).await?;
        let mounted = self.install_built(id, prepared).await;
        match mounted {
            Ok(entry)
                if entry
                    .fiber
                    .as_ref()
                    .is_none_or(|fiber| fiber.state != FiberState::Failed) =>
            {
                state
                    .definitions
                    .insert(id.into(), Definition { image, config });
                Ok(entry)
            }
            failed => {
                let cause = match &failed {
                    Ok(entry) => format!("candidate apply failed: {:?}", entry.fiber),
                    Err(error) => error.message.clone(),
                };
                if self.contains(id) {
                    self.stop(id).await?;
                }
                let restored = match old.image.prepare(&old.config) {
                    Ok(prepared) => self.install_built(id, prepared).await,
                    Err(error) => Err(error),
                };
                match restored {
                    Ok(entry)
                        if entry
                            .fiber
                            .as_ref()
                            .is_some_and(|fiber| fiber.state != FiberState::Failed) =>
                    {
                        Err(Error::new(format!("{cause}; previous plugin restored")))
                    }
                    other => {
                        let cleanup = if self.contains(id) {
                            self.stop(id).await
                        } else {
                            Ok(())
                        };
                        state.definitions.remove(id);
                        Err(Error::new(format!(
                            "{cause}; rollback failed: {other:?}; rollback cleanup: {cleanup:?}"
                        )))
                    }
                }
            }
        }
    }
    async fn stop(&self, id: &str) -> Result<()> {
        let entry = self
            .live
            .get(id)
            .ok_or_else(|| Error::new("plugin not loaded"))?;
        let report = self
            .live
            .remove(id, entry.revision)
            .await
            .map_err(Error::new)?;
        if report.is_some_and(|report| !report.cleanup_failures.is_empty()) {
            return Err(Error::new("plugin cleanup failed; plugin was withdrawn"));
        }
        Ok(())
    }
    pub(crate) async fn unload_revision(&self, id: &str, revision: u64) -> Result<()> {
        let mut state = self.state.lock().await;
        if self
            .live
            .get(id)
            .is_none_or(|entry| entry.revision != revision)
        {
            return Ok(());
        }
        // LiveLoader checks the expected revision again at its serialized commit.
        self.live.remove(id, revision).await.map_err(Error::new)?;
        if !self.contains(id) {
            state.definitions.remove(id);
        }
        Ok(())
    }
    pub async fn unload(&self, id: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        let result = self.stop(id).await;
        if !self.contains(id) {
            state.definitions.remove(id);
        }
        result
    }
}
