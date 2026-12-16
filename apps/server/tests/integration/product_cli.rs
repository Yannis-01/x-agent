//! Process-level coverage of the product command line.

use std::{
    env, fs,
    path::Path,
    process::Command,
};

#[path = "../support/resident.rs"]
mod resident_support;

fn stage_core(directory: &Path) -> std::path::PathBuf {
    let binary = directory.join(format!("codeagent{}", env::consts::EXE_SUFFIX));
    let source = env!("CARGO_BIN_EXE_codeagent");
    if fs::hard_link(source, &binary).is_err() {
        fs::copy(source, &binary).unwrap();
    }
    binary
}

#[test]
fn bare_core_package_prints_help() {
    let directory = tempfile::tempdir().unwrap();
    let binary = stage_core(directory.path());
    let invoke = |args: &[&str]| {
        Command::new(&binary)
            .args(args)
            .env_remove("CODEAGENT_TUI_EXECUTABLE")
            .output()
            .unwrap()
    };
    let expected = invoke(&["--help"]);
    let actual = invoke(&[]);
    assert!(expected.status.success());
    assert!(
        actual.status.success(),
        "{}",
        String::from_utf8_lossy(&actual.stderr)
    );
    assert_eq!(actual.stdout, expected.stdout);
    assert!(actual.stderr.is_empty());
    assert!(String::from_utf8_lossy(&actual.stdout).contains("serve"));

    let missing_override = Command::new(&binary)
        .env(
            "CODEAGENT_TUI_EXECUTABLE",
            directory.path().join("missing-tui"),
        )
        .output()
        .unwrap();
    assert_eq!(missing_override.status.code(), Some(2));
}

