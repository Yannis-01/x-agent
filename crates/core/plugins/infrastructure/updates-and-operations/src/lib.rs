//! 产品更新与人工运维的业务插件。
mod releases;
pub use releases::{OnlineUpdateConfig, ReleaseQueryConfig};
mod coordinator;
mod plugin;
pub use plugin::{ControlPlugin, ReleaseQueryPlugin};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};

pub mod backup;
pub mod maintenance_notice;
pub mod recovery;
pub mod release_install;
pub use recovery::HTTP_ROUTES;
mod release_version;
pub mod service_definition;
pub mod service_manager;
pub mod shared_host;
pub use release_version::valid_release_version;
pub mod maintenance_command;
pub mod status_file;
