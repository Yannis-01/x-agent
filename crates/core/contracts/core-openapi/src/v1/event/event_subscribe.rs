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
        "Named SSE events for exactly one of workspace or its directory alias. The Server output adapter emits {id,type,properties} with the business event name, without SSE id or checkpoint frames. An optional cursor selects the journal read position without changing this output format; Last-Event-ID takes precedence.",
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
