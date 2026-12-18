//! `session-management/message/text-part` 的业务属性；会话归属在外层 `session_id`。
//!
//! 用户输入的可持久化正文片段：`message/created` 的伴生事件，每个文本块一条，
//! 读侧整形为 `message.part.updated` 的片段帧。

use crate::session::MessageId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageTextPart {
    /// 片段所属的消息。
    pub message_id: MessageId,
    /// 文本块在消息内容里的序号；片段标识（`{message_id}-{index}`）由它派生。
    pub index: usize,
    /// 文本块正文。
    pub text: String,
}
