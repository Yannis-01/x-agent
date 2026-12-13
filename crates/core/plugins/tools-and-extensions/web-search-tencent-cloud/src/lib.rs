//! Tencent Cloud Yuanbao search for the web access seam. This plugin owns only
//! what is specific to the service: request signing and its reply envelope.
//! Reply-to-source mapping is shared with the generic HTTP search provider.

mod descriptor;
mod env_access;
mod plugin;
mod provider;
mod signing;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    DEFAULT_TIMEOUT, ENV_SECRET_ID, ENV_SECRET_KEY, ENV_TIMEOUT_MS, Factory,
    TencentCloudSearchConfig, TencentCloudSearchError, TencentCloudSearchPlugin,
    TencentCloudSearchSettings, from_env, is_configured,
};
pub use provider::{ProviderConfig, TENCENT_CLOUD_SEARCH_PROVIDER_ID, TencentCloudSearchProvider};
pub use signing::{SignedRequest, sign_request};
