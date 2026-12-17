use crate::settings::{
    canonical::{effective_hash, layer_hash, missing_hash},
    document::{parse_file, parse_flag},
    storage::{FileTarget, ensure_gitignore},
};
use configuration_and_feature_flags_contracts::settings::{SettingsError, WritableSource};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tempfile::tempdir;

const WAIT: Duration = Duration::from_secs(10);

#[test]
fn document_hashes_match_the_public_vectors() {
    assert_eq!(
        layer_hash(&parse_flag(r#"{"temperature":0.5}"#).unwrap())
            .unwrap()
            .to_string(),
        "15c7b0a5f13f97462b6edbe1a823901fffdd6820fcc0eaac30e66da9c41f3f28"
    );
    assert_eq!(
        layer_hash(&parse_flag(r#"{"model":"model-a"}"#).unwrap())
            .unwrap()
            .to_string(),
        "611db92f12069d8bd067c9e0f36efd68866e0903e86c7029d97d07460b50150b"
    );
    let combined = parse_flag(r#"{"temperature":0.80,"model":"model-a"}"#).unwrap();
    assert_eq!(
        effective_hash(&combined).unwrap().to_string(),
        "5b41443fd20af8058d78650eae01381fd3dbe7ef7b74cae9d09586aac21cc7ce"
    );
    assert_ne!(missing_hash(), layer_hash(&Default::default()).unwrap());
}

#[test]
fn canonical_numbers_preserve_unknown_precision_and_exact_exponents() {
    let vectors = [
        ("1.0000", "1"),
        ("-0e+42", "0"),
        ("10.00100e-5", "0.00010001"),
        ("0.000001", "0.000001"),
        ("1.23E-007", "1.23e-7"),
        ("1.20000e+20", "120000000000000000000"),
        ("100e19", "1e21"),
        (
            "9999999999999999999999999.00100",
            "9.999999999999999999999999001e24",
        ),
        (
            "-0.10E+10000000000000000000000",
            "-1e9999999999999999999999",
        ),
        ("0.001e-999999999999999999999", "1e-1000000000000000000002"),
    ];
    for (input, expected) in vectors {
        let doc = parse_flag(&format!(r#"{{"n":{input}}}"#)).unwrap();
        let expected = Sha256::digest(format!(r#"{{"n":{expected}}}"#).as_bytes());
        assert_eq!(
            effective_hash(&doc).unwrap().as_bytes().as_slice(),
            expected.as_slice(),
            "{input}"
        );
    }
    let a = parse_flag(r#"{"n":9007199254740992}"#).unwrap();
    let b = parse_flag(r#"{"n":9007199254740993}"#).unwrap();
    assert_ne!(layer_hash(&a).unwrap(), layer_hash(&b).unwrap());
}

#[test]
fn canonical_strings_and_array_order_follow_the_specification() {
    let doc = parse_flag(r#"{"é":[2,1],"\u0061":{"t":"\b\t\n\u0000\u001f\"\\/"}}"#).unwrap();
    let expected = r#"{"a":{"t":"\u0008\u0009\u000a\u0000\u001f\"\\/"},"é":[2,1]}"#;
    let hash = Sha256::digest(expected.as_bytes());
    assert_eq!(
        effective_hash(&doc).unwrap().as_bytes().as_slice(),
        hash.as_slice()
    );
}

#[test]
fn jsonc_legacy_encodings_strict_cli_and_unknown_keys() {
    let text = " /* 说明 */ {\"text\":\"// 漢😀 /*x*/\", \"list\":[3, /*s*/ ], //c\r\n\"$serde_json::private::Number\":\"abc\",} ";
    let ordinary = parse_file(text.as_bytes()).unwrap();
    assert_eq!(ordinary["text"], "// 漢😀 /*x*/");
    assert_eq!(ordinary["list"], serde_json::json!([3]));
    assert_eq!(ordinary["$serde_json::private::Number"], "abc");
    for little in [true, false] {
        let mut encoded = if little {
            vec![255, 254]
        } else {
            vec![254, 255]
        };
        encoded.extend(text.encode_utf16().flat_map(|c| {
            if little {
                c.to_le_bytes()
            } else {
                c.to_be_bytes()
            }
        }));
        assert_eq!(parse_file(&encoded).unwrap(), ordinary);
    }
    assert_eq!(
        parse_file(&[&[239, 187, 191][..], text.as_bytes()].concat()).unwrap(),
        ordinary
    );
    assert!(parse_flag(text).is_err());
    assert!(parse_flag("  {}  ").is_ok());
    for malformed in [
        r#"{,}"#,
        r#"{"a":[,]}"#,
        r#"{"a":[0,,]}"#,
        r#"{"a":1,"\u0061":2}"#,
        r#"{"a":"\q"}"#,
        "null",
        "[]",
        "/*unterminated",
    ] {
        assert!(parse_file(malformed.as_bytes()).is_err(), "{malformed}");
    }
    assert!(parse_file(&[255, 254, 0]).is_err());
    assert!(parse_file(&[255, 254, 0, 216]).is_err());
    assert!(parse_file(&[0xff, 0xfe, 0, 0]).is_err());
}

fn target(root: &Path) -> FileTarget {
    FileTarget::resolve(root, Path::new(".cac/settings.json")).unwrap()
}

#[test]
fn absent_reads_and_noops_do_not_create_the_document() {
    let root = tempdir().unwrap();
    let target = target(root.path());
    assert!(target.read().unwrap().is_none());
    assert!(!root.path().join(".cac").exists());
    let mut guard = target.lock(WritableSource::Project, WAIT).unwrap();
    assert_eq!(guard.hash(), &missing_hash());
    assert!(guard.document().is_none());
    assert!(!guard.commit(Default::default()).unwrap().changed);
    assert!(!target.path().exists());
    let result = guard.commit(parse_flag(r#"{"a":1}"#).unwrap()).unwrap();
    assert!(result.changed);
    assert_eq!(guard.hash(), &result.hash);
    let bytes = fs::read(target.path()).unwrap();
    assert!(
        !guard
            .commit(parse_flag(r#"{"a":1.00}"#).unwrap())
            .unwrap()
            .changed
    );
    assert_eq!(fs::read(target.path()).unwrap(), bytes);
}

#[test]
fn external_change_between_comparison_and_commit_is_preserved() {
    let root = tempdir().unwrap();
    let target = target(root.path());
    let mut writer = target.lock(WritableSource::Project, WAIT).unwrap();
    writer.compare(&missing_hash()).unwrap();
    fs::write(target.path(), r#"{"other":"editor"}"#).unwrap();
    let current = layer_hash(&parse_flag(r#"{"other":"editor"}"#).unwrap()).unwrap();
    assert!(
        matches!(writer.commit(parse_flag(r#"{"mine":1}"#).unwrap()),
        Err(SettingsError::LayerHashConflict{current_hash,expected_hash,..}) if current_hash==current && expected_hash==missing_hash())
    );
    assert_eq!(target.read().unwrap().unwrap()["other"], "editor");
    fs::write(target.path(), b"{oops").unwrap();
    assert!(matches!(
        writer.commit(Default::default()),
        Err(SettingsError::SourceSyntax(_))
    ));
    assert_eq!(fs::read(target.path()).unwrap(), b"{oops");
}

#[test]
fn staged_settings_never_replace_an_editor_change_detected_after_sync() {
    for (initial, editor) in [
        (None, r#"{"new":"editor"}"#),
        (Some(r#"{"n":1}"#), r#"{"n":2}"#),
        // An atomic editor save can replace the file and its ACL without changing its hash.
        (Some(r#"{"n":1}"#), r#"{ "n": 1 }"#),
    ] {
        let root = tempdir().unwrap();
        let target = target(root.path());
        fs::create_dir(target.parent()).unwrap();
        if let Some(bytes) = initial {
            fs::write(target.path(), bytes).unwrap();
        }
        let writer = target.lock(WritableSource::Project, WAIT).unwrap();
        let original = super::load(&writer.directory, target.name()).unwrap();
        let staged = super::publish::stage(
            &writer.directory,
            original.as_ref().map(|r| &r.file),
            br#"{"mine":1}"#,
        )
        .unwrap();
        let replacement = target.parent().join("editor.tmp");
        fs::write(&replacement, editor).unwrap();
        if initial.is_some() {
            fs::remove_file(target.path()).unwrap();
        }
        fs::rename(replacement, target.path()).unwrap();
        let result = writer.publish_staged(staged, original.as_ref().map(|r| &r.stamp));
        let editor_hash = layer_hash(&parse_flag(editor).unwrap()).unwrap();
        if editor_hash == *writer.hash() {
            assert!(matches!(result, Err(SettingsError::SourceBusy(_))));
        } else {
            assert!(
                matches!(result, Err(SettingsError::LayerHashConflict { current_hash, .. }) if current_hash == editor_hash)
            );
        }
        assert_eq!(fs::read_to_string(target.path()).unwrap(), editor);
        assert!(!fs::read_dir(target.parent()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".cac-write-")
        }));
    }
}

#[test]
fn migrated_legacy_file_is_readable_utf8_without_bom() {
    let root = tempdir().unwrap();
    let target = target(root.path());
    fs::create_dir(root.path().join(".cac")).unwrap();
    let mut bytes = vec![255, 254];
    bytes.extend(
        r#"{"sandbox":{"enabled":true}, /* keep unknown */ "unknown":[18446744073709551617,1.2300000000000000000001,-1e9999999999999999999999],}"#
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
    );
    fs::write(target.path(), bytes).unwrap();
    let mut lock = target.lock(WritableSource::Project, WAIT).unwrap();
    let mut draft = lock.document().unwrap().clone();
    let old = draft.remove("sandbox").unwrap();
    draft.insert("sandboxEnabled".into(), old["enabled"].clone());
    let saved = lock.commit(draft.clone()).unwrap();
    assert!(saved.changed);
    assert_eq!(target.read().unwrap().unwrap(), draft);
    let updated = fs::read_to_string(target.path()).unwrap();
    assert!(updated.starts_with('{'));
    let persisted = parse_file(updated.as_bytes()).unwrap();
    let numbers = persisted["unknown"].as_array().unwrap();
    let tokens: Vec<_> = numbers
        .iter()
        .map(|value| value.as_number().unwrap().as_str())
        .collect();
    assert_eq!(
        tokens,
        [
            "18446744073709551617",
            "1.2300000000000000000001",
            "-1e9999999999999999999999"
        ]
    );
}

fn worker(root: &Path, mode: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "settings::storage::tests::storage_process_child"])
        .env("CAC_SETTINGS_UNIT_ROOT", root)
        .env("CAC_SETTINGS_UNIT_MODE", mode);
    cmd
}

#[test]
fn storage_process_child() {
    let Some(root) = std::env::var_os("CAC_SETTINGS_UNIT_ROOT").map(PathBuf::from) else {
        return;
    };
    let mode = std::env::var("CAC_SETTINGS_UNIT_MODE").unwrap();
    let target = target(&root);
    let result = if mode == "timeout" {
        assert!(matches!(
            target.lock(WritableSource::Project, Duration::from_millis(150)),
            Err(SettingsError::LockTimeout { .. })
        ));
        "timeout"
    } else {
        let mut lock = target.lock(WritableSource::Project, WAIT).unwrap();
        match lock.compare(&missing_hash()) {
            Ok(()) => {
                lock.commit(parse_flag(&format!(r#"{{"winner":"{mode}"}}"#)).unwrap())
                    .unwrap();
                "committed"
            }
            Err(SettingsError::LayerHashConflict { current_hash, .. }) => {
                assert_eq!(current_hash, layer_hash(lock.document().unwrap()).unwrap());
                "conflict"
            }
            Err(other) => panic!("{other:?}"),
        }
    };
    fs::write(root.join(mode), result).unwrap();
}

#[test]
fn two_processes_compare_one_layer_under_one_physical_lock() {
    let root = tempdir().unwrap();
    let target = target(root.path());
    let first = target.lock(WritableSource::Project, WAIT).unwrap();
    assert!(worker(root.path(), "timeout").status().unwrap().success());
    assert_eq!(
        fs::read_to_string(root.path().join("timeout")).unwrap(),
        "timeout"
    );
    drop(first);
    let mut a = worker(root.path(), "writer-a").spawn().unwrap();
    let mut b = worker(root.path(), "writer-b").spawn().unwrap();
    assert!(a.wait().unwrap().success());
    assert!(b.wait().unwrap().success());
    let winner = target.read().unwrap().unwrap()["winner"]
        .as_str()
        .unwrap()
        .to_owned();
    let loser = if winner == "writer-a" {
        "writer-b"
    } else {
        "writer-a"
    };
    assert_eq!(
        fs::read_to_string(root.path().join(winner)).unwrap(),
        "committed"
    );
    assert_eq!(
        fs::read_to_string(root.path().join(loser)).unwrap(),
        "conflict"
    );
}

#[test]
fn gitignore_uses_a_separate_locked_append_and_keeps_existing_content() {
    let root = tempdir().unwrap();
    let file = root.path().join(".gitignore");
    fs::write(&file, b"# local\r\nother").unwrap();
    ensure_gitignore(root.path()).unwrap();
    ensure_gitignore(root.path()).unwrap();
    assert_eq!(
        fs::read(file).unwrap(),
        b"# local\r\nother\r\n.cac/settings.local.json\r\n"
    );
}

fn test_git(root: &Path, args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("empty-git-config"))
        .args(args)
        .status()
}

fn init_test_repo(root: &Path) -> bool {
    match test_git(root, &["init", "--quiet"]) {
        Ok(status) => {
            assert!(status.success());
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => panic!("git init: {e}"),
    }
}

fn git_ignores_local(root: &Path) -> bool {
    match test_git(
        root,
        &[
            "check-ignore",
            "--no-index",
            "--quiet",
            ".cac/settings.local.json",
        ],
    )
    .unwrap()
    .code()
    {
        Some(0) => true,
        Some(1) => false,
        code => panic!("git check-ignore exited with {code:?}"),
    }
}

#[test]
fn gitignore_repairs_last_matching_negation_and_preserves_unrelated_rules() {
    let root = tempdir().unwrap();
    let file = root.path().join(".gitignore");
    let git_available = init_test_repo(root.path());
    fs::create_dir(root.path().join(".cac")).unwrap();
    fs::write(root.path().join(".cac/settings.local.json"), "{}").unwrap();
    for exception in [
        b"!.cac/settings.local.json".as_slice(),
        b"!**/settings.*.json",
        // Git treats braces literally and this positive rule cannot cancel the negation.
        b"!*.json\r\n.cac/{settings.local.json,other}",
    ] {
        let original = [
            b"\xef\xbb\xbf/.cac/settings.local.json\r\n".as_slice(),
            exception,
            b"\r\n# keep",
        ]
        .concat();
        fs::write(&file, original).unwrap();
        if git_available {
            assert!(!git_ignores_local(root.path()));
        }
        ensure_gitignore(root.path()).unwrap();
        ensure_gitignore(root.path()).unwrap();
        if git_available {
            assert!(git_ignores_local(root.path()));
        }
        assert_eq!(
            fs::read(&file).unwrap(),
            [
                b"\xef\xbb\xbf".as_slice(),
                exception,
                b"\r\n# keep\r\n.cac/settings.local.json\r\n"
            ]
            .concat()
        );
    }
    let unaffected = b".cac/settings.local.json\n!README.md\n";
    fs::write(&file, unaffected).unwrap();
    ensure_gitignore(root.path()).unwrap();
    assert_eq!(fs::read(&file).unwrap(), unaffected);
}

#[test]
fn case_dependent_rules_follow_the_worktrees_git_configuration() {
    let root = tempdir().unwrap();
    if !init_test_repo(root.path()) {
        return;
    }
    let dir = root.path().join(".cac");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("settings.local.json"), "{}").unwrap();
    let nested = dir.join(".gitignore");
    let rules = root.path().join(".gitignore");
    for (setting, fold) in [("false", false), ("true", true)] {
        assert!(
            test_git(
                root.path(),
                &["config", "--local", "core.ignoreCase", setting]
            )
            .unwrap()
            .success()
        );
        let before = ".cac/settings.local.json\n!**/SETTINGS.LOCAL.JSON\n";
        fs::write(&rules, before).unwrap();
        fs::write(&nested, "").unwrap();
        assert_eq!(git_ignores_local(root.path()), !fold);
        ensure_gitignore(root.path()).unwrap();
        assert!(git_ignores_local(root.path()));
        assert_eq!(
            fs::read_to_string(&rules).unwrap(),
            if fold {
                "!**/SETTINGS.LOCAL.JSON\n.cac/settings.local.json\n"
            } else {
                before
            }
        );

        fs::write(&rules, "# project\n").unwrap();
        fs::write(&nested, "!SETTINGS.LOCAL.JSON\n").unwrap();
        assert_eq!(ensure_gitignore(root.path()).is_ok(), !fold);
        assert_eq!(git_ignores_local(root.path()), !fold);
        assert_eq!(
            fs::read_to_string(&rules).unwrap(),
            if fold {
                "# project\n"
            } else {
                "# project\n.cac/settings.local.json\n"
            }
        );
        assert_eq!(
            fs::read_to_string(&nested).unwrap(),
            "!SETTINGS.LOCAL.JSON\n"
        );
    }
}

#[test]
fn ambiguous_rules_without_a_worktree_leave_existing_rules_untouched() {
    let root = tempdir().unwrap();
    let dir = root.path().join(".cac");
    fs::create_dir(&dir).unwrap();
    let rules = root.path().join(".gitignore");
    fs::write(&rules, "# project\n").unwrap();
    fs::write(dir.join(".gitignore"), "!SETTINGS.LOCAL.JSON\n").unwrap();
    assert!(matches!(
        ensure_gitignore(root.path()),
        Err(SettingsError::InvalidTarget(_))
    ));
    assert_eq!(fs::read_to_string(&rules).unwrap(), "# project\n");
    // The two modes traverse different parents but ultimately both exclude the file.
    fs::write(&rules, ".CAC/\n.cac/settings.local.json\n").unwrap();
    fs::write(dir.join(".gitignore"), "").unwrap();
    ensure_gitignore(root.path()).unwrap();
}

#[test]
fn nested_gitignore_override_is_reported_without_rewriting_the_users_file() {
    let root = tempdir().unwrap();
    let dir = root.path().join(".cac");
    fs::create_dir(&dir).unwrap();
    let nested = dir.join(".gitignore");
    let user_rules = "!settings*.json\n{settings.local.json,other}\n";
    fs::write(&nested, user_rules).unwrap();
    assert!(matches!(
        ensure_gitignore(root.path()),
        Err(SettingsError::InvalidTarget(_))
    ));
    assert_eq!(fs::read_to_string(&nested).unwrap(), user_rules);
    fs::write(root.path().join(".gitignore"), ".cac/\n").unwrap();
    ensure_gitignore(root.path()).unwrap();
}

#[test]
fn hardlinks_and_parent_traversal_are_refused() {
    let root = tempdir().unwrap();
    assert!(FileTarget::resolve(root.path(), Path::new("../outside")).is_err());
    let a = root.path().join("a");
    fs::write(&a, b"{}").unwrap();
    let b = root.path().join("b");
    fs::hard_link(&a, &b).unwrap();
    let alias = FileTarget::resolve(root.path(), &b).unwrap();
    assert!(alias.read().is_err());
    assert!(alias.lock(WritableSource::Project, WAIT).is_err());
    assert_eq!(fs::read(a).unwrap(), b"{}");
}

#[cfg(unix)]
#[test]
fn readback_rejects_a_detached_directory_even_with_an_identical_live_document() {
    let root = tempdir().unwrap();
    let target = target(root.path());
    let mut locked = target.lock(WritableSource::Project, WAIT).unwrap();
    let hash = locked
        .commit(parse_flag(r#"{"n":7}"#).unwrap())
        .unwrap()
        .hash;
    fs::rename(target.parent(), root.path().join("original")).unwrap();
    fs::create_dir(target.parent()).unwrap();
    fs::write(target.path(), br#"{"n":7}"#).unwrap();
    assert!(matches!(
        locked.confirm_published(hash),
        Err(SettingsError::CommitUnconfirmed { .. })
    ));
}

#[cfg(unix)]
#[test]
fn gitignore_verification_detects_a_directory_move_during_readback() {
    let root = tempdir().unwrap();
    let project = root.path().join("project");
    fs::create_dir(&project).unwrap();
    ensure_gitignore(&project).unwrap();
    let bound = super::Directory::open(&project, false).unwrap();
    let target = FileTarget::resolve(&project, Path::new(".gitignore")).unwrap();
    let outcome = super::checked_entry(&bound, &target, |raw| {
        fs::rename(&project, root.path().join("detached")).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(project.join(".gitignore"), &raw.unwrap().bytes).unwrap();
        Ok(())
    });
    assert!(outcome.is_err());
}

#[cfg(unix)]
#[test]
fn symlink_binding_permissions_and_retargeting() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempdir().unwrap();
    let outside = tempdir().unwrap();
    fs::create_dir(root.path().join("original")).unwrap();
    symlink("original", root.path().join("alias")).unwrap();
    let target = FileTarget::resolve(root.path(), Path::new("alias/settings.json")).unwrap();
    let mut guard = target.lock(WritableSource::Project, WAIT).unwrap();
    guard.commit(parse_flag(r#"{"a":1}"#).unwrap()).unwrap();
    assert_eq!(
        fs::metadata(target.path()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::set_permissions(target.path(), fs::Permissions::from_mode(0o640)).unwrap();
    guard.commit(parse_flag(r#"{"a":2}"#).unwrap()).unwrap();
    assert_eq!(
        fs::metadata(target.path()).unwrap().permissions().mode() & 0o777,
        0o640
    );
    fs::remove_file(root.path().join("alias")).unwrap();
    symlink(outside.path(), root.path().join("alias")).unwrap();
    assert!(guard.commit(parse_flag(r#"{"a":3}"#).unwrap()).is_err());
    assert!(!outside.path().join("settings.json").exists());
}

#[test]
fn private_input_creation_does_not_reuse_or_truncate_an_existing_file() {
    use std::io::Write;
    let root = tempdir().unwrap();
    let path = root.path().join("child-input");
    let mut f = crate::settings::storage::create_private_file(&path).unwrap();
    f.write_all(b"private").unwrap();
    f.sync_all().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"private");
    assert_eq!(
        crate::settings::storage::create_private_file(&path)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn restoring_modification_time_does_not_hide_an_external_edit() {
    let root = tempdir().unwrap();
    let target = target(root.path());
    fs::create_dir(target.parent()).unwrap();
    fs::write(target.path(), br#"{"n":1}"#).unwrap();
    let mut writer = target.lock(WritableSource::Project, WAIT).unwrap();
    let old_time = fs::metadata(target.path()).unwrap().modified().unwrap();
    fs::write(target.path(), br#"{"n":2}"#).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(target.path())
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old_time))
        .unwrap();
    assert!(matches!(
        writer.commit(parse_flag(r#"{"n":3}"#).unwrap()),
        Err(SettingsError::LayerHashConflict { .. })
    ));
    assert_eq!(target.read().unwrap().unwrap()["n"], serde_json::json!(2));
}

#[test]
fn read_only_documents_keep_their_contents() {
    let root = tempdir().unwrap();
    let target = target(root.path());
    fs::create_dir(target.parent()).unwrap();
    fs::write(target.path(), b"{}").unwrap();
    let original = fs::metadata(target.path()).unwrap().permissions();
    let mut ro = original.clone();
    ro.set_readonly(true);
    fs::set_permissions(target.path(), ro).unwrap();
    let mut writer = target.lock(WritableSource::Project, WAIT).unwrap();
    let result = writer.commit(parse_flag(r#"{"x":true}"#).unwrap());
    fs::set_permissions(target.path(), original).unwrap();
    assert!(result.is_err());
    assert_eq!(fs::read(target.path()).unwrap(), b"{}");
}

#[test]
fn existing_settings_acl_probe_does_not_conflict_with_publication() {
    let root = tempdir().unwrap();
    let target = target(root.path());
    fs::create_dir(target.parent()).unwrap();
    fs::write(target.path(), r#"{"permissions":{}}"#).unwrap();
    let mut writer = target.lock(WritableSource::Project, WAIT).unwrap();
    let draft = parse_flag(r#"{"permissions":{"deny":["tool"]}}"#).unwrap();
    assert!(writer.commit(draft.clone()).unwrap().changed);
    assert_eq!(target.read().unwrap(), Some(draft));
}
