//! context-recap 的数据结构与错误类型。

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecapTrigger {
    Manual,
    Auto,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Language(pub String);

/// 回顾生成未能产出文本的原因。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
pub enum RecapError {
    /// 模型 API 失败，携带错误文案。
    #[error("recap API error: {0}")]
    Api(String),
    /// 没有可回顾的轮次，携带提示文案。
    #[error("no turn to recap: {0}")]
    NoTurn(String),
    /// 被 `signal` 中止，不计失败。
    #[error("recap aborted")]
    Aborted,
    /// 快路径无 assistant 消息或文本为空、磁盘回退加载转录失败。
    #[error("recap failed")]
    Failed,
}
