//! 宿主依赖计数只对应当前就绪实例，不包含服务标识。

use super::*;

#[tokio::test]
async fn worker_dependencies_reports_bounded_counts_for_the_ready_instance() {
    let legacy = json!({
        "plugin_id": PLUGIN, "revision": 4, "active_version": VERSION,
        "active_package_sha256": "a".repeat(64), "previous_version": null,
        "previous_package_sha256": null,
        "worker_health": {"managed":true,"connection":"ready"},
    });
    let satisfied =
        json!({"state":"satisfied","bound_services":u32::MAX,"missing_optional_services":0});
    let degraded =
        json!({"state":"degraded","bound_services":0,"missing_optional_services":u32::MAX});
    let with_dependencies = |dependencies: Value| {
        let mut runtime = legacy.clone();
        runtime["worker_health"]["dependencies"] = dependencies;
        runtime
    };
    let mut disconnected = with_dependencies(satisfied.clone());
    disconnected["worker_health"]["connection"] = json!("unavailable");
    let mut unselected = disconnected.clone();
    unselected["worker_health"]["connection"] = json!("not_selected");
    unselected["active_version"] = Value::Null;
    unselected["active_package_sha256"] = Value::Null;
    let contradictory = [
        json!({"state":"degraded","bound_services":1,"missing_optional_services":0}),
        json!({"state":"satisfied","bound_services":0,"missing_optional_services":1}),
    ];
    let invalid = [
        json!({"state":"satisfied","bound_services":u64::from(u32::MAX)+1,"missing_optional_services":0}),
        json!({"state":"satisfied","bound_services":-1,"missing_optional_services":0}),
        json!({"state":"degraded","bound_services":0,"missing_optional_services":u64::from(u32::MAX)+1}),
        json!({"state":"satisfied","bound_services":0,"missing_optional_services":0,"service_ids":["private-host-service"]}),
        json!({"state":"satisfied","bound_services":0}),
        json!({"state":"unknown","bound_services":0,"missing_optional_services":0}),
        Value::Null,
    ];
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from_iter(
        [
            legacy.clone(),
            with_dependencies(satisfied.clone()),
            with_dependencies(degraded.clone()),
            disconnected,
            unselected,
        ]
        .into_iter()
        .chain(
            contradictory
                .into_iter()
                .chain(invalid)
                .map(with_dependencies),
        ),
    )));
    let route = get(move || {
        let reply = replies.lock().unwrap().pop_front().unwrap();
        async move { Json(reply) }
    });
    let (address, task) =
        listen(Router::new().route("/api/v1/plugins/{plugin}/runtime", route)).await;
    let sdk = PluginOperator::from_token(address, "test-launcher").unwrap();
    let legacy = serde_json::to_value(sdk.runtime(PLUGIN).await.unwrap()).unwrap();
    assert!(legacy["worker_health"].get("dependencies").is_none());
    for expected in [satisfied, degraded] {
        let runtime = serde_json::to_value(sdk.runtime(PLUGIN).await.unwrap()).unwrap();
        assert_eq!(runtime["worker_health"]["dependencies"], expected);
    }
    for _ in 0..4 {
        assert!(matches!(
            sdk.runtime(PLUGIN).await,
            Err(ClientError::Protocol(_))
        ));
    }
    for _ in 0..7 {
        assert!(matches!(
            sdk.runtime(PLUGIN).await,
            Err(ClientError::Decode(_))
        ));
    }
    task.abort();
}
