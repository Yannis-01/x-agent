use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::provider::ProviderDisableBody;
use core_wire::responses::provider::ProviderDisableResponse200;

pub const PROVIDER_DISABLE: Contract = Contract {
    id: "provider.disable",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderDisableBody>("ProviderDisableRequest", true),
    responseType: "ProviderCrudResponse",
    method: "POST",
    path: "/provider/disable",
    tags: &["provider"],
    summary: "Disable a provider (disconnect, keep apiKey)",
    description: Some(
        "Disables a custom provider by setting disabled:true in settings.json. The apiKey is preserved — only runtime availability is affected. Publishes provider.disabled SSE event.",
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
        schema: Some(Schema::of::<ProviderDisableResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "disable",
    },
};
