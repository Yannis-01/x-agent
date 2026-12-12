//! Tool-level behaviour that does not need a runtime: hook blocking, edge
//! failures, and the update diff.

use super::{HookOutcome, TaskHooks, TaskUpdateInput};
use serde_json::json;
use task_list_contracts::{OwnerChange, TaskRecord, TaskStatus};

/// A pipeline that blocks with the given errors for every event.
struct Blocking(Vec<String>);

impl TaskHooks for Blocking {
    fn created<'a>(
        &'a self,
        _session: &'a str,
        _task: &'a TaskRecord,
        _agent: Option<&'a str>,
    ) -> super::HookFuture<'a> {
        let errors = self.0.clone();
        Box::pin(async move {
            HookOutcome {
                blocking_errors: errors,
            }
        })
    }

    fn completed<'a>(
        &'a self,
        _session: &'a str,
        _task: &'a TaskRecord,
        _agent: Option<&'a str>,
    ) -> super::HookFuture<'a> {
        let errors = self.0.clone();
        Box::pin(async move {
            HookOutcome {
                blocking_errors: errors,
            }
        })
    }
}

#[test]
fn a_blocking_hook_reports_the_errors() {
    let hooks = Blocking(vec!["tests not run".to_owned()]);
    let task = TaskRecord {
        id: "1".to_owned(),
        subject: "s".to_owned(),
        description: String::new(),
        active_form: None,
        owner: None,
        created_by: None,
        status: TaskStatus::Pending,
        blocks: Vec::new(),
        blocked_by: Vec::new(),
        metadata: Default::default(),
    };
    let outcome = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(hooks.created("s", &task, None));
    assert_eq!(outcome.blocking_errors, vec!["tests not run"]);
}

#[test]
fn update_diff_reports_only_changed_fields() {
    let existing = TaskRecord {
        id: "1".to_owned(),
        subject: "old".to_owned(),
        description: "same".to_owned(),
        active_form: None,
        owner: Some("agent".to_owned()),
        created_by: None,
        status: TaskStatus::Pending,
        blocks: Vec::new(),
        blocked_by: Vec::new(),
        metadata: Default::default(),
    };
    let input: TaskUpdateInput = serde_json::from_value(json!({
        "taskId": "1",
        "subject": "new",
        "description": "same",
        "clearOwner": true
    }))
    .unwrap();
    let (update, fields) = input.changes(&existing);
    assert_eq!(update.subject.as_deref(), Some("new"));
    assert!(update.description.is_none());
    assert_eq!(update.owner, Some(OwnerChange::Clear));
    assert_eq!(fields, vec!["subject", "owner"]);
}

#[test]
fn clear_owner_and_owner_are_mutually_exclusive() {
    let input: TaskUpdateInput = serde_json::from_value(json!({
        "taskId": "1",
        "owner": "a",
        "clearOwner": true
    }))
    .unwrap();
    assert!(input.validate().is_err());
}

#[test]
fn edges_pair_the_field_they_change() {
    let input: TaskUpdateInput = serde_json::from_value(json!({
        "taskId": "2",
        "addBlocks": ["3"],
        "addBlockedBy": ["1"]
    }))
    .unwrap();
    assert_eq!(
        input.edges("2"),
        vec![
            ("2".to_owned(), "3".to_owned(), "blocks"),
            ("1".to_owned(), "2".to_owned(), "blockedBy"),
        ]
    );
}
