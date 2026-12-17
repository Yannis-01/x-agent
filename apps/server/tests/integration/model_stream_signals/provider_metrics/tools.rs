//! 用真实审批、产物发布及回环 OTLP 检查工具结果，不从错误文本猜测副作用。

use super::*;
use axum::{Json, Router, routing::post};
use opentelemetry_proto::tonic::{
    common::v1::{KeyValue, any_value},
    metrics::v1::number_data_point,
};
use std::collections::BTreeMap;

const CALLS: &str = "codeagent.tool.calls";
const DURATION: &str = "codeagent.tool.duration";
const PRIVATE_TOOL_CONTENT: &str = "private-artifact-input-telemetry-test";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn artifact_tool_counts_approval_and_confirmed_effect_on_the_host_boundary() {
    assert_tool_telemetry(false, "completed").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn artifact_tool_classifies_unconfirmed_effect_from_typed_result() {
    assert_tool_telemetry(true, "side_effect_unknown").await;
}

async fn assert_tool_telemetry(lose_confirmation: bool, outcome: &str) {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let root = directory.path().canonicalize().unwrap();
    #[cfg(windows)]
    let root = directory.path();
    let data_dir = root.join("private-data");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data_dir)
        .unwrap();
    let data = data_dir.as_path();
    let (endpoint, mut received, collector) = start_collector().await;
    let (model_address, model) = start_artifact_model().await;
    let profile = data.join("artifact-profile.yaml");
    fs::write(&profile, "runtime:\n  artifact_tool_enabled: true\n").unwrap();
    let checkpoint_key = "83".repeat(32);
    let mut service =
        FixtureService::start_with_options(data, model_address, &endpoint, |command| {
            command
                .arg("--profile")
                .arg(&profile)
                .env("CODEAGENT_CHECKPOINT_SEAL_KEY", &checkpoint_key);
        });
    let addr = service.address(data).await;
    create_session(addr, SESSION).await;
    let mut feed = Sse::open(addr, SESSION, LAUNCHER, None).await;
    let turn = submit(addr).await;
    while feed.next_for_session().await.event_type() != Some("ApprovalRequested") {}
    let database = Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    let (approval, version): (String, i64) = database.query_row(
        "SELECT a.approval_id, t.state_version FROM approval_requests a JOIN turns t USING(turn_id)
            WHERE t.turn_id = ?1",
        [&turn], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    if lose_confirmation {
        database
            .execute_batch(
                "CREATE TRIGGER fail_tool_confirmation BEFORE INSERT ON events
            WHEN NEW.event_type = 'InvocationCompleted' BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
            )
            .unwrap();
    }
    let approve = json!({"request_id":"tool-approval", "idempotency_key":"tool-approval",
        "approval_id":approval, "turn_state_version":version, "decision":"approved"});
    let approval_url = format!("/api/v1/approvals/{approval}/respond");
    let receipt = wire::post(addr, &approval_url, LAUNCHER, approve.clone(), 202).await;
    let final_event = if lose_confirmation {
        "TurnNeedsReconciliation"
    } else {
        "TurnCompleted"
    };
    while feed.next_for_session().await.event_type() != Some(final_event) {}
    assert_eq!(
        wire::post(addr, &approval_url, LAUNCHER, approve, 202).await,
        receipt
    );
    drop(feed);
    request_stop(addr).await;
    service.wait().await;
    let mut exported = timeout(DEADLINE, received.recv()).await.unwrap().unwrap();
    while let Ok(batch) = received.try_recv() {
        exported = batch;
    }
    assert_exported_tool_samples(&exported, outcome);
    let debug = format!("{exported:?}");
    for private in [
        PRIVATE_TOOL_CONTENT,
        "save_artifact",
        &approval,
        SESSION,
        &turn,
        &checkpoint_key,
        LAUNCHER,
    ] {
        assert!(!debug.contains(private), "工具指标包含业务数据");
    }
    collector.abort();
    model.abort();
}

fn assert_exported_tool_samples(exported: &ExportMetricsServiceRequest, outcome: &str) {
    let expected = BTreeMap::from([("approval_required", 1), (outcome, 1)]);
    let calls = data_sets(exported)
        .find(|metric| metric.name == CALLS)
        .unwrap_or_else(|| panic!("Collector 没有收到 {CALLS}"));
    assert_eq!(calls.unit, "{call}");
    let Some(Data::Sum(sum)) = &calls.data else {
        panic!("{CALLS} 不是计数器");
    };
    assert!(sum.is_monotonic);
    let actual = sum
        .data_points
        .iter()
        .map(|point| {
            let Some(number_data_point::Value::AsInt(count)) = point.value else {
                panic!("丢失工具调用计数");
            };
            (label(&point.attributes), count)
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(actual, expected);
    let duration = data_sets(exported)
        .find(|metric| metric.name == DURATION)
        .unwrap_or_else(|| panic!("Collector 没有收到 {DURATION}"));
    assert_eq!(duration.unit, "s");
    let Some(Data::Histogram(histogram)) = &duration.data else {
        panic!("{DURATION} 不是直方图");
    };
    let counts = histogram
        .data_points
        .iter()
        .map(|point| {
            assert!(
                point
                    .sum
                    .is_some_and(|seconds| seconds.is_finite() && seconds >= 0.0)
            );
            (label(&point.attributes), point.count as i64)
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(counts, expected);
}

fn label(attributes: &[KeyValue]) -> &str {
    let [label] = attributes else {
        panic!("工具指标只允许结果标签");
    };
    assert_eq!(label.key, "outcome");
    let Some(any_value::Value::StringValue(result)) =
        label.value.as_ref().and_then(|value| value.value.as_ref())
    else {
        panic!("工具结果标签缺失");
    };
    result
}

async fn start_artifact_model() -> (SocketAddr, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route("/v1/chat/completions", post(|Json(request): Json<Value>| async move {
        assert!(request["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == "save_artifact"));
        let (reason, message) = if request["messages"].as_array().unwrap().last().unwrap()["role"] == "tool" {
            ("stop", json!({"role":"assistant","content":"artifact delivered"}))
        } else {
            ("tool_calls", json!({"role":"assistant", "content":null,
                "tool_calls":[{"id":"artifact-tool-call", "type":"function", "function": {
                    "name":"save_artifact", "arguments":json!({"text":PRIVATE_TOOL_CONTENT}).to_string()
                }}]}))
        };
        Json(json!({"choices":[{"index":0,"finish_reason":reason,"message":message}],
            "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}}))
    }));
    let model = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, model)
}
