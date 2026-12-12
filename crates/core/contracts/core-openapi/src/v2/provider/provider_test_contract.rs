use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderTestBody;
use model_providers_contracts::responses::provider::ProviderTestResponse200;

pub const PROVIDER_TEST: SdkContract = SdkContract::v2("provider.test")
    .post("/provider/test")
    .public()
    .auth(Auth::scope("providers:read"))
    .body(Body::required_json::<ProviderTestBody>("ProviderTestRequest"))
    .tags(&["provider"])
    .summary("Test model connection")
    .description("Sends a test completion request to the specified provider/model to verify API connectivity and model availability. Returns the response text and elapsed time on success.")
    .returns(Response::json::<ProviderTestResponse200>(200, "ProviderTestResponse", "Test result"));
