mod team_list;
pub use team_list::TEAM_LIST;
mod team_member_shutdown;
pub use team_member_shutdown::TEAM_MEMBER_SHUTDOWN;
mod team_member_terminate;
pub use team_member_terminate::TEAM_MEMBER_TERMINATE;
mod team_set_member_modes;
pub use team_set_member_modes::TEAM_SET_MEMBER_MODES;
mod team_send_message;
pub use team_send_message::TEAM_SEND_MESSAGE;
/// V2 契约目录收录的团队成员管理与消息传递操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &TEAM_LIST,
    &TEAM_MEMBER_SHUTDOWN,
    &TEAM_MEMBER_TERMINATE,
    &TEAM_SET_MEMBER_MODES,
    &TEAM_SEND_MESSAGE,
];
