use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::sandbox::SandboxSetBody;
use core_wire::responses::sandbox::SandboxSetResponse200;

/// `POST /sandbox/set` — Update sandbox basic config.
pub const SANDBOX_SET: Contract = Contract {
    id: "sandbox.set",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SandboxSetBody>("SandboxSetRequest", true),
    responseType: "SandboxSetResponse",
    method: "POST",
    path: "/sandbox/set",
    tags: &["sandbox"],
    summary: "Update sandbox basic config",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sandbox:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Update result",
        schema: Some(Schema::derived::<SandboxSetResponse200>()),
    },
    capability: Capability {
        resource: "sandbox",
        action: "write",
    },
};
