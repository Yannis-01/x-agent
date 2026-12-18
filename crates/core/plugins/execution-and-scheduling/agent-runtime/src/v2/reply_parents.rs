//! 助手回复的父消息索引。
//!
//! 本代次观察到的每个会话最近一条用户或工具结果消息：工具结果是模型下一轮回复的输入，
//! 与用户消息一样作为助手回复的父消息。插件激活时由映射观察器登记并写入这里，Loop 在
//! 发布回复事件前查询，把父消息身份写进事件外层的标签。索引只活在进程内、随本次插件
//! 代次释放；本代次没有观察到的消息（例如恢复会话的历史）不构成父消息，保持旧投影的
//! 归属口径。

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// 本代次观察到的每个会话最近一条用户或工具结果消息。
#[derive(Default)]
pub struct ReplyParents(Mutex<HashMap<String, String>>);

impl ReplyParents {
    /// 记下会话里新出现的用户或工具结果消息。
    pub fn note(&self, session_id: &str, message_id: &str) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(session_id.to_owned(), message_id.to_owned());
    }

    /// 会话当前可作为助手回复父消息的消息标识。
    pub fn parent_for_assistant(&self, session_id: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(session_id)
            .cloned()
    }

    /// 共享给 Loop 的发布侧：同一代次的观察器与回复事件发布器共用一份索引。
    pub fn shared() -> Arc<Self> {
        Arc::default()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/v2/reply_parents.rs"]
mod tests;
