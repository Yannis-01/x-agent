//! Core-local memory domain contracts: types, events and service slots.

mod events;
mod services;
mod types;

pub use events::{
    MemoryDeleteEvent, MemoryDeletePayload, MemoryFirstRecallEvent, MemoryFirstRecallPayload,
    MemoryRecallEvent, MemoryRecallPayload, MemorySearchFirstRecallEvent, MemoryWriteEvent,
    MemoryWritePayload,
};
pub use services::{
    MemoryIndex, MemoryIndexApi, MemoryIndexService, MemoryStatsApi, MemoryStatsService,
    MemoryWorkspaceApi, MemoryWorkspaceService, register_index,
};
pub use types::*;

// Session SQLite memory storage ports retained from the shared contract crate.
pub use context_management_external_contracts::memory::{
    MemoryScope, MemorySearchCancellation, MemorySearchResult, MemoryStore, MemoryStoreError,
    MemoryWrite,
};
