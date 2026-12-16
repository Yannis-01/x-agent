//! 用真实回环 HTTP 和重开的 SQLite 验证人工维护跨实例生效。

use super::*;
use codeagent_plugin_session_management::storage::{
    OperatorMaintenanceAction, OperatorMaintenanceCommand, SqliteStore,
};
use core_bootstrap::{ReasonCode, StatusFile, device_credentials::TokenScope};
use serde_json::{Value, json};
use std::{io, path::Path};
use tokio::task::JoinHandle;

const STATUS: &str = "/api/v1/status";
const MAINTENANCE: &str = "/api/v1/admin/maintenance";
const ENTER: &str = "/api/v1/admin/maintenance/enter";
const EXIT: &str = "/api/v1/admin/maintenance/exit";
const SESSIONS: &str = "/api/v1/sessions";

#[tokio::test]
async fn maintenance_backup_confirmation_cannot_cross_into_a_new_maintenance_epoch() {
    const BACKUPS: &str = "/api/v1/backups";
    let directory = tempfile::tempdir().unwrap();
    let (address, task) = serve(open(directory.path()).await);
    let authorization = launcher();
    let enter = confirm(address, ENTER, command("enter-first-epoch", 0)).await;
    assert_status(&post(address, ENTER, &authorization, &enter).await, 200);

    let backup = json!({"request_id":"old-epoch-backup","idempotency_key":"old-epoch-backup"});
    let backup = confirm(address, BACKUPS, backup).await.to_string();
    let mut pending = TcpStream::connect(address).await.unwrap();
    pending.write_all(format!(
        "POST {BACKUPS} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",
        backup.len()
    ).as_bytes()).await.unwrap();
    let mut interim = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    timeout(Duration::from_secs(3), pending.read_exact(&mut interim))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");

    let exit = confirm(address, EXIT, command("exit-first-epoch", 1)).await;
    assert_status(&post(address, EXIT, &authorization, &exit).await, 200);
    let enter = confirm(address, ENTER, command("enter-next-epoch", 2)).await;
    assert_status(&post(address, ENTER, &authorization, &enter).await, 200);
    pending.write_all(backup.as_bytes()).await.unwrap();
    let mut rejected = String::new();
    timeout(
        Duration::from_secs(3),
        pending.read_to_string(&mut rejected),
    )
    .await
    .unwrap()
    .unwrap();
    assert_status(&rejected, 503);
    let stale: Value = serde_json::from_str(&backup).unwrap();
    assert_status(&post(address, BACKUPS, &authorization, &stale).await, 409);
    stop(address, task).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn incomplete_business_body_does_not_delay_or_cross_maintenance() {
    let directory = tempfile::tempdir().unwrap();
    let (address, task) = serve(open(directory.path()).await);
    let authorization = launcher();
    let mut pending = TcpStream::connect(address).await.unwrap();
    pending.write_all(format!(
        "POST {SESSIONS} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Type: application/json\r\nContent-Length: 64\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n"
    ).as_bytes()).await.unwrap();
    let mut interim = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    timeout(Duration::from_secs(3), pending.read_exact(&mut interim))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");

    let enter = confirm(address, ENTER, command("enter-during-upload", 0)).await;
    let reply = timeout(
        Duration::from_secs(5),
        post(address, ENTER, &authorization, &enter),
    )
    .await
    .unwrap();
    assert_reply(&reply, 200, &json!({"phase":"maintenance", "revision":1}));
    let mut rejected = String::new();
    timeout(
        Duration::from_secs(3),
        pending.read_to_string(&mut rejected),
    )
    .await
    .unwrap()
    .unwrap();
    assert_status(&rejected, 503);
    stop(address, task).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn launcher_enters_replays_restarts_and_exits_operator_maintenance() {
    let directory = tempfile::tempdir().unwrap();
    let service = open(directory.path()).await;
    let authorization = launcher();
    let ordinary = ordinary_client(&service);
    let (address, task) = serve(service);
    let status_file = StatusFile::new(directory.path());
    let last_start = status_file.read().unwrap().unwrap().last_successful_start;
    let draft = command("enter-maintenance", 0);
    let browser =
        format!("{authorization}Origin: http://{address}\r\nSec-Fetch-Site: same-origin\r\n");
    assert_status(
        &request(address, "HEAD", MAINTENANCE, &browser, "").await,
        403,
    );
    assert_status(
        &post(
            address,
            "/api/v1/admin/maintenance/%65nter",
            &authorization,
            &draft,
        )
        .await,
        404,
    );
    for denied in [ordinary, browser] {
        assert_status(&get(address, MAINTENANCE, &denied).await, 403);
        assert_status(&post(address, ENTER, &denied, &draft).await, 403);
    }

    let create = json!({"session_id":"before-maintenance"});
    assert_status(&post(address, SESSIONS, &authorization, &create).await, 201);
    let enter = confirm(address, ENTER, draft).await;
    let state = json!({"phase":"maintenance", "revision":1});
    for _ in 0..2 {
        assert_reply(
            &post(address, ENTER, &authorization, &enter).await,
            200,
            &state,
        );
    }
    let during = json!({"session_id":"after-maintenance"});
    assert_held(address, &state, &during).await;
    assert_eq!(
        status_file.read().unwrap().unwrap().reason_code,
        ReasonCode::OperatorMaintenance
    );
    assert_status(&post(address, EXIT, &authorization,
        &json!({"request_id":"enter-maintenance","idempotency_key":"another-key","expected_revision":1})).await, 409);
    stop(address, task).await;

    let (address, task) = serve(open(directory.path()).await);
    assert_held(address, &state, &during).await;
    assert_eq!(
        status_file.read().unwrap().unwrap().reason_code,
        ReasonCode::OperatorMaintenance
    );
    // 新进程没有预览令牌缓存，仍按 SQLite 回执重放同一命令。
    assert_reply(
        &post(address, ENTER, &authorization, &enter).await,
        200,
        &state,
    );
    let exit = confirm(address, EXIT, command("exit-maintenance", 1)).await;
    let ready = json!({"phase":"ready", "revision":2});
    for _ in 0..2 {
        assert_reply(
            &post(address, EXIT, &authorization, &exit).await,
            200,
            &ready,
        );
    }
    // 迟到的旧进场回执不重新关闭当前操作。
    assert_reply(
        &post(address, ENTER, &authorization, &enter).await,
        200,
        &state,
    );
    assert_reply(
        &get(address, MAINTENANCE, &authorization).await,
        200,
        &ready,
    );
    assert_status(&post(address, SESSIONS, &authorization, &during).await, 201);
    let response = get(address, STATUS, &authorization).await;
    assert_status(&response, 200);
    assert_eq!(body(&response)["status"], "ready");
    let exit_status = status_file.read().unwrap().unwrap();
    assert_eq!(
        exit_status.reason_code,
        ReasonCode::OperatorMaintenanceCompleted
    );
    assert_eq!(exit_status.last_successful_start, last_start);
    stop(address, task).await;
}

#[tokio::test]
async fn durable_draining_after_interruption_blocks_writes_and_allows_fresh_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("db/codeagent.sqlite");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let store = SqliteStore::open(database).unwrap();
    let original_token = "1".repeat(64);
    let digest = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(&original_token))
    };
    // 模拟确认事务已提交，但尚未发布维护快照时进程退出。
    store
        .begin_operator_maintenance(OperatorMaintenanceCommand {
            request_id: "interrupted-enter",
            idempotency_key: "interrupted-enter",
            expected_revision: 0,
            action: OperatorMaintenanceAction::Enter,
            token_digest: &digest,
        })
        .unwrap();
    drop(store);

    let (address, task) = serve(open(directory.path()).await);
    let request = json!({"session_id":"after-drain-recovery"});
    assert_held(address, &json!({"phase":"draining","revision":1}), &request).await;
    let authorization = launcher();
    assert_status(
        &post(address, EXIT, &authorization, &command("premature-exit", 1)).await,
        409,
    );
    let enter = confirm(address, ENTER, command("recover-enter", 1)).await;
    let maintained = json!({"phase":"maintenance","revision":2});
    assert_reply(
        &post(address, ENTER, &authorization, &enter).await,
        200,
        &maintained,
    );
    assert_held(address, &maintained, &request).await;
    let mut stale = command("interrupted-enter", 0);
    stale["confirmation_token"] = Value::String(original_token);
    assert_status(&post(address, ENTER, &authorization, &stale).await, 409);
    stop(address, task).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn failed_event_health_check_keeps_maintenance_closed_until_retry() {
    let directory = tempfile::tempdir().unwrap();
    let (address, task) = serve(open(directory.path()).await);
    let authorization = launcher();
    assert_status(
        &post(
            address,
            SESSIONS,
            &authorization,
            &json!({"session_id":"event-check"}),
        )
        .await,
        201,
    );
    let database = directory.path().join("db/codeagent.sqlite");
    let turn = json!({"request_id":"event-check-turn","idempotency_key":"event-check-turn","input":"check","client_capabilities":[]});
    assert_status(
        &post(
            address,
            "/api/v1/sessions/event-check/turns",
            &authorization,
            &turn,
        )
        .await,
        202,
    );
    let enter = confirm(address, ENTER, command("enter-for-event-check", 0)).await;
    let maintained = json!({"phase":"maintenance", "revision":1});
    assert_reply(
        &post(address, ENTER, &authorization, &enter).await,
        200,
        &maintained,
    );
    let exit = confirm(address, EXIT, command("exit-after-event-check", 1)).await;
    let raw = rusqlite::Connection::open(database).unwrap();
    let (event_id, digest): (String, String) = raw.query_row(
        "SELECT event_id, payload_digest FROM events WHERE session_id='event-check' ORDER BY sequence DESC LIMIT 1",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    // 事件仍能被 SQLite 读取，只有真实事件校验可以拒绝错误摘要。
    raw.execute(
        "UPDATE events SET payload_digest=?1 WHERE event_id=?2",
        [&"0".repeat(64), &event_id],
    )
    .unwrap();
    assert_status(&post(address, EXIT, &authorization, &exit).await, 503);
    assert_held(address, &maintained, &json!({"session_id":"still-closed"})).await;
    raw.execute(
        "UPDATE events SET payload_digest=?1 WHERE event_id=?2",
        [&digest, &event_id],
    )
    .unwrap();
    drop(raw);
    assert_reply(
        &post(address, EXIT, &authorization, &exit).await,
        200,
        &json!({"phase":"ready","revision":2}),
    );
    stop(address, task).await;
}

#[tokio::test]
async fn launcher_can_publish_a_new_backup_before_leaving_maintenance() {
    let directory = tempfile::tempdir().unwrap();
    let (address, task) = serve(open(directory.path()).await);
    let authorization = launcher();
    let enter = confirm(address, ENTER, command("enter-for-backup", 0)).await;
    assert_reply(
        &post(address, ENTER, &authorization, &enter).await,
        200,
        &json!({"phase":"maintenance", "revision":1}),
    );
    let backup = json!({"request_id":"maintenance-backup","idempotency_key":"maintenance-backup"});
    let backup = confirm(address, "/api/v1/backups", backup).await;
    let saved = timeout(Duration::from_secs(8), async {
        loop {
            let response = post(address, "/api/v1/backups", &authorization, &backup).await;
            if !response.starts_with("HTTP/1.1 503") {
                break response;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .unwrap();
    assert_status(&saved, 202);
    assert_eq!(body(&saved)["state"], "completed");
    let exit = confirm(address, EXIT, command("exit-after-backup", 1)).await;
    assert_reply(
        &post(address, EXIT, &authorization, &exit).await,
        200,
        &json!({"phase":"ready","revision":2}),
    );
    stop(address, task).await;
}

fn launcher() -> String {
    format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n")
}

fn ordinary_client(service: &LocalService) -> String {
    let creds = service.device_credentials().unwrap();
    creds
        .register_device(
            "plain-maintenance-client",
            "local-user",
            "keychain://operator-test",
        )
        .unwrap();
    let token = creds
        .issue_token(
            "plain-maintenance-client",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(90),
        )
        .unwrap();
    format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
        token.expose_secret()
    )
}

async fn open(path: &Path) -> LocalService {
    LocalService::open(path, loopback(), TOKEN).await.unwrap()
}

fn serve(service: LocalService) -> (SocketAddr, JoinHandle<io::Result<()>>) {
    (
        service.local_addr().unwrap(),
        tokio::spawn(service.serve_until(std::future::pending())),
    )
}

async fn stop(address: SocketAddr, task: JoinHandle<io::Result<()>>) {
    assert_status(
        &post(
            address,
            "/api/v1/status/stop",
            &launcher(),
            &json!({"confirm":true}),
        )
        .await,
        202,
    );
    timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

fn command(key: &str, revision: u64) -> Value {
    json!({"request_id":key,"idempotency_key":key,"expected_revision":revision})
}

async fn confirm(address: SocketAddr, route: &str, mut command: Value) -> Value {
    let response = post(address, route, &launcher(), &command).await;
    assert_status(&response, 202);
    let preview = body(&response);
    assert_eq!(preview["state"], "confirmation_required");
    assert_eq!(preview["confirmation_token"].as_str().unwrap().len(), 64);
    command["confirmation_token"] = preview["confirmation_token"].clone();
    command
}

async fn assert_held(address: SocketAddr, phase: &Value, request: &Value) {
    let authorization = launcher();
    assert_reply(&get(address, MAINTENANCE, &authorization).await, 200, phase);
    let response = get(address, STATUS, &authorization).await;
    assert_status(&response, 200);
    assert_eq!(body(&response)["status"], "maintenance");
    assert_status(&post(address, SESSIONS, &authorization, request).await, 503);
}

async fn post(address: SocketAddr, route: &str, headers: &str, json: &Value) -> String {
    request(address, "POST", route, headers, &json.to_string()).await
}

fn assert_reply(response: &str, status: u16, expected: &Value) {
    assert_status(response, status);
    assert_eq!(&body(response), expected);
}

fn assert_status(response: &str, status: u16) {
    let line = response.lines().next().unwrap_or_default();
    assert_eq!(
        line.split_whitespace()
            .nth(1)
            .and_then(|item| item.parse().ok()),
        Some(status),
        "{line}"
    );
}

fn body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}
