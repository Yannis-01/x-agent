//! 管理会话选模与个人默认，不负责接入装配或 Turn 派发。

mod plugin;
pub use plugin::{ModelSelectionPlugin, SelectionConfig};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::Factory;
