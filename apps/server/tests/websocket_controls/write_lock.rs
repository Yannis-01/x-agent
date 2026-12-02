//! 用真实 SQLite 写锁验证 HTTP 与 WebSocket 控制命令的重试边界。

use super::*;
use codeagent_plugin_session_management::storage::WalCaptureRecord;
use rusqlite::Connection;
use std::{fs, path::Path, time::Instant};

const LOCK_DEADLINE: Duration = Duration::from_secs(15);
const ALPHA_TURNS: &str = "/api/v1/sessions/alpha/turns";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_submission_and_cancellation_share_retryable_conflict_and_keep_exact_receipts() {
    let service = RunningService::start(false).await;
    let mut socket = service.connect("alpha").await;
    wait_for_initial_wal_capture(&service).await;
    let writer = lock_writer(&service);
    let baseline = admission_rows(&writer);
    let submission = submit("alpha", "locked-submit");
    let mut body = submission["payload"].clone();
    body.as_object_mut().unwrap().remove("session_id");
    let waiting = Instant::now();
    let (response, error) = http_post(service.addr, ALPHA_TURNS, &body, LOCK_DEADLINE).await;
    assert_http_conflict(&response, &error, "locked-submit", waiting);
    assert_eq!(
        super::storage_health::local_status(service.addr, "/health").await["status"],
        "ready"
    );
    assert_eq!(admission_rows(&writer), baseline);
    assert_eq!(service.store.event_head("alpha").unwrap(), Some(0));

    writer.execute_batch("ROLLBACK").unwrap();
    let accepted = command(&mut socket, &submission).await;
    assert_eq!(accepted["type"], "turn_accepted");
    assert_eq!(accepted["payload"]["state"], "Running");
    let turn = accepted["payload"]["turn_id"].as_str().unwrap();
    assert_eq!(turn, "alpha-turn-1");
    let initial = service.store.load_turn(turn).unwrap().unwrap();
    let initial_head = service.store.event_head("alpha").unwrap();
    let (response, replay) = http_post(service.addr, ALPHA_TURNS, &body, TIMEOUT).await;
    assert!(response.starts_with(b"HTTP/1.1 202"));
    assert_eq!(replay, accepted["payload"]);

    let cancellation = cancel(turn, initial.state_version, "locked-cancel");
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    // 已提交的接纳回执是只读查询，其他写入者持锁期间仍可重放。
    let (response, replay) = http_post(service.addr, ALPHA_TURNS, &body, TIMEOUT).await;
    assert!(response.starts_with(b"HTTP/1.1 202"));
    assert_eq!(replay, accepted["payload"]);
    let waiting = Instant::now();
    let error = send_and_read_before(&mut socket, cancellation.to_string(), LOCK_DEADLINE).await;
    assert_eq!(error["type"], "error", "{error}");
    assert_eq!(error["request_id"], "locked-cancel");
    assert_retryable(&error["payload"], "locked-cancel", waiting);
    assert_eq!(control_receipts(&writer, turn), 0);
    assert_eq!(service.store.load_turn(turn).unwrap().unwrap(), initial);
    assert_eq!(service.store.event_head("alpha").unwrap(), initial_head);

    writer.execute_batch("ROLLBACK").unwrap();
    let cancelled = command(&mut socket, &cancellation).await;
    assert_eq!(cancelled["type"], "turn_accepted");
    assert_eq!(cancelled["payload"]["state"], "Cancelled");
    assert_eq!(
        cancelled["payload"]["state_version"],
        initial.state_version + 1
    );
    assert_eq!(control_receipts(&writer, turn), 1);
    let mut body = cancellation["payload"].clone();
    body.as_object_mut().unwrap().remove("turn_id");
    let (response, replay) = http_post(
        service.addr,
        &format!("/api/v1/turns/{turn}/cancel"),
        &body,
        TIMEOUT,
    )
    .await;
    assert!(response.starts_with(b"HTTP/1.1 202"));
    assert_eq!(replay, cancelled["payload"]);
    assert_eq!(control_receipts(&writer, turn), 1);
    drop((socket, writer));
    service.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_resume_keeps_suspended_turn_and_replay_starts_it_once() {
    let service = RunningService::start(false).await;
    let (response, admitted) = http_submit(service.addr, "alpha", "before-restart").await;
    assert!(response.starts_with(b"HTTP/1.1 202"));
    let turn = admitted["turn_id"].as_str().unwrap();
    let RunningService {
        directory,
        store,
        stop,
        job,
        credentials,
        ..
    } = service;
    stop.send(()).unwrap();
    timeout(TIMEOUT, job).await.unwrap().unwrap().unwrap();
    // 旧实例导出的凭据仍持有实例锁，释放后才能重启同一目录。
    drop(credentials);
    let service = RunningService::listen(
        directory,
        store,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
    )
    .await;
    // 重启仍在后台进行，待监听器完成启动写入后再注入外部写锁。
    assert_eq!(
        super::storage_health::local_status(service.addr, "/health").await["status"],
        "ready"
    );
    let initial = service.store.load_turn(turn).unwrap().unwrap();
    assert_eq!(initial.state, "Suspended");
    let initial_head = service.store.event_head("alpha").unwrap();
    let writer = lock_writer(&service);
    let body = json!({"request_id":"locked-resume", "idempotency_key":"key-locked-resume", "state_version":initial.state_version});
    let path = format!("/api/v1/turns/{turn}/resume");
    let waiting = Instant::now();
    let (response, error) = http_post(service.addr, &path, &body, LOCK_DEADLINE).await;
    assert_http_conflict(&response, &error, "locked-resume", waiting);
    assert_eq!(service.store.load_turn(turn).unwrap().unwrap(), initial);
    assert_eq!(service.store.event_head("alpha").unwrap(), initial_head);
    assert_eq!(control_receipts(&writer, turn), 0);

    writer.execute_batch("ROLLBACK").unwrap();
    let (response, resumed) = http_post(service.addr, &path, &body, TIMEOUT).await;
    assert!(response.starts_with(b"HTTP/1.1 202"), "{resumed}");
    assert_eq!(resumed["state"], "Running");
    assert_eq!(resumed["state_version"], initial.state_version + 2);
    let (_, replay) = http_post(service.addr, &path, &body, TIMEOUT).await;
    assert_eq!(resumed, replay);
    assert_eq!(control_receipts(&writer, turn), 1);
    drop(writer);
    service.shutdown().await;
}

fn lock_writer(service: &RunningService) -> Connection {
    let writer = Connection::open(service.directory.path().join("db/codeagent.sqlite")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    writer
}

pub(super) async fn wait_for_initial_wal_capture(service: &RunningService) {
    let root = service.directory.path().join("backups/continuous-wal-v1");
    // 初代清单先于 TRUNCATE 落盘。先等基线出现，再用同一服务写连接提交 Beta 标记。
    timeout(LOCK_DEADLINE, async {
        while !any_generation(&root, |path| path.join("manifest.json").is_file()) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("initial WAL generation did not begin");
    let marker = json!({"request_id":"wal-baseline", "idempotency_key":"wal-baseline", "input":"fixture marker"});
    let (response, report) = http_post(
        service.addr,
        "/api/v1/sessions/beta/turns",
        &marker,
        LOCK_DEADLINE,
    )
    .await;
    assert!(response.starts_with(b"HTTP/1.1 202"), "{report}");
    let committed_head = service.store.event_head("beta").unwrap().unwrap();
    assert!(committed_head > 0);
    // 等归档实际覆盖标记，再注入外部写锁。只验证受控冲突，排除冷启动检查点竞争。
    timeout(LOCK_DEADLINE, async {
        while !any_generation(&root, |path| {
            fs::read(path.join("archive.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<WalCaptureRecord>(&bytes).ok())
                .is_some_and(|record| {
                    record.replayed.sessions.iter().any(|session| {
                        session.session_id == "beta"
                            && session.last_event_sequence == Some(committed_head)
                    })
                })
        }) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("verified WAL archive did not cover the fixture marker");
}

fn any_generation(root: &Path, matches: impl Fn(&Path) -> bool) -> bool {
    fs::read_dir(root).is_ok_and(|entries| entries.flatten().any(|entry| matches(&entry.path())))
}

fn admission_rows(db: &Connection) -> (i64, i64, i64, i64) {
    db.query_row(
        "SELECT (SELECT count(*) FROM turns), (SELECT count(*) FROM messages),
                (SELECT count(*) FROM queue_entries), (SELECT count(*) FROM turn_admission_receipts)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap()
}

fn control_receipts(db: &Connection, turn: &str) -> i64 {
    db.query_row(
        "SELECT count(*) FROM turn_control_receipts WHERE turn_id=?1",
        [turn],
        |row| row.get(0),
    )
    .unwrap()
}

fn assert_http_conflict(response: &[u8], problem: &Value, request_id: &str, waiting: Instant) {
    assert!(response.starts_with(b"HTTP/1.1 409"), "{problem}");
    assert_retryable(problem, request_id, waiting);
}

fn assert_retryable(problem: &Value, request_id: &str, waiting: Instant) {
    assert!(waiting.elapsed() >= Duration::from_secs(4));
    assert_eq!(problem["status"], 409);
    assert_eq!(problem["code"], "conflict");
    assert_eq!(problem["request_id"], request_id);
    assert_eq!(problem["retryable"], true);
    assert_eq!(problem["detail"], "turn write is temporarily busy");
}
