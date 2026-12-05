use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::config::ConfigValidationResponse200;

/// `GET /config/validation` — Get settings validation errors.
pub const CONFIG_VALIDATION: Contract = Contract {
    id: "config.validation",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SettingsValidationResponse",
    method: "GET",
    path: "/config/validation",
    tags: &["config"],
    summary: "Get settings validation errors",
    description: Some(
        "Returns validation errors found in settings files at server startup. Invalid files are skipped entirely — errors are informational, not blocking. TUI clients use this to show a settings error dialog before rendering the REPL.",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Settings validation result",
        schema: Some(Schema::derived::<ConfigValidationResponse200>()),
    },
    capability: Capability {
        resource: "config",
        action: "validation",
    },
};
