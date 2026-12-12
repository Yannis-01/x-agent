use super::*;
use sandbox_execution_contracts::{EndReason, Implementation, Mode, RestrictionKind, SandboxAssessment};

fn outcome() -> SandboxRunOutcome {
    SandboxRunOutcome {
        exit_code: Some(3),
        stdout: "out".as_bytes().to_vec(),
        stderr: "err".as_bytes().to_vec(),
        truncated: true,
        timed_out: false,
        cancelled: false,
        end_reason: Some(EndReason::Exited),
        elapsed_ms: Some(12),
        reaped: Some(true),
        job_id: Some("job-1".into()),
    }
}

#[test]
fn the_tool_output_mirrors_the_run() {
    let output = tool_output(&outcome(), Some("git".into()));
    assert_eq!(output.exit_code, Some(3));
    assert_eq!(output.stdout, "out");
    assert_eq!(output.stderr, "err");
    assert!(output.truncated && !output.timed_out && !output.cancelled);
    assert_eq!(output.command_name.as_deref(), Some("git"));
    assert!(!output.background && !output.preflight_unavailable);
}

#[test]
fn output_that_is_not_utf8_is_not_an_error() {
    let mut run = outcome();
    run.stdout = vec![0xff, b'a'];
    let output = tool_output(&run, None);
    assert_eq!(output.stdout, "\u{fffd}a");
}

#[test]
fn the_summary_names_the_sandbox_the_mode_and_the_dropped_rules() {
    let assessment = SandboxAssessment {
        implementation: Implementation::WinRestricted,
        required_mode: Some(Mode::Unelevated),
        required_mode_available: true,
        unsupported: vec![RestrictionKind::DenyRead],
    };
    let summary = execution_summary(ExecutionSummary::sandboxed(&assessment, &outcome()));
    assert_eq!(summary["sandboxed"], true);
    assert_eq!(summary["implementation"], "win_restricted");
    assert_eq!(summary["mode"], "unelevated");
    assert_eq!(summary["dropped"], serde_json::json!(["deny_read"]));
    assert_eq!(summary["endReason"], "exited");
    // 说明里只有类别，没有路径、域名或命令。
    assert_eq!(summary.to_string().contains("/"), false);
}

#[test]
fn the_outside_summary_says_the_command_did_not_run_in_the_sandbox() {
    let summary = outside_summary();
    assert_eq!(summary["sandboxed"], false);
    assert_eq!(summary["reason"], "sandbox_unavailable");
}

#[test]
fn a_hypershell_run_has_no_mode() {
    let assessment = SandboxAssessment {
        implementation: Implementation::HyperShell,
        required_mode: None,
        required_mode_available: true,
        unsupported: vec![],
    };
    let summary = execution_summary(ExecutionSummary::sandboxed(&assessment, &outcome()));
    assert_eq!(summary["implementation"], "hypershell");
    assert!(summary.get("mode").is_none());
}