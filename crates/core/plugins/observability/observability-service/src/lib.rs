//! 工具与存储事务的度量接纳插件。
mod plugin;
pub use plugin::*;

pub mod settings;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
