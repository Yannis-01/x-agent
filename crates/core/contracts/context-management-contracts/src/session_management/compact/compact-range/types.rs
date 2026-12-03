//! compact-range 的数据结构与错误类型。

use crate::session_management::session::MessageId;

pub struct RangeSpec {
    pub start_id: MessageId,
    pub end_id: MessageId,
    pub summary: String,
}
