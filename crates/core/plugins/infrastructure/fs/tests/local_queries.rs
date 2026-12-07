//! Integration coverage of the typed local query and subscription interfaces.
use codeagent_plugin_fs::{Activation, Factory, FileSystemConfig, FileSystemPlugin};
use cordis_plugin_sdk::Runtime;
use core_contracts::CancellationToken;
use fs_contracts::{FileSystemService, FsEntryType, FsErrorCode, FsPathType};
use futures_util::StreamExt;
use std::{fs, path::Path, sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

async fn service(runtime: &Runtime, dir: &Path) -> (Activation, FileSystemService) {
    let ctx = runtime.context();
    let mut config = FileSystemConfig::new(dir);
    config.max_text_bytes = 8;
    let activation = Factory
        .activate(&ctx, FileSystemPlugin, config)
        .await
        .unwrap();
    let service = ctx
        .get::<FileSystemService>()
        .unwrap()
        .call(|s, _| s.clone())
        .unwrap();
    (activation, service)
}

/// # Brief
/// A previously resolved file disappears when its parent is replaced by a regular file.
#[tokio::test]
async fn stat_reports_absence_when_a_parent_stops_being_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("folder");
    let file = parent.join("file");
    fs::create_dir(&parent).unwrap();
    fs::write(&file, "old").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, service) = service(&runtime, dir.path()).await;
    let signal = CancellationToken::new();
    let target = service.resolve(&file, None, &signal).await.unwrap();
    assert!(service.stat(&target, &signal).await.unwrap().is_some());
    fs::rename(&parent, dir.path().join("moved")).unwrap();
    fs::write(&parent, "regular file").unwrap();
    assert_eq!(service.stat(&target, &signal).await.unwrap(), None);
    assert_eq!(service.lstat(&file, None, &signal).await.unwrap(), None);
    activation.deactivate().await.unwrap();
}

/// # Brief
/// Enumerate names without recursion or shell expansion and exercise byte windows.
#[tokio::test]
async fn lists_immediate_entries_and_seeks_bounded_byte_windows() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("child")).unwrap();
    fs::write(dir.path().join("child/nested"), []).unwrap();
    fs::write(dir.path().join("~"), []).unwrap();
    fs::write(dir.path().join(".a #%"), [0xff, 0, 2, 3]).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, service) = service(&runtime, dir.path()).await;
    let signal = CancellationToken::new();
    let root = service
        .resolve(Path::new("."), None, &signal)
        .await
        .unwrap();
    let listing = service.list_dir(&root, &signal).await.unwrap();
    assert_eq!(
        listing
            .iter()
            .map(|e| e.name.to_str().unwrap())
            .collect::<Vec<_>>(),
        [".a #%", "child", "~"]
    );
    let file = &listing[0];
    assert_eq!(file.kind, FsEntryType::File);
    assert_eq!(file.size, Some(4));
    assert!(service.contains(&root, &file.target));
    assert!(service.contains(&root, &root));
    assert!(!service.contains(&file.target, &root));
    assert_eq!(
        service.process_path(&listing[2].target),
        dir.path().canonicalize().unwrap().join("~")
    );
    assert_ne!(
        service
            .resolve(Path::new("~"), None, &signal)
            .await
            .unwrap()
            .key(),
        listing[2].target.key()
    );
    assert!(
        service
            .file_url(&file.target)
            .unwrap()
            .as_str()
            .ends_with(".a%20%23%25")
    );
    assert_eq!(
        service.process_path_from_host_path(Path::new("child")),
        None
    );
    assert_eq!(
        service.process_path_from_host_path(&dir.path().join("child/../missing")),
        Some(dir.path().join("missing"))
    );
    let entry = service
        .lstat(Path::new(".a #%"), None, &signal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.kind, FsPathType::File);
    assert!(
        service
            .lstat(Path::new(".a #%/absent"), None, &signal)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(entry.version, file.version.clone().unwrap());
    assert_eq!(
        service
            .list_dir(&file.target, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotDirectory
    );
    for (offset, length, expected) in [
        (0, 2, &[0xff, 0][..]),
        (2, 5, &[2, 3][..]),
        (4, 1, &[][..]),
        (77, 1, &[][..]),
        (0, 0, &[][..]),
    ] {
        assert_eq!(
            service
                .read_byte_range(&file.target, offset, length, &signal)
                .await
                .unwrap(),
            expected
        );
    }
    assert_eq!(
        service
            .read_byte_range(&root, 0, 0, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotRegularFile
    );
    activation.deactivate().await.unwrap();
}

/// # Brief
/// Distinguish path entries from resolved targets, including dangling links.
#[cfg(unix)]
#[tokio::test]
async fn lstat_preserves_symlinks_and_parent_traversal_is_physical() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("real/sub")).unwrap();
    fs::write(dir.path().join("real/up"), b"real").unwrap();
    symlink("real/sub", dir.path().join("link")).unwrap();
    symlink("absent", dir.path().join("dangling")).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, service) = service(&runtime, dir.path()).await;
    let signal = CancellationToken::new();
    let root = service
        .resolve(Path::new("."), None, &signal)
        .await
        .unwrap();
    for link in ["link", "dangling"] {
        assert_eq!(
            service
                .lstat(Path::new(link), None, &signal)
                .await
                .unwrap()
                .unwrap()
                .kind,
            FsPathType::Symlink
        );
    }
    assert!(
        service
            .lstat(Path::new("absent"), None, &signal)
            .await
            .unwrap()
            .is_none()
    );
    let listing = service.list_dir(&root, &signal).await.unwrap();
    assert_eq!(listing[0].kind, FsEntryType::Other);
    assert!(listing[0].version.is_none());
    assert_eq!(listing[1].kind, FsEntryType::Directory);
    let target = service
        .resolve(Path::new("link/../up"), None, &signal)
        .await
        .unwrap();
    assert_eq!(
        service.read_text(&target, &signal).await.unwrap().text,
        "real"
    );
    activation.deactivate().await.unwrap();
}

