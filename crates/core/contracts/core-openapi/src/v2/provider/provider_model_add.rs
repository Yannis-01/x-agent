use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderModelAddBody;
use model_providers_contracts::responses::provider::ProviderModelAddResponse200;

pub const PROVIDER_MODEL_ADD: Contract = Contract {
    id: "provider.model.add",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderModelAddBody>("ModelAddRequest", true),
    responseType: "ProviderCrudResponse",
    method: "POST",
    path: "/provider/model/add",
    tags: &["provider"],
    summary: "Add a model to a provider",
    description: Some(
        "Adds a new model configuration under an existing custom provider. Validates that context >= output when both are provided.",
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
        schema: Some(Schema::of::<ProviderModelAddResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "model.add",
    },
};
