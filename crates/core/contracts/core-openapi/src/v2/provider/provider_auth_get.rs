use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderAuthGetBody;
use model_providers_contracts::responses::provider::ProviderAuthGetResponse200;

pub const PROVIDER_AUTH_GET: Contract = Contract {
    id: "provider.auth.get",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderAuthGetBody>("ProviderAuthGetRequest", true),
    responseType: "ProviderAuthStatusResponse",
    method: "POST",
    path: "/provider/auth/get",
    tags: &["provider"],
    summary: "Get provider authentication status",
    description: Some(
        "Queries whether a custom provider has an API key configured. Returns authenticated=true if providers.<id>.options.apiKey exists.",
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
        description: "Auth status",
        schema: Some(Schema::of::<ProviderAuthGetResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "auth.get",
    },
};
