use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::global::GlobalTelemetryEventBody;
use core_wire::responses::global::GlobalTelemetryEventResponse200;

/// `POST /global/telemetry-event` — Log a telemetry event from TUI side.
pub const GLOBAL_TELEMETRY_EVENT: SdkContract = SdkContract::v2("global.telemetryEvent")
    .post("/global/telemetry-event")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .body(Body::required_json::<GlobalTelemetryEventBody>("TelemetryEventRequest"))
    .tags(&["global"])
    .summary("Log a telemetry event from TUI side")
    .description("Receives a telemetry event from the TUI side and logs it via the kernel telemetry pipeline.")
    .returns(Response::json::<GlobalTelemetryEventResponse200>(200, "TelemetryEventResponse", "Event logged result"));
