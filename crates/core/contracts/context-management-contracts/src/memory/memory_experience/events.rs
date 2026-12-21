//! memory-experience notification events.

use cordis_rs::Event;
use serde::{Deserialize, Serialize};

/// Payload of `memory-management/memory.experience_inject.completed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryExperienceInjectCompletedPayload {
    /// Number of injected experiences.
    pub injected_count: usize,
    /// Length of rendered text.
    pub text_length: usize,
}

/// `memory-management/memory.experience_inject.completed`: emitted after experiences are injected.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryExperienceInjectCompletedEvent;

impl Event for MemoryExperienceInjectCompletedEvent {
    const NAME: &'static str = "memory-management/memory.experience_inject.completed";
    type Args = crate::EventEnvelope<MemoryExperienceInjectCompletedPayload>;
    type Output = ();
}

/// Payload of `memory-management/memory.experience_feedback.applied`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryExperienceFeedbackAppliedPayload {
    /// `positive` or `negative`.
    pub feedback_type: String,
    /// Number of target files affected.
    pub target_files: usize,
}

/// `memory-management/memory.experience_feedback.applied`: emitted after feedback handling.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryExperienceFeedbackAppliedEvent;

impl Event for MemoryExperienceFeedbackAppliedEvent {
    const NAME: &'static str = "memory-management/memory.experience_feedback.applied";
    type Args = crate::EventEnvelope<MemoryExperienceFeedbackAppliedPayload>;
    type Output = ();
}
