//! 真实本机服务经 CLI 二次确认后才写入用户选择的文件。

use super::*;
use core_bootstrap::device_credentials::TokenScope;
use std::io::Write;
use std::process::{Output, Stdio};

#[tokio::test]
async fn cli_export_honors_confirmation_and_never_overwrites_the_destination() {
    let data = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let destination = output.path().join("会话 archive.zip");
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("export-device", "local-user", "fixture")
        .unwrap();
    let device = credentials
        .issue_token(
            "export-device",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let token = device.expose_secret();
    let service = TestService::serve(service);
    let client = Client::connect(service.address, Some(token)).await.unwrap();
    let session = client
        .create_session(&CreateSession {
            request_id: "export.v-路径/测试?".into(),
            idempotency_key: "export-session-key".into(),
            workspace_id: "workspace-local".into(),
            title: "CLI 导出测试".into(),
            config_profile: "config-default".into(),
        })
        .await
        .unwrap();
    let declined = invoke(
        service.address,
        token,
        &session.session_id,
        &destination,
        b"no\n",
    )
    .await;
    assert!(!declined.status.success());
    assert!(!destination.exists());
    assert!(declined.stdout.is_empty());

    let saved = invoke(
        service.address,
        token,
        &session.session_id,
        &destination,
        b"yes\n",
    )
    .await;
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    let receipt: Value = serde_json::from_slice(&saved.stdout).unwrap();
    assert_eq!(receipt["session_id"], session.session_id);
    assert!(receipt.get("confirmation_token").is_none());
    assert_eq!(
        receipt["size_bytes"],
        fs::metadata(&destination).unwrap().len()
    );
    let bytes = fs::read(&destination).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
    assert!(archive.by_name("manifest.json").is_ok());

    let existing = invoke(
        service.address,
        token,
        &session.session_id,
        &destination,
        b"yes\n",
    )
    .await;
    assert!(!existing.status.success());
    assert_eq!(fs::read(&destination).unwrap(), bytes);
    assert_eq!(fs::read_dir(output.path()).unwrap().count(), 1);
    service.finish().await;
}

async fn invoke(
    address: SocketAddr,
    token: &str,
    session: &str,
    output: &Path,
    input: &'static [u8],
) -> Output {
    let session = session.to_owned();
    let output = output.to_owned();
    let token = token.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(["session", "export", &session, "--output"])
            .arg(output)
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(input);
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}
