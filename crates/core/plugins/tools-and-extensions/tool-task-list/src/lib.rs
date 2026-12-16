//! CodeAgent task list tools: `TodoWrite`, and the `TaskCreate`/`TaskGet`/
//! `TaskList`/`TaskUpdate` suite over one persisted task list.
//!
//! The task tools track work items of a coding session. They come in two
//! mutually exclusive tracks: `TodoWrite` replaces one flat checklist, while
//! the Task suite edits a persisted task list whose entries carry a dependency
//! graph and an owner. Both tracks are registered; the enabling switch decides
//! which one the model sees.
//!
//! The persisted list lives in the session's task directory. Creation takes a
//! file lock with bounded retries, allocates ids from the maximum of the
//! highest stored id and a high-water mark, and writes each record through a
//! temporary file that is renamed into place, so a concurrent writer never sees
//! a torn record and a deleted id is never reused.

mod descriptor;
mod events;
mod plugin;
mod store;
mod todo;
mod tools;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use events::{
    EVENT_SOURCE, TaskListEvent, TodoEvents, TodoUpdated, TodoUpdatedItem, TodoUpdatedProperties,
};
pub use plugin::TASK_TRACK_FEATURE;
pub use plugin::{Factory, TaskListConfig, TaskListPlugin, TaskListPluginError};
pub use store::FileTaskList;
pub use todo::{TODO_WRITE_TOOL_NAME, TodoList, TodoStore, TodoWriteOutput};
pub use tools::{
    HookOutcome, NoTaskHooks, TASK_CREATE_TOOL_NAME, TASK_GET_TOOL_NAME, TASK_LIST_TOOL_NAME,
    TASK_UPDATE_TOOL_NAME, TaskHooks, TaskTools,
};
