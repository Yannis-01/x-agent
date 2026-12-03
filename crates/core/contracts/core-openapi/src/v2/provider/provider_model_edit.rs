use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderModelEditBody;
use model_providers_contracts::responses::provider::ProviderModelEditResponse200;

pub const PROVIDER_MODEL_EDIT: Contract = Contract {
    id: "provider.model.edit",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderModelEditBody>("ModelEditRequest", true),
    responseType: "ProviderCrudResponse",
    method: "PATCH",
    path: "/provider/model/edit",
    tags: &["provider"],
    summary: "Edit a model under a provider",
    description: Some(
        "Edits fields of an existing model configuration. Validates that context >= output when both are provided.",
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
        schema: Some(Schema::of::<ProviderModelEditResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "model.edit",
    },
};
