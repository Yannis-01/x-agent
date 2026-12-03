use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderTestBody;
use model_providers_contracts::responses::provider::ProviderTestResponse200;

pub const PROVIDER_TEST: Contract = Contract {
    id: "provider.test",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderTestBody>("ProviderTestRequest", true),
    responseType: "ProviderTestResponse",
    method: "POST",
    path: "/provider/test",
    tags: &["provider"],
    summary: "Test model connection",
    description: Some(
        "Sends a test completion request to the specified provider/model to verify API connectivity and model availability. Returns the response text and elapsed time on success.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("providers:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Test result",
        schema: Some(Schema::of::<ProviderTestResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "test",
    },
};
