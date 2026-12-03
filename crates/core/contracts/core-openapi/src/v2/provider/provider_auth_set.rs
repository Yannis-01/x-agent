use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderAuthSetBody;
use model_providers_contracts::responses::provider::ProviderAuthSetResponse200;

pub const PROVIDER_AUTH_SET: Contract = Contract {
    id: "provider.auth.set",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderAuthSetBody>("ProviderAuthSetRequest", true),
    responseType: "ProviderCrudResponse",
    method: "POST",
    path: "/provider/auth/set",
    tags: &["provider"],
    summary: "Set provider authentication",
    description: Some(
        "Sets the API key for a custom provider. Writes to providers.<id>.options.apiKey in ~/.cac/settings.json (same storage path as addProvider's options.apiKey).",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("providers:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Operation result",
        schema: Some(Schema::of::<ProviderAuthSetResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "auth.set",
    },
};
