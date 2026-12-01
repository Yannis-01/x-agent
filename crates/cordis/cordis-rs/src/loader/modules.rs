//! Named, prelinked Rust plugin modules. Hosts resolve executable code; the
//! kernel resolves names and export selection without evaluating JavaScript.
use super::{LiveEntrySnapshot, LiveLoader, LiveLocation, LiveUpdateOutcome};
use crate::{Plugin, PreparedPlugin};
use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, thiserror::Error)]
pub enum ModuleError {
    #[error("invalid or duplicate module name: {0}")]
    InvalidName(String),
    #[error("module not found: {0}")]
    NotFound(String),
    #[error("module has no default plugin export")]
    MissingDefault,
    #[error("module import: {0}")]
    Import(Arc<str>),
    #[error("module configuration: {0}")]
    Configuration(String),
    #[error(transparent)]
    Control(#[from] super::LiveLoaderError),
}

type Install = Box<
    dyn FnOnce(
            LiveLoader,
            LiveLocation,
            String,
            bool,
        ) -> BoxFuture<'static, Result<LiveEntrySnapshot, ModuleError>>
        + Send,
>;
type Prepare = dyn Fn(Value) -> Result<PreparedModule, ModuleError> + Send + Sync;
type Update = dyn Fn(LiveLoader, String, u64, Value) -> BoxFuture<'static, Result<LiveUpdateOutcome, ModuleError>>
    + Send
    + Sync;

/// Prepared before touching the live tree; a failed prepare preserves old input.
pub struct PreparedModule(Install);
impl PreparedModule {
    pub fn new<F>(install: F) -> Self
    where
        F: FnOnce(
                LiveLoader,
                LiveLocation,
                String,
                bool,
            ) -> BoxFuture<'static, Result<LiveEntrySnapshot, ModuleError>>
            + Send
            + 'static,
    {
        Self(Box::new(install))
    }
    pub async fn install(
        self,
        loader: &LiveLoader,
        location: LiveLocation,
        id: String,
        enabled: bool,
    ) -> Result<LiveEntrySnapshot, ModuleError> {
        (self.0)(loader.clone(), location, id, enabled).await
    }
}

#[derive(Clone)]
pub struct PluginModule {
    prepare: Arc<Prepare>,
    update: Arc<Update>,
}
impl PluginModule {
    /// JSON-resolvable module whose effective input can be inspected without
    /// knowing P. Other modules keep the unrestricted typed Plugin contract.
    pub fn new_inspectable<P, F>(factory: F) -> Self
    where
        P: Plugin,
        P::Config: DeserializeOwned,
        P::Input: serde::Serialize,
        F: Fn() -> P + Send + Sync + 'static,
    {
        Self::inspectable(factory, None)
    }
    /// Attach an author-supplied schema to each installed module instance.
    pub fn new_inspectable_with_metadata<P, F>(factory: F, metadata: crate::ConfigValue) -> Self
    where
        P: Plugin,
        P::Config: DeserializeOwned,
        P::Input: serde::Serialize,
        F: Fn() -> P + Send + Sync + 'static,
    {
        Self::inspectable(factory, Some(metadata))
    }
    fn inspectable<P, F>(factory: F, metadata: Option<crate::ConfigValue>) -> Self
    where
        P: Plugin,
        P::Config: DeserializeOwned,
        P::Input: serde::Serialize,
        F: Fn() -> P + Send + Sync + 'static,
    {
        Self {
            prepare: Arc::new(move |config| {
                let config = serde_json::from_value(config)
                    .map_err(|e| ModuleError::Configuration(e.to_string()))?;
                let prepared = PreparedPlugin::prepare(factory(), config)
                    .map_err(|e| ModuleError::Configuration(e.to_string()))?
                    .with_config_protocol(
                        |plugin: &P, raw| {
                            let json = raw.get::<Value>().ok_or_else(|| {
                                crate::ConfigError::Message("JSON configuration required".into())
                            })?;
                            let config = serde_json::from_value((*json).clone())
                                .map_err(|e| crate::ConfigError::Message(e.to_string()))?;
                            plugin
                                .prepare(config)
                                .map_err(|e| crate::ConfigError::Message(e.to_string()))
                        },
                        |input| {
                            let json = serde_json::to_value(input.as_ref())
                                .map_err(|e| crate::ConfigError::Message(e.to_string()))?;
                            Ok(crate::ConfigValue::from_shared(input).with_projection(json))
                        },
                    );
                let prepared = match &metadata {
                    Some(metadata) => prepared.with_config_metadata(metadata.clone()),
                    None => prepared,
                };
                Ok(PreparedModule(Box::new(
                    move |live, location, id, enabled| {
                        Box::pin(async move {
                            Ok(live.insert_at(location, id, prepared, enabled).await?)
                        })
                    },
                )))
            }),
            update: Arc::new(move |live, id, revision, config| {
                Box::pin(async move {
                    let config = serde_json::from_value(config)
                        .map_err(|e| ModuleError::Configuration(e.to_string()))?;
                    let prepared = live
                        .prepare_update::<P>(&id, revision, config)
                        .map_err(|e| ModuleError::Configuration(e.to_string()))?;
                    Ok(live.update_prepared(prepared).await?)
                })
            }),
        }
    }
    /// Adapt an executable-module host without adding another plugin trait.
    pub fn from_factory<F>(factory: F) -> Self
    where
        F: Fn(Value) -> Result<PreparedModule, ModuleError> + Send + Sync + 'static,
    {
        Self {
            prepare: Arc::new(factory),
            update: Arc::new(|_, _, _, _| {
                Box::pin(async {
                    Err(ModuleError::Configuration(
                        "this module requires replacement; use TreeLoader reconciliation".into(),
                    ))
                })
            }),
        }
    }
    pub fn new<P, F>(factory: F) -> Self
    where
        P: Plugin,
        P::Config: DeserializeOwned,
        F: Fn() -> P + Send + Sync + 'static,
    {
        Self {
            prepare: Arc::new(move |config| {
                let config = serde_json::from_value(config)
                    .map_err(|e| ModuleError::Configuration(e.to_string()))?;
                let prepared = PreparedPlugin::prepare(factory(), config)
                    .map_err(|e| ModuleError::Configuration(e.to_string()))?;
                Ok(PreparedModule(Box::new(
                    move |live, location, id, enabled| {
                        Box::pin(async move {
                            Ok(live.insert_at(location, id, prepared, enabled).await?)
                        })
                    },
                )))
            }),
            update: Arc::new(move |live, id, revision, config| {
                Box::pin(async move {
                    let config = serde_json::from_value(config)
                        .map_err(|e| ModuleError::Configuration(e.to_string()))?;
                    let prepared = live
                        .prepare_update::<P>(&id, revision, config)
                        .map_err(|e| ModuleError::Configuration(e.to_string()))?;
                    Ok(live.update_prepared(prepared).await?)
                })
            }),
        }
    }
    pub fn prepare(&self, config: Value) -> Result<PreparedModule, ModuleError> {
        crate::panic_boundary::run(|| (self.prepare)(config))
            .map_err(|_| ModuleError::Configuration("module factory panicked".into()))?
    }
    pub async fn update(
        &self,
        live: &LiveLoader,
        id: &str,
        revision: u64,
        config: Value,
    ) -> Result<LiveUpdateOutcome, ModuleError> {
        (self.update)(live.clone(), id.into(), revision, config).await
    }
}

/// Explicit native export object; no guessing ESM/CommonJS object shapes.
#[derive(Clone, Default)]
pub struct ModuleExports {
    pub default: Option<PluginModule>,
    pub named: BTreeMap<String, PluginModule>,
}
impl ModuleExports {
    pub fn unwrap_exports(&self) -> Result<PluginModule, ModuleError> {
        self.default.clone().ok_or(ModuleError::MissingDefault)
    }
}
