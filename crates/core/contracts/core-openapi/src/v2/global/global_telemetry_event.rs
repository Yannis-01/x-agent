use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::global::GlobalTelemetryEventBody;
use core_wire::responses::global::GlobalTelemetryEventResponse200;

/// `POST /global/telemetry-event` — Log a telemetry event from TUI side.
pub const GLOBAL_TELEMETRY_EVENT: Contract = Contract {
    id: "global.telemetryEvent",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<GlobalTelemetryEventBody>("TelemetryEventRequest", true),
    responseType: "TelemetryEventResponse",
    method: "POST",
    path: "/global/telemetry-event",
    tags: &["global"],
    summary: "Log a telemetry event from TUI side",
    description: Some(
        "Receives a telemetry event from the TUI side and logs it via the kernel telemetry pipeline.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Event logged result",
        schema: Some(Schema::derived::<GlobalTelemetryEventResponse200>()),
    },
    capability: Capability {
        resource: "global",
        action: "telemetryEvent",
    },
};