/// # Brief
/// Split a four-byte character at the read boundary, reject a short tail, and retire idle readers.
#[tokio::test]
async fn streams_utf8_and_retires_idle_readers() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!("{}🐟\r\n", "a".repeat(64 * 1024 - 1));
    fs::write(dir.path().join("data"), text.as_bytes()).unwrap();
    fs::write(dir.path().join("bad"), [b'x', 0xe2, 0x82]).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, service) = service(&runtime, dir.path()).await;
    let signal = CancellationToken::new();
    let target = service
        .resolve(Path::new("data"), None, &signal)
        .await
        .unwrap();
    let mut stream = service.stream_text(&target, &signal).await.unwrap();
    let mut full = String::new();
    while let Some(part) = stream.next().await {
        full.push_str(&part.unwrap());
    }
    assert_eq!(full, text);
    let bad = service
        .resolve(Path::new("bad"), None, &signal)
        .await
        .unwrap();
    let mut invalid = service.stream_text(&bad, &signal).await.unwrap();
    assert_eq!(invalid.next().await.unwrap().unwrap(), "x");
    assert_eq!(
        invalid.next().await.unwrap().unwrap_err().code,
        FsErrorCode::NotText
    );
    assert!(invalid.next().await.is_none());
    let cancel = CancellationToken::new();
    let mut stopped = service.stream_text(&target, &cancel).await.unwrap();
    cancel.cancel();
    assert_eq!(
        stopped.next().await.unwrap().unwrap_err().code,
        FsErrorCode::Aborted
    );
    let mut early = service.stream_text(&target, &signal).await.unwrap();
    early.next().await.unwrap().unwrap();
    drop(early);
    let mut idle = service.stream_text(&target, &signal).await.unwrap();
    timeout(Duration::from_secs(4), activation.deactivate())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        idle.next().await.unwrap().unwrap_err().code,
        FsErrorCode::Unavailable
    );
}

/// # Brief
/// Watch creation, replacement, deletion and recreation, then await close and retirement.
#[tokio::test]
async fn watches_an_absent_target_and_drains_open_subscriptions() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, service) = service(&runtime, dir.path()).await;
    let signal = CancellationToken::new();
    let target = service
        .resolve(Path::new("missing"), None, &signal)
        .await
        .unwrap();
    let (send, mut receive) = mpsc::unbounded_channel();
    let handle = service
        .watch(
            &target,
            Arc::new(move |event| {
                let _ = send.send(event);
            }),
            &signal,
        )
        .await
        .unwrap();
    // Initialization cancellation no longer owns the ready subscription.
    signal.cancel();
    let watched = dir.path().join("missing");
    async fn notified(receive: &mut mpsc::UnboundedReceiver<Result<(), fs_contracts::FsError>>) {
        timeout(Duration::from_secs(8), receive.recv())
            .await
            .expect("missing filesystem notification")
            .unwrap()
            .unwrap();
        while let Ok(event) = receive.try_recv() {
            event.unwrap();
        }
    }
    fs::write(&watched, b"created").unwrap();
    notified(&mut receive).await;
    fs::write(dir.path().join("staged"), b"replacement").unwrap();
    fs::rename(dir.path().join("staged"), &watched).unwrap();
    notified(&mut receive).await;
    fs::remove_file(&watched).unwrap();
    notified(&mut receive).await;
    fs::write(&watched, b"recreated").unwrap();
    notified(&mut receive).await;
    handle.close().await.unwrap();
    handle.close().await.unwrap();
    while receive.try_recv().is_ok() {}
    fs::write(dir.path().join("missing"), b"updated").unwrap();
    assert!(receive.recv().await.is_none());
    let live = CancellationToken::new();
    let root = service.resolve(Path::new("."), None, &live).await.unwrap();
    let subscription = service.watch(&root, Arc::new(|_| {}), &live).await.unwrap();
    timeout(Duration::from_secs(4), activation.deactivate())
        .await
        .unwrap()
        .unwrap();
    subscription.close().await.unwrap();
}

