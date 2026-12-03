use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderModelDeleteBody;
use model_providers_contracts::responses::provider::ProviderModelDeleteResponse200;

pub const PROVIDER_MODEL_DELETE: Contract = Contract {
    id: "provider.model.delete",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderModelDeleteBody>("ModelDeleteRequest", true),
    responseType: "ProviderCrudResponse",
    method: "DELETE",
    path: "/provider/model/delete",
    tags: &["provider"],
    summary: "Delete a model from a provider",
    description: Some(
        "Deletes a model configuration from a custom provider. Builtin provider models cannot be deleted.",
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
        schema: Some(Schema::of::<ProviderModelDeleteResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "model.delete",
    },
};
