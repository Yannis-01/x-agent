use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::events::event::EventSubscribeEvent200TextEventStream;
use core_wire::requests::event::EventSubscribeQuery;

pub const EVENT_SUBSCRIBE: Contract = Contract {
    id: "event.subscribe",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "Event",
    method: "GET",
    path: "/event",
    tags: &["event"],
    summary: "Stream instance events",
    description: Some(
        "Streams durable public events for exactly one of workspace or its directory alias; both normalize to the same workspace view. Last-Event-ID overrides cursor.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<EventSubscribeQuery>()),
    response: Response {
        kind: "sse",
        status: 200,
        description: "Server-sent event stream for the instance",
        schema: Some(Schema::of::<EventSubscribeEvent200TextEventStream>()),
    },
    capability: Capability {
        resource: "event",
        action: "subscribe",
    },
};
