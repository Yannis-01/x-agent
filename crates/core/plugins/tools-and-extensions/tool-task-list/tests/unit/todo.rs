//! The in-memory checklist: replacement, per-key isolation and all-done.

use crate::todo::{TodoItem, TodoStatus, TodoStore};

fn item(content: &str, status: TodoStatus) -> TodoItem {
    TodoItem {
        content: content.to_owned(),
        status,
        active_form: format!("Doing {content}"),
    }
}

#[test]
fn replace_returns_the_previous_list() {
    let store = TodoStore::new();
    let first = store
        .replace("s", vec![item("one", TodoStatus::Pending)])
        .unwrap();
    assert!(first.old_todos.is_empty());
    let second = store
        .replace("s", vec![item("two", TodoStatus::Pending)])
        .unwrap();
    assert_eq!(second.old_todos.len(), 1);
    assert_eq!(second.old_todos[0].content, "one");
    assert_eq!(store.get("s").len(), 1);
}

#[test]
fn an_all_completed_list_is_cleared_from_the_store() {
    let store = TodoStore::new();
    store
        .replace(
            "s",
            vec![
                item("one", TodoStatus::Completed),
                item("two", TodoStatus::Completed),
            ],
        )
        .unwrap();
    assert!(store.get("s").is_empty());
}

#[test]
fn lists_are_isolated_by_key() {
    let store = TodoStore::new();
    store
        .replace("agent-a", vec![item("a", TodoStatus::Pending)])
        .unwrap();
    store
        .replace("agent-b", vec![item("b", TodoStatus::Pending)])
        .unwrap();
    assert_eq!(store.get("agent-a")[0].content, "a");
    assert_eq!(store.get("agent-b")[0].content, "b");
    store.clear("agent-a");
    assert!(store.get("agent-a").is_empty());
    assert_eq!(store.get("agent-b").len(), 1);
}
