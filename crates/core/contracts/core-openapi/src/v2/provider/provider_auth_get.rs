use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderAuthGetBody;
use model_providers_contracts::responses::provider::ProviderAuthGetResponse200;

pub const PROVIDER_AUTH_GET: SdkContract = SdkContract::v2("provider.auth.get")
    .post("/provider/auth/get")
    .public()
    .auth(Auth::scope("providers:read"))
    .body(Body::required_json::<ProviderAuthGetBody>("ProviderAuthGetRequest"))
    .tags(&["provider"])
    .summary("Get provider authentication status")
    .description("Queries whether a custom provider has an API key configured. Returns authenticated=true if providers.<id>.options.apiKey exists.")
    .returns(Response::json::<ProviderAuthGetResponse200>(200, "ProviderAuthStatusResponse", "Auth status"));
