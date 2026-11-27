//! 通过真实本机监听验证通知隔离、浏览器确认和重复提交。

use super::*;
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::device_credentials::TokenScope;
use rusqlite::Connection;
use serde_json::{Value, json};

const LIST: &str = "/api/v1/notifications";
const NOW: &str = "2026-11-23T00:00:00Z";

#[tokio::test]
async fn notifications_are_owner_scoped_and_browser_acknowledgement_is_idempotent() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let file = data.path().join("db/codeagent.sqlite");
    let seed = SqliteStore::open(&file).unwrap();
    let raw = Connection::open(&file).unwrap();
    for (project, owner, session, branch, turn, event) in [
        ("w", "local-user", "s", "b", "t", "failure-1"),
        ("w", "local-user", "s2", "b2", "t2", "failure-2"),
        (
            "w-foreign",
            "other-owner",
            "s-foreign",
            "b-foreign",
            "t-foreign",
            "other-failure",
        ),
    ] {
        if session != "s2" {
            seed.create_workspace(
                project,
                owner,
                "../../crates/core/runtime/bootstrap",
                "p",
                NOW,
            )
            .unwrap();
        }
        seed.create_session(session, project, "p", NOW, NOW)
            .unwrap();
        seed.create_branch(branch, session, None, "genesis", "p", "{}", NOW)
            .unwrap();
        seed.create_turn(turn, session, branch, "m", "p", "{}", "{}", "{}", NOW)
            .unwrap();
        raw.execute(
            "UPDATE turns SET state='Failed',state_version=3 WHERE turn_id=?1",
            [turn],
        )
        .unwrap();
        seed.append_event(
            event,
            session,
            Some(turn),
            "TurnFailed",
            1,
            None,
            "digest",
            None,
            NOW,
        )
        .unwrap();
    }
    let foreign = seed
        .list_owner_notifications("other-owner", None, 10)
        .unwrap();
    drop(seed);
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("read-only", "local-user", "fixture:read-only")
        .unwrap();
    devices
        .register_device("reviewer", "local-user", "fixture:reviewer")
        .unwrap();
    let ttl = Duration::from_secs(60);
    let reader = devices
        .issue_token("read-only", &[TokenScope::Read], ttl)
        .unwrap();
    let reviewer = devices
        .issue_token("reviewer", &[TokenScope::Read, TokenScope::Write], ttl)
        .unwrap();
    let proof = devices.browser_csrf_proof(reviewer.expose_secret());
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    assert!(get(address, LIST, "").await.starts_with("HTTP/1.1 401"));
    let read_headers = format!("Authorization: Bearer {}\r\n", reader.expose_secret());
    let first = get(address, &format!("{LIST}?limit=1"), &read_headers).await;
    let first = response(&first, 200);
    let cursor = first["next_after"].as_str().unwrap();
    let second = get(
        address,
        &format!("{LIST}?limit=1&after={cursor}"),
        &read_headers,
    )
    .await;
    let second = response(&second, 200);
    assert!(second["next_after"].is_null());
    assert_ne!(
        first["notifications"][0]["event_id"],
        second["notifications"][0]["event_id"]
    );
    for notice in [&first["notifications"][0], &second["notifications"][0]] {
        assert!(matches!(
            notice["event_id"].as_str(),
            Some("failure-1" | "failure-2")
        ));
    }
    let invalid = get(address, &format!("{LIST}?unknown=1"), &read_headers).await;
    assert_eq!(response(&invalid, 400)["code"], "validation");

    let notice = &first["notifications"][0];
    let path = format!(
        "{LIST}/{}/acknowledge",
        notice["notification_id"].as_str().unwrap()
    );
    let command = json!({
        "event_id": notice["event_id"], "resource_version": notice["resource_version"],
        "request_id": "notice-request", "idempotency_key": "notice-key"
    });
    let json = "Content-Type: application/json\r\n";
    let reader_json = format!("{read_headers}{json}");
    assert!(
        request(address, "POST", &path, &reader_json, &command.to_string())
            .await
            .starts_with("HTTP/1.1 401")
    );
    let browser = format!(
        "Authorization: Bearer {}\r\nOrigin: http://{address}\r\n{json}",
        reviewer.expose_secret()
    );
    assert!(
        request(address, "POST", &path, &browser, &command.to_string())
            .await
            .starts_with("HTTP/1.1 403")
    );
    let headers = format!("{browser}X-CodeAgent-CSRF: {proof}\r\n");
    let mut stale = command.clone();
    stale["resource_version"] = json!(2);
    let rejected = request(address, "POST", &path, &headers, &stale.to_string()).await;
    assert_eq!(response(&rejected, 409)["request_id"], "notice-request");

    let foreign_path = format!("{LIST}/{}/acknowledge", foreign[0].notification_id);
    let mut foreign_command = command.clone();
    foreign_command["event_id"] = json!(foreign[0].event_id);
    let rejected = request(
        address,
        "POST",
        &foreign_path,
        &headers,
        &foreign_command.to_string(),
    )
    .await;
    assert_eq!(response(&rejected, 404)["code"], "not_found");

    let first_ack = request(address, "POST", &path, &headers, &command.to_string()).await;
    let first_ack = response(&first_ack, 200);
    assert_eq!(first_ack["state"], "acknowledged");
    assert_eq!(first_ack["resource_version"], 3);
    let replay = request(address, "POST", &path, &headers, &command.to_string()).await;
    assert_eq!(response(&replay, 200), first_ack);
    let remaining = get(address, LIST, &read_headers).await;
    assert_eq!(
        response(&remaining, 200)["notifications"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let session = notice["session_id"].as_str().unwrap();
    let events = get(
        address,
        &format!("/api/v1/sessions/{session}/events"),
        &read_headers,
    )
    .await;
    assert!(events.starts_with("HTTP/1.1 200"), "{events}");
    let events: Value = serde_json::from_str(events.split_once("\r\n\r\n").unwrap().1).unwrap();
    let events = events["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["event_type"], "NotificationAcknowledged");
    let acknowledgement: Value =
        serde_json::from_str(events[1]["payload_json"].as_str().unwrap()).unwrap();
    assert_eq!(
        acknowledgement["notification_id"],
        notice["notification_id"]
    );
    let stored: (String, i64) = raw
        .query_row(
            "SELECT state,state_version FROM turns WHERE turn_id=?1",
            [notice["turn_id"].as_str().unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored, ("Failed".into(), 3));
    let audited: u32 = raw.query_row("SELECT count(*) FROM audit_records WHERE action='notification.acknowledge' AND device_id='reviewer'", [], |row| row.get(0)).unwrap();
    assert_eq!(audited, 1);
    drop(raw);
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

fn response(wire: &str, status: u16) -> Value {
    assert!(wire.starts_with(&format!("HTTP/1.1 {status}")), "{wire}");
    assert!(wire.contains("cache-control: no-store"));
    let (_, body) = wire.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap()
}
