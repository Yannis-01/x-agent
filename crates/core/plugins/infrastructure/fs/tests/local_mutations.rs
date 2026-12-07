use codeagent_plugin_fs::{Factory, FileSystemConfig, FileSystemPlugin};
use cordis_plugin_sdk::Runtime;
use core_contracts::CancellationToken;
use fs_contracts::{
    FileSystemService, FsEditRequest, FsErrorCode, FsMoveOptions, FsMoveSourceStatus,
    FsMutationGuard, FsPatchHunk, FsWriteIntent, FsWriteOperation,
};
use std::path::Path;

fn hunk(old: &str, new: &str) -> FsPatchHunk {
    FsPatchHunk {
        line_number: 2,
        context: None,
        old_lines: vec![old.into()],
        new_lines: vec![new.into()],
        is_end_of_file: false,
    }
}

/// # Brief
/// Check conditional edits, full-file diff limits, and binary file deletion through Cordis.
#[tokio::test]
async fn local_changes_guard_the_observed_version_and_return_storage_results() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let mut config = FileSystemConfig::new(root.path());
    config.max_text_bytes = 64;
    config.diff_basis_max_bytes = 8;
    let activation = Factory
        .activate(&ctx, FileSystemPlugin, config)
        .await
        .unwrap();
    let files = ctx.get::<FileSystemService>().unwrap();
    files
        .call_async(|files, _| async move {
            let s = CancellationToken::new();
            let path = files.resolve(Path::new("sub/f"), None, &s).await.unwrap();
            let created = files
                .write_text(&path, "a\r\nb", FsWriteIntent::Unconditional, &s)
                .await
                .unwrap();
            assert_eq!(created.operation, FsWriteOperation::Create);
            assert_eq!(created.before, None);
            assert_eq!(created.after, "a\nb");
            let version = created.version.unwrap();
            let edit = FsEditRequest {
                old_string: "a\nb".into(),
                new_string: "x\ny".into(),
                replace_all: false,
            };
            let updated = files
                .edit_text(
                    &path,
                    &edit,
                    FsMutationGuard::IfVersion(version.clone()),
                    &s,
                )
                .await
                .unwrap();
            assert_eq!(
                (
                    updated.before.as_str(),
                    updated.after.as_str(),
                    updated.replacements
                ),
                ("a\nb", "x\ny", 1)
            );
            assert_eq!(files.read_bytes(&path, 64, &s).await.unwrap(), b"x\r\ny");
            assert_eq!(
                files
                    .edit_text(
                        &path,
                        &edit,
                        FsMutationGuard::IfVersion(version.clone()),
                        &s
                    )
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::StaleVersion
            );
            assert_eq!(
                files
                    .delete_file(&path, FsMutationGuard::IfVersion(version), &s)
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::StaleVersion
            );
            let current = files
                .write_text(&path, "size=8!!", FsWriteIntent::Unconditional, &s)
                .await
                .unwrap();
            assert_eq!(current.before, None);
            let oversized = "x".repeat(65);
            let result = files
                .write_text(&path, &oversized, FsWriteIntent::Unconditional, &s)
                .await
                .unwrap();
            assert_eq!(result.after, oversized);
            assert_eq!(
                files.read_text(&path, &s).await.unwrap_err().code,
                FsErrorCode::TooLarge
            );
            assert_eq!(
                files
                    .delete_file(&path, FsMutationGuard::Any, &s)
                    .await
                    .unwrap()
                    .before,
                None
            );
            assert_eq!(
                files
                    .delete_file(&path, FsMutationGuard::Any, &s)
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::StaleVersion
            );
        })
        .await
        .unwrap();
    std::fs::write(root.path().join("bin"), [0, 4, 255]).unwrap();
    files
        .call_async(|files, _| async move {
            let s = CancellationToken::new();
            let bin = files.resolve(Path::new("bin"), None, &s).await.unwrap();
            assert_eq!(
                files
                    .delete_file(&bin, FsMutationGuard::Any, &s)
                    .await
                    .unwrap()
                    .before,
                None
            );
            let dir = files.resolve(Path::new("sub"), None, &s).await.unwrap();
            assert_eq!(
                files
                    .delete_file(&dir, FsMutationGuard::Any, &s)
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::NotRegularFile
            );
        })
        .await
        .unwrap();
    assert!(!root.path().join("bin").exists());
    activation.deactivate().await.unwrap();
}

