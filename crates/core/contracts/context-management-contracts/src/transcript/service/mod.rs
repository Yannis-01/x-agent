//! Core-local transcript service 声明。
//!
//! `TranscriptService` 与 fork 能力都由外部契约仓声明：服务句柄持有 `TranscriptApi`，
//! fork 走 `TranscriptApi::fork_transcript` / `TranscriptApi::list_session_ids`，由后端实现。
//! 本模块只补充 Core 自己的后端装配服务名。

pub use context_management_external_contracts::transcript::service::*;

#[path = "../../service/transcript-jsonl/mod.rs"]
pub mod transcript_jsonl;
#[path = "../../service/transcript-sqlite/mod.rs"]
pub mod transcript_sqlite;

pub use transcript_jsonl::TranscriptJsonlService;
pub use transcript_sqlite::TranscriptSqliteService;
