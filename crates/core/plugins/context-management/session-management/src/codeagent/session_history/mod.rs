//! `session-history` 插件的业务实现：可逆行为的内存登记 + 变更服务注册/分发 + 检查点分发。
//!
//! 落盘归属：可逆变更的持久化由各变更服务自己持有（file-backup 把每条文件变更写入 SQLite，并在
//! 回退时经 `BackupService::effects_in_range` 提供范围查询）；session-history 不把 effects 写进
//! JSONL 转录，恢复会话也不重建 effects 注册表——只在回退时把内存注册表与各已注册服务的查询结果
//! 合并（按 `message_id` + `service_key` + `payload` 去重）后分发回退。
//!
//! 契约层（`context-management-contracts`）只定义 trait 与数据结构；本模块负责注册表与合并口径，
//! Cordis 适配在 [`crate::plugin::codeagent::session_history`]。
//!
//! TODO(session-history): 尚未提供 HTTP 端点（回退范围查询 / 回退编排入口）；待会话回退 HTTP 层接入时
//! 在这里补上对应的查询与编排入口。
//! NOTE(context-session-history-metrics)：观测指标 `session_history.effect.count`（按 service_key 分
//! 标签）目前以 `tracing` 结构化字段（`service_key`）承载——本 crate 没有指标基建依赖，仓库里
//! 的 OpenTelemetry meter 只在 bootstrap 与 fs 插件内接线，没有面向插件的能力，因此无需动作。
//! 指标基建就绪后（出现插件可用的 meter 端口）迁移成同名计数器；届时回看此处。

mod session_history;

pub use session_history::SessionHistory;
