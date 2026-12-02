use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionSummarizeBody;
use core_wire::requests::session::SessionSummarizePath;
use core_wire::requests::session::SessionSummarizeQuery;
use core_wire::responses::session::SessionSummarizeResponse200V1;

pub const SESSION_SUMMARIZE: Contract = Contract {
    id: "session.summarize",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SessionSummarizeBody>("SessionSummarizeRequest", true),
    responseType: "BooleanResponse",
    method: "POST",
    path: "/session/{sessionID}/summarize",
    tags: &["session"],
    summary: "总结会话",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::of::<SessionSummarizePath>()),
    querySchema: Some(Schema::of::<SessionSummarizeQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Summarized",
        schema: Some(Schema::for_alias::<SessionSummarizeResponse200V1, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "summarize",
    },
};
