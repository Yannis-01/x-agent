mod command_list;
pub use command_list::COMMAND_LIST;
mod command_extensions;
pub use command_extensions::{COMMAND_ALL, COMMAND_DETAIL, COMMAND_REMOVE};
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &COMMAND_LIST,
    &COMMAND_DETAIL,
    &COMMAND_ALL,
    &COMMAND_REMOVE,
];
