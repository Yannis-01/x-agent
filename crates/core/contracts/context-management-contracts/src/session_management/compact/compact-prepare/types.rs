//! compact-prepare 的数据结构与错误类型。

use crate::session_management::session::CommitTicket;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefixFingerprint(pub String);

#[derive(Clone)]
pub struct PreparedLease {
    pub summary_text: String,
    pub prefix_fingerprint: PrefixFingerprint,
    pub ticket: CommitTicket,
}
