mod agent_add;
pub use agent_add::AGENT_ADD;
mod agent_detail;
pub use agent_detail::AGENT_DETAIL;
mod agent_delete;
pub use agent_delete::AGENT_DELETE;
mod agent_create;
pub use agent_create::AGENT_CREATE;
mod agent_update;
pub use agent_update::AGENT_UPDATE;
/// V2 契约目录收录的Agent 安装与自定义配置操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &AGENT_ADD,
    &AGENT_DETAIL,
    &AGENT_DELETE,
    &AGENT_CREATE,
    &AGENT_UPDATE,
];
