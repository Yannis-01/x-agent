#![allow(dead_code)]
use cordis_rs::{FiberId, PluginRunContext, loader::*, sdk::FunctionPlugin};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

pub struct Directory(pub PathBuf);
impl Directory {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = loop {
            let path = std::env::temp_dir().join(format!(
                "cordis-loader-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create private loader fixture: {error}"),
            }
        };
        std::fs::write(
            path.join("Cargo.toml"),
            "[package]\nname='fixture'\nversion='0.1.0'\n",
        )
        .unwrap();
        Self(path.canonicalize().unwrap())
    }
    pub fn write(&self, name: &str, value: Value) {
        std::fs::write(self.0.join(name), serde_json::to_vec(&value).unwrap()).unwrap();
    }
    pub fn module(&self, name: &str, value: u64) {
        self.write(name, json!({"value":value}));
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
pub type Applied = Arc<Mutex<Vec<(u64, u64, FiberId)>>>;
#[derive(Clone)]
pub struct Sources {
    pub root: PathBuf,
    pub loads: Arc<Mutex<BTreeMap<String, usize>>>,
    pub applied: Applied,
    pub cleaned: Arc<Mutex<Vec<FiberId>>>,
}
impl Sources {
    pub fn new(directory: &Directory) -> Self {
        Self {
            root: directory.0.clone(),
            loads: Arc::default(),
            applied: Arc::default(),
            cleaned: Arc::default(),
        }
    }
    pub fn key(&self, name: &str) -> ModuleId {
        ModuleId {
            namespace: String::new(),
            id: self.root.join(name).to_string_lossy().into_owned(),
        }
    }
    pub fn request(&self, name: &str) -> ModuleRequest {
        ModuleRequest::new(name, self.root.clone())
    }
}
impl ModuleProvider for Sources {
    fn resolve(&self, request: &ModuleRequest) -> Result<ModuleLocation, ModuleError> {
        let base = if request.base.as_os_str().is_empty() {
            &self.root
        } else {
            &request.base
        };
        let source = base
            .join(&request.specifier)
            .canonicalize()
            .map_err(|error| ModuleError::Import(error.to_string().into()))?;
        if !source.starts_with(&self.root) {
            return Err(ModuleError::Import("outside module root".into()));
        }
        Ok(ModuleLocation {
            key: ModuleId {
                namespace: request.namespace.clone(),
                id: source.to_string_lossy().into_owned(),
            },
            source: Some(source),
            manifest: Some(self.root.join("Cargo.toml")),
        })
    }
    fn load(
        &self,
        location: ModuleLocation,
    ) -> BoxFuture<'static, Result<ModuleDefinition, ModuleError>> {
        let sources = self.clone();
        Box::pin(async move {
            let source = location.source.unwrap();
            *sources
                .loads
                .lock()
                .unwrap()
                .entry(source.file_name().unwrap().to_string_lossy().into_owned())
                .or_default() += 1;
            tokio::task::yield_now().await;
            let definition: Value = serde_json::from_slice(
                &std::fs::read(&source)
                    .map_err(|error| ModuleError::Import(error.to_string().into()))?,
            )
            .map_err(|error| ModuleError::Import(error.to_string().into()))?;
            let value = definition["value"].as_u64().unwrap_or_default();
            let fail = definition["apply_fail"].as_bool().unwrap_or(false);
            let dependencies = definition["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|dep| ModuleId {
                    namespace: location.key.namespace.clone(),
                    id: source
                        .parent()
                        .unwrap()
                        .join(dep.as_str().unwrap())
                        .canonicalize()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                })
                .collect();
            let module = PluginModule::new(move || {
                let applied = sources.applied.clone();
                let cleaned = sources.cleaned.clone();
                FunctionPlugin::new(
                    format!("source-{value}"),
                    move |ctx: PluginRunContext, input: Arc<u64>| {
                        let applied = applied.clone();
                        let cleaned = cleaned.clone();
                        async move {
                            let id = ctx.fiber().unwrap().id();
                            ctx.defer_sync("source cleanup", move || {
                                cleaned.lock().unwrap().push(id);
                                Ok::<_, std::io::Error>(())
                            })
                            .unwrap();
                            if fail {
                                return Err(std::io::Error::other("candidate apply failure"));
                            }
                            applied.lock().unwrap().push((value, *input, id));
                            Ok(())
                        }
                    },
                )
                .validate(|config| {
                    if config == 0 {
                        Err(std::io::Error::other("zero config"))
                    } else {
                        Ok(config)
                    }
                })
            });
            Ok(ModuleDefinition {
                exports: ModuleExports {
                    default: Some(module),
                    ..Default::default()
                },
                dependencies,
            })
        })
    }
}
pub fn node(id: &str, module: &str, config: u64) -> ConfigNode {
    ConfigNode::Plugin {
        id: id.into(),
        module: module.into(),
        config: json!(config),
        disabled: false,
    }
}
pub fn tree(nodes: Vec<ConfigNode>) -> ConfigTree {
    let mut tree = ConfigTree::default();
    for node in nodes {
        tree.create(None, usize::MAX, node).unwrap();
    }
    tree
}
pub fn write_tree(path: &Path, nodes: Vec<ConfigNode>) {
    tree(nodes).save(path).unwrap();
}
