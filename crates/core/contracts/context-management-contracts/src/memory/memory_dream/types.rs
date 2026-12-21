//! memory-dream activity, schedule, phase and task state types.

use serde::{Deserialize, Serialize};

/// Dream activity data (report input).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamActivity {
    /// Extracted count.
    pub extracted: u32,
    /// Extracted files.
    pub extracted_files: Vec<String>,
    /// Refined count.
    pub refined: u32,
    /// Merged count (archive referencing a newly added file).
    pub merged: u32,
    /// Archived count.
    pub archived: u32,
    /// Skipped low-quality experiences.
    pub skipped: Vec<String>,
    /// Files touched by consolidation.
    pub files: Vec<String>,
    /// Positive feedback count.
    pub feedback_positive: u32,
    /// Negative feedback count.
    pub feedback_negative: u32,
    /// Experiences affected by feedback.
    pub feedback_affected: Vec<String>,
}

/// Dream phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DreamPhase {
    Starting,
    Updating,
}

/// Dream task status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DreamTaskStatus {
    Running,
    Completed,
    Failed,
    Killed,
}

/// Dream single turn summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamTurn {
    pub text: String,
    pub tool_use_count: u32,
}

/// Dream background task state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamTaskState {
    pub task_type: String,
    pub phase: DreamPhase,
    pub files: u32,
    pub turns: Vec<DreamTurn>,
    pub reviewing_sessions: Vec<String>,
    pub status: DreamTaskStatus,
}

/// Dream schedule configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DreamScheduleConfig {
    /// Minimum interval hours.
    pub min_hours: u32,
    /// Minimum touched sessions.
    pub min_sessions: u32,
}

impl Default for DreamScheduleConfig {
    fn default() -> Self {
        Self {
            min_hours: crate::memory::common::constants::DEFAULT_DREAM_MIN_HOURS,
            min_sessions: crate::memory::common::constants::DEFAULT_DREAM_MIN_SESSIONS,
        }
    }
}

/// Dream schedule gate reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DreamGateReason {
    Disabled,
    Subagent,
    NonInteractive,
    NotEnoughHours,
    NotEnoughSessions,
    LockHeld,
    Allowed,
}

impl DreamGateReason {
    /// Stable snake_case label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Subagent => "subagent",
            Self::NonInteractive => "non_interactive",
            Self::NotEnoughHours => "not_enough_hours",
            Self::NotEnoughSessions => "not_enough_sessions",
            Self::LockHeld => "lock_held",
            Self::Allowed => "allowed",
        }
    }
}

/// Dream schedule decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamGateDecision {
    pub allowed: bool,
    pub reason: DreamGateReason,
}
