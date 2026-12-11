use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderModelDeleteBody;
use model_providers_contracts::responses::provider::ProviderModelDeleteResponse200;

pub const PROVIDER_MODEL_DELETE: SdkContract = SdkContract::v2("provider.model.delete")
    .delete("/provider/model/delete")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderModelDeleteBody>("ModelDeleteRequest"))
    .tags(&["provider"])
    .summary("Delete a model from a provider")
    .description("Deletes a model configuration from a custom provider. Builtin provider models cannot be deleted.")
    .returns(Response::json::<ProviderModelDeleteResponse200>(200, "ProviderCrudResponse", "Operation result"));
