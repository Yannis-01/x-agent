//! 产品更新与人工运维的业务插件。
mod releases;
pub use releases::{OnlineUpdateConfig, ReleaseQueryConfig};
mod coordinator;
mod plugin;
pub use plugin::{ControlPlugin, ReleaseQueryPlugin};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};

pub mod release_install;
pub mod service_definition;
mod release_version;
pub use release_version::valid_release_version;
