//! FTS5 implementation of the memory index contract.
//!
//! The crate owns the SQLite schema, tokenization, filtering, incremental
//! reconciliation and event-driven synchronization. It depends on `fs` and on
//! the `memory-index` contract service through Cordis.
pub(crate) mod index;
pub(crate) mod query;
pub(crate) mod scan;
pub(crate) mod schema;
pub(crate) mod tokenize;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_index_fts5::MemoryIndexFts5Plugin;
pub use crate::plugin::{Activation, Factory};
pub use index::{Fts5Index, ReconcileStats};
pub use tokenize::{
    CHINESE_STOPWORDS, ENGLISH_STOPWORDS, tokenize_for_indexing, tokenize_fts5_query,
};
