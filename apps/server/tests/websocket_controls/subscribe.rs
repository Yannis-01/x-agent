//! 显式重订沿用快照投影和持久游标，旧连接仍可从握手路径直接读取事实。

use super::*;

#[tokio::test]
async fn read_only_socket_resubscribes_and_receives_snapshot_before_replay() {
    let mut profile = codeagent_plugin_configuration_and_feature_flags::Profile::default();
    profile.storage.snapshot_fact_threshold = 2;
    let service = RunningService::start_with_profile(false, &profile).await;
    write_lock::wait_for_initial_wal_capture(&service).await;
    // 由生产写入链路生成阈值快照，避免测试连接与服务争用 SQLite 写入。
    let (first_response, _) = http_submit(service.addr, "alpha", "before-snapshot").await;
    let (second_response, _) = http_submit(service.addr, "alpha", "at-snapshot").await;
    assert!(first_response.starts_with(b"HTTP/1.1 202"));
    assert!(second_response.starts_with(b"HTTP/1.1 202"));
    let snapshot_sequence = service.store.event_head("alpha").unwrap().unwrap();
    let snapshot_id = timeout(TIMEOUT, async {
        loop {
            let read = service
                .store
                .read_session_snapshot("alpha", None, "v1")
                .unwrap()
                .unwrap();
            if let Some(snapshot) = read
                .snapshot
                .filter(|item| item.last_sequence == snapshot_sequence)
            {
                break snapshot.snapshot_id;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("第二次提交的阈值快照尚未发布");
    let (_, admitted) = http_submit(service.addr, "alpha", "after-snapshot").await;
    let credentials = service.credentials.as_ref().unwrap();
    credentials
        .register_device("read-only", "local-user", "read-only-reference")
        .unwrap();
    let reader = credentials
        .issue_token("read-only", &[TokenScope::Read], TIMEOUT * 10)
        .unwrap();
    let mut socket = connect_with_secret(service.addr, "alpha", reader.expose_secret()).await;
    let command_body = |session: &str, cursor: Option<String>| {
        json!({
            "type":"subscribe", "payload":{"session_id":session,"cursor":cursor,"request_id":"subscribe-r"}
        })
    };
    for (session, cursor, status) in [
        ("beta", None, 404),
        ("alpha", Some("alpha:9999".into()), 400),
    ] {
        let rejected = command(&mut socket, &command_body(session, cursor)).await;
        assert_eq!(rejected["type"], "error");
        assert_eq!(rejected["request_id"], "subscribe-r");
        assert_eq!(rejected["payload"]["status"], status);
    }
    let accepted = command(&mut socket, &command_body("alpha", None)).await;
    assert_eq!(accepted["type"], "snapshot");
    assert_eq!(accepted["request_id"], "subscribe-r");
    assert_eq!(accepted["payload"]["snapshot"]["snapshot_id"], snapshot_id);
    assert_eq!(
        accepted["payload"]["cursor"],
        format!("alpha:{snapshot_sequence}")
    );
    let replay = next_event(&mut socket).await;
    assert_eq!(replay["sequence"], snapshot_sequence + 1);
    assert_eq!(replay["turn_id"], admitted["turn_id"]);
    let explicit = command(&mut socket, &command_body("alpha", Some("alpha:0".into()))).await;
    assert_eq!(explicit["payload"]["cursor"], "alpha:0");
    assert_eq!(next_event(&mut socket).await["sequence"], 1);
    drop(socket);
    service.shutdown().await;
}

async fn next_event(socket: &mut Socket) -> Value {
    timeout(TIMEOUT, async {
        loop {
            let message = socket.next().await.unwrap().unwrap();
            if let Message::Text(text) = message {
                return serde_json::from_str(text.as_str()).unwrap();
            }
        }
    })
    .await
    .unwrap()
}
