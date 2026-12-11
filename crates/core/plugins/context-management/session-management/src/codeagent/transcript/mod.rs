//! `transcript` 插件为所有会话提供统一的转录存储入口。
//!
//! - 装配时调用 `register_store` 注册唯一后端，首次注册成功后拒绝再次注册。
//! - `create_transcripts` 将会话转录的初始化委托给后端。
//! - 后端通过 `SessionId` 或 `TranscriptTarget` 定位会话，并负责修订仲裁、幂等、删除栅栏与落盘。

mod message;
mod transcript;

pub use message::MessageUtil;
pub use transcript::{Transcript, entry_value};
