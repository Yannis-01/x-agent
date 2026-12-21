use super::*;

/// UT for tilde expansion and NFC normalization of the configured data directory.
#[test]
fn ut_resolves_tilde_and_normalizes_unicode() {
    let home = if cfg!(windows) {
        PathBuf::from(r"C:\Users\tester")
    } else {
        PathBuf::from("/home/tester")
    };
    let resolved =
        resolve_data_dir(Some(PathBuf::from("~/cafe\u{301}")), || Ok(home.clone())).unwrap();
    assert_eq!(resolved, home.join("caf\u{e9}"));
}

/// UT for rejecting configured paths that remain relative after expansion.
#[test]
fn ut_rejects_relative_configured_directory() {
    let result = resolve_data_dir(Some(PathBuf::from("relative")), || {
        panic!("relative path validation must not consult home")
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
}

/// An absolute override is sufficient even when no home directory is available.
#[test]
fn ut_absolute_override_does_not_use_home() {
    let path = if cfg!(windows) {
        PathBuf::from(r"C:\config")
    } else {
        PathBuf::from("/config")
    };
    let resolved = resolve_data_dir(Some(path.clone()), || panic!("home is unused"));
    assert_eq!(resolved.unwrap(), path);
}
