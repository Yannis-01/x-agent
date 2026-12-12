//! Core-local transcript plugin contracts.

pub use context_management_external_contracts::transcript::*;

pub mod transcript_ext;
pub use transcript_ext::{
    ConversationEntryInputExt, EntryTypeExt, MessagePayloadExt, OperationEntryInputExt,
    PartKindExt, ProviderEntryInputExt, SessionInitEntryInputExt, SystemEntryInputExt,
    UsagePayloadExt,
};

#[path = "transcript-jsonl/mod.rs"]
pub mod transcript_jsonl;
#[path = "transcript-sqlite/mod.rs"]
pub mod transcript_sqlite;

pub mod service;

pub use transcript_jsonl::JSONL_BACKEND_KIND;
pub use transcript_sqlite::SQLITE_BACKEND_KIND;
