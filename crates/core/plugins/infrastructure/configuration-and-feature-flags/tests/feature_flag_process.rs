use codeagent_plugin_configuration_and_feature_flags::feature_flags::config_from_process;
use std::{env, fmt, process::Command, time::Duration};

const ENABLE_AUTO_REFRESH: &str = "FF_ENABLE_AUTO_REFRESH";
const EXPECTED_INTERVAL: &str = "CODEAGENT_FEATURE_FLAGS_TEST_EXPECTED_INTERVAL";
const EXPECTED_CLIENT: &str = "CODEAGENT_FEATURE_FLAGS_TEST_EXPECTED_CLIENT";
const ENTRYPOINT: &str = "CODEAGENT3_ENTRYPOINT";
const CI_MARKER: &str = "GITHUB_ACTIONS";
const SESSION_MARKER: &str = "CODEAGENT3_SESSION_ACCESS_TOKEN";
const WEBSOCKET_MARKER: &str = "CODEAGENT3_WEBSOCKET_AUTH_FILE_DESCRIPTOR";

#[test]
fn process_polling_is_opt_in() {
    if let Ok(expected) = env::var(EXPECTED_INTERVAL) {
        codeagent_environment_host::ensure_test_host();
        let config = config_from_process("1.2.3");
        let expected = expected.parse().ok().map(Duration::from_secs);
        assert_eq!(config.refresh_interval, expected);
        assert!(config.provider.is_none());
        return;
    }

    for (enabled, expected) in [(None, "off"), (Some("true"), "300"), (Some("false"), "off")] {
        let mut child = Command::new(env::current_exe().unwrap());
        child
            .args(["--exact", "process_polling_is_opt_in"])
            .env_remove(ENABLE_AUTO_REFRESH)
            .env(EXPECTED_INTERVAL, expected);
        if let Some(enabled) = enabled {
            child.env(ENABLE_AUTO_REFRESH, enabled);
        }
        assert_test_child(&mut child, format_args!("enable={enabled:?}"));
    }
}

#[test]
fn client_type_maps_launcher_environment_for_core() {
    if let Ok(expected) = env::var(EXPECTED_CLIENT) {
        codeagent_environment_host::ensure_test_host();
        let config = config_from_process("1.2.3");
        let actual = config.attributes["client_type"].as_str();
        assert_eq!(actual, Some(expected.as_str()));
        assert_eq!(config.attributes["cli_version"], "1.2.3");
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
