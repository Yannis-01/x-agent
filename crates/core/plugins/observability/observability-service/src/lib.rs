//! 工具/存储度量接纳与有限本地操作记录。操作记录不依赖可选导出。
mod operations;
pub use operations::{OperationRecordLimits, OperationRecordsHost};
mod plugin;
pub use plugin::*;

mod current_values;
mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
