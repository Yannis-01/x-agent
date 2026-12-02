use codeagent_plugin_configuration_and_feature_flags::feature_flags::{
    ProcessOptions, config_from_process,
};
use std::{env, fmt, process::Command, time::Duration};

const ENABLE_AUTO_REFRESH: &str = "FF_ENABLE_AUTO_REFRESH";
const EXPECTED_INTERVAL: &str = "CODEAGENT_FEATURE_FLAGS_TEST_EXPECTED_INTERVAL";
const HOST_INTERVAL: &str = "CODEAGENT_FEATURE_FLAGS_TEST_HOST_INTERVAL";
const EXPECTED_CLIENT: &str = "CODEAGENT_FEATURE_FLAGS_TEST_EXPECTED_CLIENT";
const ENTRYPOINT: &str = "CODEAGENT3_ENTRYPOINT";
const CI_MARKER: &str = "GITHUB_ACTIONS";
const SESSION_MARKER: &str = "CODEAGENT3_SESSION_ACCESS_TOKEN";
const WEBSOCKET_MARKER: &str = "CODEAGENT3_WEBSOCKET_AUTH_FILE_DESCRIPTOR";

#[test]
fn polling_is_opt_in_and_explicit_host_interval_takes_precedence() {
    if let Ok(expected) = env::var(EXPECTED_INTERVAL) {
        let refresh_interval = env::var(HOST_INTERVAL)
            .ok()
            .map(|seconds| Duration::from_secs(seconds.parse().unwrap()));
        let config = config_from_process(ProcessOptions {
            refresh_interval,
            ..ProcessOptions::default()
        });
        let expected = expected.parse().ok().map(Duration::from_secs);
        assert_eq!(config.refresh_interval, expected);
        return;
    }

    for (enabled, host_interval, expected) in [
        (None, None, "off"),
        (Some("true"), None, "300"),
        (Some("false"), None, "off"),
        (Some("true"), Some("42"), "42"),
        (Some("true"), Some("0"), "off"),
    ] {
        let mut child = Command::new(env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "polling_is_opt_in_and_explicit_host_interval_takes_precedence",
            ])
            .env_remove(ENABLE_AUTO_REFRESH)
            .env_remove(HOST_INTERVAL)
            .env(EXPECTED_INTERVAL, expected);
        if let Some(enabled) = enabled {
            child.env(ENABLE_AUTO_REFRESH, enabled);
        }
        if let Some(host_interval) = host_interval {
            child.env(HOST_INTERVAL, host_interval);
        }
        assert_test_child(
            &mut child,
            format_args!("enable={enabled:?}, host_interval={host_interval:?}"),
        );
    }
}

#[test]
fn client_type_maps_launcher_environment_for_core() {
    if let Ok(expected) = env::var(EXPECTED_CLIENT) {
        let config = config_from_process(ProcessOptions::default());
        let actual = config.attributes["client_type"].as_str();
        assert_eq!(actual, Some(expected.as_str()));
        return;
    }

    let verify = |settings: &[(&str, &str)], expected| {
        let mut child = Command::new(env::current_exe().unwrap());
        child
            .args(["--exact", "client_type_maps_launcher_environment_for_core"])
            .env_remove(ENTRYPOINT)
            .env_remove(CI_MARKER)
            .env_remove(SESSION_MARKER)
            .env_remove(WEBSOCKET_MARKER)
            .env(EXPECTED_CLIENT, expected)
            .envs(settings.iter().copied());
        assert_test_child(&mut child, format_args!("expected client {expected}"));
    };

    verify(&[], "cli");
    verify(&[(ENTRYPOINT, "sdk-ts")], "sdk-typescript");
    verify(&[(ENTRYPOINT, "sdk-py")], "sdk-python");
    for entry in [
        "sdk-cli",
        "claude-vscode",
        "local-agent",
        "claude-desktop",
        "remote",
    ] {
        verify(&[(ENTRYPOINT, entry)], entry);
    }
    verify(&[(SESSION_MARKER, "fixture-marker")], "remote");
    verify(&[(WEBSOCKET_MARKER, "3")], "remote");
    verify(
        &[
            (ENTRYPOINT, "sdk-py"),
            (CI_MARKER, "true"),
            (SESSION_MARKER, "fixture-marker"),
        ],
        "github-action",
    );
    verify(&[(CI_MARKER, "false"), (SESSION_MARKER, "")], "cli");
}

fn assert_test_child(child: &mut Command, case: fmt::Arguments<'_>) {
    let output = child.output().unwrap();
    assert!(
        output.status.success(),
        "{case}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
