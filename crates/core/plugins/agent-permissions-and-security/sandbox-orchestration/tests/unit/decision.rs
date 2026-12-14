use super::*;
use sandbox_execution_contracts::{Implementation, Mode, RestrictionKind, SandboxAssessment};

fn assessment(unsupported: &[RestrictionKind]) -> SandboxAssessment {
    SandboxAssessment {
        implementation: Implementation::WinRestricted,
        required_mode: Some(Mode::Elevated),
        required_mode_available: false,
        unsupported: unsupported.to_vec(),
    }
}

#[test]
fn without_a_sandbox_the_setting_decides_between_refusing_and_running_outside() {
    let reason = SandboxUnavailable::NotInstalled;
    assert_eq!(
        when_unavailable(&SandboxSettings::default(), &reason),
        Decision::Host
    );
    assert_eq!(
        when_unavailable(
            &SandboxSettings {
                fail_if_unavailable: true,
                ..SandboxSettings::default()
            },
            &reason
        ),
        Decision::Refuse {
            reason: "the command was not run: no sandbox is available on this machine (no sandbox program is installed). Install the sandbox or set sandbox.failIfUnavailable to false.".into()
        }
    );
}

#[test]
fn an_assessment_always_runs_and_drops_what_cannot_be_enforced() {
    // 提权模式不可用：命令改用非提权模式运行，做不到的限制被去掉。
    let decision = when_assessed(
        &SandboxSettings {
            fail_if_unavailable: true,
            ..SandboxSettings::default()
        },
        &assessment(&[
            RestrictionKind::NetworkAllowlist,
            RestrictionKind::DenyRead,
            RestrictionKind::NetworkAllowlist,
        ]),
    );
    assert_eq!(
        decision,
        Decision::Run(SandboxDecision {
            proceed: true,
            dropped: vec![RestrictionKind::DenyRead, RestrictionKind::NetworkAllowlist]
        })
    );
    // 没有做不到的限制时什么都不去掉。
    assert_eq!(
        when_assessed(&SandboxSettings::default(), &assessment(&[])),
        Decision::Run(SandboxDecision {
            proceed: true,
            dropped: vec![]
        })
    );
}

#[test]
fn bash_without_the_elevated_mode_always_runs_outside_the_sandbox() {
    // 只有 Bash 会走到这条规则，它不看 `failIfUnavailable`。
    assert_eq!(when_mode_unavailable(), Decision::Host);
}
