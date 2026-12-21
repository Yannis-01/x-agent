//! Cordis event semantics for memory notification events.

use cordis_rs::Event;
use serde::{Deserialize, Serialize};

/// Payload of `memory-management/memory.write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryWritePayload {
    /// Memory directory.
    pub memory_dir: String,
    /// File name relative to the directory.
    pub filename: String,
    /// Memory kind.
    pub memory_type: String,
}

/// `memory-management/memory.write`: emitted after a memory file is persisted.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryWriteEvent;

impl Event for MemoryWriteEvent {
    const NAME: &'static str = "memory-management/memory.write";
    type Args = crate::EventEnvelope<MemoryWritePayload>;
    type Output = ();
}

/// Payload of `memory-management/memory.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDeletePayload {
    /// Memory directory.
    pub memory_dir: String,
    /// File name relative to the directory.
    pub filename: String,
    /// Deletion reason.
    pub reason: String,
}

/// `memory-management/memory.delete`: emitted after a memory file is deleted.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryDeleteEvent;

impl Event for MemoryDeleteEvent {
    const NAME: &'static str = "memory-management/memory.delete";
    type Args = crate::EventEnvelope<MemoryDeletePayload>;
    type Output = ();
}

/// Payload of `memory-management/memory.recall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecallPayload {
    /// Memory directory.
    pub memory_dir: String,
    /// File name relative to the directory.
    pub filename: String,
    /// Recall source.
    pub source: String,
}

/// `memory-management/memory.recall`: emitted when a memory file is recalled.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryRecallEvent;

impl Event for MemoryRecallEvent {
    const NAME: &'static str = "memory-management/memory.recall";
    type Args = crate::EventEnvelope<MemoryRecallPayload>;
    type Output = ();
}

/// Payload of `memory-management/memory.search.first_recall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFirstRecallPayload {
    /// Memory directory.
    pub memory_dir: String,
}

/// `memory-management/memory.search.first_recall`: emitted once on first recall for migration.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryFirstRecallEvent;

impl Event for MemoryFirstRecallEvent {
    const NAME: &'static str = "memory-management/memory.search.first_recall";
    type Args = crate::EventEnvelope<MemoryFirstRecallPayload>;
    type Output = ();
}

/// Alias for the first-recall event type.
pub type MemorySearchFirstRecallEvent = MemoryFirstRecallEvent;
