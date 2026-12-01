pub(super) use core_services::base::DrainError;
pub(super) type SchedulerService = core_services::base::SchedulerService<crate::ServerState>;
pub(super) type LaunchScheduler = core_services::base::LaunchScheduler<crate::ServerState>;
pub(super) type SchedulerPlugin =
    codeagent_plugin_background_jobs::scheduler::SchedulerPlugin<crate::ServerState>;
