use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderDisableBody;
use model_providers_contracts::responses::provider::ProviderDisableResponse200;

pub const PROVIDER_DISABLE: SdkContract = SdkContract::v2("provider.disable")
    .post("/provider/disable")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderDisableBody>("ProviderDisableRequest"))
    .tags(&["provider"])
    .summary("Disable a provider (disconnect, keep apiKey)")
    .description("Disables a custom provider by setting disabled:true in settings.json. The apiKey is preserved — only runtime availability is affected. Publishes provider.disabled SSE event.")
    .returns(Response::json::<ProviderDisableResponse200>(200, "ProviderCrudResponse", "Operation result"));
