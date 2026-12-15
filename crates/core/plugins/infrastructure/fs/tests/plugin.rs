use codeagent_plugin_fs::{Activation, Factory, FileSystemConfig, FileSystemPlugin};
use cordis_plugin_sdk::{Context, Runtime, ServiceRef};
use core_contracts::CancellationToken;
use fs_contracts::services::FileSystemService;
use fs_contracts::{FsErrorCode, FsWriteIntent, FsWriteOperation};
use std::path::Path;

async fn mount(
    ctx: &Context,
    config: FileSystemConfig,
) -> (Activation, ServiceRef<FileSystemService>) {
    let activation = Factory
        .activate(ctx, FileSystemPlugin, config)
        .await
        .unwrap();
    (activation, ctx.get::<FileSystemService>().unwrap())
}

/// SDV for typed service discovery, target identity, and retirement.
/// # Brief
/// Mount the local provider, resolve one file through two paths, and retire the service.
#[tokio::test]
async fn a_consumer_can_resolve_and_read_through_the_filesystem_service() {
    let workspace = tempfile::tempdir().unwrap();
    let absolute = workspace.path().join("note.txt");
    std::fs::write(&absolute, "first\r\n").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (activation, files) = mount(&ctx, FileSystemConfig::new(workspace.path())).await;
    // Exercise the backend retirement check after Cordis withdraws the publication.
    let files = files.call(|files, _| files.clone()).unwrap();
    let signal = CancellationToken::new();
    let target = files
        .resolve(Path::new("note.txt"), None, &signal)
        .await
        .unwrap();
    let absolute_target = files.resolve(&absolute, None, &signal).await.unwrap();
    let read = files.read_text(&target, &signal).await.unwrap();

    assert_eq!(target.key(), absolute_target.key());
    assert_eq!(read.text, "first\r\n");
    assert_eq!(
        files.stat(&target, &signal).await.unwrap().unwrap().version,
        read.version
    );
    activation.deactivate().await.unwrap();
    assert!(ctx.get::<FileSystemService>().is_err());
    assert_eq!(
        files.stat(&target, &signal).await.unwrap_err().code,
        FsErrorCode::Unavailable
    );
}

/// SDV for atomic create and version-guarded replacement.
/// # Brief
/// Race two creates and two replacements, then compare the winning bytes to disk.
#[tokio::test]
async fn only_one_writer_can_replace_the_same_observed_version() {
    let workspace = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (activation, files) = mount(&ctx, FileSystemConfig::new(workspace.path())).await;
    files
        .call_async(|files, _| {
            let workspace = &workspace;
            async move {
                let signal = CancellationToken::new();
                let path = Path::new("sub/note.txt");
                let target = files.resolve(path, None, &signal).await.unwrap();

                assert!(files.stat(&target, &signal).await.unwrap().is_none());
                let (first, second) = tokio::join!(
                    files.write_text(&target, "old", FsWriteIntent::CreateIfAbsent, &signal),
                    files.write_text(&target, "other", FsWriteIntent::CreateIfAbsent, &signal),
                );
                let (winner, loser, initial) = if first.is_ok() {
                    (first, second, "old")
                } else {
                    (second, first, "other")
                };
                let created = winner.unwrap();
                assert_eq!(created.operation, FsWriteOperation::Create);
                assert_eq!(loser.unwrap_err().code.as_str(), "already_exists");
                assert_eq!(
                    std::fs::read_to_string(workspace.path().join(path)).unwrap(),
                    initial
                );

                let intent = FsWriteIntent::ReplaceIfVersion {
                    version: created.version.unwrap(),
                };
                let (first, second) = tokio::join!(
                    files.write_text(&target, "first", intent.clone(), &signal),
                    files.write_text(&target, "second", intent, &signal),
                );
                let (winner, loser, final_text) = if first.is_ok() {
                    (first, second, "first")
                } else {
                    (second, first, "second")
                };
                assert_eq!(winner.unwrap().operation, FsWriteOperation::Update);
                assert_eq!(loser.unwrap_err().code, FsErrorCode::StaleVersion);
                assert_eq!(
                    std::fs::read_to_string(workspace.path().join(path)).unwrap(),
                    final_text
                );
            }
        })
        .await
        .unwrap();
    activation.deactivate().await.unwrap();
}

