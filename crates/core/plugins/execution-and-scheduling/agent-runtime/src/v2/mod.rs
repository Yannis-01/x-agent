//! V2 新增的 Agent Runtime、Agent Loop 。

/// 为每次 Run 创建单独句柄，分别处理业务执行、取消受理和最终资源清理。
pub mod loop_runtime;
/// 按 Session 路由输入，管理实例代次、受理门禁和 worker 的关闭。
pub mod runtime;
/// 取得或创建会话的上下文访问句柄，供 Runtime 与 Loop 共用。
mod session_context;
/// 插队输入的队列与收集监听器；Loop 只发布附件收集事件，不感知插队语义。
mod steering;
