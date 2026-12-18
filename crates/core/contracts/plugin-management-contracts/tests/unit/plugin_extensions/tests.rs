use crate::{normalize_extension_version, try_normalize_extension_version};

#[test]
fn short_versions_are_padded() {
    assert_eq!(normalize_extension_version("1"), "1.0.0");
    assert_eq!(normalize_extension_version("1.2"), "1.2.0");
}

#[test]
fn prerelease_and_build_metadata_are_preserved() {
    assert_eq!(
        normalize_extension_version("1.0.0-alpha.1+build.5"),
        "1.0.0-alpha.1+build.5"
    );
    assert_eq!(
        normalize_extension_version("1.0.0+build.5"),
        "1.0.0+build.5"
    );
}

#[test]
fn invalid_version_falls_back_to_zero() {
    assert_eq!(normalize_extension_version("not-a-version"), "0.0.0");
    assert!(try_normalize_extension_version("not-a-version").is_err());
}
