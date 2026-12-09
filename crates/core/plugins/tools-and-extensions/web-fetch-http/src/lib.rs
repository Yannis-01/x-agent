//! Anonymous HTTP(S) `WebFetchProvider`. It contributes to the web seam without
//! owning the service.

mod plugin;
mod policy;
mod provider;

pub use plugin::{Factory, WebFetchHttpConfig, WebFetchHttpPlugin, WebRuntimePlugin};
pub use policy::{
    FetchableKind, WEB_FETCH_MAX_URL_LENGTH, classify_content_type, is_same_origin, parse_charset,
    parse_fetch_url, validate_fetch_url,
};
pub use provider::{HttpFetchLimits, HttpFetchProvider, LOCAL_FETCH_PROVIDER_ID};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
