mod question_list;
pub use question_list::QUESTION_LIST;
mod question_reply;
pub use question_reply::QUESTION_REPLY;
mod question_reject;
pub use question_reject::QUESTION_REJECT;
pub const CONTRACTS: &[&crate::SdkContract] = &[&QUESTION_LIST, &QUESTION_REPLY, &QUESTION_REJECT];
