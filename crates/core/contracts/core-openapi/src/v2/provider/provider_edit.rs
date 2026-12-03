use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use model_providers_contracts::requests::provider::ProviderEditBody;
use model_providers_contracts::responses::provider::ProviderEditResponse200;

pub const PROVIDER_EDIT: Contract = Contract {
    id: "provider.edit",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<ProviderEditBody>("ProviderEditRequest", true),
    responseType: "ProviderCrudResponse",
    method: "PATCH",
    path: "/provider/edit",
    tags: &["provider"],
    summary: "Edit an existing custom provider",
    description: Some(
        "Edits fields of an existing custom provider. Builtin providers cannot be edited.",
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
        schema: Some(Schema::of::<ProviderEditResponse200>()),
    },
    capability: Capability {
        resource: "provider",
        action: "edit",
    },
};
