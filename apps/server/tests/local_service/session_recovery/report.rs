//! 逐会话恢复证据只出现在原生运维入口。

use super::*;
use core_bootstrap::device_credentials::TokenScope;

const REPORT: &str = "/api/v1/recovery/report";

#[tokio::test]
async fn trusted_recovery_report_is_bounded_and_redacted() {
    let directory = fixture();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("ordinary", "local-user", "keychain:report")
        .unwrap();
    let ordinary = credentials
        .issue_token("ordinary", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    drop(credentials);

    let store = SqliteStore::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    for number in 0..50 {
        store
            .create_session(
                &format!("00-extra-{number:02}"),
                "w",
                "config-default",
                RETENTION,
                NOW,
            )
            .unwrap();
    }
    let snapshot = r#"{"content":"snapshot-body-is-private"}"#;
    store
        .save_snapshot(
            "evidence-beta",
            "beta",
            1,
            snapshot,
            "legacy-digest",
            "v1",
            NOW,
        )
        .unwrap();
    let digest = format!("{:x}", Sha256::digest(b"{}"));
    for number in 0..9 {
        store
            .append_event(
                &format!("bad-{number}"),
                "alpha",
                None,
                "FixtureEvent",
                2,
                Some("{}"),
                &digest,
                None,
                NOW,
            )
            .unwrap();
    }
    store
        .create_message(
            "private-message",
            "beta",
            "branch-beta",
            None,
            "user",
            Some("{}"),
            &digest,
            NOW,
        )
        .unwrap();
    store
        .create_turn(
            "private-turn",
            "beta",
            "branch-beta",
            "private-message",
            "config-default",
            "{}",
            "{}",
            "{}",
            NOW,
        )
        .unwrap();
    let database = Connection::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    database
        .execute(
            "UPDATE turns SET state='Suspended' WHERE turn_id='private-turn'",
            [],
        )
        .unwrap();
    database.execute_batch(
        "INSERT INTO invocations(invocation_id,turn_id,kind,plugin_id,plugin_version,
             request_digest,phase,side_effect_state,result_reference) VALUES
         ('private-call-1','private-turn','tool','private-plugin','9.0.0','private-digest','Started','OutcomeUnknown','private-result'),
         ('private-call-2','private-turn','tool','private-plugin','9.0.0','private-digest','Running','OutcomeUnknown','private-result'),
         ('private-call-3','private-turn','tool','private-plugin','9.0.0','private-digest','Completed','Committed','private-result');"
    ).unwrap();
    drop(database);
    drop(store);

    let (stop, ended) = oneshot::channel();
    let server = tokio::spawn(service.serve_until(async {
        let _ = ended.await;
    }));
    let report = get(addr, REPORT, &auth()).await;
    assert!(report.starts_with("HTTP/1.1 200"), "{report}");
    assert!(report.contains("cache-control: no-store"));
    for private in [
        "snapshot-body-is-private",
        "private-turn",
        "private-message",
        "private-call",
        "private-plugin",
        "private-result",
        "detail",
        "local-user",
    ] {
        assert!(!report.contains(private), "{private}");
    }
    let body: Value = serde_json::from_str(report.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["sessions_checked"], 52);
    assert_eq!(body["recoverable_turns"], 1);
    assert_eq!(body["unknown_side_effects"], 2);
    assert_eq!(body["global_issues"], json!([]));
    assert_eq!(body["global_issues_truncated"], false);
    assert_eq!(body["issues"], 9);
    assert_eq!(body["sessions_truncated"], true);
    let sessions = body["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 50);
    let alpha = &sessions[0];
    assert_eq!(alpha["session_id"], "alpha");
    assert_eq!(alpha["observed_event_cursor"], "alpha:10");
    assert_eq!(alpha["unknown_side_effects"], 0);
    assert_eq!(alpha["issues"].as_array().unwrap().len(), 8);
    assert_eq!(
        alpha["issues"][0],
        json!({"code":"event_version_incompatible","sequence":2})
    );
    assert_eq!(alpha["issues_truncated"], true);
    let beta = &sessions[1];
    assert_eq!(beta["session_id"], "beta");
    assert_eq!(
        beta["snapshot"],
        json!({"snapshot_id":"evidence-beta","sequence":1})
    );
    assert_eq!(beta["recoverable_turns"], 1);
    assert_eq!(beta["unknown_side_effects"], 2);

    assert!(get(addr, REPORT, "").await.starts_with("HTTP/1.1 401"));
    let ordinary = format!("Authorization: Bearer {}\r\n", ordinary.expose_secret());
    assert!(
        get(addr, REPORT, &ordinary)
            .await
            .starts_with("HTTP/1.1 403")
    );
    for context in [
        format!("Origin: http://{addr}\r\n"),
        "Sec-Fetch-Mode: same-origin\r\n".into(),
        "Cookie: private=browser\r\n".into(),
        "X-Codeagent-Csrf: browser\r\n".into(),
    ] {
        let reply = get(addr, REPORT, &format!("{}{context}", auth())).await;
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
        assert!(!reply.contains("evidence-beta"));
    }
    let aggregate = get(addr, "/api/v1/recovery", &ordinary).await;
    assert!(aggregate.starts_with("HTTP/1.1 200"));
    let original: Value =
        serde_json::from_str(aggregate.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(
        original,
        json!({"state":"RecoveryError","sessions_checked":52,"issues":9,"recoverable_turns":1})
    );
    // 通过正常回放触发隔离，再由停机流程跳过该会话的坏事件。
    assert!(
        get(addr, "/api/v1/sessions/alpha/events", &auth())
            .await
            .starts_with("HTTP/1.1 409")
    );
    let _ = stop.send(());
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