#[test]
fn sdv_product_cli_process() {
    // Management commands take the service lock. Never contend with the user's host.
    let home = tempfile::tempdir().unwrap();
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_codeagent"))
            .args(args)
            .env("CODEAGENT3_CONFIG_DIR", home.path().join("resident"))
            .env("CODEAGENT3_SETTINGS_DIR", home.path().join("settings"))
            .env_remove("CODEAGENT3_FLAG_SETTINGS_PATH")
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .output()
            .unwrap()
    };
    let version = option_env!("CODEAGENT3_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    let output = invoke(&["--version"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{version} (CodeAgent)\n")
    );
    assert!(output.stderr.is_empty());

    let output = invoke(&["--help"]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    for flag in [
        "--version",
        "--help",
        "--health-check",
        "--output-format",
        "--standalone",
    ] {
        assert!(help.contains(flag));
    }
    assert!(help.contains("serve"));
    assert!(help.contains("generate"));

    let output = invoke(&["generate"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let specification: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!("generate did not print JSON: {error}")
        });
    assert_eq!(specification["openapi"], "3.1.0");
    assert!(specification["paths"].is_object());

    let output = invoke(&["--health-check"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "OK\n");
    let output = invoke(&["--output-format", "json", "--health-check"]);
    assert_eq!(output.status.code(), Some(0));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["data"]["healthy"], true);
    assert_eq!(data["command_id"], "flag.health_check");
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
    let output = Command::new(env!("CARGO_BIN_EXE_codeagent"))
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
            "ok": true, "command_id": "flag.version", "data": { "version": version, "product": "CodeAgent" },
        })
    );
    assert!(output.stderr.is_empty());

    let output = invoke(&["--data-dir", "unused", "--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--data-dir <path>"));

    let output = invoke(&["--model-config", "unused", "--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--model-config <json>"));

    let output = invoke(&["--disable-update", "--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--data-dir <path>"));

    let output = invoke(&["--output-format", "json", "--health-check", "--version"]);
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error["error"]["code"], "cli.invalid_arguments");

    let output = invoke(&["service-definition", "--help"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("service-definition --data-dir"));

    // plugin validate adapts to the plugin manager's package verification.
    let output = invoke(&["plugin", "validate"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!output.stderr.is_empty());

    let output = invoke(&["plugin", "list"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("@builtin"));

    let output = invoke(&["plugin", "install", "sample", "--scope", "bogus"]);
    assert_eq!(output.status.code(), Some(1));

    let output = invoke(&["--output-format", "json", "plugin", "marketplace", "list"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["command_id"], "plugin.marketplace");

    let output = invoke(&["--output-format", "json", "mcp", "list"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["command_id"], "mcp.list");
    assert!(data["data"]["servers"].is_array());

    let output = invoke(&["mcp", "add-json", "sample", "{not json}"]);
    assert_eq!(output.status.code(), Some(1));

    let output = invoke(&["mcp", "remove", "sample", "--scope", "enterprise"]);
    assert_eq!(output.status.code(), Some(1));

    let output = invoke(&["--output-format", "json", "agents", "list"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["command_id"], "agents.list");
    assert!(data["data"]["agents"].is_array());

    // The AI Market is not integrated, so `agents add` and `mcp add` are not registered.
    for args in [
        vec!["agents", "add", "writer", "--description", "x"],
        vec!["mcp", "add", "some-market-entry"],
    ] {
        let output = invoke(&args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand"),
            "{args:?}"
        );
    }
    // `log` needs an archive backend that Core does not have, so it is not registered.
    let help = invoke(&["--help"]);
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(!help.lines().any(|line| line.trim_start().starts_with("log ")));

    let output = invoke(&["--output-format", "json", "skills", "list"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["command_id"], "skills.list");
    assert!(data["data"]["skills"].is_array());

    let output = invoke(&["--output-format", "json", "command", "list"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["command_id"], "command.list");
    assert!(data["data"]["commands"].is_array());

    let output = invoke(&["--output-format", "json", "sessions", "list"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["command_id"], "sessions.list");
    assert!(data["data"]["sessions"].is_array());

    let output = invoke(&["--output-format", "json", "models"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["command_id"], "models");
    assert!(data["data"]["providers"].is_array());

    let output = invoke(&["--output-format", "json", "update"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["command_id"], "update");
    assert_eq!(data["data"]["outcome"], "not_configured");

    let output = invoke(&["plugins", "validate", "does-not-exist.zip"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot read"));

    let output = invoke(&["plugin", "validate", "apps/server/Cargo.toml"]);
    assert_eq!(output.status.code(), Some(2));

    // -p/--print needs a prompt; running one starts the service, which the unit tests cover with a fake host.
    for args in [vec!["-p"], vec!["--print"], vec!["-p", " "]] {
        let output = invoke(&args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
    }

    let output = invoke(&["--output-format", "json", "platform-login", "status"]);
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error["error"]["code"], "cli.invalid_arguments");
    assert_eq!(error["error"]["message"], "--data-dir requires a path");
}

#[test]
fn sdv_codeagent_forwards_interactive_argv_and_keeps_management_priority() {
    let config = tempfile::tempdir().unwrap();
    let binary = stage_core(config.path());
    let tui_dir = config.path().join("tui");
    fs::create_dir(&tui_dir).unwrap();
    let executable = tui_dir.join(format!("codeagent-tui{}", env::consts::EXE_SUFFIX));
    let compile = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tui_argv.rs"))
        .args(["--edition", "2024", "-o"])
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let argv = config.path().join("argv.bin");
    let listener = config.path().join("tui-listener");
    let data_dir = config.path().join(".cac");
    let resident = resident_support::ResidentCleanup::new(&data_dir);
    let invoke_product = |args: &[&str]| {
        let mut command = Command::new(&binary);
        command.env("CODEAGENT_TEST_TUI_LISTENER", &listener);
        command
            .current_dir(config.path())
            .args(args)
            .env_remove("CODEAGENT_BINARY_PATH")
            .env_remove("CODEAGENT_SERVER_URL")
            .env("CODEAGENT3_CONFIG_DIR", &data_dir)
            .env_remove("CODEAGENT3_SETTINGS_DIR")
            .env_remove("CODEAGENT3_FLAG_SETTINGS_PATH")
            .env_remove("CODEAGENT_TUI_EXECUTABLE")
            .env("CODEAGENT_TEST_TUI_ARGV", &argv)
            .output()
            .unwrap()
    };
    for args in [
        &[][..],
        &["hello, \"中文\" world"][..],
        &["--continue"][..],
        &["-c"][..],
        &["Plugin", "validate", "apps/server/Cargo.toml"][..],
        &["--output-format=json", "--unknown"][..],
        &["--session-id", "a1b2c3d4-e5f6-7890-abcd-ef1234567890"][..],
        &["--sessions", "example"][..],
        &["-s", "example"][..],
        &["-c", "--fork-session"][..],
        &["-n", "代码审查", "审查 src/main.ts"][..],
        &["--model", "maas-glm-5.2-zhipu"][..],
        &["--model", "provider/demo"][..],
        &["--model=provider/demo"][..],
        &["--thinking", "adaptive", "解释这个算法"][..],
        &["--agent", "Explore", "--verbose"][..],
        &["--output-format", "json", "列出所有 TODO"][..],
        &["--output-format=stream-json", "--", "--version"][..],
        &["--output-format=json"][..],
        &["--", "--version"][..],
    ] {
        let output = invoke_product(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty(), "{args:?}");
        let expected: Vec<_> = args.iter().flat_map(|arg| arg.bytes().chain([0])).collect();
        assert_eq!(fs::read(&argv).unwrap(), expected, "{args:?}");
        fs::remove_file(&argv).unwrap();
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let address: std::net::SocketAddr = fs::read_to_string(&listener).unwrap().parse().unwrap();
    assert!(
        std::net::TcpStream::connect(address).is_ok(),
        "shared listener stopped with the TUI"
    );
    let stop = invoke_product(&["stop"]);
    assert!(stop.status.success());
    let control = data_dir.join("lifecycle.json");
    let before = fs::read(&control).unwrap();
    for args in [
        &["--help"][..],
        &["--version"][..],
        &["-p", "must not run", "--execution-mode", "shared"][..],
        &["resident-connect", "--data-dir", data_dir.to_str().unwrap()][..],
    ] {
        let result = invoke_product(args);
        if args.len() > 1 {
            assert!(!result.status.success(), "{args:?}");
        }
        assert_eq!(fs::read(&control).unwrap(), before, "{args:?}");
    }
    assert!(!argv.exists());
    let reopened = invoke_product(&[]);
    assert!(
        reopened.status.success(),
        "{}",
        String::from_utf8_lossy(&reopened.stderr)
    );
    assert_eq!(fs::read_to_string(&listener).unwrap(), address.to_string());
    let status: serde_json::Value =
        serde_json::from_slice(&invoke_product(&["status"]).stdout).unwrap();
    assert_eq!(status["running"], true);
    assert_eq!(status["desired_running"], true);
    fs::remove_file(&argv).unwrap();
    resident.stop();
    let output = invoke_product(&["--standalone"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        fs::read(&argv).unwrap().is_empty(),
        "launcher flag reached external TUI"
    );
    fs::remove_file(&argv).unwrap();
    let address: std::net::SocketAddr = fs::read_to_string(&listener).unwrap().parse().unwrap();
    assert!(
        std::net::TcpStream::connect(address).is_err(),
        "standalone listener survived its TUI"
    );

    for (args, succeeds) in [
        (&["--help"][..], true),
        (&["--version"][..], true),
        (&["--output-format", "json", "--version"][..], true),
        (&["--output-format=json", "plugins", "invalid"][..], false),
        (&["serve", "--help"][..], true),
        (&["serve", "--unknown"][..], false),
        (&["plugins", "validate", "--help"][..], true),
        (&["plugins", "invalid"][..], false),
    ] {
        let output = invoke_product(args);
        assert_eq!(output.status.success(), succeeds, "{args:?}");
        assert!(!argv.exists(), "{args:?} unexpectedly launched the TUI");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn sdv_codeagent_lets_tui_restore_its_terminal_on_sigterm() {
    assert!(terminate_tui("trap 'printf restored > \"$2\"; exit 0' TERM").await);
}

#[cfg(unix)]
#[tokio::test]
async fn sdv_codeagent_reaps_tui_that_ignores_sigterm() {
    assert!(!terminate_tui("trap '' TERM").await);
}

#[cfg(unix)]
async fn terminate_tui(signal_handler: &str) -> bool {
    use rustix::{
        io::Errno,
        process::{Pid, Signal, kill_process, test_kill_process},
    };
    use std::{io::ErrorKind, os::unix::fs::PermissionsExt, process::Stdio, time::Duration};
    use tokio::{
        process::Command,
        time::{sleep, timeout},
    };

    let config = tempfile::tempdir().unwrap();
    fs::set_permissions(config.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let _resident = resident_support::ResidentCleanup::new(config.path());
    let executable = config.path().join("tui-wait");
    let pid_file = config.path().join("tui.pid");
    let restored = config.path().join("tui-restored");
    fs::write(
        &executable,
        format!("#!/bin/sh\n{signal_handler}\nprintf '%s\\n' \"$$\" > \"$1\"\nread -r line\n"),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

    let mut launcher = Command::new(env!("CARGO_BIN_EXE_codeagent"))
        .current_dir(config.path())
        .arg(&pid_file)
        .arg(&restored)
        .env("CODEAGENT3_CONFIG_DIR", config.path())
        .env_remove("CODEAGENT3_SETTINGS_DIR")
        .env_remove("CODEAGENT3_FLAG_SETTINGS_PATH")
        .env("CODEAGENT_TUI_EXECUTABLE", &executable)
        .env("TOKIO_WORKER_THREADS", "2")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    // Keep the child blocked on stdin even while waiting for the launcher.
    let _input = launcher.stdin.take().unwrap();
    let tui_pid = timeout(Duration::from_secs(30), async {
        loop {
            match fs::read_to_string(&pid_file) {
                Ok(pid) if pid.ends_with('\n') => {
                    return Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => panic!("could not read the TUI PID: {error}"),
            }
            assert_eq!(
                launcher.try_wait().unwrap(),
                None,
                "codeagent exited during TUI startup"
            );
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("TUI did not report its PID");
    let launcher_pid = Pid::from_raw(launcher.id().unwrap().try_into().unwrap()).unwrap();
    kill_process(launcher_pid, Signal::TERM).unwrap();

    let status = timeout(Duration::from_secs(10), launcher.wait())
        .await
        .expect("codeagent did not exit after SIGTERM")
        .unwrap();
    assert_eq!(
        test_kill_process(tui_pid),
        Err(Errno::SRCH),
        "TUI still exists"
    );
    assert_eq!(status.code(), Some(2));
    let grant = std::process::Command::new(env!("CARGO_BIN_EXE_codeagent"))
        .args(["resident-refresh", "--data-dir"])
        .arg(config.path())
        .output()
        .unwrap();
    assert!(
        grant.status.success(),
        "shared Core stopped with its launcher"
    );
    let connection: serde_json::Value = serde_json::from_slice(&grant.stdout).unwrap();
    assert!(std::net::TcpStream::connect(connection["address"].as_str().unwrap()).is_ok());
    restored.exists()
}

/// SDV for the canonical and compatibility paths for offline authentication.
///
/// # Brief
/// Query a fresh data directory through both registered command paths.
#[test]
fn sdv_auth_status_preserves_both_command_ids() {
    let data = tempfile::tempdir().unwrap();
    for (group, id) in [
        ("auth", "auth.status"),
        ("platform-login", "platform-login.status"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_codeagent"))
            .args(["--output-format", "json", group, "status", "--data-dir"])
            .arg(data.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
            serde_json::json!({
                "ok": true,
                "command_id": id,
                "data": {"provider_available": false, "session": null}
            })
        );
    }
    let output = Command::new(env!("CARGO_BIN_EXE_codeagent"))
        .args(["auth", "status", "--data-dir"])
        .arg(data.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "No platform session. Login provider unavailable.\n"
    );
}

/// SDV for the bare product login command and its resident data directory.
///
/// # Brief
/// Isolate the child's normal per-user data source, run `codeagent auth login`,
/// and verify the lock is the one the resident and the auth command share.
#[test]
fn sdv_codeagent_core_auth_uses_the_default_resident_data_directory() {
    let root = tempfile::tempdir().unwrap();
    #[cfg(target_os = "macos")]
    let (user_root, resident) = (
        "HOME",
        root.path()
            .join("Library/Application Support/codeagent/resident"),
    );
    #[cfg(windows)]
    let (user_root, resident) = ("LOCALAPPDATA", root.path().join("codeagent/resident"));
    #[cfg(not(any(target_os = "macos", windows)))]
    let (user_root, resident) = ("XDG_DATA_HOME", root.path().join("codeagent/resident"));
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_codeagent"))
            .env(user_root, root.path())
            .args(args)
            .output()
            .unwrap()
    };
    let login = invoke(&["auth", "login"]);
    assert_eq!(login.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&login.stderr).contains("login provider unavailable"));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(resident.join("service.lock"))
        .unwrap();
    file.try_lock().unwrap();
    let status = invoke(&["auth", "status"]);
    assert_eq!(status.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&status.stderr).contains("data directory is already in use"));

    let legacy = invoke(&["platform-login", "status"]);
    assert_eq!(legacy.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&legacy.stderr).contains("--data-dir requires a path"));
    drop(file);

    let logout = invoke(&["--output-format=json", "auth", "logout"]);
    assert!(logout.status.success());
    let value: serde_json::Value = serde_json::from_slice(&logout.stdout).unwrap();
    assert_eq!(value["command_id"], "auth.logout");
    assert_eq!(value["data"]["had_session"], false);
}

#[test]
fn offline_generate_never_dispatches_to_the_tui_or_touches_host_state() {
    let temp = tempfile::tempdir().unwrap();
    let host = temp.path().join("host");
    let output = temp.path().join("openapi.json");
    let invoke = |args: &[&str], fake_tui: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent"));
        command
            .args(args)
            .current_dir(temp.path())
            .env("CODEAGENT3_CONFIG_DIR", &host)
            .env(
                "CODEAGENT3_FLAG_SETTINGS_PATH",
                temp.path().join("missing.json"),
            )
            .env_remove("CODEAGENT_TUI_EXECUTABLE");
        if fake_tui {
            command.env("CODEAGENT_TUI_EXECUTABLE", temp.path().join("must-not-run"));
        }
        command.output().unwrap()
    };
    for fake_tui in [false, true] {
        let help = invoke(&["generate", "--help"], fake_tui);
        assert!(help.status.success());
        assert!(String::from_utf8_lossy(&help.stdout).contains("--output <VALUE>"));
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
        let default = invoke(&["generate"], fake_tui);
        assert!(
            default.status.success(),
            "{}",
            String::from_utf8_lossy(&default.stderr)
        );
        let doc: serde_json::Value = serde_json::from_slice(&default.stdout).unwrap();
        assert!(!doc["paths"].as_object().unwrap().is_empty());
        assert!(!output.exists());
        for version in ["v1", "v2"] {
            let args = ["generate", version, "--output", "openapi.json"];
            let written = invoke(&args, fake_tui);
            assert!(
                written.status.success(),
                "{}",
                String::from_utf8_lossy(&written.stderr)
            );
            assert!(String::from_utf8_lossy(&written.stdout).contains("openapi.json"));
            let bytes = fs::read(&output).unwrap();
            let exported: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(!exported["paths"].as_object().unwrap().is_empty());
            assert_eq!(exported == doc, version == "v2");
            assert!(!invoke(&args, fake_tui).status.success());
            assert_eq!(fs::read(&output).unwrap(), bytes);
            fs::remove_file(&output).unwrap();
        }
        assert!(
            !invoke(
                &["generate", "unknown", "--output", "openapi.json"],
                fake_tui
            )
            .status
            .success()
        );
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }
    assert!(!host.exists());
    fs::create_dir_all(host.join("resident-v1.bin")).unwrap();
    fs::write(host.join("lifecycle.json"), b"unreadable").unwrap();
    for args in [
        vec!["--version"],
        vec!["--help"],
        vec!["generate", "--help"],
        vec!["generate"],
    ] {
        assert!(invoke(&args, true).status.success(), "{args:?}");
    }
    assert!(!invoke(&["generate", "unknown"], true).status.success());
    assert!(!output.exists());
    assert_eq!(fs::read_dir(&host).unwrap().count(), 2);
    assert_eq!(
        fs::read(host.join("lifecycle.json")).unwrap(),
        b"unreadable"
    );
}

#[test]
fn sdv_named_worktree_isolates_two_cli_clients_and_never_falls_back() {
    let temp = tempfile::tempdir().unwrap();
    // TEMP may itself live under a checkout. Stop Git discovery inside the fixture
    // before exercising the non-repository case, even with a sanitized environment.
    fs::write(
        temp.path().join(".git"),
        "gitdir: nonexistent-fixture-directory\n",
    )
    .unwrap();
    let repo = temp.path().join("project with spaces");
    let config = temp.path().join("data");
    fs::create_dir(&repo).unwrap();
    let binary = stage_core(temp.path());
    let executable = temp
        .path()
        .join(format!("codeagent-tui{}", env::consts::EXE_SUFFIX));
    let compile = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tui_argv.rs"))
        .args(["--edition", "2024", "-o"])
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let invoke = |args: &[&str], marker: &str| {
        Command::new(&binary)
            .args(args)
            .current_dir(&repo)
            .env("GIT_CEILING_DIRECTORIES", temp.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("CODEAGENT_SERVER_URL")
            .env_remove("CODEAGENT_DEV_SERVER_URL")
            .env("CODEAGENT3_CONFIG_DIR", &config)
            .env("CODEAGENT_TUI_EXECUTABLE", &executable)
            .env("CODEAGENT_SERVER_WORKSPACE", &repo)
            .env(
                "CODEAGENT_TEST_TUI_ARGV",
                temp.path().join(format!("{marker}.argv")),
            )
            .env(
                "CODEAGENT_TEST_TUI_WORKSPACE",
                temp.path().join(format!("{marker}.path")),
            )
            .env("CODEAGENT_TEST_TUI_WRITE_MARKER", marker)
            .output()
            .unwrap()
    };
    let resident = resident_support::ResidentCleanup::new(&config);
    let failure = invoke(&["--worktree", "no-repo"], "reject");
    assert!(!failure.status.success());
    assert!(!config.join("resident-v1.bin").exists());
    assert!(!temp.path().join("reject.path").exists());

    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=.no-hooks",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    fs::write(repo.join("tracked.txt"), "baseline").unwrap();
    git(&["add", "tracked.txt"]);
    git(&["commit", "-qm", "fixture"]);
    fs::write(repo.join("tracked.txt"), "uncommitted").unwrap();
    for args in [
        &["-w", "../escape"][..],
        &["--worktree", "agent-a1234567"][..],
        &["-w", "--continue"][..],
        &["-p", "test", "-w", "../escape"][..],
    ] {
        assert!(!invoke(args, "reject").status.success(), "{args:?}");
    }
    assert!(!temp.path().join("reject.path").exists());
    assert!(!config.join("runs").exists());
    let (left, right) = std::thread::scope(|s| {
        let left = s.spawn(|| invoke(&["--worktree", "left", "task"], "left"));
        let right = s.spawn(|| invoke(&["-w", "right", "task"], "right"));
        (left.join().unwrap(), right.join().unwrap())
    });
    for (name, result) in [("left", left), ("right", right)] {
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let expected = repo.join(".codeagent/worktrees").join(name);
        let reported = fs::read_to_string(temp.path().join(format!("{name}.path"))).unwrap();
        assert_eq!(
            fs::canonicalize(reported).unwrap(),
            fs::canonicalize(&expected).unwrap()
        );
        assert_eq!(
            fs::read_to_string(expected.join("tracked.txt")).unwrap(),
            name
        );
        assert_eq!(
            fs::read(temp.path().join(format!("{name}.argv"))).unwrap(),
            b"task\0"
        );
    }
    assert!(
        !invoke(&["-p", "test", "--worktree", "left"], "reject")
            .status
            .success()
    );
    assert!(!invoke(&["--worktree=right"], "reject").status.success());
    assert!(!config.join("runs").exists());
    assert!(!temp.path().join("reject.path").exists());
    assert_eq!(
        fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "uncommitted"
    );
    assert_eq!(
        fs::read_to_string(repo.join(".codeagent/worktrees/left/tracked.txt")).unwrap(),
        "left"
    );
    assert!(!repo.join(".codeagent/worktrees/left_r2").exists());
    resident.stop();
}

#[cfg(feature = "acp")]
#[test]
fn acp_artifact_profile_accepts_model_catalog_and_requires_checkpoint_key() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let profile = root.join("profile.yaml");
    let config = root.join("models.json");
    fs::write(&profile, "runtime:\n  artifact_tool_enabled: true\n").unwrap();
    fs::write(&config, r#"{"default":{"provider_id":"volcano","model_id":"test"},"providers":[{"kind":"volcano","base_url":"https://127.0.0.1:1/v1","models":["test"]}]}"#).unwrap();
    for has_key in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent"));
        command
            .current_dir(&root)
            .args(["--disable-update", "--profile"])
            .arg(&profile)
            .arg("--model-config")
            .arg(&config)
            .arg("--data-dir")
            .arg(root.join(if has_key { "valid" } else { "missing-key" }))
            .arg("--acp")
            .env("VOLCANO_API_KEY", "local-test")
            .env_remove("CODEAGENT_CHECKPOINT_SEAL_KEY");
        if has_key {
            command.env("CODEAGENT_CHECKPOINT_SEAL_KEY", "42".repeat(32));
        }
        // Closed stdin ends the ACP connection as soon as the host has started.
        let output = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), has_key, "{stderr}");
        if !has_key {
            assert!(stderr.contains("approval checkpoint key"), "{stderr}");
        }
    }
}

#[cfg(feature = "acp")]
#[path = "product_cli/acp_windows.rs"]
mod acp_windows;

#[cfg(feature = "acp")]
#[path = "product_cli/acp_startup.rs"]
mod acp_startup;
