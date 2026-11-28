//! 验证生产入口的凭据错误只输出固定诊断。

use core_bootstrap::{ReasonCode, StatusFile};
use std::process::Command;

#[test]
fn invalid_launcher_checkpoint_key_fails_startup_with_sanitized_status() {
    let directory = tempfile::tempdir().unwrap();
    let secret = "invalid-test-key-do-not-echo";
    let output = Command::new(env!("CARGO_BIN_EXE_codeagent-server"))
        .arg("--data-dir")
        .arg(directory.path())
        .args(["--bind", "0.0.0.0:0"])
        .env("CODEAGENT_BEARER_TOKEN", "checkpoint-launcher-test")
        .env("CODEAGENT_CHECKPOINT_SEAL_KEY", secret)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid checkpoint signing credential"));
    assert!(!stderr.contains(secret));
    assert!(output.stdout.is_empty());
    let status = StatusFile::new(directory.path()).read().unwrap().unwrap();
    assert_eq!(status.reason_code, ReasonCode::InvalidCredential);
}