/// # Brief
/// Apply complete ordered patches, preserve untouched line endings, and move with independent guards.
#[tokio::test]
async fn patch_and_move_publish_only_the_complete_guarded_destination() {
    let root = tempfile::tempdir().unwrap();
    let raw = "keep\nanchor\r\nold\r\ntail\n";
    std::fs::write(root.path().join("src"), raw).unwrap();
    std::fs::write(root.path().join("dst"), "prior").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, FileSystemPlugin, FileSystemConfig::new(root.path()))
        .await
        .unwrap();
    ctx.get::<FileSystemService>()
        .unwrap()
        .call_async(|files, _| async move {
            let s = CancellationToken::new();
            let source = files.resolve(Path::new("src"), None, &s).await.unwrap();
            let dst = files.resolve(Path::new("dst"), None, &s).await.unwrap();
            let src_version = files.stat(&source, &s).await.unwrap().unwrap().version;
            let dst_version = files.stat(&dst, &s).await.unwrap().unwrap().version;
            let mut first = hunk("old", "new");
            first.context = Some("anchor".into());
            assert_eq!(
                files
                    .patch_text(
                        &source,
                        &[first.clone(), hunk("missing", "err")],
                        FsMutationGuard::Any,
                        &s
                    )
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::PatchMismatch
            );
            assert_eq!(files.read_text(&source, &s).await.unwrap().text, raw);
            let mut options = FsMoveOptions {
                source_guard: FsMutationGuard::IfVersion(src_version),
                destination_intent: FsWriteIntent::CreateIfAbsent,
                hunks: Some(vec![first]),
            };
            assert_eq!(
                files
                    .move_file(&source, &source, &options, &s)
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::SameTarget
            );
            assert_eq!(
                files
                    .move_file(&source, &dst, &options, &s)
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::AlreadyExists
            );
            assert_eq!(files.read_text(&dst, &s).await.unwrap().text, "prior");
            options.destination_intent = FsWriteIntent::ReplaceIfVersion {
                version: dst_version,
            };
            let stopped = CancellationToken::new();
            stopped.cancel();
            assert_eq!(
                files
                    .move_file(&source, &dst, &options, &stopped)
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::Aborted
            );
            let outcome = files.move_file(&source, &dst, &options, &s).await.unwrap();
            assert_eq!(outcome.destination.operation, FsWriteOperation::Update);
            assert_eq!(outcome.source_status, FsMoveSourceStatus::Deleted);
            assert_eq!(outcome.destination.before.as_deref(), Some("prior"));
            assert_eq!(outcome.source_before, Some(raw.replace("\r\n", "\n")));
            assert_eq!(
                files.read_text(&dst, &s).await.unwrap().text,
                "keep\nanchor\r\nnew\r\ntail\n"
            );
            assert!(files.stat(&source, &s).await.unwrap().is_none());
        })
        .await
        .unwrap();
    activation.deactivate().await.unwrap();
}

#[cfg(unix)]
/// # Brief
/// A move must return its published destination even if the host denies removal of the source.
#[tokio::test]
async fn move_receipt_reports_the_hosts_actual_source_cleanup() {
    use std::{fs, io, os::unix::fs::PermissionsExt};

    let workspace = tempfile::tempdir().unwrap();
    let parent = workspace.path().join("locked");
    let source_path = parent.join("source");
    let probe = parent.join("probe");
    let destination_path = workspace.path().join("result");
    fs::create_dir(&parent).unwrap();
    fs::write(&source_path, "data").unwrap();
    fs::write(&probe, "").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::new(workspace.path()),
        )
        .await
        .unwrap();
    ctx.get::<FileSystemService>()
        .unwrap()
        .call_async(|files, _| async move {
            let signal = CancellationToken::new();
            let source = files.resolve(&source_path, None, &signal).await.unwrap();
            let destination = files
                .resolve(&destination_path, None, &signal)
                .await
                .unwrap();
            let version = files.stat(&source, &signal).await.unwrap().unwrap().version;
            let options = FsMoveOptions {
                source_guard: FsMutationGuard::IfVersion(version),
                destination_intent: FsWriteIntent::CreateIfAbsent,
                hunks: None,
            };
            let permissions = fs::metadata(&parent).unwrap().permissions();
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).unwrap();
            // Effective privileges can override the read-only mode, e.g. in a root CI container.
            let probe_result = fs::remove_file(probe);
            let moved = files
                .move_file(&source, &destination, &options, &signal)
                .await;
            fs::set_permissions(&parent, permissions).unwrap();
            let receipt = moved.unwrap();
            assert_eq!(receipt.destination.operation, FsWriteOperation::Create);
            assert_eq!(receipt.destination.after, "data");
            let published = files.read_text(&destination, &signal).await.unwrap();
            assert_eq!(receipt.destination.version, Some(published.version));
            assert_eq!(fs::read(destination_path).unwrap(), b"data");
            match probe_result {
                Err(error) => {
                    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                    assert!(matches!(
                        receipt.source_status,
                        FsMoveSourceStatus::RemovalFailed {
                            code: FsErrorCode::PermissionDenied,
                            ..
                        }
                    ));
                    assert_eq!(fs::read(source_path).unwrap(), b"data");
                }
                Ok(()) => {
                    assert_eq!(receipt.source_status, FsMoveSourceStatus::Deleted);
                    assert!(!source_path.exists());
                }
            }
        })
        .await
        .unwrap();
    activation.deactivate().await.unwrap();
}

