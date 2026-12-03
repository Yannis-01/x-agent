pub(super) use background_jobs_contracts::services::DrainError;
pub(super) type SchedulerService =
    background_jobs_contracts::services::SchedulerService<crate::ServerState>;
pub(super) type LaunchScheduler =
    background_jobs_contracts::services::LaunchScheduler<crate::ServerState>;
pub(super) type SchedulerPlugin =
    codeagent_plugin_background_jobs::scheduler::SchedulerPlugin<crate::ServerState>;
