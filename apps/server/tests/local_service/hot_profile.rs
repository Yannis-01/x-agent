//! 真实 HTTP 热更新、回执、请求限流和跨重启回滚。

use super::*;
use serde_json::{Value, json};

const ADMIN: &str = "/api/v1/admin/profile";

fn authorized() -> String {
    format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n")
}

fn json_response(response: &str) -> (u16, Value) {
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (
        status,
        serde_json::from_str(body).unwrap_or_else(|_| panic!("{response}")),
    )
}

async fn profile(addr: SocketAddr) -> Value {
    let (status, body) = json_response(&get(addr, ADMIN, &authorized()).await);
    assert_eq!(status, 200, "{body}");
    body
}

async fn manage(addr: SocketAddr, action: &str, body: &Value) -> (u16, Value) {
    json_response(
        &request(
            addr,
            "POST",
            &format!("{ADMIN}/{action}"),
            &authorized(),
            &body.to_string(),
        )
        .await,
    )
}

async fn submit(addr: SocketAddr, id: &str) {
    let response = request(
        addr,
        "POST",
        "/api/v1/sessions/pinned/turns",
        &authorized(),
        &json!({"input":id,"request_id":id,"idempotency_key":id,"client_capabilities":[]})
            .to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
}

#[tokio::test]
async fn unsuccessful_assembly_does_not_publish_genesis_or_a_stricter_rebase() {
    use codeagent_plugin_extension_management::TrustedKeyRing;
    use codeagent_plugin_session_management::storage::SqliteStore;
    use std::io;

    let temp = tempfile::tempdir().unwrap();
    let startup = codeagent_plugin_configuration_and_feature_flags::Profile::default();
    let stricter = codeagent_plugin_configuration_and_feature_flags::Profile::from_yaml(
        "test",
        "runtime:\n  provider_call_deadline_seconds: 49\n",
    )
    .unwrap();
    let database = temp.path().join("db/codeagent.sqlite");
    let runtime_failure = || io::Error::other("synthetic startup assembly failure");

    let failed = LocalService::open_with_runtime(
        temp.path(),
        loopback(),
        TOKEN,
        &stricter,
        TrustedKeyRing::default(),
        async |_| Err(runtime_failure()),
        |_| Ok(()),
    )
    .await;
    assert!(failed.is_err());
    assert!(
        SqliteStore::open(&database)
            .unwrap()
            .active_profile_snapshot()
            .unwrap()
            .is_none()
    );

    let service = LocalService::open_with_profile(temp.path(), loopback(), TOKEN, &startup)
        .await
        .unwrap();
    service.serve_until(async {}).await.unwrap();
    let read_active = || {
        SqliteStore::open(&database)
            .unwrap()
            .active_profile_snapshot()
            .unwrap()
            .unwrap()
    };
    let first = read_active();
    assert_eq!(first.revision, 1);

    let failed = LocalService::open_with_runtime(
        temp.path(),
        loopback(),
        TOKEN,
        &stricter,
        TrustedKeyRing::default(),
        async |_| Ok(()),
        |_| Err(runtime_failure()),
    )
    .await;
    assert!(failed.is_err());
    assert_eq!(read_active(), first);

    let service = LocalService::open_with_profile(temp.path(), loopback(), TOKEN, &startup)
        .await
        .unwrap();
    service.serve_until(async {}).await.unwrap();
    assert_eq!(read_active(), first);

    let service = LocalService::open_with_profile(temp.path(), loopback(), TOKEN, &stricter)
        .await
        .unwrap();
    service.serve_until(async {}).await.unwrap();
    let rebased = read_active();
    assert_eq!(rebased.revision, 2);
    assert_eq!(
        rebased.previous_id.as_deref(),
        Some(first.snapshot_id.as_str())
    );
}

#[tokio::test]
async fn failed_profile_commit_does_not_start_the_durable_queue() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    service.serve_until(async {}).await.unwrap();
    let store = queued_turn_store(data.path());
    let before_profile = store.active_profile_snapshot().unwrap().unwrap();
    let before_turn = store.load_turn("queued-turn-1").unwrap().unwrap();
    let before_head = store.event_head("queued").unwrap();
    assert_eq!(before_turn.state, "Admitted");
    let db = rusqlite::Connection::open(data.path().join("db/codeagent.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE test_commit_parent(id INTEGER PRIMARY KEY);
         CREATE TABLE test_commit_fault(parent_id INTEGER REFERENCES test_commit_parent(id)
              DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER test_profile_commit_fault AFTER INSERT ON audit_records
         WHEN NEW.action = 'profile.rebase' BEGIN
            INSERT INTO test_commit_fault VALUES (1);
         END;",
    )
    .unwrap();
    let stricter = codeagent_plugin_configuration_and_feature_flags::Profile::from_yaml(
        "test",
        "runtime:\n  provider_call_deadline_seconds: 49\n",
    )
    .unwrap();

    let error = LocalService::open_with_profile(data.path(), loopback(), TOKEN, &stricter)
        .await
        .err()
        .expect("延迟外键检查必须使 Profile 提交失败");
    assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
    assert_eq!(
        store.active_profile_snapshot().unwrap(),
        Some(before_profile.clone())
    );
    assert_eq!(
        store.load_turn("queued-turn-1").unwrap().as_ref(),
        Some(&before_turn)
    );
    assert_eq!(store.event_head("queued").unwrap(), before_head);

    db.execute_batch(
        "DROP TRIGGER test_profile_commit_fault;
         CREATE TRIGGER test_queue_commit_fault AFTER INSERT ON events
         WHEN NEW.session_id = 'queued' AND NEW.event_type = 'TurnStarted' BEGIN
            INSERT INTO test_commit_fault VALUES (1);
         END;",
    )
    .unwrap();
    let error = LocalService::open_with_profile(data.path(), loopback(), TOKEN, &stricter)
        .await
        .err()
        .expect("队首领取提交失败时也必须回滚 Profile");
    assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
    assert_eq!(
        store.active_profile_snapshot().unwrap(),
        Some(before_profile.clone())
    );
    assert_eq!(store.load_turn("queued-turn-1").unwrap(), Some(before_turn));
    assert_eq!(store.event_head("queued").unwrap(), before_head);

    db.execute_batch("DROP TRIGGER test_queue_commit_fault")
        .unwrap();
    let _service = LocalService::open_with_profile(data.path(), loopback(), TOKEN, &stricter)
        .await
        .unwrap();
    assert_eq!(
        store.active_profile_snapshot().unwrap().unwrap().revision,
        before_profile.revision + 1
    );
    assert_eq!(
        store.load_turn("queued-turn-1").unwrap().unwrap().state,
        "Running"
    );
    let started: u32 = db
        .query_row(
            "SELECT COUNT(*) FROM events WHERE session_id='queued' AND event_type='TurnStarted'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(started, 1);
}

#[tokio::test]
async fn invalid_programmatic_startup_cannot_publish_a_genesis_profile() {
    let data = tempfile::tempdir().unwrap();
    let mut invalid = codeagent_plugin_configuration_and_feature_flags::Profile::default();
    invalid.security.require_signed_plugins = false;
    assert!(
        LocalService::open_with_profile(data.path(), loopback(), TOKEN, &invalid)
            .await
            .is_err()
    );
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(
        data.path().join("db/codeagent.sqlite"),
    )
    .unwrap();
    assert!(store.active_profile_snapshot().unwrap().is_none());
    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    assert_eq!(
        store.active_profile_snapshot().unwrap().unwrap().revision,
        1
    );
    service.serve_until(async {}).await.unwrap();
}

#[tokio::test]
async fn profile_authority_confirmation_and_startup_overlay_preserve_turn_pins() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let forbidden = format!("{}Origin: http://{addr}\r\n", authorized());
    assert!(
        get(addr, ADMIN, &forbidden)
            .await
            .starts_with("HTTP/1.1 403")
    );
    let original = profile(addr).await;
    let original_id = original["snapshot_id"].as_str().unwrap();
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &authorized(),
            r#"{"session_id":"pinned"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    submit(addr, "before").await;
    let mut apply = json!({"request_id":"rate", "idempotency_key":"rate", "expected_revision":1,
        "yaml":"rate_limit:\n  token_bucket_capacity: 17\n"});
    let (status, preview) = manage(addr, "update", &apply).await;
    assert_eq!(status, 202, "{preview}");
    apply["confirmation_token"] = preview["confirmation_token"].clone();
    let mut replaced = apply.clone();
    replaced["yaml"] = json!("rate_limit:\n  token_bucket_capacity: 18\n");
    assert_eq!(manage(addr, "update", &replaced).await.0, 409);
    let (status, applied) = manage(addr, "update", &apply).await;
    assert_eq!(status, 202, "{applied}");
    let updated_id = applied["snapshot_id"].as_str().unwrap();
    submit(addr, "after").await;
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();

    // 启动 YAML 改了 frozen 字段、已覆盖字段和未覆盖字段。只有确认过的字段沿用热快照值。
    let startup = codeagent_plugin_configuration_and_feature_flags::Profile::from_yaml("test", "runtime:\n  provider_call_deadline_seconds: 50\nrate_limit:\n  token_bucket_capacity: 99\n  token_bucket_refill_per_second: 6\n").unwrap();
    let service = LocalService::open_with_profile(data.path(), loopback(), TOKEN, &startup)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let rebased = profile(addr).await;
    assert_eq!(rebased["revision"], 3);
    assert_eq!(rebased["rate_limit"]["token_bucket_capacity"], 17);
    assert_eq!(rebased["rate_limit"]["token_bucket_refill_per_second"], 6);
    let rollback = json!({"request_id":"rollback-rebase","idempotency_key":"rollback-rebase","expected_revision":3});
    assert_eq!(manage(addr, "rollback", &rollback).await.0, 409);
    let connection = rusqlite::Connection::open(data.path().join("db/codeagent.sqlite")).unwrap();
    let ids: Vec<String> = connection
        .prepare("SELECT config_snapshot_id FROM turns WHERE session_id='pinned' ORDER BY turn_id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(ids, [original_id, updated_id]);
    let profile_json: String = connection
        .query_row(
            "SELECT effective_config_json FROM config_snapshots WHERE snapshot_id=?1",
            [rebased["snapshot_id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&profile_json).unwrap()["runtime"]["provider_call_deadline_seconds"],
        50
    );
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    assert!(
        LocalService::open(data.path(), loopback(), TOKEN)
            .await
            .is_err(),
        "重启不能用默认文件恢复更宽松的时限"
    );
}

#[tokio::test]
async fn runtime_profile_changes_the_live_bucket_and_rolls_back_after_restart() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let initial = profile(addr).await;
    let revision = initial["revision"].as_u64().unwrap();
    let frozen = json!({"request_id":"unsafe", "idempotency_key":"unsafe", "expected_revision":revision,
        "yaml":"runtime:\n  provider_call_deadline_seconds: 1\n"});
    assert_eq!(manage(addr, "update", &frozen).await.0, 409);
    assert_eq!(profile(addr).await["revision"], revision);
    let mut allowed = json!({"request_id":"limit", "idempotency_key":"limit", "expected_revision":revision,
        "yaml":"rate_limit:\n  token_bucket_capacity: 2\n  token_bucket_refill_per_second: 1\n"});
    let (status, preview) = manage(addr, "update", &allowed).await;
    assert_eq!(status, 202, "{preview}");
    assert_eq!(preview["state"], "confirmation_required");
    assert_eq!(profile(addr).await["revision"], revision);
    allowed["confirmation_token"] = preview["confirmation_token"].clone();
    let (status, applied) = manage(addr, "update", &allowed).await;
    assert_eq!(status, 202, "{applied}");
    assert_eq!(applied["revision"], revision + 1);
    assert_eq!(
        profile(addr).await["rate_limit"]["token_bucket_capacity"],
        2
    );
    for index in 0..3 {
        let response = request(
            addr,
            "POST",
            "/api/v1/sessions",
            &authorized(),
            &json!({"session_id":format!("limit-{index}")}).to_string(),
        )
        .await;
        assert!(
            response.starts_with(if index == 2 {
                "HTTP/1.1 429"
            } else {
                "HTTP/1.1 201"
            }),
            "{response}"
        );
    }
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();

    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    assert_eq!(profile(addr).await["revision"], revision + 1);
    let mut rollback = json!({"request_id":"restore", "idempotency_key":"restore", "expected_revision":revision+1});
    let (status, preview) = manage(addr, "rollback", &rollback).await;
    assert_eq!(status, 202, "{preview}");
    rollback["confirmation_token"] = preview["confirmation_token"].clone();
    let (status, restored) = manage(addr, "rollback", &rollback).await;
    assert_eq!(status, 202, "{restored}");
    assert_eq!(restored["revision"], revision + 2);
    assert_eq!(profile(addr).await["rate_limit"], initial["rate_limit"]);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        manage(addr, "update", &allowed).await.1["revision"],
        revision + 1
    );
    assert_eq!(profile(addr).await["revision"], revision + 2);
    let mut replacements = allowed;
    replacements["confirmation_token"] = json!("f".repeat(64));
    assert_eq!(manage(addr, "update", &replacements).await.0, 409);
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

#[tokio::test]
async fn feature_flag_profile_updates_and_clears_survive_core_restart() {
    use codeagent_plugin_configuration_and_feature_flags::Profile;
    use configuration_and_feature_flags_contracts::feature_flags::{FeatureSource, OverrideLevel};

    let data = tempfile::tempdir().unwrap();
    let root = data.path().canonicalize().unwrap();
    let key = "profile-hot-acceptance-flag";
    let companion = "profile-hot-companion-flag";
    let startup = Profile::from_yaml(
        "test",
        "feature_flags: {profile-hot-acceptance-flag: false, profile-hot-companion-flag: false}",
    )
    .unwrap();
    let service = LocalService::open_with_profile(&root, loopback(), TOKEN, &startup)
        .await
        .unwrap();
    let flags = service.feature_flags().unwrap();
    assert_eq!(
        flags.eval_feature(key).source,
        FeatureSource::Override(OverrideLevel::Remote)
    );
    assert!(!flags.is_on(key));
    assert!(!flags.is_on(companion));
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    apply_feature_flags(
        address,
        1,
        "feature_flags: {profile-hot-acceptance-flag: true, profile-hot-companion-flag: true}",
    )
    .await;
    assert!(flags.is_on(key));
    assert!(flags.is_on(companion));
    assert_eq!(
        profile(address).await["feature_flags"],
        json!({key: true, companion: true})
    );
    stop.send(()).unwrap();
    serve.await.unwrap().unwrap();

    let service = LocalService::open_with_profile(&root, loopback(), TOKEN, &startup)
        .await
        .expect("previously accepted feature flags must survive startup profile overlay");
    let flags = service.feature_flags().unwrap();
    assert!(flags.is_on(key));
    assert!(flags.is_on(companion));
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    // A profile update replaces the whole map; keys it omits disappear instead of lingering.
    apply_feature_flags(
        address,
        2,
        "feature_flags: {profile-hot-acceptance-flag: false}",
    )
    .await;
    assert!(!flags.is_on(key));
    assert_eq!(flags.eval_feature(companion).source, FeatureSource::Default);
    assert_eq!(profile(address).await["feature_flags"], json!({key: false}));
    stop.send(()).unwrap();
    serve.await.unwrap().unwrap();

    let service = LocalService::open_with_profile(&root, loopback(), TOKEN, &startup)
        .await
        .unwrap();
    let flags = service.feature_flags().unwrap();
    assert_eq!(
        flags.eval_feature(companion).source,
        FeatureSource::Default,
        "the replaced map must survive restart"
    );
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    apply_feature_flags(address, 3, "feature_flags: {}").await;
    assert_eq!(flags.eval_feature(key).source, FeatureSource::Default);
    assert_eq!(profile(address).await["feature_flags"], json!({}));
    stop.send(()).unwrap();
    serve.await.unwrap().unwrap();

    let service = LocalService::open_with_profile(&root, loopback(), TOKEN, &startup)
        .await
        .unwrap();
    assert_eq!(
        service.feature_flags().unwrap().eval_feature(key).source,
        FeatureSource::Default
    );
    service.serve_until(async {}).await.unwrap();
}

async fn apply_feature_flags(address: SocketAddr, revision: u64, yaml: &str) {
    let id = format!("feature-flags-{revision}");
    let mut body = json!({
        "request_id": id, "idempotency_key": id,
        "expected_revision": revision, "yaml": yaml
    });
    let (status, preview) = manage(address, "update", &body).await;
    assert_eq!(status, 202, "{preview}");
    assert_eq!(preview["fields"], json!(["feature_flags"]));
    body["confirmation_token"] = preview["confirmation_token"].clone();
    let (status, receipt) = manage(address, "update", &body).await;
    assert_eq!(status, 202, "{receipt}");
    assert_eq!(receipt["revision"], revision + 1);
}
