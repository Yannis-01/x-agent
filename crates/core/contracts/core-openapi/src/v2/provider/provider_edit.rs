use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderEditBody;
use model_providers_contracts::responses::provider::ProviderEditResponse200;

pub const PROVIDER_EDIT: SdkContract = SdkContract::v2("provider.edit")
    .patch("/provider/edit")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderEditBody>(
        "ProviderEditRequest",
    ))
    .tags(&["provider"])
    .summary("Edit an existing custom provider")
    .description("Edits fields of an existing custom provider. Builtin providers cannot be edited.")
    .returns(Response::json::<ProviderEditResponse200>(
        200,
        "ProviderCrudResponse",
        "Operation result",
    ));
