use super::*;

// A runner with umask 0002 otherwise creates group-writable test directories.
#[cfg(unix)]
fn make_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn date(s: &str) -> Date {
    Date::parse(s, &Iso8601::DATE).unwrap()
}

#[test]
fn rolls_in_utc_and_reopens_in_append_mode() {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    make_private(directory.path());
    let first = date("2026-12-20");
    let second = date("2026-12-21");
    let mut log = DailyLog::open(directory.path().into(), first).unwrap();
    log.file.write_all(b"first day\n").unwrap();
    log.advance(second).unwrap();
    log.advance(first).unwrap(); // Clock correction must not reopen an archive.
    log.file.write_all(b"second day\n").unwrap();
    drop(log);
    let mut log = DailyLog::open(directory.path().into(), second).unwrap();
    log.file.write_all(b"second start\n").unwrap();
    assert_eq!(
        fs::read_to_string(directory.path().join("core.log.2026-12-20")).unwrap(),
        "first day\n"
    );
    assert_eq!(
        fs::read_to_string(directory.path().join("core.log.2026-12-21")).unwrap(),
        "second day\nsecond start\n"
    );
}

#[test]
fn retention_keeps_newest_archives_under_both_limits_and_ignores_other_files() {
    let directory = tempfile::tempdir().unwrap();
    let today = date("2026-12-21");
    let files = [
        "core.log.2026-12-17",
        "core.log.2026-12-18",
        "core.log.2026-12-19",
        "core.log.2026-12-20",
        "core.log.2026-12-21",
        "core.log.2026-12-22",
        "core.log.2026-12-99",
        "core.log.2026-12-01.backup",
        "core-stderr.log",
        "model-management.log.2026-12-02",
    ];
    for name in files {
        fs::write(directory.path().join(name), "1234").unwrap();
    }
    prune_archives(directory.path(), today, 3, 9);
    for (index, name) in files.into_iter().enumerate() {
        assert_eq!(directory.path().join(name).exists(), index >= 2, "{name}");
    }
    prune_archives(directory.path(), today, 1, 128);
    assert!(!directory.path().join(files[2]).exists());
    assert!(directory.path().join(files[3]).exists());
    assert!(directory.path().join(files[4]).exists());
}

#[cfg(unix)]
#[test]
fn refuses_symlinks_and_keeps_daily_files_private() {
    use std::os::unix::fs::{MetadataExt, symlink};

    let directory = tempfile::tempdir().unwrap();
    let logs = directory.path().join("logs");
    let redirected = directory.path().join("redirected");
    fs::create_dir(&redirected).unwrap();
    symlink(&redirected, &logs).unwrap();
    assert!(writer(&logs).is_err());
    assert_eq!(fs::read_dir(&redirected).unwrap().count(), 0);

    fs::remove_file(&logs).unwrap();
    fs::create_dir(&logs).unwrap();
    make_private(&logs);
    let day = date("2026-12-21");
    let path = logs.join(format!("{PREFIX}{day}"));
    let unrelated = directory.path().join("unrelated");
    fs::write(&unrelated, "unchanged").unwrap();
    symlink(&unrelated, &path).unwrap();
    assert!(DailyLog::open(logs.clone(), day).is_err());
    assert_eq!(fs::read_to_string(&unrelated).unwrap(), "unchanged");

    fs::remove_file(&path).unwrap();
    let _log = DailyLog::open(logs, day).unwrap();
    assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
}
