//! The sandbox entry contract: request validation and the capability facts.

use sandbox_execution_contracts::*;
use std::path::PathBuf;
use std::time::Duration;

/// An absolute path on the test host, independent of the platform.
fn absolute(relative: &str) -> PathBuf {
    let root = std::env::current_dir().unwrap();
    let mut path = root.clone();
    path.push(relative);
    path
}

fn request(restrictions: Restrictions) -> SandboxRunRequest {
    SandboxRunRequest {
        argv: vec![absolute("echo").into_os_string(), "hi".into()],
        tool: CommandTool::PowerShell,
        cwd: std::env::current_dir().unwrap(),
        env: Default::default(),
        stdin: None,
        timeout: Some(Duration::from_secs(1)),
        max_output_bytes: 1024,
        restrictions,
        cancellation: core_contracts::CancellationToken::new(),
        audit_log_directory: None,
    background: false,
    }
}

#[test]
fn a_runnable_request_passes_validation() {
    request(Restrictions::default()).validate().unwrap();
}

#[test]
fn validation_rejects_what_no_sandbox_could_run() {
    let mut relative = request(Restrictions::default());
    relative.argv = vec!["echo".into()];
    assert_eq!(relative.validate(), Err(InvalidRunRequest::RelativeProgram));

    let mut no_output = request(Restrictions::default());
    no_output.max_output_bytes = 0;
    assert_eq!(no_output.validate(), Err(InvalidRunRequest::ZeroOutputLimit));

    let mut zero_timeout = request(Restrictions::default());
    zero_timeout.timeout = Some(Duration::ZERO);
    assert_eq!(zero_timeout.validate(), Err(InvalidRunRequest::ZeroTimeout));
}

#[test]
fn denied_reads_domain_rules_and_offline_need_the_elevated_mode() {
    let mut fs = FileRestrictions::default();
    fs.deny_read.push(absolute("secrets"));
    assert_eq!(required_mode(&Restrictions { filesystem: fs, network: NetworkRestrictions::default() }), Mode::Elevated);
    assert_eq!(required_mode(&Restrictions { filesystem: FileRestrictions::default(), network: NetworkRestrictions::allowlist(vec!["a.example".into()]) }), Mode::Elevated);
    assert_eq!(required_mode(&Restrictions { filesystem: FileRestrictions::default(), network: NetworkRestrictions::offline() }), Mode::Elevated);
    assert_eq!(required_mode(&Restrictions::default()), Mode::Unelevated);
}

#[test]
fn unsupported_is_what_was_requested_minus_what_is_supported() {
    let mut restrictions = Restrictions::default();
    restrictions.filesystem.deny_read.push(absolute("secrets"));
    restrictions.network = NetworkRestrictions::allowlist(vec!["a.example".into()]);
    let request = request(restrictions);

    assert!(unsupported(&request, Implementation::WinRestricted, Some(Mode::Elevated)).is_empty());
    assert_eq!(
        unsupported(&request, Implementation::WinRestricted, Some(Mode::Unelevated)),
        vec![RestrictionKind::DenyRead, RestrictionKind::NetworkAllowlist]
    );
    assert_eq!(
        unsupported(&request, Implementation::HyperShell, None),
        vec![RestrictionKind::DenyRead, RestrictionKind::NetworkAllowlist]
    );
}

#[test]
fn a_dropped_restriction_leaves_the_assessment() {
    let mut restrictions = Restrictions::default();
    restrictions.network = NetworkRestrictions::allowlist(vec!["a.example".into()]);
    let mut request = request(restrictions);
    assert_eq!(
        unsupported(&request, Implementation::HyperShell, None),
        vec![RestrictionKind::NetworkAllowlist]
    );
    request.restrictions.network = NetworkRestrictions::unrestricted();
    assert!(unsupported(&request, Implementation::HyperShell, None).is_empty());
}
