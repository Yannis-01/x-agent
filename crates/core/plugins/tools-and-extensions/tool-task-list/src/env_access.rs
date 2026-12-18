//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new(crate::ENABLE_TASKS_ENV).description(
        "Task suite switch: 1 shows TaskCreate/TaskGet/TaskList/TaskUpdate, 0 shows TodoWrite",
    ),
);
