use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderModelAddBody;
use model_providers_contracts::responses::provider::ProviderModelAddResponse200;

pub const PROVIDER_MODEL_ADD: SdkContract = SdkContract::v2("provider.model.add")
    .post("/provider/model/add")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderModelAddBody>("ModelAddRequest"))
    .tags(&["provider"])
    .summary("Add a model to a provider")
    .description("Adds a new model configuration under an existing custom provider. Validates that context >= output when both are provided.")
    .returns(Response::json::<ProviderModelAddResponse200>(200, "ProviderCrudResponse", "Operation result"));