/// SDV for byte limits, UTF-8 classification, and cancelled mutations.
/// # Brief
/// Read regular files at byte boundaries and verify cancellation preserves the target.
#[tokio::test]
async fn local_reads_offer_bounded_bytes_and_utf8() {
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("utf8.txt"), "中\n").unwrap();
    std::fs::write(workspace.path().join("binary.dat"), [1, 0, 3, 4]).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (activation, files) = mount(
        &ctx,
        FileSystemConfig {
            cwd: workspace.path().to_owned(),
            max_text_bytes: 4,
            diff_basis_max_bytes: 1024,
        },
    )
    .await;
    files
        .call_async(|files, _| async move {
            let signal = CancellationToken::new();
            let text = files
                .resolve(Path::new("utf8.txt"), None, &signal)
                .await
                .unwrap();
            let binary = files
                .resolve(Path::new("binary.dat"), None, &signal)
                .await
                .unwrap();

            let read = files.read_text(&text, &signal).await.unwrap();
            assert_eq!(read.text, "中\n");
            assert_eq!(
                files.read_text(&binary, &signal).await.unwrap_err().code,
                FsErrorCode::NotText
            );
            assert_eq!(
                files
                    .read_bytes(&binary, 2, &signal)
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::TooLarge
            );
            assert_eq!(
                files.read_bytes(&binary, 4, &signal).await.unwrap(),
                [1, 0, 3, 4]
            );
            let intent = FsWriteIntent::ReplaceIfVersion {
                version: read.version,
            };
            // Writes are not size-bounded; only reads honour max_text_bytes.
            let written = files
                .write_text(&text, "longer", intent.clone(), &signal)
                .await
                .unwrap();
            assert_eq!(written.operation, FsWriteOperation::Update);
            assert_eq!(
                files.read_text(&text, &signal).await.unwrap_err().code,
                FsErrorCode::TooLarge
            );
            signal.cancel();
            assert_eq!(
                files
                    .write_text(&text, "new", intent, &signal)
                    .await
                    .unwrap_err()
                    .code,
                FsErrorCode::Aborted
            );
            assert_eq!(
                std::fs::read_to_string(workspace.path().join("utf8.txt")).unwrap(),
                "longer"
            );
        })
        .await
        .unwrap();
    activation.deactivate().await.unwrap();
}

/// Use independent runtimes and process-local lock tables. Both publishers observe
/// the same version before either can write, then the loser rereads the winner.
#[tokio::test]
async fn independent_publishers_preserve_both_edits_after_a_reread() {
    use std::process::Command;
    const CHILD: &str = "CODEAGENT_TEST_FS_PUBLISHER";
    if let Some(name) = std::env::var_os(CHILD) {
        let name = name.to_str().unwrap();
        assert!(matches!(name, "left" | "right"));
        let root = std::env::current_dir().unwrap();
        assert_eq!(
            std::fs::read(root.join("scratch-proof")).unwrap(),
            b"shared-fs-case"
        );
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let ctx = runtime.context();
        let (activation, files) = mount(&ctx, FileSystemConfig::new(&root)).await;
        files
            .call_async(|files, _| async move {
                let cancel = CancellationToken::new();
                let target = files
                    .resolve(Path::new("note.txt"), None, &cancel)
                    .await
                    .unwrap();
                let version = files.stat(&target, &cancel).await.unwrap().unwrap().version;
                let private = files.resolve(Path::new(name), None, &cancel).await.unwrap();
                files
                    .write_text(&private, name, FsWriteIntent::CreateIfAbsent, &cancel)
                    .await
                    .unwrap();
                let peer = if name == "left" { "right" } else { "left" };
                let wait_for = |file: &'static str| {
                    let path = root.join(file);
                    async move {
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(20);
                        while !path.exists() {
                            assert!(std::time::Instant::now() < deadline);
                            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        }
                    }
                };
                wait_for(peer).await;
                match files
                    .write_text(
                        &target,
                        name,
                        FsWriteIntent::ReplaceIfVersion { version },
                        &cancel,
                    )
                    .await
                {
                    Ok(_) => std::fs::write(root.join("published"), name).unwrap(),
                    Err(stale) => {
                        assert_eq!(stale.code, FsErrorCode::StaleVersion);
                        wait_for("published").await;
                        let version = files.stat(&target, &cancel).await.unwrap().unwrap().version;
                        let current = files.read_bytes(&target, 128, &cancel).await.unwrap();
                        assert_eq!(current, peer.as_bytes());
                        let merged = format!("{peer}+{name}");
                        files
                            .write_text(
                                &target,
                                &merged,
                                FsWriteIntent::ReplaceIfVersion { version },
                                &cancel,
                            )
                            .await
                            .unwrap();
                    }
                }
            })
            .await
            .unwrap();
        activation.deactivate().await.unwrap();
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    std::fs::write(root.join("scratch-proof"), b"shared-fs-case").unwrap();
    std::fs::write(root.join("note.txt"), b"initial").unwrap();
    let mut peers = ["left", "right"].map(|name| {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "independent_publishers_preserve_both_edits_after_a_reread",
                "--nocapture",
            ])
            .current_dir(root)
            .env(CHILD, name)
            .spawn()
            .unwrap()
    });
    let results = peers.each_mut().map(|child| child.wait().unwrap());
    assert!(results.iter().all(|r| r.success()));
    assert!(matches!(
        std::fs::read_to_string(root.join("note.txt"))
            .unwrap()
            .as_str(),
        "left+right" | "right+left"
    ));
}
