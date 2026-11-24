//! 校验维护代次、幂等键以及侧车与数据源隔离的边界。

use super::*;

#[test]
fn readiness_ends_the_incident_and_preserves_its_confirmation_audit() {
    let data = tempfile::tempdir().unwrap();
    let directory = data.path();
    let lease = Arc::new(super::super::lock_data_dir(directory).unwrap());
    let first = MaintenanceNotice::open(directory, true, lease.clone())
        .unwrap()
        .unwrap();
    let item = first.pending().unwrap().unwrap();
    first
        .acknowledge(
            &item.notification_id,
            &item.event_id,
            item.resource_version,
            "request",
            "key",
        )
        .unwrap();
    drop(first);

    assert!(
        MaintenanceNotice::open(directory, false, lease.clone())
            .unwrap()
            .is_none()
    );
    let history = read(&directory.join(NAME)).unwrap().unwrap();
    assert!(history.active.is_none());
    assert_eq!(history.history.len(), 1);
    assert_eq!(history.history[0].event_id(), item.event_id);
    let confirmation = history.history[0].confirmation.as_ref().unwrap();
    assert_eq!(confirmation.subject_id, SUBJECT);
    assert_eq!(confirmation.request_digest, digest("request"));

    let new = MaintenanceNotice::open(directory, true, lease)
        .unwrap()
        .unwrap();
    let new_item = new.pending().unwrap().unwrap();
    assert_ne!(new_item.event_id, item.event_id);
    assert!(matches!(
        new.acknowledge(
            &new_item.notification_id,
            &new_item.event_id,
            new_item.resource_version,
            "request-2",
            "key"
        ),
        Err(AcknowledgeError::Conflict)
    ));
    assert!(matches!(
        new.acknowledge(
            &item.notification_id,
            &item.event_id,
            item.resource_version,
            "request",
            "key"
        ),
        Err(AcknowledgeError::NotFound)
    ));
}

#[test]
fn a_runtime_primary_fault_supersedes_a_stale_startup_notice() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path();
    let lease = Arc::new(super::super::lock_data_dir(root).unwrap());
    let startup = MaintenanceNotice::open(root, true, lease.clone())
        .unwrap()
        .unwrap()
        .pending()
        .unwrap()
        .unwrap();
    assert_eq!(startup.severity, "warning");

    let first_id = MaintenanceNotice::allocate_generation().unwrap();
    let first = MaintenanceNotice::open_primary_fault(root, lease.clone(), &first_id).unwrap();
    let fault = first.pending().unwrap().unwrap();
    assert_eq!(fault.severity, "p1");
    assert_ne!(fault.event_id, startup.event_id);
    drop(first);

    let reopened = MaintenanceNotice::open_primary_fault(root, lease.clone(), &first_id).unwrap();
    assert_eq!(
        reopened.pending().unwrap().unwrap().event_id,
        fault.event_id
    );
    let restart = MaintenanceNotice::open(root, true, lease.clone())
        .unwrap()
        .unwrap();
    assert_eq!(restart.pending().unwrap().unwrap().event_id, fault.event_id);
    restart
        .acknowledge(
            &fault.notification_id,
            &fault.event_id,
            fault.resource_version,
            "req",
            "key",
        )
        .unwrap();
    assert!(restart.pending().unwrap().is_none());
    let next_id = MaintenanceNotice::allocate_generation().unwrap();
    let next = MaintenanceNotice::open_primary_fault(root, lease, &next_id).unwrap();
    let next_fault = next.pending().unwrap().unwrap();
    assert_ne!(next_fault.event_id, fault.event_id);
    let history = read(&root.join(NAME)).unwrap().unwrap().history;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].event_id(), fault.event_id);
}

#[test]
fn an_invalid_ledger_is_preserved() {
    let data = tempfile::tempdir().unwrap();
    let directory = data.path();
    let lease = Arc::new(super::super::lock_data_dir(directory).unwrap());
    let path = directory.join(NAME);
    write_private_file(&path, ".fixture-", b"invalid contents").unwrap();
    let status = MaintenanceNotice::open(directory, true, lease);
    assert!(matches!(status, Err(error) if error.kind() == io::ErrorKind::InvalidData));
    assert_eq!(fs::read(path).unwrap(), b"invalid contents\n");
}
