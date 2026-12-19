//! context-btw 的数据结构与错误类型。

use crate::context::context_token_meter::NormalizedTokenUsage;
use serde::Serialize;

/// `/btw` 调用预处理结果（`prepare_btw_call` 返回）。
///
/// 定义依据：`function_spec/内核/Core-Context/会话/详细设计-内核-上下文-上下文管理.md`
/// 3.1.6.5「数据模型设计」的 `BtwCallContext`——对应源码 `prepareBtwCall` 的
/// `string | null`：`question` 为 `None` 表示参数无效且已提示用法（`display: "system"`），
/// 调用方不发起旁路提问。
#[derive(Clone, Debug, Default)]
pub struct BtwCallContext {
    /// 校验通过的旁路提问；`None` 表示参数无效（已提示用法，不发起旁路）。
    pub question: Option<String>,
}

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
