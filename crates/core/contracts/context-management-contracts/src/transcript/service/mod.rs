//! Core-local transcript service slots.

pub use context_management_external_contracts::transcript::service::*;

#[path = "../../service/transcript-jsonl/mod.rs"]
pub mod transcript_jsonl;
#[path = "../../service/transcript-sqlite/mod.rs"]
pub mod transcript_sqlite;

pub use transcript_jsonl::TranscriptJsonlService;
pub use transcript_sqlite::TranscriptSqliteService;
