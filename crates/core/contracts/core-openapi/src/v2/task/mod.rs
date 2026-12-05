mod task_list;
pub use task_list::TASK_LIST;
mod task_get;
pub use task_get::TASK_GET;
mod task_cancel;
pub use task_cancel::TASK_CANCEL;
pub const CONTRACTS: &[&crate::Contract] = &[&TASK_LIST, &TASK_GET, &TASK_CANCEL];
