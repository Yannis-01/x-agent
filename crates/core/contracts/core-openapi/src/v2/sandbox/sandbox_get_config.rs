use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::sandbox::SandboxGetConfigResponse200;

/// `GET /sandbox/config` — Get sandbox config and status.
pub const SANDBOX_GET_CONFIG: Contract = Contract {
    id: "sandbox.getConfig",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SandboxConfigResponse",
    method: "GET",
    path: "/sandbox/config",
    tags: &["sandbox"],
    summary: "Get sandbox config and status",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sandbox:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Sandbox config and status",
        schema: Some(Schema::derived::<SandboxGetConfigResponse200>()),
    },
    capability: Capability {
        resource: "sandbox",
        action: "read",
    },
};
