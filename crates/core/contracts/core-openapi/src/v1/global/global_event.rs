use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::events::global::GlobalEventEvent200TextEventStream;
use core_wire::requests::event::GlobalEventQuery;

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
        "Named global SSE events in a fixed {directory,payload} envelope; requires launcher authority. The Server output adapter uses the business event name, without SSE id or checkpoint frames. Process events appear only in the unfiltered global view. An optional cursor selects the journal read position without changing this output format; Last-Event-ID takes precedence.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("events:global:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<GlobalEventQuery>()),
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
