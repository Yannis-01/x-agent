//! 后台任务的接纳、停止和排空；任务始终持有其资源租约。
pub use crate::plugin::background as plugin;
pub use plugin::*;
