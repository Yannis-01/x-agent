//! V2 新增的 Agent Runtime、Agent Loop 。

/// Agent Runtime 事件的统一外层构造。
mod event_envelope;
/// 输入来源的标记：会话消息 `meta` 里记下插件生成输入的来源，Runtime 与 Loop 共用。
mod input_origin;
/// 为每次 Run 创建单独句柄，分别处理业务执行、取消受理和最终资源清理。
pub mod loop_runtime;
/// 已领取的当轮输入及其附件投递。
mod queue;
pub use session_state_contracts::{
    QueueConsumed, QueueConsumedEvent, QueueSnapshot, QueueSnapshotEvent, QueuedInput,
};
/// 按 Session 路由输入，管理实例代次、受理门禁和 worker 的关闭。
pub mod runtime;
pub use runtime::{AgentFailedEvent, AgentIdleEvent};
/// 取得或创建会话的上下文访问句柄，供 Runtime 与 Loop 共用。
mod session_context;
