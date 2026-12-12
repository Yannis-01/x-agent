mod workspaces_create;
pub use workspaces_create::WORKSPACES_CREATE;
mod workspaces_list;
pub use workspaces_list::WORKSPACES_LIST;
mod workspaces_get;
pub use workspaces_get::WORKSPACES_GET;
pub const CONTRACTS: &[&crate::SdkContract] =
    &[&WORKSPACES_CREATE, &WORKSPACES_LIST, &WORKSPACES_GET];
