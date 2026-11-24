//! 生产调度和 SQLite 提交只上报新终态与有据可依的模型预算步数。

use super::*;
use opentelemetry_proto::tonic::{
    common::v1::{KeyValue, any_value},
    metrics::v1::number_data_point,
};

const TERMINAL: &str = "codeagent.turn.terminal";
const STEPS: &str = "codeagent.turn.model_steps";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_turn_and_replayed_cancel_count_only_one_terminal_fact() {
    let (endpoint, mut received, collector) = start_collector().await;
    let directory = tempfile::tempdir().unwrap();
    let mut model = model::Model::start().await;
    let mut service = FixtureService::start(directory.path(), model.address, &endpoint);
    let address = service.address(directory.path()).await;
    create_session(address, SESSION).await;
    let turn = submit(address).await;
    model.entered().await;
    let version = active_turn_version(directory.path(), &turn);
    let url = format!("/api/v1/turns/{turn}/cancel");
    let request = json!({
        "request_id":"cancel-stream", "idempotency_key":"cancel-stream", "state_version":version,
        "reason":"cancel-marker-terminal-fixture",
    });
    let committed = wire::post(address, &url, LAUNCHER, request.clone(), 202).await;
    assert_eq!(committed["state"], "Cancelled");
    assert_eq!(
        wire::post(address, &url, LAUNCHER, request, 202).await,
        committed
    );
    // 已终态可绑定另一个取消回执，它也不产生新的终态事实。
    let already_cancelled = json!({
        "request_id":"cancel-again", "idempotency_key":"cancel-again", "state_version":committed["state_version"],
        "reason":"cancel-marker-terminal-fixture",
    });
    assert_eq!(
        wire::post(address, &url, LAUNCHER, already_cancelled, 202).await,
        committed
    );

    request_stop(address).await;
    service.wait().await;
    let mut exported = timeout(DEADLINE, received.recv()).await.unwrap().unwrap();
    while let Ok(batch) = received.try_recv() {
        exported = batch;
    }
    assert_turn_terminal(&exported, "cancelled");
    assert!(data_sets(&exported).all(|metric| metric.name != STEPS));
    let debug_payload = format!("{exported:?}");
    for value in ["cancel-marker-terminal-fixture", SESSION, &turn] {
        assert!(!debug_payload.contains(value));
    }
    collector.abort();
}

pub(super) fn assert_turn_terminal(record: &ExportMetricsServiceRequest, outcome: &str) {
    let metric = data_sets(record)
        .find(|metric| metric.name == TERMINAL)
        .unwrap_or_else(|| panic!("Collector 没有收到 {TERMINAL}"));
    let Some(Data::Sum(sum)) = &metric.data else {
        panic!("{TERMINAL} 不是计数器");
    };
    assert!(sum.is_monotonic);
    let [point] = sum.data_points.as_slice() else {
        panic!("{TERMINAL} 有非预期的时序");
    };
    assert_outcome(&point.attributes, outcome);
    assert_eq!(point.value, Some(number_data_point::Value::AsInt(1)));
}

pub(super) fn assert_model_steps(record: &ExportMetricsServiceRequest, outcome: &str, steps: f64) {
    let metric = data_sets(record)
        .find(|metric| metric.name == STEPS)
        .unwrap_or_else(|| panic!("Collector 没有收到 {STEPS}"));
    assert_eq!(metric.unit, "{step}");
    let Some(Data::Histogram(histogram)) = &metric.data else {
        panic!("{STEPS} 不是直方图");
    };
    let [point] = histogram.data_points.as_slice() else {
        panic!("{STEPS} 有非预期的时序");
    };
    assert_outcome(&point.attributes, outcome);
    assert_eq!(point.count, 1);
    assert_eq!(point.sum, Some(steps));
}

fn assert_outcome(attributes: &[KeyValue], expected: &str) {
    let [outcome] = attributes else {
        panic!("Turn 遥测只应携带受控终态标签");
    };
    assert_eq!(outcome.key, "outcome");
    assert_eq!(
        outcome.value.as_ref().unwrap().value,
        Some(any_value::Value::StringValue(expected.to_owned()))
    );
}
