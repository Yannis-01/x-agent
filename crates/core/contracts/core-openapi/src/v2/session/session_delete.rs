use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionDeletePath;
use core_wire::requests::session::SessionDeleteQuery;
use core_wire::responses::session::SessionDeleteResponse200;

pub const SESSION_DELETE: Contract = Contract {
    id: "session.delete",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "BooleanResponse",
    method: "DELETE",
    path: "/session/{sessionID}",
    tags: &["session"],
    summary: "删除会话",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::of::<SessionDeletePath>()),
    querySchema: Some(Schema::of::<SessionDeleteQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Deleted session",
        schema: Some(Schema::for_alias::<SessionDeleteResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "delete",
    },
};
