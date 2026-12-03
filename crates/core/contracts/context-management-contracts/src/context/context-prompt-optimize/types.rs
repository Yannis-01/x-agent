//! context-prompt-optimize 的数据结构与错误类型。

use serde::Serialize;

/// 提示词改写失败的原因。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
pub enum OptimizeError {
    /// 改写结果超出长度上限，不截断；携带原始提示词供调用方回退。
    #[error("optimized prompt exceeds the length limit")]
    OutputTooLong { original: String },
    /// 空输入、小模型 API 失败或返回空响应；`message` 为可选的错误说明，调用方自行回退原输入。
    #[error("prompt optimization failed{}", message.as_deref().map(|m| format!(": {m}")).unwrap_or_default())]
    Api { message: Option<String> },
}
