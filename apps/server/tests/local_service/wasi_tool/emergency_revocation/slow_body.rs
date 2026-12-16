//! 真实 HTTP 头部通过鉴权后，延迟发送最后一个正文片段。

use super::*;
use tokio::io::{AsyncBufReadExt, BufReader};

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn managed_emergency_rechecks_a_slow_command_after_two_token_rotations() {
    const ID: &str = "fixture.slow-emergency";
    const PATH: &str = "/api/v1/plugins/fixture.slow-emergency/emergency-revoke";
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    let archive = data.join("emergency.zip");
    std::fs::write(
        &archive,
        signed_fixture(ID, "1.0.0", &["uppercase"], "fixture"),
    )
    .unwrap();
    let receipt = install_local_plugin(data, &archive, &trust)
        .unwrap()
        .receipt;
    let (publish, mut credentials) = tokio::sync::mpsc::unbounded_channel();
    let service = LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &Profile::default(),
        trust.clone(),
    )
    .await
    .unwrap()
    .with_managed_plugin_emergency_credentials(move |_, value, _| {
        publish
            .send(value.to_owned())
            .map_err(std::io::Error::other)
    });
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let initial = timeout(Duration::from_secs(5), credentials.recv())
        .await
        .unwrap()
        .unwrap();
    let body = json!({
        "version":"1.0.0", "package_sha256":receipt.package_sha256,
        "reason":"confirmed fixture incident", "confirm":true,
    })
    .to_string();
    let mut io = BufReader::new(TcpStream::connect(address).await.unwrap());
    let headers = format!("Authorization: Bearer {initial}\r\nContent-Type: application/json\r\n");
    io.get_mut().write_all(format!(
        "POST {PATH} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nExpect: 100-continue\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    ).as_bytes()).await.unwrap();
    let mut interim = String::new();
    timeout(Duration::from_secs(5), io.read_line(&mut interim))
        .await
        .unwrap()
        .unwrap();
    assert!(interim.starts_with("HTTP/1.1 100"), "{interim}");
    interim.clear();
    timeout(Duration::from_secs(5), io.read_line(&mut interim))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(interim, "\r\n");
    let split = body.len() - 1;
    io.get_mut()
        .write_all(&body.as_bytes()[..split])
        .await
        .unwrap();

    // 仅推进续签计时器。旧令牌的两类真实期限尚未结束，第二次轮换将它淘汰。
    tokio::time::pause();
    let replacement_tokens = timeout(Duration::from_secs(1200), async {
        let replacement = credentials.recv().await.unwrap();
        let current = credentials.recv().await.unwrap();
        (replacement, current)
    })
    .await;
    tokio::time::resume();
    let (replacement, current) = replacement_tokens.unwrap();
    assert_ne!(replacement, initial);
    assert_ne!(current, replacement);
    timeout(Duration::from_secs(5), async {
        loop {
            // 发布候选可见与成功晋升之间有一个短窗口，等原凭据退出全部槽后再送最后一段。
            let probe = request(address, "POST", PATH, &headers, "{}").await;
            if probe.starts_with("HTTP/1.1 401") {
                break;
            }
            assert!(probe.starts_with("HTTP/1.1 400"), "{probe}");
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    io.get_mut()
        .write_all(&body.as_bytes()[split..])
        .await
        .unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), io.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    let inventory =
        PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default()).unwrap();
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    assert!(response.contains("www-authenticate: Bearer"), "{response}");
    assert!(inventory.list_revocations().unwrap().is_empty());
    assert!(inventory.load_verified(ID, "1.0.0", &trust).is_ok());
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
