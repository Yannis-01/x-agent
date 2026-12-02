//! CLI command classification; execution and process assembly remain in bootstrap.
mod plugin;
pub use plugin::{CliIntegrationPlugin, classify};
pub use plugin::{
    PLATFORM_LOGIN_GROUP_ID, PLATFORM_LOGIN_LOGIN, PLATFORM_LOGIN_LOGOUT, PLATFORM_LOGIN_STATUS,
    PlatformLoginCommandGroupPlugin,
};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
