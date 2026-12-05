use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::sandbox::SandboxSetupBody;
use core_wire::responses::sandbox::SandboxSetupResponse200;

/// `POST /sandbox/setup` — Run Windows sandbox setup (elevated/unelevated).
pub const SANDBOX_SETUP: Contract = Contract {
    id: "sandbox.setup",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SandboxSetupBody>("SandboxSetupRequest", true),
    responseType: "SandboxSetupResponse",
    method: "POST",
    path: "/sandbox/setup",
    tags: &["sandbox"],
    summary: "Run Windows sandbox setup (elevated/unelevated)",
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
        description: "Setup result",
        schema: Some(Schema::derived::<SandboxSetupResponse200>()),
    },
    capability: Capability {
        resource: "sandbox",
        action: "setup",
    },
};
