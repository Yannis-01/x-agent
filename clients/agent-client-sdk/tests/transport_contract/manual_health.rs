//! 手动检查只发送空命令，并校验报告的插件身份与外部依赖语义。

use super::*;
use agent_client_sdk::{HealthCheckSource, HealthCheckStatus, WorkerResources};
use axum::http::{HeaderMap, header};
use serde_json::Value;

#[tokio::test]
async fn manual_health_uses_authenticated_post_and_validates_the_report() {
    let plugin = json!({
        "plugin_id": "p-fixed", "version": "1.0.0", "source": "probe", "status": "degraded"
    });
    let report = json!({
        "process": "healthy", "cordis": "healthy", "sqlite": "timed_out",
        "external_dependencies": "not_checked", "plugins": [plugin.clone()], "plugins_truncated": false
    });
    let valid = query(report.clone()).await.unwrap();
    assert_eq!(valid.sqlite, HealthCheckStatus::TimedOut);
    assert_eq!(valid.external_dependencies, HealthCheckStatus::NotChecked);
    assert!(
        serde_json::to_value(&valid)
            .unwrap()
            .get("model_dependency")
            .is_none()
    );
    assert_eq!(valid.plugins[0].source, HealthCheckSource::Probe);
    assert_eq!(valid.plugins[0].status, HealthCheckStatus::Degraded);
    assert!(valid.plugins[0].resources.is_none());
    assert!(
        serde_json::to_value(&valid.plugins[0])
            .unwrap()
            .get("dependencies")
            .is_none()
    );
    assert!(
        serde_json::to_value(&valid.plugins[0])
            .unwrap()
            .get("last_fault")
            .is_none()
    );

    let mut duplicate = report.clone();
    duplicate["plugins"] = json!([plugin.clone(), plugin]);
    assert!(matches!(
        query(duplicate).await,
        Err(ClientError::Protocol(_))
    ));
    for wire in ["healthy", "unavailable", "timed_out"] {
        let mut external = report.clone();
        external["model_dependency"] = json!(wire);
        let actual = query(external).await.unwrap();
        assert_eq!(actual.external_dependencies, HealthCheckStatus::NotChecked);
        assert_eq!(
            serde_json::to_value(actual).unwrap()["model_dependency"],
            wire
        );
    }
    for wire in ["degraded", "not_selected", "not_checked"] {
        let mut external = report.clone();
        external["model_dependency"] = json!(wire);
        assert!(matches!(
            query(external).await,
            Err(ClientError::Protocol(_))
        ));
    }
    let mut incompatible = report.clone();
    incompatible["external_dependencies"] = json!("healthy");
    assert!(matches!(
        query(incompatible).await,
        Err(ClientError::Protocol(_))
    ));

    let mut null_model = report;
    null_model["model_dependency"] = Value::Null;
    assert!(matches!(
        query(null_model).await,
        Err(ClientError::Decode(_))
    ));
}

#[tokio::test]
async fn worker_dependencies_are_independent_of_a_failed_probe_but_not_of_selection() {
    let dependencies = json!({"state":"degraded","bound_services":0,"missing_optional_services":1});
    let report = json!({
        "process":"healthy", "cordis":"healthy", "sqlite":"healthy",
        "external_dependencies":"not_checked", "plugins_truncated":false,
        "plugins":[{"plugin_id":"p-fixed", "version":"1.0.0", "source":"probe",
            "status":"degraded", "dependencies":dependencies.clone()}]
    });
    for status in ["degraded", "timed_out", "unavailable"] {
        let mut response = report.clone();
        response["plugins"][0]["status"] = json!(status);
        let actual = serde_json::to_value(query(response).await.unwrap()).unwrap();
        assert_eq!(actual["plugins"][0]["dependencies"], dependencies);
        assert_eq!(actual["plugins"][0]["status"], status);
    }
    let satisfied = json!({"state":"satisfied","bound_services":0,"missing_optional_services":0});
    let mut healthy = report.clone();
    healthy["plugins"][0]["status"] = json!("healthy");
    healthy["plugins"][0]["dependencies"] = satisfied.clone();
    let actual = serde_json::to_value(query(healthy).await.unwrap()).unwrap();
    assert_eq!(actual["plugins"][0]["dependencies"], satisfied);
    for status in ["healthy", "not_selected", "not_checked"] {
        let mut invalid = report.clone();
        invalid["plugins"][0]["status"] = json!(status);
        assert!(matches!(
            query(invalid).await,
            Err(ClientError::Protocol(_))
        ));
    }
    let mut no_version = report;
    no_version["plugins"][0]["version"] = Value::Null;
    assert!(matches!(
        query(no_version).await,
        Err(ClientError::Protocol(_))
    ));
}

