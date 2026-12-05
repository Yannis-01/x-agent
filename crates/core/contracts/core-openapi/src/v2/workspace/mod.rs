mod workspaces_create;
pub use workspaces_create::WORKSPACES_CREATE;
mod workspaces_list;
pub use workspaces_list::WORKSPACES_LIST;
mod workspaces_get;
pub use workspaces_get::WORKSPACES_GET;
mod workspaces_trust_get;
pub use workspaces_trust_get::WORKSPACES_TRUST_GET;
mod workspaces_trust_set;
pub use workspaces_trust_set::WORKSPACES_TRUST_SET;
/// V2 契约目录收录的工作区操作。
pub const CONTRACTS: &[&crate::Contract] = &[
    &WORKSPACES_CREATE,
    &WORKSPACES_LIST,
    &WORKSPACES_GET,
    &WORKSPACES_TRUST_GET,
    &WORKSPACES_TRUST_SET,
];
