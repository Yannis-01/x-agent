//! 以普通进程验证关键内建持久化的离线操作。

use codeagent_plugin_session_management::storage::{
    OperatorMaintenanceAction, OperatorMaintenanceCommand, SqliteStore,
};
use core_bootstrap::{ReasonCode, ServiceState, StatusFile};
use serde_json::{Value, json as json_value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

#[test]
fn main_help_advertises_the_builtin_persistence_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_codeagent-server"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for operation in ["status", "disable", "reattach"] {
        assert!(help.contains(&format!("builtin-persistence {operation}")));
        assert!(help.contains(&format!("builtin-plugin <policy|kernel> {operation}")));
    }
}

#[test]
fn offline_status_resolves_the_directory_and_returns_only_the_current_state() {
    let data = tempfile::tempdir().unwrap();
    let database = data.path().join("db");
    std::fs::create_dir(&database).unwrap();
    SqliteStore::open(database.join("codeagent.sqlite")).unwrap();
    let output = command(data.path(), "status").output().unwrap();
    assert!(output.status.success(), "{:?}", output);
    let status = json(&output);
    assert_eq!(status["phase"], "enabled");
    assert_eq!(status["revision"], 0);
    assert!(status.get("target").is_none());
    assert!(status.get("token").is_none());
    assert!(status.get("confirmation_token").is_none());
}

