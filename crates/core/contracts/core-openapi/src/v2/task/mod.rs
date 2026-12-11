mod task_list;
pub use task_list::TASK_LIST;
mod task_get;
pub use task_get::TASK_GET;
mod task_cancel;
pub use task_cancel::TASK_CANCEL;
/// V2 契约目录收录的运行时任务查询与取消操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&TASK_LIST, &TASK_GET, &TASK_CANCEL];
