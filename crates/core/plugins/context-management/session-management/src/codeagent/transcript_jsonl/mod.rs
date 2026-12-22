//! transcript-jsonl 后端：JSONL 持久化存储（实现 `TranscriptStoreBackend`）。

pub(crate) mod format;
mod identity;
mod layout;
pub(crate) mod lite;
mod load;
mod raw_scan;
mod store;
mod stream;
mod stream_parallel;
mod time;
mod uuid_bloom;
mod write_engine;
mod write_init;

pub use layout::TRANSCRIPT_SUFFIX;
pub use layout::validate_session_id;
pub use store::{JsonlStore, JsonlStoreConfig, SharedJsonlStore};
pub(crate) use write_engine::WriteEngine;

/// v2 操作条目的 system 子类型：`type=system` + `subtype=v2op`。
pub(crate) const OP_SUBTYPE: &str = "v2op";
