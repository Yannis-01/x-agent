//! 模型运行时的 Cordis 插件，拥有模型注册表及其生命周期。

mod agent_model_config;
mod call_log;
mod catalog;
mod descriptor;
mod env_access;
mod hooks;
mod https;
mod inference;
mod model_events;
pub use model_events::QueueNotifications;
pub mod model_port;
mod model_registry;
mod output_recovery;
mod plugin;
mod prepared_call;
mod reasoning_policy;
mod request_log;
mod transport;

pub use call_log::MODEL_API_CALL_LOG_TARGET;
pub use catalog::{
    CatalogProvider, CatalogProviderSource, ModelCatalogSnapshot, assemble_model_catalog,
    first_available_text_model, fixed_provider_catalog, initial_transcript_model,
    matches_provider_binding, resolve_bound_provider, resolve_model_reference, resolve_provider,
};
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use https::{HttpsCodecRegistry, HttpsModelGateway, HttpsModelProtocol, HttpsModelProvider};
pub use inference::{CodecRegistry, ScopedModelRuntime};
pub use model_registry::provider_for_turn;
pub use plugin::{
    CacLlmPlugin, CatalogConfig, CatalogPlugin, Factory, LlmRequestPlugin, LlmRuntimePlugin,
    ModelPortPlugin, ProviderRegistration,
};
pub use transport::HTTPS_MODEL_REQUEST_TARGET;

/// Build a model catalog for a host with preconfigured adapter instances.
pub fn model_catalog(
    default: core_contracts::ModelRef,
    providers: Vec<core_contracts::ModelProviderInfo>,
    routes: std::collections::BTreeMap<
        core_contracts::ModelRef,
        std::sync::Arc<dyn core_contracts::ModelAdapter>,
    >,
) -> model_access_contracts::services::LlmRuntime {
    model_access_contracts::services::LlmRuntime::new(std::sync::Arc::new(
        model_registry::ModelRegistry::new(default, providers, routes),
    ))
}
