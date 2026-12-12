use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderEnableBody;
use model_providers_contracts::responses::provider::ProviderEnableResponse200;

pub const PROVIDER_ENABLE: SdkContract = SdkContract::v2("provider.enable")
    .post("/provider/enable")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderEnableBody>("ProviderEnableRequest"))
    .tags(&["provider"])
    .summary("Enable a provider (reconnect, restore availability)")
    .description("Enables a previously disabled provider by setting disabled:false in settings.json. Restores runtime availability for the provider. Publishes provider.enabled SSE event.")
    .returns(Response::json::<ProviderEnableResponse200>(200, "ProviderCrudResponse", "Operation result"));
