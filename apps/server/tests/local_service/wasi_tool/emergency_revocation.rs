//! 原生启动器在线撤销采用真实 HTTP 和签名插件库。

use super::*;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginInstallationStore, PluginPackagePin, PluginRevocationMode,
};
use core_bootstrap::device_credentials::TokenScope;

#[path = "emergency_revocation/slow_body.rs"]
mod slow_body;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn managed_emergency_publisher_finishes_before_listener_release_on_stop() {
    let directory = tempfile::tempdir().unwrap();
    let (entered, mut publishing) = tokio::sync::mpsc::unbounded_channel();
    let (release, done) = std::sync::mpsc::channel();
    let done = std::sync::Mutex::new(done);
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap()
        .with_managed_plugin_emergency_credentials(move |_, _, _| {
            entered.send(()).map_err(std::io::Error::other)?;
            done.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map_err(std::io::Error::other)
        });
    let address = service.local_addr().unwrap();
    let running = tokio::spawn(service.serve_until(std::future::pending()));
    timeout(Duration::from_secs(5), publishing.recv())
        .await
        .unwrap()
        .unwrap();
    let launcher = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let shutdown = request(
        address,
        "POST",
        "/api/v1/status/stop",
        &launcher,
        r#"{"confirm":true}"#,
    )
    .await;
    assert!(shutdown.starts_with("HTTP/1.1 202"), "{shutdown}");
    // 停机信号已生效，但 OS 写入尚未返回。另一实例仍不能占用同一监听地址。
    let rejected = request(
        address,
        "POST",
        "/api/v1/sessions",
        &launcher,
        r#"{"session_id":"stopping"}"#,
    )
    .await;
    assert!(rejected.starts_with("HTTP/1.1 503"), "{rejected}");
    assert!(tokio::net::TcpListener::bind(address).await.is_err());
    release.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn aborted_emergency_publisher_retains_the_address_until_its_write_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let other_directory = tempfile::tempdir().unwrap();
    let (entered, mut publishing) = tokio::sync::mpsc::unbounded_channel();
    let (release, done) = std::sync::mpsc::channel();
    let done = std::sync::Mutex::new(done);
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap()
        .with_managed_plugin_emergency_credentials(move |_, _, _| {
            entered.send(()).map_err(std::io::Error::other)?;
            done.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map_err(std::io::Error::other)
        });
    let address = service.local_addr().unwrap();
    let running = tokio::spawn(service.serve_until(std::future::pending()));
    timeout(Duration::from_secs(5), publishing.recv())
        .await
        .unwrap()
        .unwrap();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());

    // 新数据目录不受前一实例目录锁约束，必须仍由凭据发布持有实际端口。
    let rebound = std::net::TcpListener::bind(address);
    assert!(
        rebound.is_err(),
        "a new instance could claim the address before the old publisher returns"
    );
    release.send(()).unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            if std::net::TcpListener::bind(address).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let replacement = LocalService::open(other_directory.path(), address, TOKEN)
        .await
        .unwrap();
    replacement.serve_until(async {}).await.unwrap();
}

