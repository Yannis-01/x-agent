mod permission_list;
pub use permission_list::PERMISSION_LIST;
mod permission_reply;
pub use permission_reply::PERMISSION_REPLY;
pub const CONTRACTS: &[&crate::SdkContract] = &[&PERMISSION_LIST, &PERMISSION_REPLY];
