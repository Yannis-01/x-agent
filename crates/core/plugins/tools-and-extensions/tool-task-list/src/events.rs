//! The `todo.updated` domain event of the task list tools.
//!
//! Both tracks publish the same event after a successful write: `TodoWrite`
//! after it replaced the checklist, the Task suite after a create, update or
//! delete changed the persisted list. The payload always carries the complete
//! list, so a client replaces its view instead of applying a delta.

use cordis_plugin_sdk::Event;
pub use core_domain_events::{EventEnvelope, EventVisibility};
use serde::Serialize;

/// The source written to the envelope of the `todo.updated` event.
pub const EVENT_SOURCE: &str = "tool-task-list";

/// Public shape of one todo, shared by the two tracks.
///
/// This is the `Todo` object of the `todo.updated` event schema. The schema
/// sets `additionalProperties: false`, and clients reject a whole event that
/// carries a field outside it, so no field is added here without changing
/// the schema first.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoUpdatedItem {
    /// Id of the task. Absent for `TodoWrite`, whose items have no identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: String,
    pub status: String,
    /// The task model has no priority; every todo reports the same value.
    pub priority: String,
    /// Identity of the agent that created the task.
    #[serde(rename = "createdBy", skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Identity of the task owner, when one is assigned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

/// Properties of one `todo.updated` event.
///
/// Only `sessionID` and `todos` are allowed; the schema rejects any other
/// property of the event.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoUpdatedProperties {
    /// Session that owns the list.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// The complete list after the write.
    pub todos: Vec<TodoUpdatedItem>,
}

/// A notification event carried in the unified envelope. Visibility and source
/// are fixed by the event type; a publisher cannot change them.
///
/// The publisher generates the id and the timestamp and hands both to
/// [`Self::envelope`]; the contract never generates ids or reads process state.
pub trait TaskListEvent: Event<Output = ()> {
    /// Business properties of the event.
    type Properties;

    /// Builds the envelope for an event owned by `session_id`.
    fn envelope(
        event_id: String,
        timestamp: String,
        session_id: &str,
        properties: Self::Properties,
    ) -> EventEnvelope<Self::Properties>;
}

/// A todo or task list changed.
pub struct TodoUpdated;

impl Event for TodoUpdated {
    const NAME: &'static str = "todo.updated";
    type Args = EventEnvelope<TodoUpdatedProperties>;
    type Output = ();
}

impl TaskListEvent for TodoUpdated {
    type Properties = TodoUpdatedProperties;

    fn envelope(
        event_id: String,
        timestamp: String,
        session_id: &str,
        properties: Self::Properties,
    ) -> EventEnvelope<Self::Properties> {
        EventEnvelope::new(event_id, <Self as Event>::NAME, timestamp, properties)
            .with_visibility(EventVisibility::Public)
            .with_source(EVENT_SOURCE)
            .with_session_id(session_id)
    }
}

/// The notification outlet of the task list tools.
///
/// The tools only report a change through this port. How it reaches clients
/// is the host's decision, and a failing outlet never fails the tool call.
pub trait TodoEvents: Send + Sync {
    fn updated(&self, event: TodoUpdatedProperties);
}
