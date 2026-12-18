//! Core-local transcript plugin contracts.

pub use context_management_external_contracts::transcript::*;

pub mod stream;
pub use stream::{ReadChunkExt, chunked_entries_stream, empty_entry_stream, error_entry_stream};

pub mod transcript_ext;
pub use transcript_ext::{
    AssistantEntryInputExt, EntryTypeExt, MessagePartExt, OperationEntryInputExt, PartKindExt,
    ProviderEntryInputExt, SessionInitEntryInputExt, SystemEntryInputExt, SystemMessageExt,
    UsagePayloadExt, UserContentExt, UserEntryInputExt, UserMessageExt,
};

#[path = "transcript-jsonl/mod.rs"]
pub mod transcript_jsonl;
#[path = "transcript-sqlite/mod.rs"]
pub mod transcript_sqlite;

pub mod service;

pub use transcript_jsonl::JSONL_BACKEND_KIND;
pub use transcript_sqlite::SQLITE_BACKEND_KIND;
