//! 手动备份的本机 HTTP、重试和维护恢复验收。

use super::*;

async fn manual_command(addr: SocketAddr, body: &str) -> String {
    timeout(Duration::from_secs(5), async {
        loop {
            let response = request(addr, "POST", "/api/v1/backups", body).await;
            if !response.starts_with("HTTP/1.1 503") || !response.contains("backup service is busy")
            {
                return response;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap()
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn manual_backup_requires_confirmation_and_publishes_one_verified_image() {
    let data = tempfile::tempdir().unwrap();
    let server = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let devices = server.device_credentials().unwrap();
    devices
        .register_device("device", "local-user", "keychain://device")
        .unwrap();
    let device = devices
        .issue_token(
            "device",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    // 后续只需要令牌，测试会停机并重新打开同一个数据目录。
    drop(devices);
    let addr = server.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopping.await;
    }));
    // 等待启动时自动备份结束。两个入口共享同一个备份操作槽。
    timeout(Duration::from_secs(5), async {
        loop {
            if json_body(&request(addr, "GET", "/api/v1/status", "").await)
                ["last_successful_full_backup_unix_seconds"].is_number() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let operator_status = request(addr, "GET", "/api/v1/status", "").await;
    assert_eq!(json_body(&operator_status)["can_create_backup"], true);
    let device_status = request_with_token(
        addr,
        "GET",
        "/api/v1/status",
        Some(device.expose_secret()),
        "",
    )
    .await;
    assert_eq!(json_body(&device_status)["can_create_backup"], false);

    let create = request(
        addr,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"manual-session"}"#,
    )
    .await;
    assert!(create.starts_with("HTTP/1.1 201"), "{create}");
    let prepare = r#"{"request_id":"backup-request","idempotency_key":"backup-key"}"#;
    assert!(
        request_with_token(addr, "POST", "/api/v1/backups", None, prepare)
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(
        request_with_token(
            addr,
            "POST",
            "/api/v1/backups",
            Some(device.expose_secret()),
            prepare
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    let challenge = request(addr, "POST", "/api/v1/backups", prepare).await;
    assert!(challenge.starts_with("HTTP/1.1 202"), "{challenge}");
    let json: Value = serde_json::from_str(challenge.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(json["state"], "confirmation_required");
    let token = json["confirmation_token"].as_str().unwrap();
    let repeated = manual_command(addr, prepare).await;
    let repeated: Value = serde_json::from_str(repeated.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(repeated["confirmation_token"], token);
    assert!((1..=60).contains(&repeated["expires_in_seconds"].as_u64().unwrap()));
    let wrong = manual_command(addr, &serde_json::json!({
        "request_id": "another-request", "idempotency_key": "backup-key", "confirmation_token": token
    }).to_string()).await;
    assert!(wrong.starts_with("HTTP/1.1 409"), "{wrong}");
    let confirm = serde_json::json!({
        "request_id": "backup-request", "idempotency_key": "backup-key", "confirmation_token": token
    })
    .to_string();
    let (response, simultaneous) = tokio::join!(
        manual_command(addr, &confirm),
        manual_command(addr, &confirm)
    );
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let body = response.split_once("\r\n\r\n").unwrap().1;
    assert!(simultaneous.starts_with("HTTP/1.1 202"), "{simultaneous}");
    assert_eq!(simultaneous.split_once("\r\n\r\n").unwrap().1, body);
    let report: Value = serde_json::from_str(body).unwrap();
    assert_eq!(report["state"], "completed");
    let id = report["backup_id"].as_str().unwrap();
    let bundle = data.path().join("backups").join(id);
    let manifest = codeagent_plugin_session_management::storage::BackupManifest::read_json(
        bundle.join("manifest.json"),
    )
    .unwrap();
    SqliteStore::verify_recoverable_backup(bundle.join("database.sqlite"), &manifest, "v1", || {
        false
    })
    .unwrap();
    let retry = manual_command(addr, &confirm).await;
    assert!(retry.starts_with("HTTP/1.1 202"), "{retry}");
    assert_eq!(retry.split_once("\r\n\r\n").unwrap().1, body);

    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    let server = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopping.await;
    }));
    let retry = manual_command(addr, &confirm).await;
    assert!(retry.starts_with("HTTP/1.1 202"), "{retry}");
    assert_eq!(retry.split_once("\r\n\r\n").unwrap().1, body);
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();

    let primary = data.path().join("db/codeagent.sqlite");
    let database = rusqlite::Connection::open(&primary).unwrap();
    let audit_count: i64 = database.query_row(
        "SELECT COUNT(*) FROM audit_records WHERE action = 'backup.create' AND request_id = 'backup-request'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(audit_count, 1);
    drop(database);

    // 在独立目录演练灾后恢复，原服务的 SQLite 映射和数据保持原样。
    let recovery = tempfile::tempdir().unwrap();
    let image = recovery.path().join("backups").join(id);
    fs::create_dir_all(&image).unwrap();
    for file in ["manifest.json", "database.sqlite"] {
        fs::copy(bundle.join(file), image.join(file)).unwrap();
        fs::remove_file(bundle.join(file)).unwrap();
    }
    fs::remove_dir(bundle).unwrap();
    let original = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let addr = original.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(original.serve_until(async {
        let _ = stopping.await;
    }));
    let missing = manual_command(addr, &confirm).await;
    assert!(missing.starts_with("HTTP/1.1 409"), "{missing}");
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();

    let damaged = recovery.path().join("db");
    fs::create_dir(&damaged).unwrap();
    fs::write(damaged.join("codeagent.sqlite"), [b'x'; 4096]).unwrap();
    fs::write(damaged.join("codeagent.sqlite-wal"), "damaged WAL").unwrap();
    fs::write(damaged.join("codeagent.sqlite-shm"), "damaged SHM").unwrap();
    let recovered = LocalService::open(recovery.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    assert_eq!(
        StatusFile::new(recovery.path())
            .read()
            .unwrap()
            .unwrap()
            .state,
        ServiceState::Maintenance
    );
    let addr = recovered.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(recovered.serve_until(async {
        let _ = stopping.await;
    }));
    let response = request(addr, "GET", "/api/v1/sessions/manual-session", "").await;
    assert_eq!(json_body(&response)["session_id"], "manual-session");
    let maintenance_status = request(addr, "GET", "/api/v1/status", "").await;
    assert_eq!(json_body(&maintenance_status)["can_create_backup"], false);
    let blocked = request(addr, "POST", "/api/v1/backups", prepare).await;
    assert!(blocked.starts_with("HTTP/1.1 503"), "{blocked}");
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}