#[tokio::test]
async fn manual_health_preserves_the_selected_workers_latest_fault_without_a_resource_sample() {
    let fault =
        json!({"code":"health_unavailable","origin":"guest","observed_at_unix_seconds":1700000000});
    let report = json!({
        "process":"healthy", "cordis":"healthy", "sqlite":"healthy",
        "external_dependencies":"not_checked", "plugins_truncated":false,
        "plugins":[{"plugin_id":"p-fixed", "version":"1.0.0", "source":"probe",
            "status":"unavailable", "last_fault":fault.clone()}]
    });
    let result = query(report.clone()).await.unwrap();
    assert_eq!(result.plugins[0].version.as_deref(), Some("1.0.0"));
    assert!(result.plugins[0].resources.is_none());
    assert_eq!(
        serde_json::to_value(&result.plugins[0]).unwrap()["last_fault"],
        fault
    );
    for status in ["not_selected", "not_checked"] {
        let mut invalid = report.clone();
        invalid["plugins"][0]["status"] = json!(status);
        assert!(matches!(
            query(invalid).await,
            Err(ClientError::Protocol(_))
        ));
    }
    let mut no_version = report;
    no_version["plugins"][0]["version"] = Value::Null;
    assert!(matches!(
        query(no_version).await,
        Err(ClientError::Protocol(_))
    ));
}

#[tokio::test]
async fn manual_health_preserves_partial_resource_readings_when_the_probe_times_out() {
    let report = json!({
        "process":"healthy", "cordis":"healthy", "sqlite":"healthy",
        "external_dependencies":"not_checked", "plugins_truncated":false,
        "plugins":[{"plugin_id":"p-fixed", "version":"1.0.0", "source":"probe",
            "status":"timed_out", "resources":{"disk_used_bytes":1024,"active_calls":0}}]
    });
    let valid = query(report.clone()).await.unwrap();
    assert_eq!(
        valid.plugins[0].resources,
        Some(WorkerResources {
            cpu_millis: None,
            resident_memory_bytes: None,
            disk_used_bytes: Some(1024),
            active_calls: Some(0),
        })
    );
    let mut failed_probe = report.clone();
    failed_probe["plugins"][0]["status"] = json!("unavailable");
    let observed = query(failed_probe).await.unwrap();
    assert_eq!(observed.plugins[0].resources, valid.plugins[0].resources);

    let mut unselected = report.clone();
    unselected["plugins"][0]["version"] = Value::Null;
    unselected["plugins"][0]["status"] = json!("not_selected");
    assert!(matches!(
        query(unselected).await,
        Err(ClientError::Protocol(_))
    ));

    let mut overflow = report;
    overflow["plugins"][0]["resources"]["active_calls"] = json!(u64::from(u32::MAX) + 1);
    assert!(matches!(query(overflow).await, Err(ClientError::Decode(_))));
}

async fn query(report: Value) -> Result<agent_client_sdk::ManualHealthReport, ClientError> {
    let route = post(
        move |headers: HeaderMap, Json(command): Json<Value>| async move {
            assert_eq!(headers[header::AUTHORIZATION], "Bearer same-device-bearer");
            assert_eq!(command, json!({}));
            Json(report)
        },
    );
    let (address, task) = listen(Router::new().route("/api/v1/status/health-check", route)).await;
    let client = Client::connect(address, Some("same-device-bearer"))
        .await
        .unwrap();
    let result = client.check_health().await;
    task.abort();
    result
}
