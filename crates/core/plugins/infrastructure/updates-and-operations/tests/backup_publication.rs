use codeagent_plugin_updates_and_operations::backup::publish_bundle;
use std::{fs, io};

#[test]
fn only_a_completed_and_admitted_bundle_is_published() {
    let root = tempfile::tempdir().unwrap();
    let destination = root.path().join("daily");
    let build = |stage: &std::path::Path| {
        fs::write(stage.join("image"), b"fixture")?;
        Ok(42)
    };
    for kind in [io::ErrorKind::Other, io::ErrorKind::Interrupted] {
        let result = publish_bundle(root.path(), &destination, build, || Err(kind.into()));
        assert_eq!(result.unwrap_err().kind(), kind);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
    assert_eq!(
        publish_bundle(root.path(), &destination, build, || Ok(())).unwrap(),
        42
    );
    assert_eq!(fs::read(destination.join("image")).unwrap(), b"fixture");
    assert_eq!(
        publish_bundle(root.path(), &destination, build, || Ok(()))
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}
