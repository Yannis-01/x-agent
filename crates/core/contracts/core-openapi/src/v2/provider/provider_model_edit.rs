use crate::{Auth, Body, Response, SdkContract};
use model_providers_contracts::requests::provider::ProviderModelEditBody;
use model_providers_contracts::responses::provider::ProviderModelEditResponse200;

pub const PROVIDER_MODEL_EDIT: SdkContract = SdkContract::v2("provider.model.edit")
    .patch("/provider/model/edit")
    .public()
    .auth(Auth::scope("providers:write"))
    .body(Body::required_json::<ProviderModelEditBody>("ModelEditRequest"))
    .tags(&["provider"])
    .summary("Edit a model under a provider")
    .description("Edits fields of an existing model configuration. Supplying newModelID atomically moves the model configuration to a new ID, retaining provider roles and custom metadata. Validates that context >= output when both are provided.")
    .returns(Response::json::<ProviderModelEditResponse200>(200, "ProviderCrudResponse", "Operation result"));
