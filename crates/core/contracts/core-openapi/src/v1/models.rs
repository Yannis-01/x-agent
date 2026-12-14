use crate::{Auth, Response, SdkContract};
use core_wire::requests::config::ConfigProvidersQuery;
use core_wire::responses::config::ProviderConfigProvidersResult;

pub const MODELS_LIST: SdkContract = SdkContract::v1("models.list")
    .get("/models")
    .public()
    .client_method("list")
    .auth(Auth::scope("providers:read"))
    .query::<ConfigProvidersQuery>()
    .tags(&["model"])
    .summary("List available models")
    .description("Returns the providers and models visible to the authorized catalog query. Forced refresh is available on the v2 provider catalog.")
    .returns(Response::json::<ProviderConfigProvidersResult>(
        200,
        "ProviderConfigProvidersResult",
        "Visible model catalog",
    ));

pub const CONTRACTS: &[&SdkContract] = &[&MODELS_LIST];
