//! 按会话隔离的输入队列和命令互斥服务。
mod descriptor;
mod events;
mod plugin;
mod queue;
mod recovery;
mod state;

pub use plugin::{SessionStatePlugin, public_event_mappings};
pub use state::service;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};

#[cfg(test)]
#[path = "../tests/unit/mod.rs"]
mod tests;
