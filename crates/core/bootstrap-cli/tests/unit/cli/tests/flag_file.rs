use super::*;
use tempfile::tempdir;

#[test]
fn file_inputs_accept_jsonc_but_inline_inputs_are_strict_and_redacted() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("private-settings.json");
    let jsonc = "{/* private */ \"enabled\":true,}";
    fs::write(&path, jsonc).unwrap();
    let (doc, location) = load(path.as_os_str(), true).unwrap();
    assert_eq!(doc, parse_flag(r#"{"enabled":true}"#).unwrap());
    assert!(location.is_absolute());
    assert_eq!(fs::read_to_string(&location).unwrap(), jsonc);
    for value in [
        jsonc,
        r#" ["private"]"#,
        r#"{"private":1,"private":2}"#,
        "{private",
    ] {
        let error = load(OsStr::new(value), true).unwrap_err();
        assert!(error.contains("--settings"));
        assert!(!error.contains("private"));
    }
    fs::write(&path, "private").unwrap();
    assert!(
        !load(path.as_os_str(), true)
            .unwrap_err()
            .contains("private")
    );
    fs::remove_file(&path).unwrap();
    assert!(
        !load(path.as_os_str(), false)
            .unwrap_err()
            .contains("private")
    );
    assert!(load(dir.path().as_os_str(), true).is_err());
    assert!(load(OsStr::new(r#"{"private":true}"#), false).is_err());
}

#[test]
fn oversized_file_is_rejected_before_parsing() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("large.json");
    File::create(&path).unwrap().set_len(MAX_BYTES + 1).unwrap();
    assert_eq!(load(path.as_os_str(), true).unwrap_err(), TOO_LARGE);
}

#[test]
fn concurrent_publishers_reuse_the_same_private_file_and_reject_tampering() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("global configuration");
    let json = br#"{"hello":"world"}"#;
    let expected = root.join(CACHE).join(cache_name(json));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| assert_eq!(cache(&root, json).unwrap(), expected));
        }
    });
    assert_eq!(fs::read_dir(root.join(CACHE)).unwrap().count(), 1);
    assert_eq!(fs::read(&expected).unwrap(), json);
    assert_eq!(
        load(expected.as_os_str(), false).unwrap().0,
        parse_file(json).unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(expected.metadata().unwrap().mode() & 0o077, 0);
        assert_eq!(root.join(CACHE).metadata().unwrap().mode() & 0o077, 0);
    }
    fs::write(&expected, "{}").unwrap();
    assert!(cache(&root, json).is_err());
    assert!(load(expected.as_os_str(), false).is_err());
    assert_eq!(fs::read(&expected).unwrap(), b"{}");
}

#[test]
fn hard_linked_cache_entries_are_not_reused() {
    let dir = tempdir().unwrap();
    let path = cache(dir.path(), b"{}").unwrap();
    fs::hard_link(&path, dir.path().join("copy")).unwrap();
    assert!(cache(dir.path(), b"{}").is_err());
    assert!(load(path.as_os_str(), false).is_err());
}

#[test]
fn pruning_keeps_recent_reused_and_unrelated_files() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let old = cache(root, b"{}").unwrap();
    let reused = cache(root, br#"{"used":true}"#).unwrap();
    let unrelated = root.join(CACHE).join("private.json");
    let mismatch = root.join(CACHE).join(cache_name(b"not this file"));
    for path in [&unrelated, &mismatch] {
        create_private_file(path).unwrap().write_all(b"{}").unwrap();
    }
    for path in [&old, &unrelated, &mismatch, &reused] {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - RETENTION - Duration::from_secs(120))
            .unwrap();
    }
    assert_eq!(cache(root, br#"{"used":true}"#).unwrap(), reused);
    let fresh = cache(root, br#"{"new":true}"#).unwrap();
    assert!(!old.exists());
    for path in [unrelated, mismatch, reused, fresh] {
        assert!(path.is_file());
    }
}

#[cfg(unix)]
#[test]
fn cache_directory_and_file_symlinks_are_rejected() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let root = dir.path();
    let external = tempdir().unwrap();
    symlink(external.path(), root.join(CACHE)).unwrap();
    assert!(cache(root, b"{}").is_err());
    assert!(fs::read_dir(external.path()).unwrap().next().is_none());
    fs::remove_file(root.join(CACHE)).unwrap();
    let path = cache(root, b"{}").unwrap();
    let original = external.path().join("original");
    fs::rename(&path, &original).unwrap();
    symlink(&original, &path).unwrap();
    assert!(cache(root, b"{}").is_err());
    assert!(load(path.as_os_str(), false).is_err());
    assert_eq!(fs::read(original).unwrap(), b"{}");
}
