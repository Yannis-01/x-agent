use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::obs::ObsStartBody;
use core_wire::responses::obs::ObsStartResponse200;

/// `POST /obs/start` — Start obs observability service.
pub const OBS_START: Contract = Contract {
    id: "obs.start",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<ObsStartBody>("ObsStartRequest", true),
    responseType: "ObsStartResponse",
    method: "POST",
    path: "/obs/start",
    tags: &["obs"],
    summary: "Start obs observability service",
    description: Some(
        "Starts the local obs observability dashboard service. Returns the host, port, and readiness state.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("obs:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "obs service start result",
        schema: Some(Schema::derived::<ObsStartResponse200>()),
    },
    capability: Capability {
        resource: "obs",
        action: "start",
    },
};
