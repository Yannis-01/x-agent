//! 使用独立服务进程复现已提交 WAL 尚未归档时的突然退出。

use super::*;
use codeagent_plugin_session_management::storage::WalCaptureRecord;
use serde_json::json;
use std::{
    io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Instant,
};

const SESSION: &str = "abrupt-wal";
const BUDGET: Duration = Duration::from_secs(35);

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn abrupt_service_exit_keeps_unsealed_commits_outside_the_recovery_cursor() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().canonicalize().unwrap();
    let profile = data.join("drill-profile.yaml");
    fs::write(&profile, "storage:\n  snapshot_fact_threshold: 1\n").unwrap();
    let mut serving = FixtureProcess::launch(&data, &profile, "working.log");
    let address = serving.address().await;
    wait_for_generation(&data).await;
    let create = request(
        address,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"abrupt-wal"}"#,
    )
    .await;
    assert!(create.starts_with("HTTP/1.1 201"), "{create}");
    admit(address, "archived").await;
    let archived = events(address, 0).await;
    let archived_sequence = last_sequence(&archived);
    assert!(archived_sequence > 0);
    let archived_cursor = cursor(archived_sequence);
    let archived_record = wait_for_capture(&data, address, archived_sequence).await;

    // 让新的归档发布确定失败，同时保持主库可写。原归档移到本夹具自己的暂存目录。
    let destination = data.join("backups");
    let parked = data.join("fixture-parked-backups");
    park_destination(&destination, &parked).await;
    assert_eq!(
        capture_record(&parked, archived_sequence),
        Some(archived_record.clone())
    );
    admit(address, "unsealed-first").await;
    admit(address, "unsealed-last").await;
    let committed = events(address, 0).await;
    let committed_sequence = last_sequence(&committed);
    let committed_cursor = cursor(committed_sequence);
    assert_eq!(committed[..archived.len()], archived);
    let unsealed = &committed[archived.len()..];
    assert_eq!(unsealed.len(), 2, "两个已接纳 Turn 各自提交一个未归档事实");
    let loss_window = duration_window(unsealed);
    let observed = backup_report(address).await;
    assert_eq!(observed["recoverable_cursor"], archived_cursor);
    assert_eq!(observed["current_cursor"], committed_cursor);
    assert_eq!(observed["possible_event_loss_window"], loss_window);

    // 不触发服务停机接口，标准库只终止本用例所持有的子进程句柄。
    serving.terminate();
    let primary = data.join("db/codeagent.sqlite");
    let wal = primary.with_file_name("codeagent.sqlite-wal");
    let shm = primary.with_file_name("codeagent.sqlite-shm");
    let wal_bytes = fs::read(&wal).expect("突然退出应留下尚未封存的 WAL");
    assert!(wal_bytes.len() > 32, "WAL 应包含真实帧");
    let shm_bytes = fs::read(&shm).ok();
    assert_eq!(
        capture_record(&parked, archived_sequence),
        Some(archived_record)
    );
    fs::remove_file(&destination).unwrap();
    fs::rename(&parked, &destination).unwrap();

    // 两份独立副本证明末尾事实只在进程退出留下的 WAL 中。读取不修改生产目录里的诊断文件。
    verify_crashed_primary(&data, &primary, &wal_bytes, &committed, archived.len());
    let damaged = b"fixture damaged primary after sudden process termination";
    fs::write(&primary, damaged).unwrap();
    let started = Instant::now();
    let mut maintenance = FixtureProcess::launch(&data, &profile, "recovery.log");
    let address = maintenance.address().await;
    let state = StatusFile::new(&data).read().unwrap().unwrap();
    assert_eq!(state.state, ServiceState::Maintenance);
    assert_eq!(state.reason_code, ReasonCode::RecoveryRequiresAttention);

    let snapshot =
        json_body(&request(address, "GET", "/api/v1/sessions/abrupt-wal/snapshot", "").await);
    assert!(snapshot["snapshot_id"].is_string(), "应读取恢复点实际快照");
    let snapshot_sequence = snapshot["last_sequence"].as_u64().unwrap();
    let payload: Value = serde_json::from_str(snapshot["snapshot_json"].as_str().unwrap()).unwrap();
    assert_eq!(payload["session"]["session_id"], SESSION);
    assert_eq!(payload["last_sequence"], snapshot_sequence);
    assert!(snapshot_sequence <= archived_sequence);
    let resumed = events(address, snapshot_sequence).await;
    let recovery_ms = started.elapsed().as_millis();
    let recovered = events(address, 0).await;
    assert_eq!(recovered, archived);
    assert_eq!(
        resumed,
        archived[usize::try_from(snapshot_sequence).unwrap()..]
    );
    let recovered_sequence = last_sequence(&recovered);
    for (index, event) in recovered.iter().enumerate() {
        assert_eq!(event["sequence"], index + 1, "校验归档事实连续无重复");
    }
    let report = backup_report(address).await;
    assert_eq!(report["recoverable_cursor"], archived_cursor);
    assert_eq!(report["current_cursor"], Value::Null);
    assert_eq!(report["possible_event_loss_window"], Value::Null);
    let denied = request(address, "POST", "/api/v1/sessions/abrupt-wal/turns",
        r#"{"request_id":"maintenance-r","idempotency_key":"maintenance-k","input":"must not run","client_capabilities":[]}"#).await;
    assert!(denied.starts_with("HTTP/1.1 503"), "{denied}");
    assert_eq!(events(address, 0).await, recovered);
    maintenance.terminate();
    assert_eq!(fs::read(primary).unwrap(), damaged);
    assert_eq!(fs::read(wal).unwrap(), wal_bytes);
    assert_eq!(fs::read(shm).ok(), shm_bytes);

    if let Some(path) = std::env::var_os("CODEAGENT_ABRUPT_RECOVERY_EVIDENCE") {
        let evidence = json!({
            "scenario": "abrupt_process_exit_with_unsealed_wal_and_primary_damage",
            "capture_destination_blocked_before_exit": true,
            "platform": std::env::consts::OS,
            "read_only_recovery_rto_ms": recovery_ms,
            "committed_cursor": committed_cursor,
            "archived_cursor": archived_cursor,
            "recovered_cursor": cursor(recovered_sequence),
            "snapshot_cursor": cursor(snapshot_sequence),
            "lost_committed_events": committed_sequence - recovered_sequence,
            "pre_crash_possible_event_loss_window": loss_window,
        });
        fs::write(path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
}

struct FixtureProcess {
    child: Child,
    log: PathBuf,
}

impl FixtureProcess {
    fn launch(data: &Path, profile: &Path, log: &str) -> Self {
        let log = data.join(log);
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent"));
        let child = command
            .arg("--data-dir")
            .arg(data)
            .arg("--profile")
            .arg(profile)
            .args(["--bind", "127.0.0.1:0"])
            .env("CODEAGENT_BEARER_TOKEN", TOKEN)
            .env_remove("CODEAGENT_CHECKPOINT_SEAL_KEY")
            .env_remove("CODEAGENT_OTLP_ENDPOINT")
            .stdin(Stdio::null())
            .stdout(Stdio::from(fs::File::create(&log).unwrap()))
            .spawn()
            .expect("应能运行随测服务二进制");
        Self { child, log }
    }

    async fn address(&mut self) -> SocketAddr {
        timeout(BUDGET, async {
            loop {
                let output = fs::read_to_string(&self.log).unwrap_or_default();
                assert!(
                    self.child.try_wait().unwrap().is_none(),
                    "夹具启动失败 {output}"
                );
                if let Some(address) = output
                    .lines()
                    .filter_map(|line| line.strip_prefix("CodeAgent listening on http://"))
                    .find_map(|address| address.parse().ok())
                {
                    return address;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("服务在演练预算内未就绪")
    }

    fn terminate(&mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "夹具必须在注入时仍在运行"
        );
        self.child.kill().unwrap();
        assert!(
            !self.child.wait().unwrap().success(),
            "突然退出不能报告正常停机"
        );
    }
}

impl Drop for FixtureProcess {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

async fn admit(address: SocketAddr, id: &str) {
    let input = json!({"request_id":id,"idempotency_key":id,"input":id,"client_capabilities":[]});
    let response = request(
        address,
        "POST",
        "/api/v1/sessions/abrupt-wal/turns",
        &input.to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
}

async fn events(address: SocketAddr, after: u64) -> Vec<Value> {
    let path = format!("/api/v1/sessions/{SESSION}/events?cursor={}", cursor(after));
    let body = json_body(&request(address, "GET", &path, "").await);
    assert_eq!(body["has_more"], false);
    body["events"].as_array().unwrap().clone()
}

async fn backup_report(address: SocketAddr) -> Value {
    json_body(&request(address, "GET", "/api/v1/sessions/abrupt-wal/backup", "").await)
}

fn cursor(sequence: u64) -> String {
    format!("{SESSION}:{sequence}")
}

fn last_sequence(events: &[Value]) -> u64 {
    events.last().unwrap()["sequence"].as_u64().unwrap()
}

async fn wait_for_capture(data: &Path, address: SocketAddr, sequence: u64) -> WalCaptureRecord {
    timeout(BUDGET, async {
        loop {
            if let Some(record) = capture_record(&data.join("backups"), sequence) {
                let report = backup_report(address).await;
                if report["recoverable_cursor"] == cursor(sequence) {
                    assert_eq!(report["current_cursor"], cursor(sequence));
                    assert_eq!(report["possible_event_loss_window"], Value::Null);
                    return record;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("服务没有发布含测试事实的连续 WAL 归档")
}

async fn wait_for_generation(data: &Path) {
    let root = data.join("backups/continuous-wal-v1");
    timeout(BUDGET, async {
        loop {
            if let Ok(entries) = fs::read_dir(&root)
                && entries
                    .flatten()
                    .any(|entry| entry.path().join("manifest.json").is_file())
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("服务没有发布连续 WAL 基线");
}

fn capture_record(backups: &Path, sequence: u64) -> Option<WalCaptureRecord> {
    fs::read_dir(backups.join("continuous-wal-v1"))
        .ok()?
        .flatten()
        .find_map(|entry| {
            let bytes = fs::read(entry.path().join("archive.json")).ok()?;
            let record: WalCaptureRecord = serde_json::from_slice(&bytes).ok()?;
            record
                .replayed
                .sessions
                .iter()
                .any(|item| {
                    item.session_id == SESSION
                        && item.last_event_sequence == i64::try_from(sequence).ok()
                })
                .then_some(record)
        })
}

async fn park_destination(destination: &Path, parked: &Path) {
    timeout(BUDGET, async {
        loop {
            match fs::rename(destination, parked) {
                Ok(()) => break,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
                    ) =>
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("无法暂存夹具归档目录 {error}"),
            }
        }
    })
    .await
    .expect("归档进程未释放目录");
    fs::write(destination, b"fixture-only backup destination outage").unwrap();
}

fn verify_crashed_primary(
    data: &Path,
    primary: &Path,
    wal: &[u8],
    committed: &[Value],
    archived_count: usize,
) {
    let without_wal = data.join("forensic-main.sqlite");
    let with_wal = data.join("forensic-wal.sqlite");
    fs::copy(primary, &without_wal).unwrap();
    fs::copy(primary, &with_wal).unwrap();
    fs::write(with_wal.with_file_name("forensic-wal.sqlite-wal"), wal).unwrap();
    let read = |path: &Path| -> Vec<(String, u64, String)> {
        let db = rusqlite::Connection::open(path).unwrap();
        let mut statements = db.prepare(
            "SELECT event_id,sequence,payload_digest FROM events WHERE session_id=?1 ORDER BY sequence"
        ).unwrap();
        statements
            .query_map([SESSION], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let expected: Vec<_> = committed
        .iter()
        .map(|event| {
            (
                event["event_id"].as_str().unwrap().to_owned(),
                event["sequence"].as_u64().unwrap(),
                event["payload_digest"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(read(&with_wal), expected);
    assert!(
        read(&without_wal).len() <= archived_count,
        "两个末尾提交必须仍依赖退出时保留的物理 WAL"
    );
}

fn duration_window(events: &[Value]) -> Value {
    let times: Vec<_> = events
        .iter()
        .map(|event| {
            let timestamp = time::OffsetDateTime::parse(
                event["occurred_at"].as_str().unwrap(),
                &time::format_description::well_known::Rfc3339,
            )
            .unwrap();
            u64::try_from(timestamp.unix_timestamp_nanos() / 1_000_000).unwrap()
        })
        .collect();
    json!({"earliest_unix_millis": times.iter().min().unwrap(), "latest_unix_millis": times.iter().max().unwrap()})
}
