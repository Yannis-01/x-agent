//! 构造和读取会话消息的方法。契约仓只定义数据结构，这些方法在 Core 这边实现；
//! 使用方把需要的 trait 引入作用域后，按 `AttachmentMessage::text(..)`、`message.head()` 的形式调用。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::session::{
    AttachmentMessage, BoundaryMessage, ConversationMessage, Message, MessageBlock, MessageHead,
    MessageId, PartKind,
};

/// 按变体读取会话消息。
pub trait MessageExt {
    /// 每条消息都有的信息。
    fn head(&self) -> &MessageHead;

    /// 每条消息都有的信息，可修改。
    fn head_mut(&mut self) -> &mut MessageHead;

    /// system、user、assistant、tool 消息的内容；其他消息返回 `None`。
    fn conversation(&self) -> Option<&ConversationMessage>;

    /// system、user、assistant、tool 消息的内容，可修改；其他消息返回 `None`。
    fn conversation_mut(&mut self) -> Option<&mut ConversationMessage>;

    /// attachment 和 extension 消息的内容；其他消息返回 `None`。
    fn provider(&self) -> Option<&AttachmentMessage>;

    /// 内容块；不是 system、user、assistant、tool 消息时为空切片。
    fn blocks(&self) -> &[MessageBlock];
}

impl MessageExt for Message {
    fn head(&self) -> &MessageHead {
        match self {
            Self::System(message) | Self::User(message) | Self::Assistant(message) => &message.head,
            Self::Tool(message) => &message.head,
            Self::Attachment(message) | Self::Extension(message) => &message.head,
            Self::CompactBoundary(message) | Self::RevertBoundary(message) => &message.head,
        }
    }

    fn head_mut(&mut self) -> &mut MessageHead {
        match self {
            Self::System(message) | Self::User(message) | Self::Assistant(message) => {
                &mut message.head
            }
            Self::Tool(message) => &mut message.head,
            Self::Attachment(message) | Self::Extension(message) => &mut message.head,
            Self::CompactBoundary(message) | Self::RevertBoundary(message) => &mut message.head,
        }
    }

    fn conversation(&self) -> Option<&ConversationMessage> {
        match self {
            Self::System(message) | Self::User(message) | Self::Assistant(message) => Some(message),
            Self::Tool(message) => Some(message),
            Self::Attachment(_)
            | Self::Extension(_)
            | Self::CompactBoundary(_)
            | Self::RevertBoundary(_) => None,
        }
    }

    fn conversation_mut(&mut self) -> Option<&mut ConversationMessage> {
        match self {
            Self::System(message) | Self::User(message) | Self::Assistant(message) => Some(message),
            Self::Tool(message) => Some(message),
            Self::Attachment(_)
            | Self::Extension(_)
            | Self::CompactBoundary(_)
            | Self::RevertBoundary(_) => None,
        }
    }

    fn provider(&self) -> Option<&AttachmentMessage> {
        match self {
            Self::Attachment(message) | Self::Extension(message) => Some(message),
            Self::System(_)
            | Self::User(_)
            | Self::Assistant(_)
            | Self::Tool(_)
            | Self::CompactBoundary(_)
            | Self::RevertBoundary(_) => None,
        }
    }

    fn blocks(&self) -> &[MessageBlock] {
        self.conversation()
            .map(|message| message.content.as_slice())
            .unwrap_or(&[])
    }
}

/// 构造消息头。
pub trait MessageHeadExt: Sized {
    /// 构造一个写入转录、照常发布消息事件的消息头，其余字段取空值。
    fn new() -> Self;
}

impl MessageHeadExt for MessageHead {
    fn new() -> Self {
        Self {
            id: MessageId::default(),
            uuid: String::new(),
            timestamp: String::new(),
            is_persist: true,
            is_mute: false,
            meta: BTreeMap::new(),
        }
    }
}

/// 构造 system、user、assistant、tool 消息的内容。
pub trait ConversationMessageExt: Sized {
    /// 用内容块构造一条会话消息，消息头按 [`MessageHeadExt::new`] 取值，其余字段取空值。
    fn new(content: Vec<MessageBlock>) -> Self;
}

impl ConversationMessageExt for ConversationMessage {
    fn new(content: Vec<MessageBlock>) -> Self {
        Self {
            head: MessageHead::new(),
            subtype: None,
            content,
            model_response_id: None,
            usage: None,
            synthesized: false,
            is_api_error: false,
            stop_reason: None,
        }
    }
}

/// 构造附件消息。提供方收集附件时产出的就是附件消息，收集到的附件消息原样写入会话。
pub trait AttachmentMessageExt: Sized {
    /// 用提供方类型和元数据构造一条附件消息：写入转录，照常发布消息事件，不出现在界面上。
    fn new(subtype: impl Into<String>, content: Value) -> Self;

    /// 用提供方类型和纯文本构造一条附件消息：写入转录，照常发布消息事件，在界面上显示为文本片段。
    fn text(subtype: impl Into<String>, text: impl Into<String>) -> Self;

    /// 设置这条消息在界面上显示的片段类型。
    fn with_part_kind(self, part_kind: PartKind) -> Self;

    /// 设置写入会话时是否发布消息事件；运行时自己产生、不该让客户端当成用户输入的附件
    /// （例如任务通知）应设为 `true`。
    fn with_is_mute(self, is_mute: bool) -> Self;
}

impl AttachmentMessageExt for AttachmentMessage {
    fn new(subtype: impl Into<String>, content: Value) -> Self {
        Self {
            head: MessageHead::new(),
            subtype: subtype.into(),
            content,
            part_kind: None,
        }
    }

    fn text(subtype: impl Into<String>, text: impl Into<String>) -> Self {
        Self::new(subtype, Value::String(text.into())).with_part_kind(PartKind::Text)
    }

    fn with_part_kind(mut self, part_kind: PartKind) -> Self {
        self.part_kind = Some(part_kind);
        self
    }

    fn with_is_mute(mut self, is_mute: bool) -> Self {
        self.head.is_mute = is_mute;
        self
    }
}

/// 构造压缩边界和回退边界消息。
pub trait BoundaryMessageExt: Sized {
    /// 构造一条边界消息，消息头按 [`MessageHeadExt::new`] 取值。
    fn new() -> Self;
}

impl BoundaryMessageExt for BoundaryMessage {
    fn new() -> Self {
        Self {
            head: MessageHead::new(),
        }
    }
}
