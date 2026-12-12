mod workflow_templates;
pub use workflow_templates::WORKFLOW_TEMPLATES;
mod workflow_list;
pub use workflow_list::WORKFLOW_LIST;
mod workflow_run;
pub use workflow_run::WORKFLOW_RUN;
mod workflow_get_instance;
pub use workflow_get_instance::WORKFLOW_GET_INSTANCE;
mod workflow_abort;
pub use workflow_abort::WORKFLOW_ABORT;
mod workflow_skip_agent;
pub use workflow_skip_agent::WORKFLOW_SKIP_AGENT;
mod workflow_retry_agent;
pub use workflow_retry_agent::WORKFLOW_RETRY_AGENT;
/// V2 契约目录收录的工作流模板与运行管理操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &WORKFLOW_TEMPLATES,
    &WORKFLOW_LIST,
    &WORKFLOW_RUN,
    &WORKFLOW_GET_INSTANCE,
    &WORKFLOW_ABORT,
    &WORKFLOW_SKIP_AGENT,
    &WORKFLOW_RETRY_AGENT,
];
