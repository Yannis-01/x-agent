use super::*;

fn config() -> ReleaseQueryConfig {
    ReleaseQueryConfig {
        version: "3.0.0".into(),
        commit_id: None,
        build_time: None,
        package_type: "Windows-corefull".into(),
        client_type: "cli3.x".into(),
        disable_update: false,
        force_endpoint: None,
        latest_endpoint: None,
        access_endpoint: None,
        online: None,
    }
}

fn package(kind: &str, name: &str) -> ReleasePackage {
    ReleasePackage {
        version: "4.0.0".into(),
        package_type: kind.into(),
        download_url: format!("https://example.invalid/{name}"),
        signature_url: None,
        package_name: name.into(),
        tag: None,
        create_time: None,
        commit_id: None,
        build_time: None,
        sha256: None,
        gray_group: None,
        release_notes: None,
    }
}

#[test]
fn version_precedence_compares_release_tier_and_each_calendar_field() {
    for (older, newer) in [
        ("alpha-3.2605.04.01", "prod-1.2605.04.01"),
        ("prod-3.2605.04.01", "1.2605.04.01"),
        ("1.2606.09.01", "2.2605.04.01"),
        ("1.2605.09.01", "1.2606.04.01"),
        ("1.2605.04.09", "1.2605.05.01"),
        ("1.2605.04.01.9", "1.2605.04.02.0"),
        ("1.2605.04.01.9.9", "1.2605.04.01.10.0"),
        ("1.2605.04.01.10.9.9", "1.2605.04.01.10.10.0"),
        ("1.2605.04.01.10.10.9", "1.2605.04.01.10.10.10"),
        ("1.2.3-rc.9", "1.2.3-rc.10"),
        ("1.2.3-rc.10", "1.2.3"),
    ] {
        let left = ReleaseVersion::parse(older).unwrap();
        let right = ReleaseVersion::parse(newer).unwrap();
        assert!(left < right, "{older} should precede {newer}");
    }
    assert!(
        ReleaseVersion::parse("v1.2605.04.01-prod").unwrap()
            == ReleaseVersion::parse("prod-1.2605.4.1").unwrap()
    );
    for invalid in [
        "../1.2605.04.01",
        "1.2605.04.01/..",
        r"1.2605.04.01\..",
        "1.2605.04.01:alt",
        "1.2605..01",
        "1.2605.04.01.",
        "1.2605.04.01.1.1.1.1",
    ] {
        assert!(ReleaseVersion::parse(invalid).is_none(), "{invalid}");
    }
}

#[test]
fn windows_fallback_stays_on_the_authorized_release_and_channel() {
    let mut primary = package("Windows-corefull", "full.zip");
    primary.commit_id = Some("aaaaaaa".into());
    let valid = package("Windows", "setup.exe");
    let mut wrong_version = valid.clone();
    wrong_version.version = "4.1.0".into();
    let mut wrong_commit = valid.clone();
    wrong_commit.commit_id = Some("bbbbbbb".into());
    let mut wrong_channel = valid.clone();
    wrong_channel.tag = Some("gray".into());
    let wrong_os = package("Linux_x64", "setup.exe");
    let mislabelled = package("Windows-corefull", "setup.exe");
    let packages = vec![
        wrong_version,
        wrong_commit,
        wrong_channel,
        wrong_os,
        mislabelled,
        primary.clone(),
    ];
    assert!(legacy_installer_fallback(packages.clone(), &config(), &primary).is_none());
    let mut packages = packages;
    packages.push(valid.clone());
    let fallback = legacy_installer_fallback(packages, &config(), &primary).unwrap();
    assert_eq!(fallback.download_url, valid.download_url);
    assert_eq!(fallback.commit_id, primary.commit_id);
    assert!(!supports_silent(&valid));
    assert!(!supports_silent(&package(
        "Windows-NSIS",
        "opaque-download"
    )));
    assert!(!supports_silent(&package("Windows-corefull", "setup.exe")));
    assert!(supports_silent(&primary));
}

