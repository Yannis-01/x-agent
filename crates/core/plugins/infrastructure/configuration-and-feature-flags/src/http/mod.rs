//! HTTP endpoints owned by the configuration plugin.

pub(crate) mod global_config;
pub(crate) mod workspace_config;
pub use workspace_config::{WorkspaceConfigResolver, WorkspaceConfigScopeError};

pub const HTTP_ROUTES: &[agent_plugin_http::DeclaredRoute] = &[
    global_config::GET_V1,
    global_config::PATCH_V1,
    global_config::GET_V2,
    global_config::PATCH_V2,
    workspace_config::PATCH_V1,
    workspace_config::PATCH_V2,
];
