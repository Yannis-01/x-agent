use codeagent_plugin_updates_and_operations::shared_host::{HostOperation, routes, status};
use std::{fs, io, time::Duration};

#[test]
fn web_start_contract_matches_the_terminal_entry_point() {
    assert_eq!(routes::web_start().unwrap(), "/api/v2/web/start");
}

/// SDV: Inspection must preserve an absent state root.
#[test]
fn sdv_inspecting_an_absent_host_does_not_create_state() {
    let root = tempfile::tempdir().unwrap();
    let absent = root.path().join("absent");
    let state = status(&absent).unwrap();
    assert!(!state.running);
    assert!(state.control.desired_running);
    assert!(!absent.exists());
}

/// SDV: A persistent stop cannot be cleared by automatic discovery.
#[test]
fn sdv_stop_survives_reopen_and_only_explicit_start_clears_it() {
    let root = tempfile::tempdir().unwrap();
    let revision = {
        let mut operation = HostOperation::acquire(root.path(), Duration::ZERO).unwrap();
        operation.set_running(false, Some(0)).unwrap();
        operation.control().revision
    };
    let mut operation = HostOperation::acquire(root.path(), Duration::ZERO).unwrap();
    assert_eq!(
        operation.require_running().unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        operation.set_running(true, Some(0)).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    operation.set_running(true, Some(revision)).unwrap();
    operation.require_running().unwrap();
}

/// SDV: Competing coordinators cannot overlap their control changes.
#[test]
fn sdv_operation_lock_serializes_competing_launchers() {
    let root = tempfile::tempdir().unwrap();
    let owner = HostOperation::acquire(root.path(), Duration::ZERO).unwrap();
    assert!(
        matches!(HostOperation::acquire(root.path(), Duration::from_millis(30)), Err(error) if error.kind() == io::ErrorKind::TimedOut)
    );
    drop(owner);
    assert!(HostOperation::acquire(root.path(), Duration::ZERO).is_ok());
}

/// SDV: Reconnection preserves the original browser origin.
#[test]
fn sdv_endpoint_is_stable_and_cannot_move_during_a_reconnect() {
    let root = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:12345".parse().unwrap();
    {
        let mut operation = HostOperation::acquire(root.path(), Duration::ZERO).unwrap();
        operation.bind_endpoint(address).unwrap();
    }
    let mut operation = HostOperation::acquire(root.path(), Duration::ZERO).unwrap();
    assert_eq!(operation.control().endpoint, Some(address));
    operation.bind_endpoint(address).unwrap();
    assert!(
        operation
            .bind_endpoint("127.0.0.1:23456".parse().unwrap())
            .is_err()
    );
}

/// SDV: A draining owner can coexist with a committed stop intent.
#[test]
fn sdv_live_owner_is_distinct_from_durable_running_intent() {
    let root = tempfile::tempdir().unwrap();
    let owner = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(root.path().join("service.lock"))
        .unwrap();
    owner.lock().unwrap();
    let mut operation = HostOperation::acquire(root.path(), Duration::ZERO).unwrap();
    operation.set_running(false, None).unwrap();
    let state = status(root.path()).unwrap();
    assert!(state.running);
    assert!(!state.control.desired_running);
    drop(owner);
    assert!(!status(root.path()).unwrap().running);
}

/// SDV: Corrupt and unsupported control records cannot authorize startup.
#[test]
fn sdv_damaged_or_future_control_records_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    for content in [
        "{",
        "{\"format_version\":2,\"revision\":0,\"desired_running\":true,\"endpoint\":null}",
        "{\"format_version\":1,\"revision\":0,\"desired_running\":true,\"endpoint\":\"192.0.2.1:80\"}",
    ] {
        fs::write(root.path().join("host-control.json"), content).unwrap();
        assert!(status(root.path()).is_err());
        assert!(HostOperation::acquire(root.path(), Duration::ZERO).is_err());
    }
}

/// SDV: Legacy stop survives the format transition; a damaged new record wins over fallback.
#[test]
fn sdv_migrate_legacy_stop_only_on_explicit_intent() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("host-control.json"),
        br#"{"format_version":1,"revision":4,"desired_running":false,"endpoint":null}"#,
    )
    .unwrap();
    let path = root.path().join("lifecycle.json");
    assert!(!status(root.path()).unwrap().control.desired_running);
    assert!(!path.exists());
    let mut op = HostOperation::acquire(root.path(), Duration::ZERO).unwrap();
    op.set_running(true, Some(4)).unwrap();
    assert!(status(root.path()).unwrap().control.desired_running);
    op.set_running(false, Some(5)).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(record["stop_reason"], "UserStop");
    assert_eq!(record["lifecycle_revision"], 6);
    fs::write(path, br#"{"schema_version":1,"lifecycle_revision":6,"desired_running":true,"stop_reason":"UserStop","endpoint":null}"#).unwrap();
    assert!(status(root.path()).is_err());
}
