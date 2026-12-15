//! `transcript` 插件为所有会话提供统一的转录存储入口。
//!
//! - 装配时调用 `register_store` 注册唯一后端，首次注册成功后拒绝再次注册。
//! - `create_transcripts` 将会话转录的初始化委托给后端；业务代码只在物化待落盘会话时调用它
//!   （见 [`PendingInits`]：`create_session` 不写盘，init 条目随第一次真实写入落盘）。
//! - 后端通过 `SessionId` 或 `TranscriptTarget` 定位会话，并负责修订仲裁、幂等、删除栅栏与落盘。
//! - 外部插件可经 `register_compat_store` 注册兼容插槽，把主后端没有的历史会话翻译导入主后端。

mod message;
mod pending;
mod transcript;

pub use message::MessageUtil;
pub use pending::{PendingInit, PendingInits};
pub use transcript::{Transcript, entry_value, with_entry_envelope};
