//! Product CLI and SDK must discover the same independently running host.
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

#[path = "../support/resident.rs"]
mod resident_support;
use resident_support::ResidentCleanup;

const HOST: &str = env!("CARGO_BIN_EXE_codeagent");

/// `--exact` name of a test in this file, whether it builds alone or as a module of `integration`.
fn exact_test_name(name: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_owned(),
    }
}

#[tokio::test]
async fn sdk_default_connection_child() {
    let Some(report) = env::var_os("CODEAGENT_TEST_SHARED_SDK") else {
        return;
    };
    let client = codeagent_sdk::connect_or_start_resident().await.unwrap();
    let health = client.global_health().await.unwrap();
    assert!(health.data.unwrap().healthy);
    fs::write(report, health.request.uri().authority().unwrap().as_str()).unwrap();
}

#[test]
fn parallel_product_launches_and_sdk_share_the_default_host() {
    shared(false);
}

#[test]
fn configured_directory_is_shared_and_client_failure_does_not_stop_core() {
    shared(true);
}

fn shared(configured: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let users = [
        ("HOME", tmp.path().join("home")),
        ("USERPROFILE", tmp.path().join("home")),
        ("LOCALAPPDATA", tmp.path().join("local")),
        ("XDG_DATA_HOME", tmp.path().join("xdg")),
    ];
    #[cfg(windows)]
    let default = tmp.path().join("local/codeagent/resident");
    #[cfg(target_os = "macos")]
    let default = tmp
        .path()
        .join("home/Library/Application Support/codeagent/resident");
    #[cfg(not(any(windows, target_os = "macos")))]
    let default = tmp.path().join("xdg/codeagent/resident");
    let data = if configured {
        tmp.path().join("configured 目录")
    } else {
        default
    };
    // Guard outlives every child and stops only this test's isolated host.
    let cleanup = ResidentCleanup::new(&data);
    let settings_dir = tmp.path().join("独立用户配置");
    let tui = compile_tui(tmp.path());
    let configure = |command: &mut Command| {
        command
            .envs(users.iter().cloned())
            .env_remove("CODEAGENT3_CONFIG_DIR")
            .env_remove("CODEAGENT3_SETTINGS_DIR")
            .env_remove("CODEAGENT3_FLAG_SETTINGS_PATH")
            .env_remove("CODEAGENT_BINARY_PATH")
            .env_remove("CODEAGENT_SERVER_URL")
            .env_remove("CODEAGENT_DEV_SERVER_URL")
            .env_remove("CODEAGENT_AUTH_TOKEN")
            .env_remove("CODEAGENT_SERVER_WORKSPACE");
        if configured {
            command
                .env("CODEAGENT3_CONFIG_DIR", &data)
                .env("CODEAGENT3_SETTINGS_DIR", &settings_dir);
        }
    };
    let product = |name: &str| {
        let project = tmp.path().join(format!("project-{name}"));
        fs::create_dir_all(&project).unwrap();
        let mut command = Command::new(HOST);
        configure(&mut command);
        command
            .current_dir(project)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("CODEAGENT_TUI_EXECUTABLE", &tui)
            .env(
                "CODEAGENT_TEST_TUI_LISTENER",
                tmp.path().join(format!("{name}.address")),
            )
            .env(
                "CODEAGENT_TEST_TUI_ARGV",
                tmp.path().join(format!("{name}.argv")),
            )
            .env(
                "CODEAGENT_TEST_TUI_WORKSPACE",
                tmp.path().join(format!("{name}.workspace")),
            );
        if name == "b" {
            command.env("CODEAGENT_BINARY_PATH", HOST);
        }
        command
    };
    let first = product("a").spawn().unwrap();
    let second = product("b").spawn().unwrap();
    success(first.wait_with_output().unwrap());
    success(second.wait_with_output().unwrap());
    if configured {
        assert!(settings_dir.join("settings.json").is_file());
        assert!(data.join("settings.schema.json").is_file());
        assert!(!data.join("settings.json").exists());
        assert!(!settings_dir.join("settings.schema.json").exists());
    }
    let address = fs::read_to_string(tmp.path().join("a.address")).unwrap();
    assert_eq!(
        address,
        fs::read_to_string(tmp.path().join("b.address")).unwrap()
    );
    for name in ["a", "b"] {
        assert_eq!(
            fs::read(tmp.path().join(format!("{name}.workspace"))).unwrap(),
            tmp.path()
                .join(format!("project-{name}"))
                .as_os_str()
                .as_encoded_bytes()
        );
    }
    let before = instance(&data);
    assert!(std::net::TcpStream::connect(&address).is_ok());
    let mut sdk = Command::new(env::current_exe().unwrap());
    configure(&mut sdk);
    sdk.args([
        "--exact",
        exact_test_name("sdk_default_connection_child").as_str(),
    ])
    .env("CODEAGENT_BINARY_PATH", HOST)
    .env("CODEAGENT_TEST_SHARED_SDK", tmp.path().join("sdk.address"));
    success(sdk.output().unwrap());
    assert_eq!(
        address,
        fs::read_to_string(tmp.path().join("sdk.address")).unwrap()
    );
    assert_eq!(before, instance(&data));
    let mut third = product("c");
    if configured {
        third.env("CODEAGENT_TEST_TUI_EXIT_CODE", "17");
    }
    let output = third.output().unwrap();
    assert_eq!(output.status.success(), !configured);
    assert_eq!(
        address,
        fs::read_to_string(tmp.path().join("c.address")).unwrap()
    );
    assert_eq!(before, instance(&data));
    assert!(std::net::TcpStream::connect(&address).is_ok());
    cleanup.stop();
    assert!(std::net::TcpStream::connect(&address).is_err());
}

