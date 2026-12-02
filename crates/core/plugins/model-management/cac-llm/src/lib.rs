//! 模型运行时的 Cordis 插件，拥有模型注册表及其生命周期。

mod descriptor;
mod legacy_stream_projection;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{CacLlmPlugin, CatalogConfig, CatalogPlugin, Factory, ProviderRegistration};
