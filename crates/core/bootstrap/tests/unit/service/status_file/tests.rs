use super::*;

#[test]
fn state_transitions_preserve_last_successful_start() {
    let dir = tempfile::tempdir().unwrap();
    let status = StatusFile::new(dir.path());
    assert!(status.read().unwrap().is_none());

    let failed = status
        .publish_at(ReasonCode::InvalidConfiguration, 10)
        .unwrap();
    assert_eq!(failed.state, ServiceState::StartupFailed);
    assert_eq!(failed.last_successful_start, None);
    let ready = status.publish_at(ReasonCode::Ready, 20).unwrap();
    assert_eq!(ready.state, ServiceState::Ready);
    assert_eq!(ready.last_successful_start, Some(20));
    let maintenance = status
        .publish_at(ReasonCode::RecoveryRequiresAttention, 30)
        .unwrap();
    assert_eq!(maintenance.state, ServiceState::Maintenance);
    assert_eq!(maintenance.last_successful_start, Some(20));
    let stopped = status.publish_at(ReasonCode::Stopped, 40).unwrap();
    assert_eq!(stopped.state, ServiceState::Stopped);
    assert_eq!(stopped.last_successful_start, Some(20));
    assert_eq!(status.read().unwrap(), Some(stopped));
}

#[test]
fn operator_maintenance_file_keeps_the_previous_start_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let status = StatusFile::new(dir.path());
    status.publish_at(ReasonCode::Ready, 10).unwrap();

    let enter = serde_json::from_str(r#""operator_maintenance""#).unwrap();
    let maintained = status.publish_at(enter, 20).unwrap();
    assert_eq!(maintained.state, ServiceState::Maintenance);
    assert_eq!(maintained.occurred_at, 20);
    assert_eq!(maintained.last_successful_start, Some(10));
    assert_eq!(status.read().unwrap(), Some(maintained));

    let exit = serde_json::from_str(r#""operator_maintenance_completed""#).unwrap();
    let completed = status.publish_at(exit, 30).unwrap();
    assert_eq!(completed.state, ServiceState::Ready);
    assert_eq!(completed.occurred_at, 30);
    assert_eq!(completed.last_successful_start, Some(10));
    assert_eq!(status.read().unwrap(), Some(completed));

    let restarted = status.publish_at(ReasonCode::Ready, 40).unwrap();
    assert_eq!(restarted.last_successful_start, Some(40));
    assert_eq!(status.read().unwrap(), Some(restarted));
}

#[test]
fn mounting_update_routes_restores_history_or_clears_a_premature_ready_record() {
    let dir = tempfile::tempdir().unwrap();
    let status = StatusFile::new(dir.path());

    // 首次启动没有历史。路由挂载失败后不能沿用提前写入的成功启动时间。
    status.publish_at(ReasonCode::Ready, 20).unwrap();
    status.clear().unwrap();
    assert!(status.read().unwrap().is_none());
    let failed = status
        .publish_at(ReasonCode::RuntimeUnavailable, 30)
        .unwrap();
    assert_eq!(failed.last_successful_start, None);
    status.clear().unwrap();
    assert!(status.read().unwrap().is_none());

    // 已有历史时恢复原记录，挂载失败后仍保留原来的成功启动时间。
    let history = status.publish_at(ReasonCode::Ready, 40).unwrap();
    status
        .publish_at(ReasonCode::RecoveryRequiresAttention, 50)
        .unwrap();
    status.restore(&history).unwrap();
    assert_eq!(status.read().unwrap(), Some(history));
    let failed = status
        .publish_at(ReasonCode::RuntimeUnavailable, 60)
        .unwrap();
    assert_eq!(failed.last_successful_start, Some(40));
}

#[test]
fn calendar_status_preserves_the_exact_version_and_start_time() {
    let dir = tempfile::tempdir().unwrap();
    let status = StatusFile::new(dir.path());
    status.publish_at(ReasonCode::Ready, 20).unwrap();
    let path = dir.path().join(STATUS_NAME);
    let mut document: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    document["server_version"] = "1.2605.04.01".into();
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();

    assert_eq!(
        status.read().unwrap().unwrap().server_version,
        "1.2605.04.01"
    );
    let stopped = status.publish_at(ReasonCode::Stopped, 30).unwrap();
    assert_eq!(stopped.last_successful_start, Some(20));

    document["server_version"] = "../1.2605.04.01".into();
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    assert_eq!(
        status.read().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn unavailable_builtin_persistence_has_a_dedicated_maintenance_status() {
    let dir = tempfile::tempdir().unwrap();
    let status = StatusFile::new(dir.path());
    status.publish_at(ReasonCode::Ready, 10).unwrap();
    let reason = serde_json::from_str(r#""builtin_persistence_unavailable""#).unwrap();
    let blocked = status.publish_at(reason, 20).unwrap();
    assert_eq!(blocked.state, ServiceState::Maintenance);
    assert_eq!(blocked.last_successful_start, Some(10));
    assert!(blocked.remediation.contains("builtin-persistence status"));
    assert_eq!(status.read().unwrap(), Some(blocked));
}

#[test]
fn publishes_fixed_reason_codes_and_redacted_remediation() {
    let dir = tempfile::tempdir().unwrap();
    let status = StatusFile::new(dir.path());
    status
        .publish_at(ReasonCode::InvalidCredential, 20)
        .unwrap();
    let raw = fs::read(dir.path().join("service-status.json")).unwrap();
    let document: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(document["reason_code"], "invalid_credential");
    assert_eq!(document["state"], "StartupFailed");
    assert_eq!(document["occurred_at"], 20);
    assert_eq!(document["server_version"], crate::PRODUCT_VERSION);
    assert_eq!(
        document["remediation"],
        ReasonCode::InvalidCredential.remediation()
    );
    assert!(document.get("error").is_none());
}

#[test]
fn ignores_untrusted_remediation_in_an_existing_record() {
    let dir = tempfile::tempdir().unwrap();
    let status = StatusFile::new(dir.path());
    let before = status.publish_at(ReasonCode::Ready, 20).unwrap();
    let path = dir.path().join(STATUS_NAME);
    let mut document: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    document["remediation"] = "untrusted text from a prior producer".into();
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    assert_eq!(status.read().unwrap(), Some(before));

    document["reason_code"] = "runtime_unavailable".into();
    document["remediation"] = "another untrusted reason".into();
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    assert_eq!(
        status.read().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let replacement = status.publish_at(ReasonCode::Stopped, 40).unwrap();
    assert_eq!(replacement.last_successful_start, None);
    assert_eq!(status.read().unwrap(), Some(replacement));
}

#[test]
fn reader_never_observes_partial_publication() {
    let dir = tempfile::tempdir().unwrap();
    let status = StatusFile::new(dir.path());
    status.publish_at(ReasonCode::Ready, 10).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for timestamp in 11..26 {
                status.publish_at(ReasonCode::Stopped, timestamp).unwrap();
            }
        });
        for _ in 0..60 {
            let record = status.read().unwrap().unwrap();
            assert_eq!(record.last_successful_start, Some(10));
            assert!(matches!(
                record.state,
                ServiceState::Ready | ServiceState::Stopped
            ));
        }
    });
}

#[cfg(windows)]
#[test]
fn persistent_replacement_denial_preserves_the_previous_status() {
    use std::os::windows::fs::OpenOptionsExt;

    const SHARE_READ_AND_WRITE: u32 = 0x0000_0001 | 0x0000_0002;
    let dir = tempfile::tempdir().unwrap();
    let status = StatusFile::new(dir.path());
    let previous = status.publish_at(ReasonCode::Ready, 10).unwrap();
    let retained = fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_AND_WRITE)
        .open(dir.path().join(STATUS_NAME))
        .unwrap();

    let error = status.publish_at(ReasonCode::Ready, 20).unwrap_err();
    assert!(matches!(error.raw_os_error(), Some(5 | 32 | 33)));
    drop(retained);
    assert_eq!(status.read().unwrap(), Some(previous));
}

#[cfg(unix)]
#[test]
fn atomically_replaces_unsafe_symlink_with_owner_only_file() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("never-overwrite-this");
    fs::write(&target, b"untouched").unwrap();
    let path = dir.path().join("service-status.json");
    symlink(&target, &path).unwrap();
    let status = StatusFile::new(dir.path());
    assert_eq!(
        status.read().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    status.publish_at(ReasonCode::Ready, 1).unwrap();
    assert_eq!(fs::read(target).unwrap(), b"untouched");
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
