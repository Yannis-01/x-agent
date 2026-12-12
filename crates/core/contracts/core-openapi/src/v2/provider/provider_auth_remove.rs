use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderAuthRemoveBody;
use model_providers_contracts::responses::provider::ProviderAuthRemoveResponse200;

pub const PROVIDER_AUTH_REMOVE: SdkContract = SdkContract::v2("provider.auth.remove")
    .post("/provider/auth/remove")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderAuthRemoveBody>("ProviderAuthRemoveRequest"))
    .tags(&["provider"])
    .summary("Remove provider authentication")
    .description("Removes the API key from a custom provider. Deletes providers.<id>.options.apiKey in ~/.cac/settings.json.")
    .returns(Response::json::<ProviderAuthRemoveResponse200>(200, "ProviderCrudResponse", "Operation result"));
