//! 真实 Unix 文件、私有目录和隔离文件的回归。

use super::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
};

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("data");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("attachments")).unwrap();
    for path in [&root, &root.join("attachments")] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    (temp, root)
}

#[test]
fn blocked_artifact_staging_cleanup_is_uncertain() {
    let (_temp, root) = fixture();
    let artifacts = ArtifactDirectory::open(&root).unwrap();
    let artifact_id = "a".repeat(64);
    let directory = root.join("artifacts");
    let staged = directory.join(format!(".pending-{artifact_id}"));
    let moved = directory.join("moved-staging-file");
    let result = artifacts.save(&artifact_id, b"staged text", || {
        // 模拟取消检查期间目录条目身份改变，路径上的文件不能当作本次写入清理。
        fs::rename(&staged, &moved).unwrap();
        fs::write(&staged, b"unrelated text").unwrap();
        Err(io::Error::other("cancel before publish"))
    });
    assert!(matches!(
        result,
        Err(crate::storage::ArtifactPublicationError::Uncertain(_))
    ));
    assert!(!directory.join(format!("{artifact_id}.txt")).exists());
    assert_eq!(fs::read(moved).unwrap(), b"staged text");
    assert_eq!(fs::read(staged).unwrap(), b"unrelated text");
}

#[test]
fn unix_delete_stages_digest_and_recovers_an_interrupted_staging() {
    let (_temp, root) = fixture();
    let content = b"fixture data";
    let digest = format!("{:x}", Sha256::digest(content));
    let attachments = root.join("attachments");
    let source = attachments.join(&digest);
    let stage = attachments.join(format!(".gc-{digest}"));
    let files = UnixAttachmentFiles::open(&root).unwrap();
    fs::write(&source, content).unwrap();
    files.remove_verified(&digest).unwrap();
    assert!(!source.exists() && !stage.exists());
    fs::write(&stage, content).unwrap();
    fs::write(&source, content).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert!(source.exists() && stage.exists());
    fs::remove_file(source).unwrap();
    files.remove_verified(&digest).unwrap();
    assert!(!stage.exists());
    files.remove_verified(&digest).unwrap();
}

#[test]
fn unix_file_guard_preserves_links_external_content_and_nonprivate_directory() {
    let (_temp, root) = fixture();
    let content = b"outside data";
    let digest = format!("{:x}", Sha256::digest(content));
    let original = root.join("outside");
    fs::write(&original, content).unwrap();
    let attachments = root.join("attachments");
    let source = attachments.join(&digest);
    let files = UnixAttachmentFiles::open(&root).unwrap();
    symlink(&original, &source).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert!(fs::symlink_metadata(&source).unwrap().is_symlink());
    fs::remove_file(&source).unwrap();
    fs::hard_link(&original, &source).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert_eq!(fs::read(&original).unwrap(), content);
    fs::remove_file(&source).unwrap();
    fs::write(&source, content).unwrap();
    fs::set_permissions(&attachments, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert!(UnixAttachmentFiles::open(&root).is_err());
    assert!(source.exists());
}

#[test]
fn a_noncanonical_spelling_survives_even_on_a_case_insensitive_volume() {
    let (_temp, root) = fixture();
    let contents = b"wrong spelling";
    let digest = format!("{:x}", Sha256::digest(contents));
    let alias = root.join("attachments").join(digest.to_uppercase());
    fs::write(&alias, contents).unwrap();
    let files = UnixAttachmentFiles::open(&root).unwrap();
    let _ = files.remove_verified(&digest);
    assert_eq!(fs::read(alias).unwrap(), contents);
}

#[test]
fn replacing_the_bound_attachment_directory_preserves_both_copies() {
    let (_temp, root) = fixture();
    let content = b"attachment";
    let digest = format!("{:x}", Sha256::digest(content));
    let current = root.join("attachments");
    let previous = root.join("previous");
    fs::write(current.join(&digest), content).unwrap();
    let files = UnixAttachmentFiles::open(&root).unwrap();
    fs::rename(&current, &previous).unwrap();
    fs::create_dir(&current).unwrap();
    fs::set_permissions(&current, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(current.join(&digest), content).unwrap();
    assert!(files.remove_verified(&digest).is_err());
    assert!(current.join(&digest).exists());
    assert!(previous.join(&digest).exists());
}

#[test]
fn artifact_cleanup_is_idempotent_after_cancelling_at_the_isolated_path() {
    let (_temp, root) = fixture();
    assert!(ArtifactDirectory::open_existing(&root).is_err());
    assert!(!root.join("artifacts").exists());
    let directory = ArtifactDirectory::open(&root).unwrap();
    let id = "c".repeat(64);
    let bytes = b"approved fixture contents";
    let digest = format!("{:x}", Sha256::digest(bytes));
    directory.save(&id, bytes, || Ok(())).unwrap();
    let live = root.join("artifacts").join(format!("{id}.txt"));
    let staged = root.join("artifacts").join(format!(".gc-{id}.txt"));
    assert!(
        directory
            .remove_verified(&id, &"d".repeat(64), 64, || false)
            .is_err()
    );
    assert!(live.exists());
    assert_eq!(
        directory
            .remove_verified(&id, &digest, 64, || staged.exists())
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted,
    );
    assert!(!live.exists());
    assert_eq!(fs::read(&staged).unwrap(), bytes);
    directory
        .remove_verified(&id, &digest, 64, || false)
        .unwrap();
    directory
        .remove_verified(&id, &digest, 64, || false)
        .unwrap();
    assert!(!staged.exists());
}