/// # Brief
/// Concurrent opposite-direction moves share one lock order and complete without deadlock.
#[tokio::test]
async fn opposite_moves_use_the_same_lock_order() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a"), "A").unwrap();
    std::fs::write(root.path().join("b"), "B").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, FileSystemPlugin, FileSystemConfig::new(root.path()))
        .await
        .unwrap();
    ctx.get::<FileSystemService>()
        .unwrap()
        .call_async(|files, _| async move {
            let s = CancellationToken::new();
            let a = files.resolve(Path::new("a"), None, &s).await.unwrap();
            let b = files.resolve(Path::new("b"), None, &s).await.unwrap();
            let options = FsMoveOptions {
                source_guard: FsMutationGuard::Any,
                destination_intent: FsWriteIntent::Unconditional,
                hunks: None,
            };
            let (ab, ba) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(
                    files.move_file(&a, &b, &options, &s),
                    files.move_file(&b, &a, &options, &s)
                )
            })
            .await
            .expect("both moves must complete");
            assert_eq!(ab.unwrap().source_status, FsMoveSourceStatus::Deleted);
            assert_eq!(ba.unwrap().source_status, FsMoveSourceStatus::Deleted);
            assert_ne!(
                files.stat(&a, &s).await.unwrap().is_some(),
                files.stat(&b, &s).await.unwrap().is_some()
            );
        })
        .await
        .unwrap();
    activation.deactivate().await.unwrap();
}

#[cfg(unix)]
/// # Brief
/// File operations through a resolved symlink act on its ordinary referent; moving preserves mode.
#[tokio::test]
async fn aliases_of_a_file_use_its_physical_target() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("actual");
    std::fs::write(&path, "unix").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o740)).unwrap();
    symlink(&path, root.path().join("alias")).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, FileSystemPlugin, FileSystemConfig::new(root.path()))
        .await
        .unwrap();
    let files = ctx.get::<FileSystemService>().unwrap();
    files
        .call_async(|files, _| async move {
            let s = CancellationToken::new();
            let alias = files.resolve(Path::new("alias"), None, &s).await.unwrap();
            let dest = files.resolve(Path::new("new"), None, &s).await.unwrap();
            let opts = FsMoveOptions {
                source_guard: FsMutationGuard::Any,
                destination_intent: FsWriteIntent::CreateIfAbsent,
                hunks: None,
            };
            files.move_file(&alias, &dest, &opts, &s).await.unwrap();
        })
        .await
        .unwrap();
    assert!(!path.exists());
    assert!(
        root.path()
            .join("alias")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        std::fs::metadata(root.path().join("new"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o740
    );
    std::fs::write(&path, "again").unwrap();
    files
        .call_async(|files, _| async move {
            let s = CancellationToken::new();
            let alias = files.resolve(Path::new("alias"), None, &s).await.unwrap();
            assert_eq!(
                files
                    .delete_file(&alias, FsMutationGuard::Any, &s)
                    .await
                    .unwrap()
                    .before
                    .as_deref(),
                Some("again")
            );
        })
        .await
        .unwrap();
    assert!(!path.exists());
    assert!(
        root.path()
            .join("alias")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );
    activation.deactivate().await.unwrap();
}
