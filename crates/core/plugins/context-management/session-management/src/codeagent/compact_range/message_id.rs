//! 消息 id 标签：把 `msg-N` 注入模型看到的消息正文。
//!
//! 标签是模型侧内容的永久部分（每次请求重新拼），不改写持久化转录；模型据此在
//! `range-compress` 工具里引用区间端点。标签名取协议常量 [`MESSAGE_ID_TAG`]。

use std::sync::Arc;

use context_management_contracts::context::QuerySource;
use context_management_contracts::context::message_adapter::MessageAdapter;
use context_management_contracts::session::{Message, MessageExt};
use core_contracts::SessionId;
use model_access_contracts::inference::{AdapterMessage, ContentBlock, MessageContent};

use super::state::RangeState;

/// 标签名：模型看到的是 `<message-id>msg-N</message-id>`。
pub(crate) const MESSAGE_ID_TAG: &str = "message-id";

/// 登记名：同名重复登记覆盖旧值，插件重启不会叠加多个标签。
pub(crate) const MESSAGE_ID_ADAPTER_NAME: &str = "compact-range.message-id";

/// 消息 id 标签适配器：按会话引用状态分配 `msg-N` 并拼到正文尾部。
///
/// 只处理 user / assistant 消息：user 无正文块时补一个合成文本块，assistant 没有正文块时
/// 跳过（工具调用块之后不能再追加文本，否则会破坏提供方的块序约束）。幂等：正文里已有同一
/// 标签时不再追加。
pub(crate) struct MessageIdAdapter {
    state: Arc<RangeState>,
}

impl MessageIdAdapter {
    pub(crate) fn new(state: Arc<RangeState>) -> Self {
        Self { state }
    }
}

impl MessageAdapter for MessageIdAdapter {
    fn adapt(
        &self,
        session_id: &SessionId,
        query_source: &QuerySource,
        message: &Message,
        adapter: &mut AdapterMessage,
    ) {
        // 子代理不管理上下文、也不分配 msg-N：与其拒绝调用一致，不给子代理请求注入标签。
        if query_source.0 == "subagent" {
            return;
        }
        if !matches!(message, Message::User(_) | Message::Assistant(_)) {
            return;
        }
        // 先确定标签能落在哪里：assistant 没有正文块时不注入，也不占编号（否则模型看到的
        // msg-N 会出现没有标签的空号）。user 没有正文块时补一个合成文本块。
        let placement = match &adapter.content {
            MessageContent::Text(_) => Placement::Text,
            MessageContent::Blocks(blocks) => {
                match blocks
                    .iter()
                    .rposition(|block| matches!(block, ContentBlock::Text { .. }))
                {
                    Some(index) => Placement::Block(index),
                    None if matches!(message, Message::User(_)) => Placement::NewBlock,
                    None => return,
                }
            }
        };
        let Some(label) = self.state.assign(session_id, &message.head().id) else {
            return;
        };
        let tag = format!("<{MESSAGE_ID_TAG}>{label}</{MESSAGE_ID_TAG}>");
        match (&mut adapter.content, placement) {
            (MessageContent::Text(text), _) => append_tag(text, &tag),
            (MessageContent::Blocks(blocks), Placement::Block(index)) => {
                if let ContentBlock::Text { text, .. } = &mut blocks[index] {
                    append_tag(text, &tag);
                }
            }
            (MessageContent::Blocks(blocks), Placement::NewBlock) => {
                blocks.push(ContentBlock::Text {
                    text: tag,
                    citations: None,
                    cache_control: None,
                });
            }
            // 不会到达：`placement` 由同一次匹配决定。
            (_, Placement::Text) => {}
        }
    }
}

/// 标签落点：整段文本、已存在的正文块下标，或需要补一个合成正文块。
#[derive(Clone, Copy)]
enum Placement {
    Text,
    Block(usize),
    NewBlock,
}

/// 把标签拼到正文尾部；只有尾部已经是同一标签时才跳过（正文中间的引用不阻止追加）。
fn append_tag(text: &mut String, tag: &str) {
    if text.trim_end().ends_with(tag) {
        return;
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(tag);
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_range/message_id/tests.rs"]
mod tests;
