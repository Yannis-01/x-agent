mod command_list;
pub use command_list::COMMAND_LIST;
mod command_list_all;
pub use command_list_all::COMMAND_LIST_ALL;
mod command_add;
pub use command_add::COMMAND_ADD;
mod command_delete;
pub use command_delete::COMMAND_DELETE;
mod command_detail;
pub use command_detail::COMMAND_DETAIL;
/// V2 契约目录收录的命令操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &COMMAND_LIST,
    &COMMAND_LIST_ALL,
    &COMMAND_ADD,
    &COMMAND_DELETE,
    &COMMAND_DETAIL,
];
