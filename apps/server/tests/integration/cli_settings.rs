//! The product launches this test binary as its terminal. The probe uses the same
//! v2 SDK operation as /config and records only the fields these tests own.
use codeagent_sdk::{ClientOptions, create_code_agent_client_data};
use serde_json::{Value, json};
use std::{env, fs, path::Path, process::Output, time::Duration};
use tokio::{process::Command, time::timeout};

const PROBE: &str = "capture_settings";
const REPORT: &str = "CODEAGENT_TEST_SETTINGS_REPORT";
const FLAG_PATH: &str = "CODEAGENT3_FLAG_SETTINGS_PATH";

/// `--exact` name of a test in this file, whether it builds alone or as a module of `integration`.
fn exact_test_name(name: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_owned(),
    }
}

fn probe_args() -> [String; 2] {
    ["--exact".to_owned(), exact_test_name(PROBE)]
}

#[tokio::test]
async fn capture_settings() {
    let Some(report) = env::var_os(REPORT) else {
        return;
    };
    assert!(
        env::args().skip(1).eq(probe_args()),
        "settings leaked into TUI argv"
    );
    let path = env::var_os(FLAG_PATH).expect("the launcher must pass an explicit selection");
    let mut options =
        ClientOptions::new(env::var("CODEAGENT_SERVER_URL").unwrap(), "test", "fixture");
    options.auth_token = Some(env::var("CODEAGENT_AUTH_TOKEN").unwrap());
    options.timeout = Some(Duration::from_secs(10));
    let client = create_code_agent_client_data(options).await.unwrap();
    let config = client.global_config_get().await.unwrap();
    let result = json!({
        "path": Path::new(&path),
        "disabled": config.disable_all_hooks,
        "mode": config.permissions.and_then(|permissions| permissions.default_mode),
    });
    fs::write(report, serde_json::to_vec(&result).unwrap()).unwrap();
}

async fn invoke(root: &Path, args: &[&str]) -> Output {
    assert!(env::var_os(REPORT).is_none(), "recursive TUI invocation");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codeagent"));
    for (name, _) in env::vars_os() {
        let key = name.to_string_lossy().to_ascii_uppercase();
        if key.starts_with("CODEAGENT") || key == "CLI_INSTALL_DIR" {
            cmd.env_remove(name);
        }
    }
    cmd.current_dir(root)
        .args(args)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("LOCALAPPDATA", root.join("local"))
        .env("XDG_DATA_HOME", root.join("xdg"))
        .env("CODEAGENT3_CONFIG_DIR", root.join("config"))
        .env("CODEAGENT3_SETTINGS_DIR", root.join("user"))
        .env("CODEAGENT_TUI_EXECUTABLE", env::current_exe().unwrap())
        .env(REPORT, root.join("report.json"))
        .kill_on_drop(true);
    timeout(Duration::from_secs(60), cmd.output())
        .await
        .expect("product did not exit")
        .unwrap()
}

#[tokio::test]
async fn tui_reads_the_selected_sources_without_persisting_the_overlay() {
    const DISK: &str = r#"{"permissions":{"defaultMode":"plan"},"disableAllHooks":false}"#;
    const FLAG: &str = r#"{"disableAllHooks":true}"#;
    const FILE: &str = "override file.json";
    for (mut args, mode, disabled, expected) in [
        (
            vec!["--settings", FLAG, "--setting-sources", "user"],
            json!("plan"),
            json!(true),
            Some("config/flag-tmp"),
        ),
        (
            vec![
                "--standalone",
                "--setting-sources=project",
                "--settings=override file.json",
            ],
            Value::Null,
            json!(true),
            Some(FILE),
        ),
        (vec!["--setting-sources="], Value::Null, Value::Null, None),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("user")).unwrap();
        fs::write(root.join("user/settings.json"), DISK).unwrap();
        fs::write(root.join(FILE), FLAG).unwrap();
        let probe = probe_args();
        args.extend(probe.iter().map(String::as_str));
        let output = invoke(root, &args).await;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value =
            serde_json::from_slice(&fs::read(root.join("report.json")).unwrap()).unwrap();
        assert_eq!(report["mode"], mode);
        assert_eq!(report["disabled"], disabled);
        let path = Path::new(report["path"].as_str().unwrap());
        if let Some(expected) = expected {
            assert!(path.is_absolute());
            assert_eq!(fs::read_to_string(path).unwrap(), FLAG);
            let location = if expected == FILE {
                path
            } else {
                path.parent().unwrap()
            };
            assert_eq!(
                location.canonicalize().unwrap(),
                root.join(expected).canonicalize().unwrap()
            );
        } else {
            assert!(path.as_os_str().is_empty());
        }
        assert_eq!(
            fs::read_to_string(root.join("user/settings.json")).unwrap(),
            DISK
        );
        assert_eq!(fs::read_to_string(root.join(FILE)).unwrap(), FLAG);
        assert!(!root.join("config/settings.json").exists());
    }
}

#[tokio::test]
async fn invalid_inputs_fail_before_tui_or_model_start_and_do_not_echo_payloads() {
    for args in [
        vec!["--settings", r#"{"private-marker":"#],
        vec!["--settings=missing-private-marker.json", "-p", "hello"],
        vec!["-p", "hello", "--settings", r#"["private-marker"]"#],
        vec!["--setting-sources=user,private-marker"],
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let output = invoke(tmp.path(), &args).await;
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("--setting"));
        assert!(!stderr.contains("private-marker"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private-marker"));
        assert!(!tmp.path().join("report.json").exists());
        assert!(!tmp.path().join("config").exists());
    }
}

#[tokio::test]
async fn shared_print_rejects_private_settings_before_worktree_or_core_startup() {
    let tmp = tempfile::tempdir().unwrap();
    let output = invoke(
        tmp.path(),
        &[
            "-p",
            "hello",
            "--execution-mode",
            "shared",
            "--setting-sources=",
            "--worktree",
            "sample",
        ],
    )
    .await;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("per-invocation settings require a private Core"),
        "{stderr}"
    );
    let root = tmp.path().join("config");
    for path in ["runs", "cli-settings", "lifecycle.json", "service.lock"] {
        assert!(!root.join(path).exists(), "unexpected Core state in {path}");
    }
}

#[tokio::test]
async fn serve_still_validates_settings_as_a_yaml_profile() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("profile.yaml"), "runtime: [").unwrap();
    let output = invoke(tmp.path(), &["serve", "--settings", "profile.yaml"]).await;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("YAML profile is invalid"));
}
