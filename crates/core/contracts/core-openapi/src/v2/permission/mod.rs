mod permission_list;
pub use permission_list::PERMISSION_LIST;
mod permission_reply;
pub use permission_reply::PERMISSION_REPLY;
mod permission_rules_list;
pub use permission_rules_list::PERMISSION_RULES_LIST;
mod permission_rules_add;
pub use permission_rules_add::PERMISSION_RULES_ADD;
mod permission_rules_delete;
pub use permission_rules_delete::PERMISSION_RULES_DELETE;
mod permission_blacklist;
pub use permission_blacklist::PERMISSION_BLACKLIST;
mod permission_explain;
pub use permission_explain::PERMISSION_EXPLAIN;
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &PERMISSION_LIST,
    &PERMISSION_REPLY,
    &PERMISSION_RULES_LIST,
    &PERMISSION_RULES_ADD,
    &PERMISSION_RULES_DELETE,
    &PERMISSION_BLACKLIST,
    &PERMISSION_EXPLAIN,
];
