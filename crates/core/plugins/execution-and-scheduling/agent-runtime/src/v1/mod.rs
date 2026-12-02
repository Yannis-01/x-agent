//! HTTP 持久 Turn 使用的 V1 实现。调用方通过此模块引用迁移期间的旧能力。

/// 持久 Turn 的模型及工具执行、检查点和审批续跑。
pub mod agent_loop;
/// 会话与 Turn 在应用层对外可见的状态。
pub mod application;
/// 受能力门禁保护的产物与副作用。
pub mod effects;
/// 持久 Turn 依赖的 Cordis 生命周期与 Service 发布适配。
pub mod plugin;
/// 进程重启后重建已持久化的会话和 Turn。
pub mod recovery;
