//! Built-in HTTP listener and dynamic plugin routes.
mod descriptor;
pub mod middleware;
mod plugin;
mod routes;
mod transport;
mod upgrades;
pub use agent_plugin_http::{
    ApiError, ApiErrorCode, HttpMount, HttpRegistrar, InvalidApiError, Json, Method, OriginalUri,
    Path, Query, RequestDirectory, StatusCode, header,
};
pub use core_runtime_services::edge::ManagedWebSocketUpgrade;
pub use core_runtime_services::http_server::HttpServerService;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, HttpServerPlugin};
pub use routes::PluginHttpRoutes;
