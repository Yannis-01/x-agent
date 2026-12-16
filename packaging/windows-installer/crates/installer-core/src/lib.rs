//! Core installation engine library for CodeAgent Installer.

pub mod env_check;
pub mod integration;
pub mod paths;
pub mod payload;
pub mod plugin_manager;
pub mod plugins;
pub mod profile;
pub mod transaction;

pub use installer_plugin_api as plugin_api;
pub use plugin_manager::PluginManager;
pub use transaction::InstallerEngine;
