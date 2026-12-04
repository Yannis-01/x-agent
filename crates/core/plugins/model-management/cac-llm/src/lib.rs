//! 模型运行时的 Cordis 插件，拥有模型注册表及其生命周期。

mod catalog;
mod descriptor;
mod https;
mod inference;
mod legacy_stream_projection;
mod plugin;
mod transport;

pub use catalog::catalog_candidates;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use https::{HttpsCodecRegistry, HttpsModelGateway, HttpsModelProtocol, HttpsModelProvider};
pub use inference::{CodecRegistry, ScopedModelRuntime, StreamObserver};
pub use plugin::{
    CacLlmPlugin, CatalogConfig, CatalogPlugin, Factory, LlmRuntimePlugin, ProviderRegistration,
};
pub use transport::HTTPS_MODEL_REQUEST_TARGET;
