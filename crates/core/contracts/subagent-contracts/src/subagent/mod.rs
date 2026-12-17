//! 子代理的领域端口与数据类型。
//!
//! [`api`] 放协同层对外暴露的端口：派发、终止、续命、恢复与查询，以及子代理元数据的读写
//! （[`api::SubagentMetadataStore`]）；`type` 模块放这些端口用的数据形状：派发输入与三态结果、
//! 任务快照、终止与续命结果、恢复候选与恢复管线结果、元数据与它的定位。实现细节（路由、门控、
//! 执行、汇总）不在这里。
//!
//! 时间字段统一用 [`chrono::DateTime<chrono::Utc>`]，路径字段用 [`std::path::PathBuf`]。
//! 枚举的序列化取值属于契约：`RunMode`、`IsolationMode`、`SubagentStatus`、
//! `SubagentForm`、`ResultOwner` 和恢复分类都用 `snake_case`；`DispatchResult`
//! 以 `form` 为标签，变体名保持 `Sync`/`Background`/`Inherited`；`SubagentMetadata` 的
//! 字段名用 `camelCase`（它是落盘文件格式的一部分）。

pub mod api;
pub mod r#type;

pub use api::{BoxFuture, Subagent, SubagentMetadataStore};
pub use r#type::*;
