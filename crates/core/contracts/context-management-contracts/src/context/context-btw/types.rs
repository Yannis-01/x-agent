//! context-btw 的数据结构与错误类型。

use crate::context::context_token_meter::NormalizedTokenUsage;
use serde::Serialize;

/// 旁路提问的成功回复与本次旁路请求的 token 用量。
#[derive(Clone, Debug, Serialize)]
pub struct BtwReply {
    pub response: String,
    pub usage: NormalizedTokenUsage,
}

/// 旁路提问未能得到回复的原因。
#[derive(Clone, Debug, Serialize, thiserror::Error)]
pub enum BtwError {
    /// 旁路请求 API 失败，携带透出的错误文本。
    #[error("side question API error: {0}")]
    Api(String),
    /// 模型返回空响应或单轮截断无产出；空问题、运行时未就绪时亦为此变体。
    #[error("side question produced no response")]
    NoResponse,
}
