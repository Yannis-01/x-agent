use super::*;
use crate::settings::SandboxSettings;
use permission_contracts::directory_scope::SessionDirectoryScope;
use std::path::PathBuf;

fn path(text: &str) -> PathBuf {
    PathBuf::from(text)
}

fn scope() -> SessionDirectoryScope {
    SessionDirectoryScope {
        working_directory: path("/work"),
        read_write_roots: vec![path("/work"), path("/extra")],
        read_only_roots: vec![path("/notes")],
    }
}

fn compose(settings: &SandboxSettings) -> sandbox_execution_contracts::Restrictions {
    RestrictionComposer::new().compose(&RestrictionContext {
        scope: &scope(),
        settings,
    })
}

#[test]
fn session_directories_and_configured_paths_are_unioned() {
    let settings = SandboxSettings {
        allow_read: vec![path("/docs")],
        allow_write: vec![path("/more")],
        ..SandboxSettings::default()
    };
    let restrictions = compose(&settings);
    assert_eq!(restrictions.filesystem.read_write, vec![path("/extra"), path("/more"), path("/work")]);
    assert_eq!(restrictions.filesystem.read_only, vec![path("/docs"), path("/notes")]);
    assert!(restrictions.filesystem.deny_read.is_empty());
}

#[test]
fn denied_reads_win_over_every_allow() {
    let settings = SandboxSettings {
        allow_read: vec![path("/docs")],
        deny_read: vec![path("/docs"), path("/extra")],
        ..SandboxSettings::default()
    };
    let restrictions = compose(&settings);
    // 被禁止读取的目录不再出现在任何允许列表里。
    // 会话的只读目录 /notes 没有被禁止，仍然保留。
    assert_eq!(restrictions.filesystem.read_write, vec![path("/work")]);
    assert_eq!(restrictions.filesystem.read_only, vec![path("/notes")]);
    assert_eq!(restrictions.filesystem.deny_read, vec![path("/docs"), path("/extra")]);
}

#[test]
fn a_path_inside_a_denied_directory_is_denied_too() {
    let settings = SandboxSettings {
        allow_read: vec![path("/secrets/keys")],
        deny_read: vec![path("/secrets")],
        ..SandboxSettings::default()
    };
    assert_eq!(compose(&settings).filesystem.read_only, vec![path("/notes")]);
}

#[test]
fn a_read_only_grant_never_duplicates_a_read_write_grant() {
    let settings = SandboxSettings {
        allow_read: vec![path("/extra")],
        ..SandboxSettings::default()
    };
    assert_eq!(compose(&settings).filesystem.read_only, vec![path("/notes")]);
}

#[test]
fn the_network_follows_the_switch_and_the_domain_list() {
    let unrestricted = compose(&SandboxSettings::default()).network;
    assert!(!unrestricted.blocked && unrestricted.allowed_hosts.is_empty());

    let offline = compose(&SandboxSettings {
        network_enabled: false,
        allowed_domains: vec!["a.example".into()],
        ..SandboxSettings::default()
    })
    .network;
    assert!(offline.blocked);

    let allowlist = compose(&SandboxSettings {
        allowed_domains: vec!["a.example".into()],
        ..SandboxSettings::default()
    })
    .network;
    assert!(!allowlist.blocked);
    assert_eq!(allowlist.allowed_hosts, vec!["a.example"]);
}

#[test]
fn the_permission_mode_never_changes_the_restrictions() {
    // 权限模式不进入统一参数：同样的目录范围总是得到同样的限制。
    let first = compose(&SandboxSettings::default());
    let second = compose(&SandboxSettings::default());
    assert_eq!(first, second);
}