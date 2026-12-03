//! 模型运行时的 Cordis 插件，拥有模型注册表及其生命周期。

mod descriptor;
mod https;
mod legacy_stream_projection;
mod plugin;
mod transport;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use https::{HttpsCodecRegistry, HttpsModelGateway, HttpsModelProtocol, HttpsModelProvider};
pub use plugin::{CacLlmPlugin, CatalogConfig, CatalogPlugin, Factory, ProviderRegistration};
pub use transport::HTTPS_MODEL_REQUEST_TARGET;
