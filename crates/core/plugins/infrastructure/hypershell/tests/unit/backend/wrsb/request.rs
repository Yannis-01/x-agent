use super::super::request::{Backend, RequestContext, build_request};
use sandbox_execution_contracts::{
    FileRestrictions, NetworkRestrictions, Restrictions, SandboxRunRequest,
};
use std::{ffi::OsString, path::PathBuf, time::Duration};

/// A path built the same way on every platform.
fn path(relative: &str) -> PathBuf {
    std::env::current_dir().unwrap().join(relative)
}

fn text(path: PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

fn request() -> SandboxRunRequest {
    SandboxRunRequest {
        argv: vec![path("tools/shell").into_os_string(), "-c".into()],
        tool: sandbox_execution_contracts::CommandTool::PowerShell,
        cwd: path("work"),
        env: [(OsString::from("HOME"), Some(OsString::from("/home/me")))].into_iter().collect(),
        stdin: None,
        timeout: Some(Duration::from_secs(5)),
        max_output_bytes: 4096,
        restrictions: Restrictions {
            filesystem: FileRestrictions {
                read_write: vec![path("work")],
                read_only: vec![path("notes")],
                deny_read: vec![path("secrets")],
                deny_write: vec![],
            },
            network: NetworkRestrictions::allowlist(vec!["example.com".into()]),
        },
        cancellation: core_contracts::CancellationToken::new(),
        audit_log_directory: None,
    background: false,
    }
}

#[test]
fn elevated_request_carries_every_restriction() {
    let json = build_request(&request(), &RequestContext { mode: sandbox_execution_contracts::Mode::Elevated }).unwrap();
    assert_eq!(json.backend, Backend::Elevated);
    assert_eq!(json.policy.network, "allowed");
    assert_eq!(json.policy.write_roots, vec![text(path("work"))]);
    assert_eq!(json.policy.deny_read, vec![text(path("secrets"))]);
    assert_eq!(json.policy.read_roots, vec![text(path("notes"))]);
    assert_eq!(json.policy.domains.allowed, vec!["example.com"]);
    assert_eq!(json.policy.resources.wall_time_ms, 5000);
    assert_eq!(json.policy.resources.max_output_bytes, 4096);
    assert_eq!(json.timeout_ms, Some(5000));
    // No audit folder was named, so the file log is explicitly switched off.
    assert!(!json.audit.enabled);
}

#[test]
fn unelevated_request_omits_what_that_mode_refuses() {
    let json = build_request(&request(), &RequestContext { mode: sandbox_execution_contracts::Mode::Unelevated }).unwrap();
    assert!(json.policy.deny_read.is_empty());
    assert!(json.policy.read_roots.is_empty());
    assert!(json.policy.domains.allowed.is_empty());
    // Writable roots are accepted in both modes.
    assert_eq!(json.policy.write_roots, vec![text(path("work"))]);
}

#[test]
fn a_blocked_network_and_an_audit_folder_are_written_as_given() {
    let mut request = request();
    request.restrictions.network = NetworkRestrictions::offline();
    request.audit_log_directory = Some(path("logs"));
    request.timeout = None;
    let json = build_request(&request, &RequestContext { mode: sandbox_execution_contracts::Mode::Elevated }).unwrap();
    assert_eq!(json.policy.network, "blocked");
    assert!(json.audit.enabled);
    assert_eq!(json.audit.directory.as_deref(), Some(text(path("logs")).as_str()));
    // No time limit: the sandbox reads zero as unlimited.
    assert_eq!(json.policy.resources.wall_time_ms, 0);
    assert_eq!(json.timeout_ms, None);
}

#[test]
fn the_request_serializes_to_the_documented_field_names() {
    let json = build_request(&request(), &RequestContext { mode: sandbox_execution_contracts::Mode::Unelevated }).unwrap();
    let value = serde_json::to_value(&json).unwrap();
    assert_eq!(value["version"], 1);
    assert_eq!(value["backend"], "unelevated");
    assert!(value["policy"]["deny_read"].is_null());
    assert!(value["policy"]["domains"].is_null());
    assert_eq!(value["audit"]["format"], "json");
    assert_eq!(value["env"]["HOME"], "/home/me");
}
