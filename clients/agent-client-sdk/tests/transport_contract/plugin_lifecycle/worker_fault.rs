//! 最近故障仅由受控分类构成，并附着于当前选定的 Worker 版本。

use super::*;
use std::collections::VecDeque;

#[tokio::test]
async fn runtime_preserves_only_a_structured_fault_for_the_selected_worker() {
    let fault = json!({"code":"invocation_timeout","origin":"host","observed_at_unix_seconds":0});
    let legacy = json!({
        "plugin_id": PLUGIN, "revision": 4, "active_version": VERSION,
        "active_package_sha256": "a".repeat(64), "previous_version": "1.0.0",
        "previous_package_sha256": "b".repeat(64),
        "worker_health": {"managed":true,"connection":"unavailable"},
    });
    let mut selected = legacy.clone();
    selected["worker_health"]["last_fault"] = fault.clone();

    let mut unselected = selected.clone();
    unselected["active_version"] = Value::Null;
    unselected["active_package_sha256"] = Value::Null;
    unselected["worker_health"]["connection"] = json!("not_selected");
    let mut wrong_origin = selected.clone();
    wrong_origin["worker_health"]["last_fault"]["origin"] = json!("guest");
    let invalid_faults = [
        json!({"code":"invocation_timeout","origin":"host","observed_at_unix_seconds":-1}),
        json!({"code":"unknown","origin":"host","observed_at_unix_seconds":0}),
        json!({"code":"invocation_timeout","origin":"host"}),
        json!({"code":"invocation_timeout","origin":"host","observed_at_unix_seconds":0,"message":"raw worker error"}),
        Value::Null,
    ];
    let mut replies = VecDeque::from([legacy, selected.clone(), unselected, wrong_origin]);
    for raw in invalid_faults {
        let mut reply = selected.clone();
        reply["worker_health"]["last_fault"] = raw;
        replies.push_back(reply);
    }
    let replies = Arc::new(Mutex::new(replies));
    let route = get(move || {
        let reply = replies.lock().unwrap().pop_front().unwrap();
        async move { Json(reply) }
    });
    let (address, task) =
        listen(Router::new().route("/api/v1/plugins/{plugin}/runtime", route)).await;
    let client = PluginOperator::from_token(address, "test-launcher").unwrap();
    let legacy = serde_json::to_value(client.runtime(PLUGIN).await.unwrap()).unwrap();
    assert!(legacy["worker_health"].get("last_fault").is_none());
    let valid = serde_json::to_value(client.runtime(PLUGIN).await.unwrap()).unwrap();
    assert_eq!(valid["active_version"], VERSION);
    assert_eq!(valid["worker_health"]["last_fault"], fault);
    for _ in 0..2 {
        assert!(matches!(
            client.runtime(PLUGIN).await,
            Err(ClientError::Protocol(_))
        ));
    }
    for _ in 0..5 {
        assert!(matches!(
            client.runtime(PLUGIN).await,
            Err(ClientError::Decode(_))
        ));
    }
    task.abort();
}
