//! Task record and the task list port.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Lifecycle of a persisted task. `Deleted` is a `TaskUpdate` action rather
/// than a stored state: it never appears on a record read back from the list.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
        }
    }
}

/// One task of the persisted task list.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskRecord {
    /// Decimal identifier assigned by the list. Monotonic and never reused.
    pub id: String,
    pub subject: String,
    #[serde(default)]
    pub description: String,
    /// Present continuous form shown while the task is in progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
    /// Identity of the task owner, when one is assigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Identity of the agent that created the task. It is set when the task
    /// is created and does not change when the owner is reassigned.
    #[serde(rename = "createdBy", default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    pub status: TaskStatus,
    /// Ids of tasks that cannot start until this one completes.
    #[serde(default)]
    pub blocks: Vec<String>,
    /// Ids of tasks that must complete before this one can start.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// Arbitrary metadata; a `_internal` key marks a hidden bookkeeping task.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, serde_json::Value>,
}

impl TaskRecord {
    /// Whether the list hides this task from `TaskList` and from `blockedBy`
    /// projections.
    pub fn is_internal(&self) -> bool {
        self.metadata
            .get("_internal")
            .is_some_and(|value| !value.is_null())
    }
}

/// Fields a caller may change on an existing task.
///
/// `None` keeps the stored value. Assigning and clearing an owner are two
/// different actions, so `owner` carries an [`OwnerChange`] rather than a bare
/// `Option`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskUpdate {
    pub subject: Option<String>,
    pub description: Option<String>,
    pub active_form: Option<String>,
    pub owner: Option<OwnerChange>,
    pub status: Option<TaskStatus>,
    /// Keys to merge into the task metadata; a `null` value deletes the key.
    pub metadata: Option<BTreeMap<String, serde_json::Value>>,
    /// Ids to add to `blocks`.
    pub add_blocks: Vec<String>,
    /// Ids to add to `blocked_by`.
    pub add_blocked_by: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OwnerChange {
    Set(String),
    Clear,
}

/// Result of adding one dependency edge. The `blocks` list of the blocker and
/// the `blockedBy` list of the blocked task change together or not at all.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AddEdgeOutcome {
    Added,
    AlreadyPresent,
    TaskNotFound,
    SelfDependency,
    CycleDetected,
}

#[derive(Debug, thiserror::Error)]
pub enum TaskListError {
    #[error("task list storage unavailable: {0}")]
    Storage(String),
    #[error("task list lock unavailable: {0}")]
    Locked(String),
}

/// The task lists of one process, keyed by session.
///
/// Every method takes the owning session first: a task list belongs to exactly
/// one session, and the caller supplies the identity the runtime verified.
/// Identifiers are allocated by the implementation: `create` returns the id of
/// the new record. Reads are fail-soft: a missing task is `None`, never an
/// error. Writes that cannot reach storage return [`TaskListError`].
pub trait TaskList: Send + Sync {
    /// Creates a `pending` task and returns its assigned id.
    fn create(&self, session: &str, draft: TaskDraft) -> Result<String, TaskListError>;
    fn get(&self, session: &str, id: &str) -> Result<Option<TaskRecord>, TaskListError>;
    /// All tasks in ascending id order, including internal ones.
    fn list(&self, session: &str) -> Result<Vec<TaskRecord>, TaskListError>;
    /// Applies `update`; `None` means the task does not exist.
    fn update(
        &self,
        session: &str,
        id: &str,
        update: TaskUpdate,
    ) -> Result<Option<TaskRecord>, TaskListError>;
    /// Removes the task and every reference to it from the other tasks.
    fn delete(&self, session: &str, id: &str) -> Result<bool, TaskListError>;
    /// Adds the edge `blocker -> blocked` atomically.
    fn add_edge(
        &self,
        session: &str,
        blocker: &str,
        blocked: &str,
    ) -> Result<AddEdgeOutcome, TaskListError>;
}

/// Fields of a task supplied by its creator.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskDraft {
    pub subject: String,
    pub description: String,
    pub active_form: Option<String>,
    pub owner: Option<String>,
    pub created_by: Option<String>,
    pub metadata: BTreeMap<String, serde_json::Value>,
}