#[tokio::test]
async fn managed_emergency_token_works_in_maintenance_and_has_no_other_permissions() {
    const PLUGIN: &str = "fixture.managed-emergency";
    const PATH: &str = "/api/v1/plugins/fixture.managed-emergency/emergency-revoke";
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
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
        signed_fixture(PLUGIN, "1.0.0", &["uppercase"], "fixture"),
    )
    .unwrap();
    let receipt = install_local_plugin(data, &archive, &trust)
        .unwrap()
        .receipt;
    let source = data.join("fixture.sqlite");
    let seed = codeagent_plugin_session_management::storage::SqliteStore::open(&source).unwrap();
    drop(seed);
    let bundle = data.join("backups/daily-2026-11-20");
    std::fs::create_dir_all(&bundle).unwrap();
    codeagent_plugin_session_management::storage::SqliteStore::create_recoverable_file_backup(
        &source,
        bundle.join("database.sqlite"),
        "v1",
        || false,
    )
    .unwrap()
    .write_json(bundle.join("manifest.json"))
    .unwrap();
    let database = data.join("db/codeagent.sqlite");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let corrupt = b"not a SQLite database";
    std::fs::write(&database, corrupt).unwrap();

    let (publish, mut secret) = tokio::sync::mpsc::unbounded_channel();
    let service = LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &Profile::default(),
        trust,
    )
    .await
    .unwrap()
    .with_managed_plugin_emergency_credentials(move |address, value, expires_at| {
        publish
            .send((address, value.to_owned(), expires_at))
            .map_err(std::io::Error::other)
    });
    assert!(service.device_credentials().is_none());
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let (published_address, value, _expires_at) = timeout(Duration::from_secs(5), secret.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(address, published_address);
    let scoped = format!("Authorization: Bearer {value}\r\nContent-Type: application/json\r\n");
    for (method, path) in [
        ("GET", "/api/v1/status"),
        ("GET", "/api/v1/notifications"),
        ("GET", PATH),
        ("POST", "/api/v1/status/stop"),
        ("POST", "/api/v1/plugins/fixture.managed-emergency/disable"),
    ] {
        let response = request(address, method, path, &scoped, "{}").await;
        assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    }
    for header_line in [
        format!("Origin: http://{address}\r\n"),
        "Sec-Fetch-Site: same-origin\r\n".into(),
        "Cookie: unrelated=true\r\n".into(),
        "X-CodeAgent-CSRF: fixture\r\n".into(),
    ] {
        let response = request(
            address,
            "POST",
            PATH,
            &format!("{scoped}{header_line}"),
            "{}",
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    }
    let body = json!({
        "version": "1.0.0", "package_sha256": receipt.package_sha256,
        "reason": "fixture-confirmed-incident", "confirm": true,
    });
    let result = request(address, "POST", PATH, &scoped, &body.to_string()).await;
    assert!(result.starts_with("HTTP/1.1 503"), "{result}");
    assert!(result.contains("recorded_pending_confirmation"), "{result}");
    let store =
        PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default()).unwrap();
    assert_eq!(store.list_revocations().unwrap()[0].receipt, receipt);
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    assert_eq!(std::fs::read(database).unwrap(), corrupt);
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn emergency_revocation_requires_a_native_launcher_and_exact_package() {
    const ID: &str = "fixture.emergency";
    const ENDPOINT: &str = "/api/v1/plugins/fixture.emergency/emergency-revoke";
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
    let service = LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &Profile::default(),
        trust.clone(),
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("emergency-test", "local-user", "fixture")
        .unwrap();
    let device = devices
        .issue_token(
            "emergency-test",
            &[TokenScope::Write],
            Duration::from_secs(90),
        )
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let store =
        PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default()).unwrap();
    let launcher = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let body = json!({
        "version": "1.0.0", "package_sha256": receipt.package_sha256,
        "reason": "fixture-confirmed-incident", "confirm": true,
    });
    for headers in [
        format!(
            "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
            device.expose_secret()
        ),
        format!("{launcher}Origin: http://{address}\r\n"),
        format!("{launcher}Sec-Fetch-Site: same-origin\r\n"),
        format!("{launcher}Cookie: unrelated=true\r\n"),
        format!("{launcher}X-CodeAgent-CSRF: fixture\r\n"),
    ] {
        let response = request(address, "POST", ENDPOINT, &headers, &body.to_string()).await;
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    }
    let mut unconfirmed = body.clone();
    unconfirmed["confirm"] = json!(false);
    let response = request(
        address,
        "POST",
        ENDPOINT,
        &launcher,
        &unconfirmed.to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    let mut wrong_package = body.clone();
    wrong_package["package_sha256"] = json!("a".repeat(64));
    let response = request(
        address,
        "POST",
        ENDPOINT,
        &launcher,
        &wrong_package.to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(store.list_revocations().unwrap().is_empty());

    // 主库投影失败后，独立撤销证据仍然禁止再次使用精确签名包。
    let database = rusqlite::Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    database
        .execute_batch(
            "CREATE TRIGGER fixture_pause_revocation_projection BEFORE INSERT ON plugin_revocations
         BEGIN SELECT RAISE(ABORT, 'fixture projection unavailable'); END;",
        )
        .unwrap();
    let body_text = body.to_string();
    let partial = request(address, "POST", ENDPOINT, &launcher, &body_text).await;
    assert!(partial.starts_with("HTTP/1.1 503"), "{partial}");
    let problem: Value = serde_json::from_str(partial.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(
        problem["details"]["revocation_state"],
        "recorded_pending_confirmation"
    );
    assert_eq!(
        store.list_revocations().unwrap()[0].mode,
        PluginRevocationMode::Emergency
    );
    assert!(store.load_verified(ID, "1.0.0", &trust).is_err());
    database
        .execute_batch("DROP TRIGGER fixture_pause_revocation_projection;")
        .unwrap();
    let (first, repeated) = tokio::join!(
        request(address, "POST", ENDPOINT, &launcher, &body_text),
        request(address, "POST", ENDPOINT, &launcher, &body_text),
    );
    for response in [&first, &repeated] {
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(!response.contains("fixture-confirmed-incident"));
    }
    let payload = |response: &str| -> Value {
        serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    assert_eq!(payload(&first), payload(&repeated));
    let mut same_identity = body.clone();
    same_identity["reason"] = json!("new-command");
    let response = request(
        address,
        "POST",
        ENDPOINT,
        &launcher,
        &same_identity.to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    let records = store.list_revocations().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].mode, PluginRevocationMode::Emergency);
    assert_eq!(records[0].receipt, receipt);
    let count: i64 = database
        .query_row(
            "SELECT count(*) FROM plugin_revocations WHERE plugin_id=?1 AND plugin_version='1.0.0'",
            [ID],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn service_shutdown_cancels_emergency_before_it_can_acquire_the_publication_lock() {
    const ID: &str = "fixture.emergency-stop";
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    let archive = data.join("stop.zip");
    std::fs::write(
        &archive,
        signed_fixture(ID, "1.0.0", &["uppercase"], "fixture"),
    )
    .unwrap();
    let receipt = install_local_plugin(data, &archive, &trust)
        .unwrap()
        .receipt;
    let service = LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &Profile::default(),
        trust,
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let store =
        PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default()).unwrap();
    let pin = PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };
    let held = store.dispatch_publication_permit(ID, &pin).unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let pending = tokio::spawn(async move {
        request(
            address,
            "POST",
            "/api/v1/plugins/fixture.emergency-stop/emergency-revoke",
            &format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n"),
            &json!({
                "version": pin.version, "package_sha256": pin.package_sha256,
                "reason": "fixture-lock-wait", "confirm": true,
            })
            .to_string(),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!pending.is_finished(), "请求应在等发布锁");
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let error = pending.await.unwrap();
    assert!(error.starts_with("HTTP/1.1 503"), "{error}");
    assert!(store.list_revocations().unwrap().is_empty());
    drop(held);
}