#[test]
fn policy_and_kernel_commands_report_target_and_replay_their_original_receipt() {
    for (target, other) in [("policy", "kernel"), ("kernel", "policy")] {
        let data = tempfile::tempdir().unwrap();
        let primary = maintenance_primary(data.path());
        let before = std::fs::read(&primary).unwrap();
        let ready = plugin_command(data.path(), target, "status")
            .output()
            .unwrap();
        assert!(ready.status.success(), "{ready:?}");
        assert_eq!(
            json(&ready),
            json_value!({"target":target,"revision":0,"phase":"enabled"})
        );
        let forbidden = plugin_command(data.path(), target, "status")
            .args(["--request-id", "unused"])
            .output()
            .unwrap();
        assert!(!forbidden.status.success());
        let disable_id = format!("disable-{target}");
        let denied = answer(
            plugin_command(data.path(), target, "disable").args(["--request-id", &disable_id]),
            b"no\n",
        );
        assert!(!denied.status.success());
        assert!(denied.stdout.is_empty());
        let disabled = answer(
            plugin_command(data.path(), target, "disable").args(["--request-id", &disable_id]),
            b"yes\n",
        );
        assert!(disabled.status.success(), "{disabled:?}");
        assert_eq!(
            json(&disabled),
            json_value!({"target":target,"revision":1,"phase":"disabled"})
        );
        let reattach_id = format!("reattach-{target}");
        let reattached = answer(
            plugin_command(data.path(), target, "reattach").args(["--request-id", &reattach_id]),
            b"yes\r\n",
        );
        assert!(reattached.status.success(), "{reattached:?}");
        assert_eq!(
            json(&reattached),
            json_value!({"target":target,"revision":2,"phase":"reattach_pending"})
        );
        // 重试应返回本次停用的原回执，当前选择已经不同，不需要 stdin 或新令牌。
        let repeated = plugin_command(data.path(), target, "disable")
            .args(["--request-id", &disable_id])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(repeated.status.success(), "{repeated:?}");
        assert_eq!(repeated.stdout, disabled.stdout);
        assert!(repeated.stderr.is_empty());
        let wrong_target = plugin_command(data.path(), other, "disable")
            .args(["--request-id", &disable_id])
            .output()
            .unwrap();
        assert!(!wrong_target.status.success());
        assert!(wrong_target.stdout.is_empty());
        assert!(
            !plugin_command(data.path(), "sqlite", "status")
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(std::fs::read(primary).unwrap(), before);
    }
}

#[test]
fn sqlite_selection_changes_only_after_explicit_confirmation() {
    let data = tempfile::tempdir().unwrap();
    let primary = maintenance_primary(data.path());
    let before = std::fs::read(&primary).unwrap();

    let declined = change(data.path(), "disable", "declined", b"yes please\n");
    assert!(!declined.status.success());
    assert!(String::from_utf8_lossy(&declined.stderr).contains("yes"));
    assert!(declined.stdout.is_empty());
    assert_eq!(
        json(&command(data.path(), "status").output().unwrap())["phase"],
        "enabled"
    );

    let disabled = change(data.path(), "disable", "disable-confirmed", b"yes\n");
    assert!(disabled.status.success(), "{disabled:?}");
    assert_eq!(json(&disabled)["phase"], "disabled");
    assert_eq!(json(&disabled)["revision"], 1);
    assert!(json(&disabled).get("confirmation_token").is_none());
    let blocked = StatusFile::new(data.path()).read().unwrap().unwrap();
    assert_eq!(blocked.state, ServiceState::Maintenance);
    assert_eq!(
        blocked.reason_code,
        ReasonCode::BuiltinPersistenceUnavailable
    );
    let wrong_action = command(data.path(), "reattach")
        .args(["--request-id", "disable-confirmed"])
        .output()
        .unwrap();
    assert!(!wrong_action.status.success());
    assert!(String::from_utf8_lossy(&wrong_action.stderr).contains("conflicts"));
    assert!(wrong_action.stdout.is_empty());

    let reattached = change(data.path(), "reattach", "reattach-confirmed", b"yes\r\n");
    assert!(reattached.status.success(), "{reattached:?}");
    let receipt = json(&reattached);
    assert_eq!(receipt["phase"], "reattach_pending");
    assert_eq!(receipt["revision"], 2);
    assert_eq!(
        json(&command(data.path(), "status").output().unwrap()),
        receipt
    );

    let ledger = data.path().join("builtin-persistence.json");
    let committed = std::fs::read(&ledger).unwrap();
    let instance = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(data.path().join("service.lock"))
        .unwrap();
    instance.try_lock().unwrap();
    let replay = |operation, request| {
        command(data.path(), operation)
            .args(["--request-id", request])
            .output()
            .unwrap()
    };
    assert!(!replay("disable", "disable-confirmed").status.success());
    drop(instance);
    for (operation, request, original) in [
        ("disable", "disable-confirmed", &disabled),
        ("reattach", "reattach-confirmed", &reattached),
    ] {
        // 已提交回执只核对动作和请求，不读取 stdin，也不重新生成预览令牌。
        let repeated = replay(operation, request);
        assert!(repeated.status.success(), "{repeated:?}");
        assert_eq!(repeated.stdout, original.stdout);
        assert!(repeated.stderr.is_empty());
    }
    assert_eq!(std::fs::read(ledger).unwrap(), committed);
    // 选版和重新挂载请求均写入独立账本，原 SQLite 文件只读复核。
    assert_eq!(std::fs::read(&primary).unwrap(), before);
}

fn change(data_dir: &Path, operation: &str, request: &str, input: &[u8]) -> Output {
    answer(
        command(data_dir, operation).args(["--request-id", request]),
        input,
    )
}

fn answer(command: &mut Command, answer: &[u8]) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(answer).unwrap();
    child.wait_with_output().unwrap()
}

fn maintenance_primary(directory: &Path) -> std::path::PathBuf {
    let db = directory.join("db");
    std::fs::create_dir(&db).unwrap();
    let primary = db.join("codeagent.sqlite");
    let store = SqliteStore::open(&primary).unwrap();
    let draining = store
        .begin_operator_maintenance(OperatorMaintenanceCommand {
            action: OperatorMaintenanceAction::Enter,
            request_id: "fixture-maintenance",
            idempotency_key: "fixture-maintenance",
            expected_revision: 0,
            token_digest: &"1".repeat(64),
        })
        .unwrap();
    store
        .complete_operator_maintenance(draining.revision)
        .unwrap();
    primary
}

fn command(data_dir: &Path, operation: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-server"));
    command.current_dir(data_dir).args([
        "builtin-persistence",
        operation,
        "--data-dir",
        "../../crates/core/runtime/bootstrap",
    ]);
    command
}

fn plugin_command(data_dir: &Path, target: &str, operation: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-server"));
    command.current_dir(data_dir).args([
        "builtin-plugin",
        target,
        operation,
        "--data-dir",
        "../../crates/core/runtime/bootstrap",
    ]);
    command
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}
