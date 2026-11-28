//! 人工维护、停写、排空与恢复接纳的业务插件。
mod coordinator;
mod plugin;
pub use plugin::ControlPlugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
