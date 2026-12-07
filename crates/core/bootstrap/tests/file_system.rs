use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use configuration_and_feature_flags_contracts::Profile;
use core_bootstrap::LocalService;
use core_contracts::CancellationToken;
use fs_contracts::{FsErrorCode, FsMutationGuard, FsWriteIntent, FsWriteOperation};
use std::{future::ready, path::Path};

/// SDV for Core startup, the mounted Cordis service, and shutdown.
/// # Brief
/// Open Core with a Profile, perform conditional writes on disk, and retire the handle.
#[tokio::test]
async fn startup_profile_mounts_local_file_service_until_shutdown() {
    let workspace = tempfile::tempdir().unwrap();
    let service_data = tempfile::tempdir().unwrap();
    let root = serde_json::to_string(workspace.path()).unwrap();
    let profile = Profile::from_yaml(
        "filesystem profile",
        &format!("fs:\n  cwd: {root}\n  max_text_bytes: 6\n  diff_basis_max_bytes: 6\n"),
    )
    .unwrap();
    let service = LocalService::open_with_profile(
        &service_data.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-test-token",
        &profile,
    )
    .await
    .unwrap();
    let files = service.file_system().expect("Core mounted codeagent.fs");
    let signal = CancellationToken::new();
    let path = Path::new("note.txt");
    let target = files.resolve(path, None, &signal).await.unwrap();

    assert!(files.stat(&target, &signal).await.unwrap().is_none());
    let created = files
        .write_text(&target, "before", FsWriteIntent::CreateIfAbsent, &signal)
        .await
        .unwrap();
    assert_eq!(created.operation, FsWriteOperation::Create);
    let read = files.read_text(&target, &signal).await.unwrap();
    assert_eq!(read.text, "before");
    assert_eq!(created.version, Some(read.version.clone()));

    let intent = FsWriteIntent::ReplaceIfVersion {
        version: read.version,
    };
    let updated = files
        .write_text(&target, "after", intent.clone(), &signal)
        .await
        .unwrap();
    assert_eq!(updated.operation, FsWriteOperation::Update);
    assert_eq!(updated.before, None); // The old file is exactly at the exclusive diff limit.
    assert_eq!(updated.after, "after");
    assert_eq!(
        files
            .write_text(&target, "stale", intent, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::StaleVersion
    );
    assert_eq!(
        files.read_bytes(&target, 5, &signal).await.unwrap(),
        b"after"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join(path)).unwrap(),
        "after"
    );

    let root = files.resolve(Path::new("."), None, &signal).await.unwrap();
    let items = files.list_dir(&root, &signal).await.unwrap();
    assert_eq!(items.len(), 1);
    let child = &items[0];
    assert_eq!(child.name, path.as_os_str());
    assert_eq!(child.target.key(), target.key());
    let guard = FsMutationGuard::IfVersion(child.version.clone().unwrap());
    let removed = files
        .delete_file(&child.target, guard, &signal)
        .await
        .unwrap();
    assert_eq!(removed.before.as_deref(), Some("after"));
    assert!(!workspace.path().join(path).exists());

    service.serve_until(ready(())).await.unwrap();
    assert_eq!(
        files.read_text(&target, &signal).await.unwrap_err().code,
        FsErrorCode::Unavailable
    );
}
