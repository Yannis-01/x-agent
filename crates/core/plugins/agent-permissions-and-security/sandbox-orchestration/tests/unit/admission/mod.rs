use crate::admission::rule::HostReason;
use crate::settings::SandboxSettings;
use super::*;

fn input<'a>(cancelled: bool, settings: &'a SandboxSettings, supported: bool, command: &'a str) -> AdmissionInput<'a> {
    AdmissionInput {
        cancelled,
        settings,
        platform_supported: supported,
        command,
    }
}

#[test]
fn the_default_setting_sends_every_command_to_the_sandbox() {
    let settings = SandboxSettings::default();
    assert!(settings.enabled);
    assert_eq!(
        AdmissionRules::new().evaluate(&input(false, &settings, true, "ls")),
        AdmissionVerdict::Sandboxed
    );
}

#[test]
fn a_disabled_sandbox_keeps_commands_out() {
    let settings = SandboxSettings {
        enabled: false,
        ..SandboxSettings::default()
    };
    assert_eq!(
        AdmissionRules::new().evaluate(&input(false, &settings, true, "ls")),
        AdmissionVerdict::Host(HostReason::Disabled)
    );
}

#[test]
fn an_unsupported_platform_has_no_sandbox() {
    let settings = SandboxSettings::default();
    assert_eq!(
        AdmissionRules::new().evaluate(&input(false, &settings, false, "ls")),
        AdmissionVerdict::Unavailable
    );
}

#[test]
fn a_cancelled_call_is_cancelled_before_any_other_rule() {
    let settings = SandboxSettings {
        enabled: false,
        ..SandboxSettings::default()
    };
    assert_eq!(
        AdmissionRules::new().evaluate(&input(true, &settings, false, "ls")),
        AdmissionVerdict::Cancelled
    );
}