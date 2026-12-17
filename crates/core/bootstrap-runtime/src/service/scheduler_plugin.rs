pub(super) use background_jobs_contracts::services::DrainError;
pub(super) struct SchedulerInput {
    pub(super) state: crate::ServerState,
    pub(super) maintenance_dispatch: Option<crate::scheduler::MaintenanceDispatch>,
}

pub(super) type SchedulerService =
    background_jobs_contracts::services::SchedulerService<SchedulerInput>;
pub(super) type LaunchScheduler =
    background_jobs_contracts::services::LaunchScheduler<SchedulerInput>;
pub(super) type SchedulerPlugin =
    codeagent_plugin_background_jobs::scheduler::SchedulerPlugin<SchedulerInput>;
