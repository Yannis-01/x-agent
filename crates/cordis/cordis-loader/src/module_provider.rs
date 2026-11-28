//! Native executable-module implementation of the kernel's host protocol.
use crate::{BuildSpec, Error, Result, build::Builder, native::NativeImage};
use cordis_rs::loader::{
    ModuleDefinition, ModuleError, ModuleExports, ModuleId, ModuleLocation, ModuleProvider,
    ModuleRequest, PluginModule,
};
use futures_util::future::BoxFuture;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

#[derive(Clone, Debug)]
pub struct NativeModuleSpec {
    pub artifact: PathBuf,
    pub manifest: PathBuf,
    pub dependencies: Vec<PathBuf>,
}
#[derive(Clone)]
pub struct NativeModuleProvider {
    root: PathBuf,
    definitions: Arc<RwLock<BTreeMap<String, Definition>>>,
    source_manifests: Arc<RwLock<BTreeMap<PathBuf, PathBuf>>>,
    builder: Option<Builder>,
}
#[derive(Clone)]
enum Plan {
    Artifact(NativeModuleSpec),
    Source(BuildSpec),
}
#[derive(Clone)]
struct Definition {
    key: String,
    source: PathBuf,
    manifest: PathBuf,
    plan: Plan,
}
impl NativeModuleProvider {
    pub fn new(root: PathBuf) -> Result<Self> {
        Ok(Self {
            root: root.canonicalize().map_err(Error::new)?,
            definitions: Arc::default(),
            source_manifests: Arc::default(),
            builder: None,
        })
    }
    pub(crate) fn with_builder(root: PathBuf, builder: Builder) -> Result<Self> {
        Ok(Self {
            builder: Some(builder),
            ..Self::new(root)?
        })
    }
    fn trusted(&self, path: &Path) -> Result<PathBuf> {
        let path = path.canonicalize().map_err(Error::new)?;
        if !path.starts_with(&self.root) {
            return Err(Error::new("module is outside the trusted directory"));
        }
        Ok(path)
    }
    /// A replacement uses a new immutable artifact path. Old code remains
    /// mapped according to the existing native-image lifetime contract.
    pub fn set(&self, name: String, mut spec: NativeModuleSpec) -> Result<()> {
        if name.trim().is_empty() {
            return Err(Error::new("empty module name"));
        }
        spec.artifact = self.trusted(&spec.artifact)?;
        spec.manifest = self.trusted(&spec.manifest)?;
        spec.dependencies = spec
            .dependencies
            .iter()
            .map(|path| self.trusted(path))
            .collect::<Result<_>>()?;
        self.source_manifests.write().unwrap().extend(
            spec.dependencies
                .iter()
                .map(|path| (path.clone(), spec.manifest.clone())),
        );
        self.definitions.write().unwrap().insert(
            name,
            Definition {
                key: spec.artifact.to_string_lossy().into_owned(),
                source: spec.artifact.clone(),
                manifest: spec.manifest.clone(),
                plan: Plan::Artifact(spec),
            },
        );
        Ok(())
    }
    /// Compile a named ordinary Rust plugin on import and again after cache
    /// invalidation. Configuration is supplied by each configuration-tree node.
    pub fn set_source(&self, name: String, mut spec: BuildSpec) -> Result<()> {
        if name.trim().is_empty() {
            return Err(Error::new("empty module name"));
        }
        if self.builder.is_none() {
            return Err(Error::new(
                "source imports require the managed PluginLoader builder",
            ));
        }
        spec.manifest = self.trusted(&spec.manifest)?;
        let mut digest = Sha256::new();
        digest.update(spec.factory.as_bytes());
        digest.update([u8::from(spec.prepared_factory)]);
        let key = format!(
            "{}#cordis-{:x}",
            spec.manifest.to_string_lossy(),
            digest.finalize()
        );
        self.definitions.write().unwrap().insert(
            name,
            Definition {
                key,
                source: spec.manifest.clone(),
                manifest: spec.manifest.clone(),
                plan: Plan::Source(spec),
            },
        );
        Ok(())
    }
}
impl ModuleProvider for NativeModuleProvider {
    fn resolve(&self, request: &ModuleRequest) -> std::result::Result<ModuleLocation, ModuleError> {
        let named = {
            let definitions = self.definitions.read().unwrap();
            definitions
                .get(&request.specifier)
                .or_else(|| {
                    definitions
                        .values()
                        .find(|definition| definition.key == request.specifier)
                })
                .cloned()
        };
        if let Some(definition) = named {
            return Ok(ModuleLocation {
                key: ModuleId {
                    namespace: request.namespace.clone(),
                    id: definition.key,
                },
                source: Some(definition.source),
                manifest: Some(definition.manifest),
            });
        }
        let path = request.base.join(&request.specifier);
        let source = self
            .trusted(&path)
            .map_err(|error| ModuleError::Import(error.to_string().into()))?;
        let manifest = self.source_manifests.read().unwrap().get(&source).cloned();
        Ok(ModuleLocation {
            key: ModuleId {
                namespace: request.namespace.clone(),
                id: source.to_string_lossy().into_owned(),
            },
            source: Some(source),
            manifest,
        })
    }
    fn load(
        &self,
        location: ModuleLocation,
    ) -> BoxFuture<'static, std::result::Result<ModuleDefinition, ModuleError>> {
        let definition = self
            .definitions
            .read()
            .unwrap()
            .values()
            .find(|definition| definition.key == location.key.id)
            .cloned();
        let builder = self.builder.clone();
        let source_manifests = self.source_manifests.clone();
        Box::pin(async move {
            let Some(definition) = definition else {
                return Ok(ModuleDefinition {
                    exports: ModuleExports::default(),
                    dependencies: Vec::new(),
                });
            };
            let (artifact, dependencies) = match definition.plan {
                Plan::Artifact(spec) => (spec.artifact, spec.dependencies),
                Plan::Source(spec) => {
                    let built = builder
                        .ok_or_else(|| ModuleError::Import("native builder missing".into()))?
                        .build(&spec)
                        .await
                        .map_err(|error| ModuleError::Import(error.to_string().into()))?;
                    source_manifests.write().unwrap().extend(
                        built
                            .sources
                            .iter()
                            .map(|path| (path.clone(), definition.manifest.clone())),
                    );
                    (built.artifact, built.sources)
                }
            };
            let image = NativeImage::open(&artifact)
                .map_err(|error| ModuleError::Import(error.to_string().into()))?;
            let module = PluginModule::from_factory(move |config| {
                image
                    .prepare(&config)
                    .map_err(|error| ModuleError::Configuration(error.to_string()))
            });
            Ok(ModuleDefinition {
                exports: ModuleExports {
                    default: Some(module),
                    ..Default::default()
                },
                dependencies: dependencies
                    .into_iter()
                    .map(|path| ModuleId {
                        namespace: location.key.namespace.clone(),
                        id: path.to_string_lossy().into_owned(),
                    })
                    .collect(),
            })
        })
    }
}
