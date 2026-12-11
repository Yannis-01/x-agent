mod cron_task_list;
pub use cron_task_list::CRON_TASK_LIST;
mod cron_task_create;
pub use cron_task_create::CRON_TASK_CREATE;
mod cron_task_delete;
pub use cron_task_delete::CRON_TASK_DELETE;
mod cron_task_get;
pub use cron_task_get::CRON_TASK_GET;
mod cron_task_update;
pub use cron_task_update::CRON_TASK_UPDATE;
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &CRON_TASK_LIST,
    &CRON_TASK_CREATE,
    &CRON_TASK_DELETE,
    &CRON_TASK_GET,
    &CRON_TASK_UPDATE,
];
