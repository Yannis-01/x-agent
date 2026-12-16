use super::*;

#[test]
fn only_regular_media_files_without_aliases_are_served() {
    let home = tempfile::tempdir().unwrap();
    let path = home
        .path()
        .join("projects/project/session/media/image/image.png");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, vec![7u8; 2 * 1024 * 1024]).unwrap();
    assert_eq!(
        open_media(&path).unwrap().metadata().unwrap().len(),
        2 * 1024 * 1024
    );
    std::fs::hard_link(&path, home.path().join("alias")).unwrap();
    assert!(open_media(&path).is_err());
    assert!(open_media(path.parent().unwrap()).is_err());
    #[cfg(unix)]
    {
        let link = path.with_file_name("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_media(&link).is_err());
    }
}

#[tokio::test]
async fn slow_reader_has_no_prefetch_and_revocation_blocks_the_very_next_chunk() {
    use futures_util::StreamExt;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    let file = tempfile::NamedTempFile::new().unwrap();
    let size = 2 * 1024 * 1024;
    std::fs::write(file.path(), vec![7; size]).unwrap();
    let granted = Arc::new(AtomicBool::new(true));
    let checks = Arc::new(AtomicUsize::new(0));
    let stream = || {
        let granted = granted.clone();
        let checks = checks.clone();
        Box::pin(authorized_chunks(
            file.reopen().unwrap(),
            size as u64,
            move || {
                checks.fetch_add(1, Ordering::SeqCst);
                granted.load(Ordering::SeqCst)
            },
        ))
    };
    let mut slow = stream();
    assert_eq!(slow.next().await.unwrap().unwrap(), vec![7; 64 * 1024]);
    tokio::task::yield_now().await;
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    granted.store(false, Ordering::SeqCst);
    for mut reader in [slow, stream()] {
        assert_eq!(
            reader.next().await.unwrap().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(reader.next().await.is_none());
    }
    granted.store(true, Ordering::SeqCst);
    let mut fresh = stream();
    let mut total = 0;
    while let Some(part) = fresh.next().await {
        let bytes = part.unwrap();
        assert!(bytes.len() <= 64 * 1024);
        total += bytes.len();
    }
    assert_eq!(total, size);
}
