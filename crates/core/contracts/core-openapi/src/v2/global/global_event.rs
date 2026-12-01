use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::events::global::GlobalEventEvent200TextEventStream;

pub const GLOBAL_EVENT: Contract = Contract {
    id: "global.event",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "GlobalEvent",
    method: "GET",
    path: "/global/event",
    tags: &["global"],
    summary: "Stream global events",
    description: Some(
        "Streams opencode GlobalEvent SSE messages from the global live event source.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "sse",
        status: 200,
        description: "Global event stream adapter",
        schema: Some(Schema::of::<GlobalEventEvent200TextEventStream>()),
    },
    capability: Capability {
        resource: "global",
        action: "event",
    },
};
