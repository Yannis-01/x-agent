//! The `todo.updated` domain event of the task list tools.
//!
//! Both tracks publish the same event after a successful write: `TodoWrite`
//! after it replaced the checklist, the Task suite after a create, update or
//! delete changed the persisted list. The payload always carries the complete
//! list, so a client replaces its view instead of applying a delta.

use cordis_plugin_sdk::Event;
use serde::Serialize;

/// Public shape of one todo, shared by the two tracks.
///
/// `id`, `content` and `status` are the fields of the `Todo` schema that
/// clients already consume. The Task track adds the fields a task carries
/// beyond a checklist item; `TodoWrite` leaves them out.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoUpdatedItem {
    /// Id of the task. Absent for `TodoWrite`, whose items have no identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Identity of the task owner, when one is assigned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Ids of the tasks that must complete before this one can start.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    /// Ids of the tasks that cannot start until this one completes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
}

/// Properties of one `todo.updated` event.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoUpdatedProperties {
    /// Session that owns the list.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Name of the tool whose write produced the event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The complete list after the write.
    pub todos: Vec<TodoUpdatedItem>,
}

/// A todo or task list changed.
pub struct TodoUpdated;

impl Event for TodoUpdated {
    const NAME: &'static str = "todo.updated";
    type Args = TodoUpdatedProperties;
    type Output = ();
}

/// The notification outlet of the task list tools.
///
/// The tools only report a change through this port. How it reaches clients
/// is the host's decision, and a failing outlet never fails the tool call.
pub trait TodoEvents: Send + Sync {
    fn updated(&self, event: TodoUpdatedProperties);
}
