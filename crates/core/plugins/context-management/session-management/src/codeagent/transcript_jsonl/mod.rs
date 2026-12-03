//! transcript-jsonl 后端：JSONL 持久化存储（实现 `TranscriptStoreBackend`）。

mod chain;
mod format;
mod layout;
mod lite;
mod load;
mod store;
mod time;
mod write_engine;

pub(crate) use layout::validate_session_id;
pub use store::{JsonlStore, JsonlStoreConfig};
pub(crate) use write_engine::WriteEngine;
