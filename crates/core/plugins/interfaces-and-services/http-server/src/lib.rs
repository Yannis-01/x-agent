//! Built-in HTTP listener and dynamic plugin routes.
mod descriptor;
pub mod middleware;
mod plugin;
mod routes;
pub mod server_lifecycle;
mod transport;
mod upgrades;
pub use agent_plugin_http::{
    ApiError, ApiErrorCode, Auth, Body, Capability, Contract, DeclaredRoute, HttpMount,
    HttpRegistrar, InvalidApiError, Json, Method, OperationBuilder, OriginalUri, Path, Query,
    RequestDirectory, RequestType, Response, Schema, SdkContract, StatusCode, header, sdk_route,
};
pub use core_runtime_services::edge::ManagedWebSocketUpgrade;
pub use core_runtime_services::http_server::HttpServerService;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, HttpServerPlugin, LIFECYCLE_ROUTES_ID, LifecycleRoutesConfig,
    LifecycleRoutesPlugin,
};
pub use routes::{DeclaredRoutes, PluginHttpRoutes};
pub use server_lifecycle::LifecycleEvent;
