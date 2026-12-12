use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderDeleteBody;
use model_providers_contracts::responses::provider::ProviderDeleteResponse200;

pub const PROVIDER_DELETE: SdkContract = SdkContract::v2("provider.delete")
    .delete("/provider/delete")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderDeleteBody>("ProviderDeleteRequest"))
    .tags(&["provider"])
    .summary("Delete a custom provider")
    .description("Deletes a custom provider and all its models from configuration. Builtin providers cannot be deleted.")
    .returns(Response::json::<ProviderDeleteResponse200>(200, "ProviderCrudResponse", "Operation result"));
