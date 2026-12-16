use codeagent_plugin_session_management::storage::RuntimeStorageFault;
use axum::{Extension, extract::State, http::StatusCode, response::IntoResponse};

use super::{Readiness, TransportState, health, readiness, sdk_health};

#[derive(Clone)]
struct FakeTransportState(Option<RuntimeStorageFault>);

impl TransportState for FakeTransportState {
    fn storage_fault(&self) -> Option<RuntimeStorageFault> {
        self.0
    }
}

#[test]
fn readiness_is_ready_without_fault() {
    assert_eq!(readiness(Some(Readiness::Ready), None), "ready");
}

#[test]
fn readiness_is_maintenance_for_maintenance_mode() {
    assert_eq!(
        readiness(Some(Readiness::Maintenance), None),
        "maintenance"
    );
}

#[test]
fn readiness_is_maintenance_for_storage_fault() {
    assert_eq!(
        readiness(
            Some(Readiness::Ready),
            Some(RuntimeStorageFault::Corrupt)
        ),
        "maintenance"
    );
}

#[tokio::test]
async fn health_reports_ready_status() {
    let response = health(
        State(FakeTransportState(None)),
        Some(Extension(Readiness::Ready)),
    )
    .await;

    assert_eq!(response.0.status, "ready");
    assert_eq!(response.0.service, "codeagent");
}

#[tokio::test]
async fn health_returns_ok() {
    let response = health(State(FakeTransportState(None)), None)
        .await
        .into_response();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn sdk_health_is_ok_when_ready() {
    let (status, body) = sdk_health(
        State(FakeTransportState(None)),
        Some(Extension(Readiness::Ready)),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.0["healthy"], true);
    let version = body.0["version"].as_str().expect("version is a string");
    assert!(!version.is_empty());
}

#[tokio::test]
async fn sdk_health_is_unavailable_in_maintenance() {
    let (status, body) = sdk_health(
        State(FakeTransportState(None)),
        Some(Extension(Readiness::Maintenance)),
    )
    .await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body.0["healthy"], false);
    let version = body.0["version"].as_str().expect("version is a string");
    assert!(!version.is_empty());
}
