use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderDeleteBody;
use model_providers_contracts::responses::provider::ProviderDeleteResponse200;

pub const PROVIDER_DELETE: Contract = Contract {
    id: "provider.delete",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderDeleteBody>("ProviderDeleteRequest", true),
    responseType: "ProviderCrudResponse",
    method: "DELETE",
    path: "/provider/delete",
    tags: &["provider"],
    summary: "Delete a custom provider",
    description: Some(
        "Deletes a custom provider and all its models from configuration. Builtin providers cannot be deleted.",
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
        schema: Some(Schema::of::<ProviderDeleteResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "delete",
    },
};
