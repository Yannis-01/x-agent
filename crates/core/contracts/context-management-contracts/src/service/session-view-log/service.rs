//! 会话当前视图日志的只读服务契约。
//!
//! 调用方按视图顺序读取槽位元数据，并只在需要时加载消息正文；不要求会话层理解具体业务
//! （例如 token 用量汇总、`msg-N` 标签分配）。
//!
//! 这是只读访问器：未登记会话返回 `NotFound`，不触发打开/恢复或会话事件等副作用。

use cordis_rs::Service;

use crate::session::{Message, SessionError};
use crate::{BoxFuture, SessionId};

/// 视图日志槽位元数据（不加载消息正文）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionViewSlot {
    /// 消息标识的 64 位不透明指纹（当前由会话侧 FNV-1a 生成）；空消息标识时无业务意义。
    /// 调用方只能用于快速定位/分组，不得把指纹相等当成消息标识完全相等的唯一依据。
    pub message_id_hash: u64,
    /// 是否为 user 消息。
    pub is_user: bool,
    /// 是否为 assistant 消息。
    pub is_assistant: bool,
    /// assistant 是否带有正文块。
    pub assistant_has_text: bool,
    /// 消息标识是否为空。
    pub empty_message_id: bool,
}

/// 会话当前视图日志的只读访问器。
pub trait SessionViewLog: Send + Sync {
    /// 视图槽位数量。
    fn len(&self) -> usize;

    /// 视图是否为空。
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 按视图顺序读取槽位元数据；越界返回 `Ok(None)`，槽位损坏/元数据不可用返回错误。
    fn slot(&self, index: usize) -> Result<Option<SessionViewSlot>, SessionError>;

    /// 按视图顺序加载槽位消息正文；越界返回 `Ok(None)`。
    fn message(&self, index: usize) -> Result<Option<Message>, SessionError>;

    /// 按视图顺序遍历槽位元数据，`visitor` 返回 `false` 时提前结束。
    fn for_each_slot(
        &self,
        visitor: &mut dyn FnMut(usize, SessionViewSlot) -> bool,
    ) -> Result<(), SessionError> {
        for index in 0..self.len() {
            let Some(slot) = self.slot(index)? else {
                continue;
            };
            if !visitor(index, slot) {
                break;
            }
        }
        Ok(())
    }
}

/// 会话视图日志访问端口。
pub trait SessionViewLogApi: Send + Sync {
    /// 读取已登记会话当前视图日志的只读访问器；未登记会话返回 `NotFound`，不触发打开。
    fn view_log<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Box<dyn SessionViewLog>, SessionError>>;
}

/// 会话视图日志服务槽。
pub struct SessionViewLogService {
    pub api: Box<dyn SessionViewLogApi>,
}

impl Service for SessionViewLogService {
    const NAME: &'static str = "codeagent.context.session-view-log";
}
