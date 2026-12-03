//! V2 新增的 Agent Runtime、Agent Loop 与外部执行服务占位实现。

/// 外部执行服务的占位实现，遵循生产适配器相同的取消与返回协议。
pub mod delegates;
/// 为每次 Run 创建单独句柄，分别处理业务执行、取消受理和最终资源清理。
pub mod loop_runtime;
/// 按 Session 路由输入，管理实例代次、受理门禁和 worker 的关闭。
pub mod runtime;
