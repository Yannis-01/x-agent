//! context-adapter 的业务 trait 接口。

use crate::context::RequestContext;
use crate::context::context_adapter::{AdapterError, OpenAIRequest, OpenAIResponse};
use crate::session::Message;

/// context-adapter 的业务接口，在请求快照与 OpenAI 格式之间转换。
pub trait ContextAdapterApi: Send + Sync {
    /// 将请求上下文归一为 OpenAI 请求体：过滤虚拟消息，附件上浮重排并展开为用户语义消息，剥离过大的 PDF/图片块，清理已下线工具引用，修复工具调用与结果的配对（补缺/修孤儿/去重），过滤末尾 assistant 消息的 thinking；同输入同输出，保证前缀缓存命中。
    /// # 参数
    /// - `request_context`：当前请求快照（有效消息、系统提示段与工具清单）。
    /// # 返回值
    /// `Ok`：模型 Provider 使用的 OpenAI 请求体；`Err(AdapterError::Normalize)`：请求快照无法归一（如消息块无法映射），不生成残缺请求体。
    fn to_openai(&self, request_context: &RequestContext) -> Result<OpenAIRequest, AdapterError>;

    /// 将 OpenAI 响应反向转换为内部会话消息（响应内容块归一为内部统一内容块）。
    /// # 参数
    /// - `response`：模型 Provider 返回的 OpenAI 响应体，允许任意 JSON。
    /// # 返回值
    /// `Ok`：由响应转换得到的会话消息；`Err(AdapterError::InvalidResponse)`：响应不是可识别的消息对象（如非对象、缺少消息字段、内容块无法解析），不构造占位消息。
    #[allow(clippy::wrong_self_convention)]
    fn from_openai(&self, response: &OpenAIResponse) -> Result<Message, AdapterError>;
}
