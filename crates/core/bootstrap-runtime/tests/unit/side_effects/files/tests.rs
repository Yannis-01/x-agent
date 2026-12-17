use super::*;
use std::fs;

#[test]
fn publication_permit_remains_held_until_the_final_file_exists() {
    struct CheckOnDrop(std::path::PathBuf);
    impl Drop for CheckOnDrop {
        fn drop(&mut self) {
            assert!(self.0.is_file(), "发布许可早于文件发布释放");
        }
    }

    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("private");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let files = codeagent_plugin_session_management::storage::open_artifact_files(&data).unwrap();
    let id = "d".repeat(64);
    let published = data.join("artifacts").join(format!("{id}.txt"));
    files
        .save(&id, b"published", || {
            assert!(!published.exists());
            Ok(CheckOnDrop(published.clone()))
        })
        .unwrap();
}

#[test]
fn artifact_paths_and_duplicate_publishes_are_bounded() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("private-data");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let driver = codeagent_plugin_session_management::storage::open_artifact_files(&data).unwrap();
    let id = "a".repeat(64);
    assert!(!driver.matches(&id, &hash(b"first")).unwrap());
    assert!(driver.save("../escape", b"denied", || Ok(())).is_err());
    assert!(
        driver
            .save(&id, &vec![0; MAX_ARTIFACT_BYTES + 1], || Ok(()))
            .is_err()
    );
    assert!(
        driver
            .save(&id, b"denied", || Err::<(), _>(io::Error::other(
                "cancelled"
            )))
            .is_err()
    );
    assert_eq!(fs::read_dir(data.join("artifacts")).unwrap().count(), 0);
    driver.save(&id, b"first", || Ok(())).unwrap();
    assert!(driver.save(&id, b"second", || Ok(())).is_err());
    assert!(driver.matches(&id, &hash(b"first")).unwrap());
    assert!(!driver.matches(&id, &hash(b"second")).unwrap());
    assert_eq!(fs::read_dir(data.join("artifacts")).unwrap().count(), 1);
}

#[test]
fn matching_hardlink_is_not_accepted_as_artifact_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("private-data");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let driver = codeagent_plugin_session_management::storage::open_artifact_files(&data).unwrap();
    let original = data.join("external.txt");
    let id = "b".repeat(64);
    let target = data.join("artifacts").join(format!("{id}.txt"));
    fs::write(&original, b"evidence bytes").unwrap();
    fs::hard_link(&original, &target).unwrap();
    assert!(driver.matches(&id, &hash(b"evidence bytes")).is_err());
    assert_eq!(fs::read(original).unwrap(), b"evidence bytes");
}
