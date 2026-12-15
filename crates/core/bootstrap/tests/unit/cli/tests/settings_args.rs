use super::{ConfigSource::*, extract};
use std::ffi::{OsStr, OsString};

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

#[test]
fn local_settings_are_removed_without_reordering_the_invocation() {
    let json = r#"{"note":"a=b --setting-sources"}"#;
    for (input, expected) in [
        (vec!["--settings", json, "-p", "hello"], vec!["-p", "hello"]),
        (vec!["-p", "--settings", json, "hello"], vec!["-p", "hello"]),
        (
            vec!["--print", "serve", "--settings", json],
            vec!["--print", "serve"],
        ),
        (
            vec!["--settings", json, "--standalone", "hello"],
            vec!["--standalone", "hello"],
        ),
        (
            vec!["--standalone", "--settings", json, "hello"],
            vec!["--standalone", "hello"],
        ),
        (vec!["--settings", json], vec![]),
    ] {
        let mut argv = args(&input);
        let parsed = extract(&mut argv).unwrap();
        assert!(parsed.accept_inherited);
        assert_eq!(parsed.settings.as_deref(), Some(OsStr::new(json)));
        assert_eq!(parsed.sources, None);
        assert_eq!(argv, args(&expected));
    }
}

#[test]
fn file_sources_are_a_set_in_priority_order() {
    let mut argv = args(&[
        "--setting-sources=localSettings, projectSettings, user,additionalSettings,userLocalSettings,userSettings,local,project",
        "--settings=C:/work profiles/a=b.json",
        "-p",
        "ask",
    ]);
    let parsed = extract(&mut argv).unwrap();
    assert_eq!(
        parsed.settings.as_deref(),
        Some(OsStr::new("C:/work profiles/a=b.json"))
    );
    assert_eq!(
        parsed.sources,
        Some(vec![User, UserLocal, Additional, Project, Local])
    );
    assert_eq!(argv, args(&["-p", "ask"]));

    for input in [vec!["--setting-sources="], vec!["--setting-sources", ""]] {
        let mut argv = args(&input);
        let parsed = extract(&mut argv).unwrap();
        assert_eq!(parsed.sources, Some(Vec::new()));
        assert!(parsed.accept_inherited);
        assert!(argv.is_empty());
    }
}

#[test]
fn local_entry_points_accept_inherited_settings() {
    for input in [
        vec![],
        vec!["--standalone"],
        vec!["-p", "ask"],
        vec!["--print=--settings=x"],
        vec!["hello"],
    ] {
        let mut argv = args(&input);
        let parsed = extract(&mut argv).unwrap();
        assert!(parsed.accept_inherited);
        assert!(parsed.settings.is_none());
        assert_eq!(argv, args(&input));
    }
}

#[test]
fn option_values_and_literal_arguments_are_not_settings() {
    let mut argv = args(&[
        "--system-prompt",
        "--settings=literal",
        "--append-system-prompt=--replay",
        "--setting-sources",
        "local,user",
        "--",
        "--settings",
        "--binary",
    ]);
    let parsed = extract(&mut argv).unwrap();
    assert!(parsed.accept_inherited);
    assert_eq!(parsed.settings, None);
    assert_eq!(parsed.sources, Some(vec![User, Local]));
    assert_eq!(
        argv,
        args(&[
            "--system-prompt",
            "--settings=literal",
            "--append-system-prompt=--replay",
            "--",
            "--settings",
            "--binary",
        ])
    );
    let mut argv = args(&[
        "--server-token",
        "--settings",
        "--",
        "--setting-sources=bad",
    ]);
    let parsed = extract(&mut argv).unwrap();
    assert!(!parsed.accept_inherited);
    assert_eq!(parsed.settings, None);
    assert_eq!(argv.len(), 4);
}

#[test]
fn management_commands_and_help_never_load_user_supplied_settings() {
    for input in [
        vec!["serve", "--settings", "profile.yaml"],
        vec![
            "--output-format",
            "json",
            "serve",
            "--settings=profile.yaml",
        ],
        vec!["--output-format=text", "plugins", "validate", "--settings"],
        vec!["auth", "login", "--settings=test"],
        vec!["service-install", "--settings", "value"],
        vec!["--data-dir", "data"],
        vec!["resident-connect", "--data-dir", "data"],
        vec!["--help"],
        vec!["-V"],
    ] {
        let mut argv = args(&input);
        let parsed = extract(&mut argv).unwrap();
        assert!(!parsed.accept_inherited);
        assert!(parsed.settings.is_none() && parsed.sources.is_none());
        assert_eq!(argv, args(&input));
    }
    let mut argv = args(&["--settings", "unused.json", "--help"]);
    let parsed = extract(&mut argv).unwrap();
    assert!(!parsed.accept_inherited && parsed.settings.is_none());
    assert_eq!(argv, args(&["--help"]));
}

#[test]
fn remote_and_replay_modes_cannot_apply_settings() {
    for input in [
        vec!["--server-url=https://example.invalid"],
        vec!["--server-token", "private"],
        vec!["--auth-token=private"],
        vec!["--binary", "core"],
        vec!["--replay"],
        vec!["--terminal-check"],
    ] {
        let mut argv = args(&input);
        assert!(!extract(&mut argv).unwrap().accept_inherited);
        argv.push("--settings=private".into());
        let error = extract(&mut argv).err().unwrap();
        assert!(!error.contains("private"));
    }
}

#[test]
fn invalid_invocations_are_unchanged_and_diagnostics_omit_values() {
    for input in [
        vec!["--settings"],
        vec!["--settings="],
        vec!["--settings", "--help"],
        vec!["--settings", "private", "--settings={}"],
        vec!["--setting-sources"],
        vec!["--setting-sources", "--"],
        vec!["--setting-sources=user", "--setting-sources=user"],
        vec!["--setting-sources=flagSettings"],
        vec!["--setting-sources=pluginSettings"],
        vec!["--setting-sources=additional"],
        vec!["--setting-sources=userLocal"],
        vec!["--setting-sources=user,,project"],
        vec!["--setting-sources=user,private"],
        vec!["--settings=private", "serve", "--settings", "profile.yaml"],
        vec!["--setting-sources=user", "auth", "status"],
    ] {
        let mut argv = args(&input);
        let error = extract(&mut argv).err().unwrap();
        assert!(!error.contains("private"));
        assert_eq!(argv, args(&input));
    }
}

#[cfg(unix)]
#[test]
fn non_unicode_paths_survive_separate_and_attached_forms() {
    use std::os::unix::ffi::OsStringExt;
    let path = OsString::from_vec(b"config-\xff.json".to_vec());
    let mut inline = OsString::from("--settings=");
    inline.push(&path);
    for mut argv in [vec!["--settings".into(), path.clone()], vec![inline]] {
        assert_eq!(extract(&mut argv).unwrap().settings.as_ref(), Some(&path));
        assert!(argv.is_empty());
    }
}