/// # Brief
/// Resolve drive-relative input against the explicit working directory and encode a UNC URL.
#[cfg(windows)]
#[tokio::test]
async fn preserves_native_drive_and_unc_path_rules() {
    use fs_contracts::{FsTarget, FsTargetKey};
    use std::path::{Component, PathBuf, Prefix};
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("note"), b"data").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, service) = service(&runtime, dir.path()).await;
    let cwd = dir.path().canonicalize().unwrap();
    let Some(Component::Prefix(prefix)) = cwd.components().next() else {
        panic!("expected a Windows temporary directory");
    };
    let drive = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive as char,
        _ => panic!("a local drive is required for this test"),
    };
    let signal = CancellationToken::new();
    let relative = PathBuf::from(format!("{drive}:note"));
    let a = service
        .resolve(&relative, Some(&cwd), &signal)
        .await
        .unwrap();
    let b = service
        .resolve(&cwd.join("note"), None, &signal)
        .await
        .unwrap();
    assert_eq!(a.key(), b.key());
    assert!(
        service
            .lstat(&relative, Some(&cwd), &signal)
            .await
            .unwrap()
            .is_some()
    );
    let share = PathBuf::from(r"\\server\share\a #.rs");
    let unc = FsTarget::new(FsTargetKey::new(&share), share);
    assert_eq!(
        service.file_url(&unc).unwrap().as_str(),
        "file://server/share/a%20%23.rs"
    );
    activation.deactivate().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn lists_a_looping_link_alongside_versioned_regular_files() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("note"), b"ok").unwrap();
    symlink("loop", dir.path().join("loop")).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, service) = service(&runtime, dir.path()).await;
    let signal = CancellationToken::new();
    let root = service
        .resolve(Path::new("."), None, &signal)
        .await
        .unwrap();

    let entries = service.list_dir(&root, &signal).await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "loop");
    assert_eq!(entries[0].kind, FsEntryType::Other);
    assert!(entries[0].size.is_none() && entries[0].version.is_none());
    assert_eq!(
        entries[0].target.display_path(),
        root.display_path().join("loop")
    );
    assert_eq!(entries[1].name, "note");
    assert_eq!(entries[1].kind, FsEntryType::File);
    let stat = service
        .stat(&entries[1].target, &signal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entries[1].version.as_ref(), Some(&stat.version));
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn a_watch_callback_can_request_close_without_waiting_for_itself() {
    use fs_contracts::FsWatchHandle;
    use std::sync::OnceLock;

    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, service) = service(&runtime, dir.path()).await;
    let signal = CancellationToken::new();
    let target = service
        .resolve(Path::new("note"), None, &signal)
        .await
        .unwrap();
    let slot = Arc::new(OnceLock::<FsWatchHandle>::new());
    let subscription = Arc::downgrade(&slot);
    let executor = tokio::runtime::Handle::current();
    let (release, wait) = std::sync::mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    let (send, mut receive) = mpsc::unbounded_channel();
    let watcher = service
        .watch(
            &target,
            Arc::new(move |_| {
                let slot = subscription.upgrade().unwrap();
                if let Some(handle) = slot.get() {
                    let closed = executor
                        .block_on(async { timeout(Duration::from_secs(2), handle.close()).await });
                    let _ = send.send(closed);
                    wait.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(8))
                        .unwrap();
                }
            }),
            &signal,
        )
        .await
        .unwrap();
    slot.set(watcher).unwrap();
    fs::write(dir.path().join("note"), b"change").unwrap();
    let result = timeout(Duration::from_secs(8), receive.recv())
        .await
        .unwrap()
        .unwrap();
    let error = result
        .expect("callback must not wait for itself")
        .unwrap_err();
    assert_eq!(error.code, FsErrorCode::IoError);
    let mut external_close = std::pin::pin!(slot.get().unwrap().close());
    assert!(futures_util::poll!(&mut external_close).is_pending());
    release.send(()).unwrap();
    timeout(Duration::from_secs(4), external_close)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(4), activation.deactivate())
        .await
        .unwrap()
        .unwrap();
}
