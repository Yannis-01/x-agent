//! 通过真实分支事件跨过快照阈值，核对回环 OTLP 的已发布样本。

use super::otlp_fixture::MetricsFixture;
use super::*;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use rusqlite::Connection;
use serde_json::json;

const METRIC: &str = "codeagent.sqlite.snapshot.duration";
const SESSION: &str = "snapshot-metric-private-session";
const LIMIT: Duration = Duration::from_secs(10);

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collector_counts_only_the_committed_background_snapshot() {
    let data = tempfile::tempdir().unwrap();
    let profile = data.path().join("snapshot-profile.yaml");
    fs::write(&profile, "storage:\n  snapshot_fact_threshold: 2\n").unwrap();
    let (address, metrics) = MetricsFixture::start(data.path(), Some(&profile)).await;
    // 等首次空备份发布，避免填充演练会话之后再生成初始备份快照。
    timeout(LIMIT, async {
        loop {
            let status = json_body(&request(address, "GET", "/api/v1/status", "").await);
            if status["last_successful_full_backup_unix_seconds"].is_number() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let created = request(
        address,
        "POST",
        "/api/v1/sessions",
        &json!({"session_id":SESSION}).to_string(),
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 201"), "{created}");
    let db = Connection::open(data.path().join("db/codeagent.sqlite")).unwrap();
    let snapshot = format!("/api/v1/sessions/{SESSION}/snapshot");

    branch(address, "snapshot-metric-private-branch-1").await;
    wait_for_check(&db).await;
    let below = json_body(&request(address, "GET", &snapshot, "").await);
    assert!(below["snapshot_id"].is_null());
    branch(address, "snapshot-metric-private-branch-2").await;
    wait_for_check(&db).await;
    let published = json_body(&request(address, "GET", &snapshot, "").await);
    assert_eq!(published["snapshot_id"], format!("threshold:{SESSION}:2"));
    assert_eq!(published["last_sequence"], 2);
    branch(address, "snapshot-metric-private-branch-3").await;
    wait_for_check(&db).await;
    let latest = json_body(&request(address, "GET", &snapshot, "").await);
    assert_eq!(latest["snapshot_id"], published["snapshot_id"]);
    drop(db);

    let export = metrics.finish(address).await;
    let db = Connection::open_with_flags(
        data.path().join("db/codeagent.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let snapshots: i64 = db.query_row(
        "SELECT count(*) FROM snapshots WHERE session_id=?1 AND snapshot_id=?2 AND last_sequence=3",
        [SESSION, &format!("shutdown:{SESSION}:3")],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(
        snapshots, 1,
        "应真实提交独立停机快照，且不改变后台指标样本数"
    );
    let encoded = format!("{export:?}");
    for private in [
        SESSION,
        "snapshot-metric-private-branch",
        "snapshot-profile.yaml",
        TOKEN,
    ] {
        assert!(!encoded.contains(private), "指标包含业务内容或路径");
    }
    let metric = export
        .resource_metrics
        .iter()
        .flat_map(|item| &item.scope_metrics)
        .flat_map(|scope| &scope.metrics)
        .find(|metric| metric.name == METRIC)
        .expect("Collector 没有收到快照生成耗时");
    assert_eq!(metric.unit, "s");
    let Some(Data::Histogram(samples)) = &metric.data else {
        panic!("快照耗时应为直方图");
    };
    let [point] = samples.data_points.as_slice() else {
        panic!("只允许一个无标签时序");
    };
    assert!(point.attributes.is_empty());
    assert!(point.exemplars.is_empty());
    assert_eq!(point.count, 1);
    assert!(
        point
            .sum
            .is_some_and(|duration| duration.is_finite() && duration >= 0.0)
    );
}

async fn branch(address: SocketAddr, name: &str) {
    let response = request(
        address,
        "POST",
        &format!("/api/v1/sessions/{SESSION}/branches"),
        &json!({"branch_id":name}).to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 201"), "{response}");
}

async fn wait_for_check(db: &Connection) {
    timeout(LIMIT, async {
        loop {
            let count: i64 = db
                .query_row(
                    "SELECT count(*) FROM snapshot_pending_sessions WHERE session_id=?1",
                    [SESSION],
                    |row| row.get(0),
                )
                .unwrap();
            if count == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
