//! memory-agents scope, snapshot and custom-agent memory types.

use serde::{Deserialize, Serialize};

/// Agent memory scope (`user`, `project`, `local`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentMemoryScope {
    /// Cross-project user memory.
    User,
    /// Team-shared project memory.
    Project,
    /// Machine-local project memory.
    Local,
}

impl AgentMemoryScope {
    /// Canonical lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }

    /// Parse a scope string case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "user" => Some(Self::User),
            "project" => Some(Self::Project),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}

/// Agent memory snapshot action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotAction {
    /// No operation.
    None,
    /// First-time initialization from snapshot.
    Initialize,
    /// Snapshot is newer and should prompt update.
    PromptUpdate,
}

/// Result of checking a project agent memory snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotCheckResult {
    /// Decided action.
    pub action: SnapshotAction,
    /// Snapshot `updatedAt` timestamp when action is not `none`.
    pub snapshot_timestamp: Option<String>,
}

impl Default for SnapshotCheckResult {
    fn default() -> Self {
        Self {
            action: SnapshotAction::None,
            snapshot_timestamp: None,
        }
    }
}

/// Project snapshot metadata (`snapshot.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotMeta {
    /// Snapshot timestamp.
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
}

/// Local sync metadata (`.snapshot-synced.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedMeta {
    /// Last synchronized snapshot timestamp.
    #[serde(rename = "syncedFrom")]
    pub synced_from: String,
}

/// Pending snapshot update marker on a custom agent definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSnapshotUpdate {
    /// New snapshot timestamp.
    pub snapshot_timestamp: String,
}

/// Custom agent definition subset related to memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAgentDefinition {
    /// Agent type identifier.
    pub agent_type: String,
    /// Memory scope declared by the agent.
    pub memory: Option<AgentMemoryScope>,
    /// Pending snapshot update marker.
    pub pending_snapshot_update: Option<PendingSnapshotUpdate>,
}
