//! CLI command classification, registration and platform login command handling.
pub mod platform_login;
mod plugin;
pub use plugin::{
    AUTH_LOGIN, AUTH_LOGOUT, AUTH_STATUS, PLATFORM_LOGIN_GROUP_ID, PLATFORM_LOGIN_LOGIN,
    PLATFORM_LOGIN_LOGOUT, PLATFORM_LOGIN_STATUS, PlatformLoginCommandGroupPlugin,
};
pub use plugin::{CliIntegrationPlugin, classify};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
