//! 真实服务和回环 OTLP Collector 验证写事务耗时包含 SQLite 写锁等待。

use super::otlp_fixture::MetricsFixture;
use super::*;
use opentelemetry_proto::tonic::{common::v1::any_value, metrics::v1::metric::Data};
use rusqlite::Connection;
use serde_json::json;

const WRITE_DURATION: &str = "codeagent.sqlite.write_transaction.duration";
const SESSION_MARKER: &str = "private-sqlite-metric-session";
const REQUEST_MARKER: &str = "private-sqlite-metric-request";
const TITLE_MARKER: &str = "private-sqlite-metric-title";
const LIMIT: Duration = Duration::from_secs(15);

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_write_metrics_include_lock_wait_and_report_bounded_outcomes() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (address, metrics) = MetricsFixture::start(data, None).await;
    business_write_lock::wait_for_initial_archive(data, address).await;

    let writer = Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut command = json!({"session_id":SESSION_MARKER,"request_id":REQUEST_MARKER,
        "idempotency_key":REQUEST_MARKER,"title":TITLE_MARKER,
        "workspace_id":"workspace-local","config_profile":"default"});
    let blocked = request_with_deadline(
        address,
        "POST",
        "/api/v1/sessions",
        &format!("Authorization: Bearer {TOKEN}\r\n"),
        &command.to_string(),
        LIMIT,
    )
    .await;
    assert!(blocked.starts_with("HTTP/1.1 409"), "{blocked}");
    let problem: Value = serde_json::from_str(blocked.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(problem["retryable"], true);
    writer.execute_batch("ROLLBACK").unwrap();
    drop(writer);
    let accepted = request(address, "POST", "/api/v1/sessions", &command.to_string()).await;
    assert!(accepted.starts_with("HTTP/1.1 201"), "{accepted}");
    command["title"] = "a conflicting input".into();
    let conflict = request(address, "POST", "/api/v1/sessions", &command.to_string()).await;
    assert!(conflict.starts_with("HTTP/1.1 409"), "{conflict}");
    let export = metrics.finish(address).await;
    let payload = format!("{export:?}");
    for marker in [
        SESSION_MARKER,
        REQUEST_MARKER,
        TITLE_MARKER,
        TOKEN,
        "codeagent.sqlite-wal",
    ] {
        assert!(!payload.contains(marker), "指标包含业务标识或数据库路径");
    }
    let histogram = export
        .resource_metrics
        .iter()
        .flat_map(|r| &r.scope_metrics)
        .flat_map(|scope| &scope.metrics)
        .find(|metric| metric.name == WRITE_DURATION)
        .expect("Collector 没有收到 SQLite 写事务耗时");
    assert_eq!(histogram.unit, "s");
    let Some(Data::Histogram(samples)) = &histogram.data else {
        panic!("写耗时应为直方图");
    };
    let mut outcomes = std::collections::BTreeSet::new();
    for sample in &samples.data_points {
        let [label] = sample.attributes.as_slice() else {
            panic!("仅允许固定结果标签");
        };
        assert_eq!(label.key, "outcome");
        let Some(any_value::Value::StringValue(outcome)) =
            label.value.as_ref().and_then(|value| value.value.as_ref())
        else {
            panic!("结果标签应为固定字符串");
        };
        assert!(outcomes.insert(outcome.as_str()));
        assert!(sample.exemplars.is_empty());
        assert!(sample.count > 0);
        if outcome == "contention" {
            assert!(sample.max.is_some_and(|max| max >= 4.0));
        }
    }
    assert_eq!(
        outcomes,
        ["contention", "error", "ok"].into_iter().collect()
    );
}
