//! Host intent must survive clients and must not be undone by discovery.
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

#[path = "support/resident.rs"]
mod resident_support;
use resident_support::ResidentCleanup;

const HOST: &str = env!("CARGO_BIN_EXE_codeagent");

fn command(root: &Path, action: &str) -> Command {
    let mut command = Command::new(HOST);
    command.args(["host", action, "--data-dir"]).arg(root);
    command
}

fn json(output: Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// SDV: Management status and stop never create a host.
#[test]
fn sdv_status_is_read_only_and_stop_persists_without_starting_a_host() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("not-created");
    let status = json(command(&root, "status").output().unwrap());
    assert_eq!(status["running"], false);
    assert_eq!(status["desired_running"], true);
    assert!(!root.exists());
    let stopped = json(command(&root, "stop").output().unwrap());
    assert_eq!(stopped["running"], false);
    assert_eq!(stopped["desired_running"], false);
    assert_eq!(stopped["stop_reason"], "UserStop");
    assert!(!root.join("db/codeagent.sqlite").exists());
    assert!(!root.join("resident-v1.bin").exists());
    let output = Command::new(HOST)
        .args(["resident-connect", "--data-dir"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("explicitly stopped"));
    let conflict = command(&root, "start")
        .args(["--expected-revision", "0"])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert_eq!(
        json(command(&root, "status").output().unwrap())["desired_running"],
        false
    );
}

/// SDV: A stale management revision cannot stop a newer host.
#[test]
fn sdv_explicit_start_reuses_the_endpoint_and_control_revision_rejects_stale_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shared 目录");
    let cleanup = ResidentCleanup::new(&root);
    let first = json(command(&root, "start").output().unwrap());
    assert_eq!(first["running"], true);
    let endpoint = first["endpoint"].as_str().unwrap();
    assert!(std::net::TcpStream::connect(endpoint).is_ok());
    let conflict = Command::new(HOST)
        .args(["resident-run", "--data-dir"])
        .arg(&root)
        .args(["--bind", "127.0.0.1:1"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("endpoint conflicts"));
    let bytes = fs::read(root.join("lifecycle.json")).unwrap();
    let again = json(command(&root, "start").output().unwrap());
    assert_eq!(first, again);
    assert_eq!(bytes, fs::read(root.join("lifecycle.json")).unwrap());
    let conflict = command(&root, "stop")
        .args(["--expected-revision", "0"])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert_eq!(
        json(command(&root, "status").output().unwrap())["running"],
        true
    );
    let stopped = json(command(&root, "stop").output().unwrap());
    assert_eq!(stopped["running"], false);
    assert_eq!(stopped["desired_running"], false);
    let next = json(command(&root, "start").output().unwrap());
    assert_eq!(next["running"], true);
    assert_eq!(next["endpoint"], first["endpoint"]);
    assert!(next["revision"].as_u64().unwrap() > first["revision"].as_u64().unwrap());
    cleanup.stop();
}

/// SDV: an earlier confirmation cannot stop a replacement at the same endpoint and revision.
#[test]
fn sdv_stop_is_bound_to_the_previewed_boot_even_if_revision_is_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("boot-guard");
    let cleanup = ResidentCleanup::new(&root);
    let first = json(command(&root, "start").output().unwrap());
    let old = first["boot_id"].as_str().unwrap();
    let revision = first["revision"].as_u64().unwrap().to_string();
    let restarted = json(command(&root, "restart").output().unwrap());
    assert_eq!(first["endpoint"], restarted["endpoint"]);
    assert_eq!(first["revision"], restarted["revision"]);
    let current = restarted["boot_id"].as_str().unwrap();
    assert_ne!(old, current);
    let control = fs::read(root.join("lifecycle.json")).unwrap();
    for args in [
        vec!["--expected-boot-id", current],
        vec!["--expected-revision", &revision, "--expected-boot-id", old],
        vec!["--expected-revision", "0", "--expected-boot-id", current],
    ] {
        assert!(
            !command(&root, "stop")
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(fs::read(root.join("lifecycle.json")).unwrap(), control);
        assert_eq!(json(command(&root, "status").output().unwrap()), restarted);
    }
    let result = json(
        command(&root, "stop")
            .args([
                "--expected-boot-id",
                current,
                "--expected-revision",
                &revision,
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(result["desired_running"], false);
    assert!(result["boot_id"].is_null());
    cleanup.stop();
}

/// SDV: Independent print never opens a stopped shared database.
#[test]
fn sdv_default_print_owns_private_state_even_when_shared_start_is_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shared");
    json(command(&root, "stop").output().unwrap());
    let before = fs::read(root.join("lifecycle.json")).unwrap();
    let project = tmp.path().join("project");
    fs::create_dir(&project).unwrap();
    let output = Command::new(HOST)
        .args(["-p", "offline fixture"])
        .current_dir(&project)
        .env("CODEAGENT3_CONFIG_DIR", &root)
        .env_remove("CODEAGENT3_ADDITIONAL_ASSETS_DIR")
        .env_remove("CODEAGENT_SERVER_URL")
        .env_remove("CODEAGENT_AUTH_TOKEN")
        .output()
        .unwrap();
    // No provider is configured; failure must leave only this run's private state.
    assert!(!output.status.success());
    assert_eq!(before, fs::read(root.join("lifecycle.json")).unwrap());
    assert!(!root.join("db/codeagent.sqlite").exists());
    let runs: Vec<_> = fs::read_dir(root.join("runs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].join("service.lock").exists());
    let record = fs::read_to_string(runs[0].join("private-run-v1.json")).unwrap();
    assert!(!record.contains("offline fixture"));
    let record: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert!(record["delivered_at"].is_null());
    assert_eq!(record["reclaim_candidate"], false);
    assert_eq!(
        json(command(&root, "status").output().unwrap())["running"],
        false
    );
}

/// SDV: Modern management spellings share the original revision and never start on inspection.
#[test]
fn sdv_management_aliases_and_invalid_print_do_not_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("absent");
    let run = |verb: &str| {
        json(
            Command::new(HOST)
                .args([verb, "--data-dir"])
                .arg(&root)
                .output()
                .unwrap(),
        )
    };
    assert_eq!(run("status")["running"], false);
    assert!(!root.exists());
    let invalid = Command::new(HOST)
        .args([
            "-p",
            "test",
            "--execution-mode",
            "standalone",
            "--sdk-url",
            "http://127.0.0.1:1",
        ])
        .env("CODEAGENT3_CONFIG_DIR", &root)
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(!root.join("runs").exists());
    assert!(!root.join("service.lock").exists());
    assert_eq!(run("stop")["desired_running"], false);
    assert_eq!(
        run("status"),
        json(command(&root, "status").output().unwrap())
    );
}