fn compile_tui(dir: &Path) -> PathBuf {
    let output = dir.join(format!("tui{}", env::consts::EXE_SUFFIX));
    success(
        Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tui_argv.rs"))
            .args(["--edition", "2024", "-o"])
            .arg(&output)
            .output()
            .unwrap(),
    );
    output
}

fn instance(data: &Path) -> String {
    let output = Command::new(HOST)
        .args(["resident-refresh", "--data-dir"])
        .arg(data)
        .output()
        .unwrap();
    assert!(output.status.success(), "resident helper failed");
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    reply["instance_id"].as_str().unwrap().to_owned()
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn relative_config_directory_is_rejected_before_starting_a_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    for mode in [Vec::<&str>::new(), vec!["--standalone"]] {
        let output = Command::new(HOST)
            .args(mode)
            .current_dir(tmp.path())
            .env("CODEAGENT3_CONFIG_DIR", "relative-data")
            .env_remove("CODEAGENT_BINARY_PATH")
            .env_remove("CODEAGENT_SERVER_URL")
            .env_remove("CODEAGENT_DEV_SERVER_URL")
            .env("CODEAGENT_TUI_EXECUTABLE", compile_tui(tmp.path()))
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("absolute data directory"));
        assert!(!tmp.path().join("relative-data").exists());
    }
}

#[test]
fn configured_endpoint_never_boots_a_local_owner_or_accepts_a_private_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let tui = compile_tui(dir.path());
    let data = dir.path().join("private");
    for key in ["CODEAGENT_SERVER_URL", "CODEAGENT_DEV_SERVER_URL"] {
        for args in [
            &["--standalone"][..],
            &["--worktree", "isolated"][..],
            &[][..],
        ] {
            let marker = dir.path().join(key);
            let output = Command::new(HOST)
                .args(args)
                .current_dir(dir.path())
                .env_remove("CODEAGENT_SERVER_URL")
                .env_remove("CODEAGENT_DEV_SERVER_URL")
                .env(key, "http://127.0.0.1:1")
                .env("CODEAGENT3_CONFIG_DIR", &data)
                .env("CODEAGENT_TUI_EXECUTABLE", &tui)
                .env("CODEAGENT_TEST_TUI_ARGV", &marker)
                .output()
                .unwrap();
            let _cleanup = data
                .join("resident-v1.bin")
                .is_file()
                .then(|| ResidentCleanup::new(&data));
            let launched = args.is_empty();
            assert_eq!(
                output.status.success(),
                launched,
                "{key} {args:?}: {output:?}"
            );
            assert_eq!(marker.exists(), launched);
            if !launched {
                let message = String::from_utf8_lossy(&output.stderr);
                assert!(message.contains("Core connection"), "{message}");
            }
            assert!(!data.join("resident-v1.bin").exists());
            assert!(!data.join("db").exists());
            assert!(!data.join("runs").exists());
        }
    }
}