#[test]
fn a_forced_windows_executable_without_package_type_uses_the_legacy_type() {
    let rule: ForceRule = serde_json::from_value(serde_json::json!({
        "data": "https://example.invalid/setup.exe?token=asset",
        "packageVersion": "4.0.0",
    }))
    .unwrap();
    let windows = rule.selection(&config()).target.unwrap();
    assert_eq!(windows.package_type, "Windows");
    assert_eq!(
        legacy_installer_kind("/setup.exe", &windows.package_type),
        Some(InstallerKind::Windows)
    );
    let linux = rule
        .selection(&ReleaseQueryConfig {
            package_type: "Linux_x64".into(),
            ..config()
        })
        .target
        .unwrap();
    assert!(legacy_installer_kind("/setup.exe", &linux.package_type).is_none());
}

#[test]
fn forced_package_age_uses_both_available_build_times_and_preserves_current_build_rules() {
    let mut config = ReleaseQueryConfig {
        commit_id: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
        build_time: Some("2026-11-30T00:00:00Z".into()),
        ..config()
    };
    for (version, commit, build_time, accepted) in [
        ("3.0.0", "bbbbbbb", Some("2026-11-29 23:59:59"), false),
        ("3.0.0", "bbbbbbb", Some("2026-11-30T08:00:00+08:00"), false),
        ("3.0.0", "aaaaaaa", Some("2026-11-29 23:59:59"), true),
        ("4.0.0", "bbbbbbb", Some("2026-11-29 23:59:59"), false),
        ("2.0.0", "bbbbbbb", Some("2026-11-29 23:59:59"), false),
        ("2.0.0", "bbbbbbb", Some("2026-11-30T00:00:01Z"), true),
        ("2.0.0", "bbbbbbb", Some("unavailable"), true),
        ("2.0.0", "bbbbbbb", None, true),
    ] {
        let rule: ForceRule = serde_json::from_value(serde_json::json!({
            "data": "https://example.invalid/core.zip",
            "packageVersion": version, "commitId": commit, "buildTime": build_time,
        }))
        .unwrap();
        assert_eq!(
            rule.selection(&config).target.is_some(),
            accepted,
            "{version}, {commit}, {build_time:?}"
        );
    }

    config.build_time = None;
    let rule: ForceRule = serde_json::from_value(serde_json::json!({
        "data": "https://example.invalid/core.zip",
        "packageVersion": "2.0.0", "commitId": "bbbbbbb", "buildTime": "2026-11-29T00:00:00Z",
    }))
    .unwrap();
    assert!(rule.selection(&config).target.is_some());
}

#[test]
fn silent_selection_uses_newer_complete_packages_and_checks_rebuild_age_and_revision() {
    let config = ReleaseQueryConfig {
        commit_id: Some("a".repeat(40)),
        build_time: Some("2026-11-25T00:00:00Z".into()),
        ..config()
    };
    let newer = package("Windows-corefull", "full.zip");
    let mut legacy = package("Windows", "newer.exe");
    legacy.version = "5.0.0".into();
    let mut rebuild = package("Windows-corefull", "rebuild.zip");
    rebuild.version = config.version.clone();
    rebuild.commit_id = Some("bbbbbbb".into());
    rebuild.create_time = Some("2026-11-26T00:00:00Z".into());

    assert_eq!(
        silent_offer(vec![legacy, rebuild.clone(), newer.clone()], &config),
        Some(newer)
    );
    assert_eq!(
        silent_offer(vec![rebuild.clone()], &config),
        Some(rebuild.clone())
    );

    let mut older = rebuild.clone();
    older.build_time = Some("2026-11-24T00:00:00Z".into());
    let mut already_installed = rebuild.clone();
    already_installed.commit_id = Some("aaaaaaa".into());
    rebuild.create_time = None;
    assert!(silent_offer(vec![older, already_installed, rebuild], &config).is_none());
}

#[test]
fn rollback_link_is_selected_from_the_authorized_version_and_platform() {
    let mut authorized = package("Windows-corefull", "full.zip");
    authorized.tag = Some("enterprise".into());
    let mut invalid_url = authorized.clone();
    invalid_url.create_time = Some("2026-12-01T00:00:00Z".into());
    invalid_url.download_url = "file:///tmp/alternate.zip".into();
    let mut other_version = authorized.clone();
    other_version.version = "5.0.0".into();
    let foreign = package("Linux_x64-corefull", "linux.zip");
    let legacy = package("Windows", "setup.exe");

    let packages = vec![
        invalid_url,
        other_version,
        foreign,
        legacy,
        authorized.clone(),
    ];
    assert_eq!(
        rollback_package(&packages, &config(), "4.0.0"),
        Some(authorized)
    );
}
