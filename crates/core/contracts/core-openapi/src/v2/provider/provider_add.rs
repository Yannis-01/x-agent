use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderAddBody;
use model_providers_contracts::responses::provider::ProviderAddResponse200;

pub const PROVIDER_ADD: SdkContract = SdkContract::v2("provider.add")
    .post("/provider/add")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderAddBody>("ProviderAddRequest"))
    .tags(&["provider"])
    .summary("Add a custom provider")
    .description("Adds a new custom provider configuration to ~/.cac/settings.json. Rejects builtin provider IDs and duplicate provider IDs.")
    .returns(Response::json::<ProviderAddResponse200>(200, "ProviderCrudResponse", "Operation result"));
