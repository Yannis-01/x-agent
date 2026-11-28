use super::tree;

#[test]
fn a_plugin_at_the_development_root_does_not_snapshot_its_host_artifact_cache() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/lib.rs"), "pub fn plugin() {}\n").unwrap();
    std::fs::create_dir_all(root.path().join(".cordis-host/lib")).unwrap();
    std::fs::write(root.path().join(".cordis-host/lib/host.rlib"), [1, 2, 3]).unwrap();
    let snapshot = root.path().join(".cordis-artifacts/test/implementation");
    tree(root.path(), &snapshot).unwrap();
    assert!(snapshot.join("src/lib.rs").is_file());
    assert!(!snapshot.join(".cordis-host").exists());
    assert!(!snapshot.join(".cordis-artifacts").exists());
}
