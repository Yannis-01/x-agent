//! File store: id allocation, high-water mark, edges and deletion.

use crate::FileTaskList;
use std::collections::BTreeMap;
use task_list_contracts::{AddEdgeOutcome, TaskDraft, TaskList, TaskStatus, TaskUpdate};

fn draft(subject: &str) -> TaskDraft {
    TaskDraft {
        subject: subject.to_owned(),
        ..TaskDraft::default()
    }
}

fn list() -> (tempfile::TempDir, FileTaskList) {
    let dir = tempfile::tempdir().unwrap();
    let list = FileTaskList::new(dir.path());
    (dir, list)
}

#[test]
fn the_creator_is_stored_and_survives_a_owner_change() {
    let (dir, list) = list();
    let id = list
        .create(
            "s",
            TaskDraft {
                created_by: Some("agent-1".to_owned()),
                ..draft("written by agent-1")
            },
        )
        .unwrap();
    list.update(
        "s",
        &id,
        TaskUpdate {
            owner: Some(task_list_contracts::OwnerChange::Set("agent-2".to_owned())),
            ..TaskUpdate::default()
        },
    )
    .unwrap();
    let record = list.get("s", &id).unwrap().unwrap();
    assert_eq!(record.created_by.as_deref(), Some("agent-1"));
    assert_eq!(record.owner.as_deref(), Some("agent-2"));
    let stored: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("s").join(format!("{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(stored["createdBy"], "agent-1", "the wire key is createdBy");
}

#[test]
fn a_record_written_before_the_creator_field_existed_still_reads() {
    let (dir, list) = list();
    std::fs::create_dir_all(dir.path().join("s")).unwrap();
    std::fs::write(
        dir.path().join("s").join("1.json"),
        serde_json::json!({
            "id": "1",
            "subject": "created before createdBy existed",
            "description": "",
            "status": "pending",
            "blocks": [],
            "blockedBy": [],
            "metadata": {}
        })
        .to_string(),
    )
    .unwrap();
    let record = list.get("s", "1").unwrap().unwrap();
    assert_eq!(record.created_by, None);
}

#[test]
fn ids_are_monotonic_and_never_reused_after_delete() {
    let (_dir, list) = list();
    let one = list.create("s", draft("one")).unwrap();
    let two = list.create("s", draft("two")).unwrap();
    assert_eq!((one.as_str(), two.as_str()), ("1", "2"));
    assert!(list.delete("s", "2").unwrap());
    let three = list.create("s", draft("three")).unwrap();
    assert_eq!(three, "3", "a deleted id must not be reused");
}

#[test]
fn a_stale_high_water_mark_does_not_reuse_a_stored_id() {
    let (_dir, list) = list();
    assert_eq!(list.create("s", draft("one")).unwrap(), "1");
    // Simulate a lost mark: the next id still comes from the stored records.
    std::fs::remove_file(list.root().join("s").join(".highwatermark")).unwrap();
    assert_eq!(list.create("s", draft("two")).unwrap(), "2");
}

#[test]
fn reads_are_fail_soft() {
    let (_dir, list) = list();
    assert!(list.get("s", "404").unwrap().is_none());
    assert!(list.get("s", "../etc").unwrap().is_none());
    assert!(list.list("missing").unwrap().is_empty());
}

#[test]
fn sessions_are_isolated() {
    let (_dir, list) = list();
    list.create("one", draft("a")).unwrap();
    list.create("two", draft("b")).unwrap();
    assert_eq!(list.list("one").unwrap().len(), 1);
    assert_eq!(list.list("two").unwrap().len(), 1);
}

#[test]
fn edges_are_added_to_both_tasks_and_cycles_are_refused() {
    let (_dir, list) = list();
    let a = list.create("s", draft("a")).unwrap();
    let b = list.create("s", draft("b")).unwrap();
    let c = list.create("s", draft("c")).unwrap();
    assert_eq!(list.add_edge("s", &a, &b).unwrap(), AddEdgeOutcome::Added);
    assert_eq!(
        list.add_edge("s", &a, &b).unwrap(),
        AddEdgeOutcome::AlreadyPresent
    );
    assert_eq!(list.add_edge("s", &b, &c).unwrap(), AddEdgeOutcome::Added);
    assert_eq!(
        list.add_edge("s", &c, &a).unwrap(),
        AddEdgeOutcome::CycleDetected
    );
    assert_eq!(
        list.add_edge("s", &a, &a).unwrap(),
        AddEdgeOutcome::SelfDependency
    );
    assert_eq!(
        list.add_edge("s", &a, "404").unwrap(),
        AddEdgeOutcome::TaskNotFound
    );
    let record = list.get("s", &a).unwrap().unwrap();
    assert_eq!(record.blocks, vec![b.clone()]);
    let record = list.get("s", &b).unwrap().unwrap();
    assert_eq!(record.blocked_by, vec![a.clone()]);
}

#[test]
fn deleting_a_task_removes_references_to_it() {
    let (_dir, list) = list();
    let a = list.create("s", draft("a")).unwrap();
    let b = list.create("s", draft("b")).unwrap();
    list.add_edge("s", &a, &b).unwrap();
    assert!(list.delete("s", &a).unwrap());
    let record = list.get("s", &b).unwrap().unwrap();
    assert!(record.blocked_by.is_empty());
    assert!(!list.delete("s", &a).unwrap());
}

#[test]
fn metadata_updates_merge_and_null_deletes() {
    let (_dir, list) = list();
    let id = list.create("s", draft("a")).unwrap();
    let mut metadata = BTreeMap::new();
    metadata.insert("kind".to_owned(), serde_json::json!("test"));
    metadata.insert("_internal".to_owned(), serde_json::json!(true));
    list.update(
        "s",
        &id,
        TaskUpdate {
            metadata: Some(metadata),
            ..TaskUpdate::default()
        },
    )
    .unwrap();
    let record = list.get("s", &id).unwrap().unwrap();
    assert!(record.is_internal());
    let mut metadata = BTreeMap::new();
    metadata.insert("_internal".to_owned(), serde_json::Value::Null);
    list.update(
        "s",
        &id,
        TaskUpdate {
            metadata: Some(metadata),
            ..TaskUpdate::default()
        },
    )
    .unwrap();
    let record = list.get("s", &id).unwrap().unwrap();
    assert!(!record.is_internal());
    assert_eq!(
        record.metadata.get("kind"),
        Some(&serde_json::json!("test"))
    );
}

#[test]
fn status_and_owner_changes_are_persisted() {
    let (_dir, list) = list();
    let id = list.create("s", draft("a")).unwrap();
    let record = list
        .update(
            "s",
            &id,
            TaskUpdate {
                status: Some(TaskStatus::InProgress),
                owner: Some(task_list_contracts::OwnerChange::Set("agent".to_owned())),
                ..TaskUpdate::default()
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(record.status, TaskStatus::InProgress);
    assert_eq!(record.owner.as_deref(), Some("agent"));
}
