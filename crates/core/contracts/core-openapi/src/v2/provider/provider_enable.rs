use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderEnableBody;
use model_providers_contracts::responses::provider::ProviderEnableResponse200;

pub const PROVIDER_ENABLE: Contract = Contract {
    id: "provider.enable",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderEnableBody>("ProviderEnableRequest", true),
    responseType: "ProviderCrudResponse",
    method: "POST",
    path: "/provider/enable",
    tags: &["provider"],
    summary: "Enable a provider (reconnect, restore availability)",
    description: Some(
        "Enables a previously disabled provider by setting disabled:false in settings.json. Restores runtime availability for the provider. Publishes provider.enabled SSE event.",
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
        schema: Some(Schema::of::<ProviderEnableResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "enable",
    },
};
