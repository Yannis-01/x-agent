pub(super) use agent_service_contracts::DrainError;
pub(super) type SchedulerService = agent_service_contracts::SchedulerService<crate::ServerState>;
pub(super) type LaunchScheduler = agent_service_contracts::LaunchScheduler<crate::ServerState>;
pub(super) type SchedulerPlugin = agent_scheduler::SchedulerPlugin<crate::ServerState>;
