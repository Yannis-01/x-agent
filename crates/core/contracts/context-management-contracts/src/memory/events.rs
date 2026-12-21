//! Cordis event semantics for the memory domain.

use cordis_rs::Event;
use serde::{Deserialize, Serialize};

/// Payload of `memory.write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryWritePayload {
    /// Memory directory.
    pub memory_dir: String,
    /// File name relative to the directory.
    pub filename: String,
    /// Memory kind.
    pub memory_type: String,
}

/// `memory.write`: emitted after a memory file is persisted.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryWriteEvent;

impl Event for MemoryWriteEvent {
    const NAME: &'static str = "memory.write";
    type Args = MemoryWritePayload;
    type Output = ();
}

/// Payload of `memory.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDeletePayload {
    /// Memory directory.
    pub memory_dir: String,
    /// File name relative to the directory.
    pub filename: String,
    /// Deletion reason.
    pub reason: String,
}

/// `memory.delete`: emitted after a memory file is deleted.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryDeleteEvent;

impl Event for MemoryDeleteEvent {
    const NAME: &'static str = "memory.delete";
    type Args = MemoryDeletePayload;
    type Output = ();
}

/// Payload of `memory.recall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecallPayload {
    /// Memory directory.
    pub memory_dir: String,
    /// File name relative to the directory.
    pub filename: String,
    /// Recall source.
    pub source: String,
}

/// `memory.recall`: emitted when a memory file is recalled.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryRecallEvent;

impl Event for MemoryRecallEvent {
    const NAME: &'static str = "memory.recall";
    type Args = MemoryRecallPayload;
    type Output = ();
}

/// Payload of `memory.search.first_recall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFirstRecallPayload {
    /// Memory directory.
    pub memory_dir: String,
}

/// `memory.search.first_recall`: emitted once on first recall for migration.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryFirstRecallEvent;

impl Event for MemoryFirstRecallEvent {
    const NAME: &'static str = "memory.search.first_recall";
    type Args = MemoryFirstRecallPayload;
    type Output = ();
}

/// Alias for the first-recall event type.
pub type MemorySearchFirstRecallEvent = MemoryFirstRecallEvent;

/// Payload of `memory.experience_inject.completed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryExperienceInjectCompletedPayload {
    /// Number of injected experiences.
    pub injected_count: usize,
    /// Length of rendered text.
    pub text_length: usize,
}

/// `memory.experience_inject.completed`: emitted after experiences are injected.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryExperienceInjectCompletedEvent;

impl Event for MemoryExperienceInjectCompletedEvent {
    const NAME: &'static str = "memory.experience_inject.completed";
    type Args = MemoryExperienceInjectCompletedPayload;
    type Output = ();
}

/// Payload of `memory.experience_feedback.applied`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryExperienceFeedbackAppliedPayload {
    /// `positive` or `negative`.
    pub feedback_type: String,
    /// Number of target files affected.
    pub target_files: usize,
}

/// `memory.experience_feedback.applied`: emitted after feedback handling.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryExperienceFeedbackAppliedEvent;

impl Event for MemoryExperienceFeedbackAppliedEvent {
    const NAME: &'static str = "memory.experience_feedback.applied";
    type Args = MemoryExperienceFeedbackAppliedPayload;
    type Output = ();
}
