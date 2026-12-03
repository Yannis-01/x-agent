use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderAuthRemoveBody;
use model_providers_contracts::responses::provider::ProviderAuthRemoveResponse200;

pub const PROVIDER_AUTH_REMOVE: Contract = Contract {
    id: "provider.auth.remove",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderAuthRemoveBody>("ProviderAuthRemoveRequest", true),
    responseType: "ProviderCrudResponse",
    method: "POST",
    path: "/provider/auth/remove",
    tags: &["provider"],
    summary: "Remove provider authentication",
    description: Some(
        "Removes the API key from a custom provider. Deletes providers.<id>.options.apiKey in ~/.cac/settings.json.",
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
        schema: Some(Schema::of::<ProviderAuthRemoveResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "auth.remove",
    },
};
