use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::global::GlobalGuideBody;
use core_wire::responses::global::GlobalGuideResponse200;

/// `POST /global/guide` — Generate a guidance prompt for the user's question.
pub const GLOBAL_GUIDE: Contract = Contract {
    id: "global.guide",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<GlobalGuideBody>("GuideRequest", true),
    responseType: "GuideResponse",
    method: "POST",
    path: "/global/guide",
    tags: &["global"],
    summary: "Generate a guidance prompt for the user's question",
    description: Some(
        "Constructs a guidance prompt based on the user's question, helping them formulate better instructions.",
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
        description: "Guidance prompt result",
        schema: Some(Schema::derived::<GlobalGuideResponse200>()),
    },
    capability: Capability {
        resource: "global",
        action: "guide",
    },
};
