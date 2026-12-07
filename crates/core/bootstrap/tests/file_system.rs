use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use configuration_and_feature_flags_contracts::Profile;
use core_bootstrap::LocalService;
use core_contracts::CancellationToken;
use fs_contracts::{
    FileSystemService, FsEditRequest, FsErrorCode, FsMoveOptions, FsMoveSourceStatus,
    FsMutationGuard, FsPatchHunk, FsPathType, FsTarget, FsTextStream, FsVersion, FsWriteIntent,
    FsWriteOperation,
};
use futures_util::{StreamExt, TryStreamExt};
use std::{future::ready, path::Path, sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

async fn edit_then_patch(
    files: &FileSystemService,
    target: &FsTarget,
    version: FsVersion,
    signal: &CancellationToken,
) -> FsVersion {
    let edited = files
        .edit_text(
            target,
            &FsEditRequest {
                old_string: "after".into(),
                new_string: "edit".into(),
                replace_all: false,
            },
            FsMutationGuard::IfVersion(version),
            signal,
        )
        .await
        .unwrap();
    assert_eq!(
        (edited.before.as_str(), edited.after.as_str()),
        ("after", "edit")
    );
    assert_eq!(edited.replacements, 1);
    let patched = files
        .patch_text(
            target,
            &[FsPatchHunk {
                line_number: 1,
                context: None,
                old_lines: vec!["edit".into()],
                new_lines: vec!["月".into()],
                is_end_of_file: true,
            }],
            FsMutationGuard::IfVersion(edited.version.unwrap()),
            signal,
        )
        .await
        .unwrap();
    assert_eq!(
        (patched.before.as_str(), patched.after.as_str()),
        ("edit", "月\n")
    );
    patched.version.unwrap()
}

fn assert_moved_file_paths(files: &FileSystemService, target: &FsTarget, host_path: &Path) {
    let process_path = files.process_path(target);
    assert_eq!(
        files.process_path_from_host_path(host_path).as_ref(),
        Some(&process_path)
    );
    assert_eq!(std::fs::read(process_path).unwrap(), "月\n".as_bytes());
    let url = files.file_url(target).unwrap();
    assert!(url.as_str().ends_with("/moved%20note.txt"));
    assert_eq!(
        url.to_file_path().unwrap().canonicalize().unwrap(),
        host_path
    );
}

async fn stream_above_profile_limit(
    files: &FileSystemService,
    workspace: &Path,
    signal: &CancellationToken,
) -> FsTextStream {
    let body = "A月🌊z";
    std::fs::write(workspace.join("large.txt"), body).unwrap();
    let target = files
        .resolve(Path::new("large.txt"), None, signal)
        .await
        .unwrap();
    assert_eq!(
        files.read_text(&target, signal).await.unwrap_err().code,
        FsErrorCode::TooLarge
    );
    assert_eq!(
        files.read_bytes(&target, 6, signal).await.unwrap_err().code,
        FsErrorCode::TooLarge
    );
    assert_eq!(
        files.read_byte_range(&target, 4, 4, signal).await.unwrap(),
        "🌊".as_bytes()
    );
    let text = files
        .stream_text(&target, signal)
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap()
        .concat();
    assert_eq!(text, body);
    files.stream_text(&target, signal).await.unwrap()
}

/// SDV for Core startup, the mounted Cordis service, and shutdown.
/// # Brief
/// Follow versions across writes, patches, a move and a deletion through the mounted service.
/// Core shutdown must drain a live watch and an idle stream even when their handles are retained.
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
    let destination_name = Path::new("moved note.txt");
    let destination = files
        .resolve(destination_name, None, &signal)
        .await
        .unwrap();
    assert!(files.contains(&root, &destination));
    let (send, mut notifications) = mpsc::channel(1);
    let subscription = files
        .watch(
            &destination,
            Arc::new(move |event| {
                let _ = send.try_send(event);
            }),
            &signal,
        )
        .await
        .unwrap();
    let patched_version = edit_then_patch(&files, &target, updated.version.unwrap(), &signal).await;
    let moved = files
        .move_file(
            &target,
            &destination,
            &FsMoveOptions {
                source_guard: FsMutationGuard::IfVersion(patched_version),
                destination_intent: FsWriteIntent::CreateIfAbsent,
                hunks: None,
            },
            &signal,
        )
        .await
        .unwrap();
    assert_eq!(moved.source_status, FsMoveSourceStatus::Deleted);
    assert_eq!(moved.destination.operation, FsWriteOperation::Create);
    assert!(!workspace.path().join(path).exists());
    timeout(Duration::from_secs(10), notifications.recv())
        .await
        .expect("new destination should invalidate the watch")
        .unwrap()
        .unwrap();

    let host_path = workspace
        .path()
        .join(destination_name)
        .canonicalize()
        .unwrap();
    let items = files.list_dir(&root, &signal).await.unwrap();
    assert_eq!(items.len(), 1);
    let child = &items[0];
    assert_eq!(child.name, destination_name.as_os_str());
    assert_eq!(child.target.key(), destination.key());
    assert_eq!(child.version, moved.destination.version);
    let entry = files
        .lstat(destination_name, None, &signal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.kind, FsPathType::File);
    assert_eq!(child.version.as_ref(), Some(&entry.version));
    assert_moved_file_paths(&files, &child.target, &host_path);
    let guard = FsMutationGuard::IfVersion(child.version.clone().unwrap());
    let removed = files
        .delete_file(&child.target, guard, &signal)
        .await
        .unwrap();
    assert_eq!(removed.before.as_deref(), Some("月\n"));
    assert!(!host_path.exists());

    let mut idle = stream_above_profile_limit(&files, workspace.path(), &signal).await;
    timeout(Duration::from_secs(10), service.serve_until(ready(())))
        .await
        .expect("active filesystem resources must drain on Core shutdown")
        .unwrap();
    assert!(notifications.is_closed());
    subscription.close().await.unwrap();
    assert_eq!(
        idle.next().await.unwrap().unwrap_err().code,
        FsErrorCode::Unavailable
    );
    assert_eq!(
        files.read_text(&target, &signal).await.unwrap_err().code,
        FsErrorCode::Unavailable
    );
}
