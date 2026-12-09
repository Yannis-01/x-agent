//! The lightweight track: one flat checklist per agent or session.
//!
//! `TodoWrite` replaces the whole list on every call. There is no incremental
//! update, no persistence and no lock: the list belongs to the process and the
//! key that isolates it is the agent identity, falling back to the session.

use std::{collections::BTreeMap, sync::Mutex};

use serde::{Deserialize, Serialize};

pub const TODO_WRITE_TOOL_NAME: &str = "TodoWrite";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
    pub active_form: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
        }
    }
}

pub type TodoList = Vec<TodoItem>;

/// Result of one `TodoWrite` call.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoWriteOutput {
    pub old_todos: TodoList,
    pub new_todos: TodoList,
}

/// In-memory checklists keyed by agent or session identity.
#[derive(Default)]
pub struct TodoStore {
    lists: Mutex<BTreeMap<String, TodoList>>,
}

impl TodoStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the list stored under `key` and returns the previous list.
    ///
    /// When every item is completed the stored list becomes empty, so a
    /// finished checklist does not linger across later turns. The call still
    /// returns the list it was given.
    pub fn replace(&self, key: &str, todos: TodoList) -> Result<TodoWriteOutput, String> {
        let mut lists = self
            .lists
            .lock()
            .map_err(|_| "todo store unavailable".to_owned())?;
        let old_todos = lists.remove(key).unwrap_or_default();
        if todos
            .iter()
            .all(|todo| todo.status == TodoStatus::Completed)
        {
            lists.insert(key.to_owned(), Vec::new());
        } else {
            lists.insert(key.to_owned(), todos.clone());
        }
        Ok(TodoWriteOutput {
            old_todos,
            new_todos: todos,
        })
    }

    /// The list currently stored under `key`.
    pub fn get(&self, key: &str) -> TodoList {
        self.lists
            .lock()
            .ok()
            .and_then(|lists| lists.get(key).cloned())
            .unwrap_or_default()
    }

    /// Removes the list stored under `key`.
    pub fn clear(&self, key: &str) {
        if let Ok(mut lists) = self.lists.lock() {
            lists.remove(key);
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/todo.rs"]
mod tests;
