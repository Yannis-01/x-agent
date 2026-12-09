use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::event::EventSnapshotQuery;
use core_wire::responses::event::EventSnapshot;

pub const EVENT_SNAPSHOT: Contract = Contract {
    id: "event.snapshot",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "EventSnapshot",
    method: "GET",
    path: "/event/snapshot",
    tags: &["event"],
    summary: "Read partial workspace state and an event cursor",
    description: Some(
        "Returns session metadata and a cursor captured before the business read; messages, permissions and questions require separate reconciliation.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<EventSnapshotQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Partial workspace snapshot",
        schema: Some(Schema::of::<EventSnapshot>()),
    },
    capability: Capability {
        resource: "event",
        action: "snapshot",
    },
};
