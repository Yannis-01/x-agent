//! 旁路提问的会话级缓存（设计 `sideQuestionCache`）。
//!
//! 设计依据：`system_spec/内核/上下文/会话/系统设计-内核-上下文-会话-会话操作与辅助.md`
//! §`sr.session-btw.side-question`——
//!
//! - 用例场景图：`prepare_btw_call(question)` 负责「校验 / 计数 / 清缓存」；
//! - `sr.session-btw.side-question.006`：**组件重挂载**（消费方界面布局切换）时「同一问题的
//!   响应被同步恢复，不重发请求」。
//!
//! 端点是无状态请求，没有独立的「恢复」入口，因此把两条语义合并到同一入口：同一会话的**同一
//! 问题**直接返回上次结果（等价于恢复），**换了问题**就用新结果覆盖该会话条目（等价于 prepare
//! 时清缓存）。设计没有定义 TTL 与容量上限，这里也不引入——缓存只在进程内、插件代次内有效，
//! 重启或重挂载即失效，不落盘、不上报。

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::MutexGuard;

use context_management_contracts::SessionId;
use context_management_contracts::context::context_btw::BtwReply;

/// 一个会话的缓存条目：最近一次旁路问答。
struct Entry {
    /// 归一化后的问题，命中的比较依据。
    question: String,
    /// 该问题的成功回复。
    reply: BtwReply,
}

/// 按会话缓存旁路回答：每个会话只保留最近一次问答。
#[derive(Default)]
pub struct SideQuestionCache {
    entries: Mutex<HashMap<SessionId, Entry>>,
}

impl SideQuestionCache {
    /// 空缓存。
    pub fn new() -> Self {
        Self::default()
    }

    /// 查缓存：会话与问题都相同时返回上次回复。
    ///
    /// 换了问题只算未命中，**不删**当前条目：写入新回复由 [`Self::put`] 覆盖。
    pub fn get(&self, session_id: &SessionId, question: &str) -> Option<BtwReply> {
        let entries = self.lock();
        let entry = entries.get(session_id)?;
        (entry.question == question).then(|| entry.reply.clone())
    }

    /// 写入成功回复：覆盖该会话的旧条目（等价于 prepare 时清缓存）。
    pub fn put(&self, session_id: &SessionId, question: &str, reply: BtwReply) {
        self.lock().insert(
            session_id.clone(),
            Entry {
                question: question.to_owned(),
                reply,
            },
        );
    }

    /// 清掉一个会话的缓存（会话关闭或需要强制刷新时）。
    pub fn forget(&self, session_id: &SessionId) {
        self.lock().remove(session_id);
    }

    /// 当前条目数（测试接缝）。
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// 是否没有任何条目（测试接缝）。
    pub fn is_empty(&self) -> bool {
        self.len() == 0_usize
    }

    /// 锁中毒时取回内部值：缓存没有跨调用不变量，继续工作比 panic 更合适。
    fn lock(&self) -> MutexGuard<'_, HashMap<SessionId, Entry>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl std::fmt::Debug for SideQuestionCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 只暴露规模：问题正文与回复都不进日志/调试输出。
        formatter
            .debug_struct("SideQuestionCache")
            .field("entries", &self.len())
            .finish()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_btw/cache.rs"]
mod tests;
