//! 团队的领域端口与数据类型。
//!
//! [`api`] 放协同层对外暴露的团队端口：建队与解散、派生成员、消息投递、成员关闭与
//! 终止、成员模式批量切换、查询、身份解析与恢复、孤儿回收与存活判定；`type` 模块放
//! 这些端口用的数据形状：团队档案、成员、邮箱、身份指针与端口入出参。实现细节（档案
//! 原子写、邮箱分片、成员监督、审批回流）不在这里。
//!
//! 端口是对象安全的：实现方以 `Arc<dyn AgentTeam>` 放进
//! [`crate::AgentCoordinationService`]，消费方经 Cordis 服务引用调用。
//!
//! 序列化取值属于契约：枚举一律 `snake_case`；`StructuredMessage` 以 `type` 为标签，
//! `MemberModel` 以 `kind` 为标签。时间字段统一用 [`chrono::DateTime<chrono::Utc>`]，
//! 路径字段用 [`std::path::PathBuf`]。

pub mod api;
pub mod events;
pub mod r#type;

pub use api::AgentTeam;
pub use events::*;
pub use r#type::*;
