//! Process-level coverage of the product command line.

use std::process::{Command, Output};

fn invoke(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_codeagent-core"))
        .args(args)
        .output()
        .unwrap()
}

/// Runs one command with the user configuration kept inside a temporary directory.
fn invoke_with_config(args: &[&str], config: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_codeagent-core"))
        .args(args)
        .env("CODEAGENT3_CONFIG_DIR", config)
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
    assert!(help.contains("serve"));

    let output = invoke(&["serve", "--help"]);
    assert!(output.status.success());
    let serve = String::from_utf8_lossy(&output.stdout);
    for option in [
        "--config-dir",
        "--host",
        "--port",
        "--settings",
        "--skip-safe-check",
        "--token",
    ] {
        assert!(serve.contains(option), "{option}");
    }

    let output = invoke(&["serve"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--config-dir is required"));

    let output = invoke(&["serve", "--config-dir", "unused", "--host", "192.0.2.1"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("loopback"));

    // Paths that are not valid UTF-8 keep going through the entry that reads raw arguments.
    #[cfg(windows)]
    let unpaired = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0xD800])
    };
    #[cfg(not(windows))]
    let unpaired = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![0xFF])
    };
    let output = Command::new(env!("CARGO_BIN_EXE_codeagent-core"))
        .args(["serve", "--config-dir"])
        .arg(unpaired)
        .args(["--host", "192.0.2.9"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        error.contains("loopback"),
        "non-UTF-8 paths must still be parsed: {error}"
    );
    let output = invoke(&["serve", "--config-dir", "unused", "--token", " "]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--token requires a non-empty value"));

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

    // The permission commands read and write real configuration files.
    let config = tempfile::tempdir().unwrap();
    let output = invoke_with_config(&["--help"], config.path());
    assert!(String::from_utf8_lossy(&output.stdout).contains("permission rules"));

    let output = invoke_with_config(&["permission", "modes"], config.path());
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("default"));

    let output = invoke_with_config(&["permission", "rules"], config.path());
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("No permission rules found."));

    let rule = [
        "permission",
        "add-rule",
        "--tool",
        "Bash",
        "--content",
        "git status",
        "--behavior",
        "allow",
        "--source",
        "user",
    ];
    let output = invoke_with_config(&rule, config.path());
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Added Bash(git status)"));

    let output = invoke_with_config(&["permission", "rules"], config.path());
    assert!(String::from_utf8_lossy(&output.stdout).contains("allow Bash(git status)"));

    let mut delete = vec!["permission", "delete-rule"];
    delete.extend_from_slice(&rule[2..]);
    let output = invoke_with_config(&delete, config.path());
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Deleted Bash(git status)"));

    let output = invoke_with_config(&["permission", "rules"], config.path());
    assert!(String::from_utf8_lossy(&output.stdout).contains("No permission rules found."));

    let output = invoke(&["permission", "add-rule", "--behavior", "maybe"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--behavior must be allow, deny or ask")
    );

    let output = Command::new(env!("CARGO_BIN_EXE_codeagent-server"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--data-dir <path>"));
}
