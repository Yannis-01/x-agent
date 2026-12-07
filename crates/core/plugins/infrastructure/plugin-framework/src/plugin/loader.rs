//! Prelinked business plugins share the host Loader's configuration tree.
use cordis_plugin_sdk::{
    Context, FiberHandle, Plugin, PluginRunContext, PreparedPlugin,
    loader::{
        ConfigNode, ModuleCatalog, ModuleError, ModuleExports, PluginModule, PreparedModule,
        TreeLoader,
    },
};
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

type Factory = Arc<dyn Fn() -> PreparedModule + Send + Sync>;
type Register = Box<dyn Fn(&str, PluginModule) -> io::Result<()> + Send + Sync>;

pub(super) struct BuiltinLoader {
    owner: FiberHandle,
    tree: TreeLoader,
    factories: Arc<Mutex<HashMap<String, Factory>>>,
    registered: HashSet<String>,
    register: Register,
}

impl BuiltinLoader {
    pub(super) fn new(
        owner: FiberHandle,
        tree: TreeLoader,
        register: impl Fn(&str, PluginModule) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            owner,
            tree,
            factories: Arc::default(),
            registered: HashSet::new(),
            register: Box::new(register),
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
        (self.register)(name, module)
    }

    pub(super) fn live(&self) -> cordis_plugin_sdk::loader::LiveLoader {
        self.tree.live()
    }
    pub(super) fn fiber(&self, id: &str) -> Option<FiberHandle> {
        self.live().fiber(id)
    }

    pub(super) async fn install<P: Plugin>(
        &mut self,
        id: &str,
        prepared: PreparedPlugin<P>,
    ) -> io::Result<FiberHandle> {
        if let Some(entry) = self.live().get(id) {
            if entry
                .fiber
                .is_none_or(|fiber| fiber.state != cordis_plugin_sdk::FiberState::Disposed)
            {
                return Err(io::Error::other(format!(
                    "Loader entry already exists: {id}"
                )));
            }
            self.remove(id).await?;
        }
        let factory: Factory = Arc::new(move || {
            let prepared = prepared.clone();
            PreparedModule::new(move |live, location, key, enabled| {
                Box::pin(async move { Ok(live.insert_at(location, key, prepared, enabled).await?) })
            })
        });
        let previous = self.factories.lock().unwrap().insert(id.into(), factory);
        drop(previous);
        let name = format!("core.builtin/{id}");
        if !self.registered.contains(id) {
            let factories = Arc::downgrade(&self.factories);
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
            if let Err(error) = (self.register)(&name, module) {
                let rejected = self.factories.lock().unwrap().remove(id);
                drop(rejected);
                return Err(error);
            }
            self.registered.insert(id.into());
        }
        let snapshot = self.tree.snapshot();
        let result = self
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
            if self.tree.store(id).is_none() {
                let rejected = self.factories.lock().unwrap().remove(id);
                drop(rejected);
            }
            return Err(io::Error::other(error));
        }
        self.fiber(id)
            .ok_or_else(|| io::Error::other("Loader did not publish a built-in Fiber"))
    }

    pub(super) async fn remove(&mut self, id: &str) -> io::Result<()> {
        if self.tree.store(id).is_some() {
            self.tree
                .remove(self.tree.snapshot().revision, id.into())
                .await
                .map_err(io::Error::other)?;
        }
        let retired = self.factories.lock().unwrap().remove(id);
        drop(retired);
        Ok(())
    }

    pub(super) async fn close(self) -> io::Result<()> {
        let report = self.owner.dispose().await.map_err(io::Error::other)?;
        let retired = std::mem::take(&mut *self.factories.lock().unwrap());
        drop(retired);
        match report.cleanup_failures.first() {
            Some(error) => Err(io::Error::other(error.to_string())),
            None => Ok(()),
        }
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
