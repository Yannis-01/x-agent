//! transcript-jsonl 后端：JSONL 持久化存储（实现 `TranscriptStoreBackend`）。

mod format;
mod identity;
mod layout;
mod lite;
mod load;
mod replay;
mod store;
mod time;
mod write_engine;

pub use layout::TRANSCRIPT_SUFFIX;
pub use layout::validate_session_id;
pub use replay::{Diagnostic as ReplayDiagnostic, ReplayOptions, Replayed, replay};
pub use store::{JsonlStore, JsonlStoreConfig, SharedJsonlStore};
pub(crate) use write_engine::WriteEngine;

/// v2 操作条目的 system 子类型：`type=system` + `subtype=v2op`。
pub(crate) const OP_SUBTYPE: &str = "v2op";
