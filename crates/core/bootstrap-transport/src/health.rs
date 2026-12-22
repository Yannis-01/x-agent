use codeagent_plugin_session_management::storage::RuntimeStorageFault;
use axum::{Extension, Json, extract::State, http::StatusCode};
use core_wire::HealthResponse;

pub trait TransportState: Clone + Send + Sync + 'static {
    fn storage_fault(&self) -> Option<RuntimeStorageFault>;
}

#[derive(Clone, Copy, Debug)]
pub enum Readiness {
    Ready,
    Maintenance,
}

pub fn readiness(
    mode: Option<Readiness>,
    storage_fault: Option<RuntimeStorageFault>,
) -> &'static str {
    if storage_fault.is_some() || matches!(mode, Some(Readiness::Maintenance)) {
        "maintenance"
    } else {
        "ready"
    }
}

pub async fn health<S: TransportState>(
    State(state): State<S>,
    mode: Option<Extension<Readiness>>,
) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: readiness(mode.map(|Extension(mode)| mode), state.storage_fault()),
        service: "codeagent",
    })
}

pub async fn sdk_health<S: TransportState>(
    State(state): State<S>,
    mode: Option<Extension<Readiness>>,
) -> (StatusCode, Json<serde_json::Value>) {
    let healthy = readiness(mode.map(|Extension(mode)| mode), state.storage_fault()) == "ready";
    let status = if healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(serde_json::json!({
            "healthy": healthy,
            "version": core_runtime_services::PRODUCT_VERSION,
        })),
    )
}

#[cfg(test)]
#[path = "../tests/unit/health.rs"]
mod tests;
