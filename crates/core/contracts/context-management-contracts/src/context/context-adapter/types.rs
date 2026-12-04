//! context-adapter 的数据结构与错误类型。

use serde_json::Value;

/// 模型 Provider 使用的 OpenAI 请求体。
#[derive(Clone, Debug, PartialEq)]
pub struct OpenAIRequest(pub Value);

/// 模型 Provider 返回的 OpenAI 响应体。
#[derive(Clone, Debug, PartialEq)]
pub struct OpenAIResponse(pub Value);

/// 请求快照与 OpenAI 格式之间的转换失败原因。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AdapterError {
    /// 请求快照无法归一为请求体，携带失败原因。
    #[error("cannot normalize request context: {0}")]
    Normalize(String),
    /// 响应体不是可识别的消息对象，例如不是 JSON 对象、缺少消息字段或内容块无法解析。
    #[error("invalid OpenAI response: {0}")]
    InvalidResponse(String),
}
