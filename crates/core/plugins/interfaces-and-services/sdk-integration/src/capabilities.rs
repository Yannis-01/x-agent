//! Wire projection for SDK capability discovery.

use axum::{Extension, Json};
use core_wire::CapabilitiesResponse;

pub const PATH: &str = "/api/v1/capabilities";

/// Availability of the services and transports attached to this HTTP surface.
#[derive(Clone, Copy, Debug, Default)]
pub struct CapabilityInputs {
    pub websocket: bool,
    pub sse: bool,
    pub storage: bool,
    pub diagnostics: bool,
    pub manual_health: bool,
    pub release: bool,
    pub browser_identity: bool,
}

pub fn routes<S: Clone + Send + Sync + 'static>() -> axum::Router<S> {
    host_routes().into_router()
}

pub fn host_routes<S: Clone + Send + Sync + 'static>() -> agent_plugin_http::HostRoutes<S> {
    agent_plugin_http::HostRoutes::new().route(PATH, agent_plugin_http::HostMethod::get(read))
}

async fn read(Extension(inputs): Extension<CapabilityInputs>) -> Json<CapabilitiesResponse> {
    Json(describe(inputs))
}

fn describe(inputs: CapabilityInputs) -> CapabilitiesResponse {
    let mut transports = vec!["http"];
    if inputs.websocket {
        transports.push("websocket");
    }
    if inputs.sse {
        transports.push("sse");
    }
    let mut features = vec![
        "sessions",
        "turns",
        "prompt_async",
        "session_abort",
        "durable_events",
        "event_cursor",
        "notification_inbox",
        "plugin_routing",
        "recovery_report",
    ];
    if inputs.storage {
        features.extend(["session_catalog", "session_branches"]);
    }
    if inputs.diagnostics {
        features.push("diagnostics_export");
    }
    if inputs.manual_health {
        features.push("manual_health_check");
    }
    if inputs.release {
        features.extend([
            updates_and_operations_contracts::wire::FEATURE,
            updates_and_operations_contracts::wire::APPLY_FEATURE,
        ]);
    }
    if inputs.websocket && inputs.browser_identity {
        features.push("browser_websocket_events");
    }
    CapabilitiesResponse {
        protocol_version: "codeagent.v1",
        transports,
        features,
    }
}
