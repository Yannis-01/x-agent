use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderAddBody;
use model_providers_contracts::responses::provider::ProviderAddResponse200;

pub const PROVIDER_ADD: Contract = Contract {
    id: "provider.add",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderAddBody>("ProviderAddRequest", true),
    responseType: "ProviderCrudResponse",
    method: "POST",
    path: "/provider/add",
    tags: &["provider"],
    summary: "Add a custom provider",
    description: Some(
        "Adds a new custom provider configuration to ~/.cac/settings.json. Rejects builtin provider IDs and duplicate provider IDs.",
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
        schema: Some(Schema::of::<ProviderAddResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "add",
    },
};
