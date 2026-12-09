//! `session-archive` 插件：会话的归档、删除编排与过期清理。
//!
//! - 归档是标签语义：经 `session-meta-tag` 的归档通道写入或清除保留字 `archived`。
//! - 删除先尽力等待在途的标题生成，再调用会话删除管线，并返回删除报告。
//! - 过期清理按保留时长删除会话：按需调用，或由 [`cleanup`] 在配置了 `cleanupPeriodDays` 时
//!   定期触发（默认关闭）。
//!
//! 消费的服务：`SessionService`、`SessionMetaTagService`；`SessionMetaTitleService` 可选。

pub mod cleanup;

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod session_archive;
pub use session_archive::{DELETE_TIMEOUT, SessionArchive};
