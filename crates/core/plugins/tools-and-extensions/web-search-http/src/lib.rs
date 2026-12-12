//! Generic HTTP search provider for the web access seam. It contributes a
//! search backend without owning the service and without vendor knowledge:
//! the endpoint, authentication and reply shape come from host configuration.

mod descriptor;
mod parse;
mod plugin;
mod provider;

pub use parse::{ResponseShape, SearchHit, extract_hits, extract_summary, is_http_url};
pub use plugin::{
    DEFAULT_TOP_K, ENV_BODY, ENV_FIELD_PREFIX, ENV_HEADERS, ENV_KEY, ENV_RESULTS_PATH,
    ENV_TIMEOUT_MS, ENV_TOP_K, ENV_URL, Factory, WebSearchHttpConfig, WebSearchHttpError,
    WebSearchHttpPlugin, WebSearchHttpSettings, from_env, is_configured,
};
pub use provider::{HttpSearchConfig, HttpSearchProvider, LOCAL_SEARCH_PROVIDER_ID};

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
