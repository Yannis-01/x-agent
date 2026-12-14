//! 消息适配器 slot：会话消息转成模型消息之后改写模型侧内容。
//!
//! `context` 插件实现登记表并在 `get_request_context` 的转换点后求值；其他插件只依赖本契约
//! 登记改写函数（反向注册），因此 `context` 不依赖任何登记方，登记方也只依赖契约。
//!
//! 这是 Core 本地契约：登记与求值都发生在 `context` 插件内部，没有跨仓消费方。

use std::sync::Arc;

use cordis_rs::Service;
use core_contracts::SessionId;
use model_access_contracts::inference::AdapterMessage;

use crate::context::QuerySource;
use crate::session::Message;

/// 模型侧消息适配器：拿到会话 ID、请求来源、原始会话消息与转换后的模型消息，改写后者。
pub trait MessageAdapter: Send + Sync {
    /// 改写一条模型消息；只允许改模型侧内容，不允许回写会话。`query_source` 区分主线程与子代理。
    fn adapt(
        &self,
        session_id: &SessionId,
        query_source: &QuerySource,
        message: &Message,
        adapter: &mut AdapterMessage,
    );
}

/// 消息适配器登记表：`context` 实现并发布为 [`MessageAdapterService`]。
pub trait MessageAdapterRegistration: Send + Sync {
    /// 登记适配器；同名登记覆盖旧值。
    fn register(&self, name: String, adapter: Arc<dyn MessageAdapter>);

    /// 撤销登记；撤销不存在的名字是幂等的。
    fn unregister(&self, name: &str);
}

/// 消息适配器登记服务：`codeagent.context.message-adapter`。
pub struct MessageAdapterService {
    /// 登记表。
    pub api: Arc<dyn MessageAdapterRegistration>,
}

impl Service for MessageAdapterService {
    const NAME: &'static str = "codeagent.context.message-adapter";
}
