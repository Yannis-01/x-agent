//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT3_DISABLE_BACKGROUND_TASKS"),
    Field::new("CODEAGENT_MAX_NESTED_AGENT_DEPTH"),
    Field::new("CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION"),
    Field::new("TERM_PROGRAM"),
    Field::new("TMUX"),
);
