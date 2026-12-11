use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderAuthSetBody;
use model_providers_contracts::responses::provider::ProviderAuthSetResponse200;

pub const PROVIDER_AUTH_SET: SdkContract = SdkContract::v2("provider.auth.set")
    .post("/provider/auth/set")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderAuthSetBody>("ProviderAuthSetRequest"))
    .tags(&["provider"])
    .summary("Set provider authentication")
    .description("Sets the API key for a custom provider. Writes to providers.<id>.options.apiKey in ~/.cac/settings.json (same storage path as addProvider's options.apiKey).")
    .returns(Response::json::<ProviderAuthSetResponse200>(200, "ProviderCrudResponse", "Operation result"));
