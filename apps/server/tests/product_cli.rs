//! Process-level coverage of the product command line.

use std::process::{Command, Output};

fn invoke(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_codeagent-core"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn sdv_product_cli_process() {
    let output = invoke(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.starts_with("CodeAgent service error:"));
    assert!(error.contains("--data-dir <path>"));

    let output = invoke(&["--version"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        concat!(env!("CARGO_PKG_VERSION"), " (CodeAgent)\n")
    );
    assert!(output.stderr.is_empty());

    let output = invoke(&["--help"]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    for flag in ["--version", "--help", "--output-format"] {
        assert!(help.contains(flag));
    }
    assert!(!help.contains("sessions"));
    for command in [
        "platform-login login",
        "platform-login status",
        "platform-login logout",
    ] {
        assert!(help.contains(command), "{help}");
    }

    let output = invoke(&["platform-login", "--help"]);
    assert_eq!(output.status.code(), Some(0));
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--data-dir"), "{help}");

    let output = invoke(&["--output-format", "json", "--version"]);
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({
            "ok": true, "command_id": "flag.version", "data": { "version": env!("CARGO_PKG_VERSION"), "product": "CodeAgent" },
        })
    );
    assert!(output.stderr.is_empty());

    let output = invoke(&["--output-format=json", "--unknown"]);
    assert_eq!(output.status.code(), Some(1));
    let diagnostic: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(diagnostic["error"]["code"], "cli.invalid_arguments");

    let output = invoke(&["--data-dir", "unused", "--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--data-dir <path>"));

    let output = invoke(&["--model-config", "unused", "--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--model-config <json>"));

    let output = invoke(&["--disable-update", "--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--data-dir <path>"));

    let output = invoke(&["--health-check", "--version"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("use --health-check by itself"));

    let output = invoke(&["service-definition", "--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("service-definition --data-dir"));

    let output = Command::new(env!("CARGO_BIN_EXE_codeagent-server"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--data-dir <path>"));

    let output = invoke(&["--output-format", "json", "platform-login", "status"]);
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error["error"]["code"], "cli.invalid_arguments");
    assert_eq!(error["error"]["message"], "--data-dir requires a path");

    let directory = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_codeagent-server"))
        .args([
            "--output-format=json",
            "platform-login",
            "status",
            "--data-dir",
        ])
        .arg(directory.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["command_id"], "platform-login.status");
    assert_eq!(status["data"]["provider_available"], false);
    assert!(status["data"]["session"].is_null());
}
